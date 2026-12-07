//! Agent runtime: one scheduler thread drains each agent's FIFO queue, one turn
//! at a time per agent, all agents in parallel. Live turn state is shared with
//! the UI behind a mutex; the UI only reads it.

use crate::proc::Cancel;
use crate::providers::{self, Ev, TurnInput};
use crate::store::{QueueItem, Store};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const HISTORY: usize = 40;

#[derive(Clone)]
pub struct Live {
    pub started: Instant,
    pub text: String,
    pub thought: String,
    pub tools: Vec<String>,
    pub notes: Vec<String>,
    pub cancel: Cancel,
}

pub type Repaint = Arc<dyn Fn() + Send + Sync>;

pub struct Runtime {
    pub store: Arc<Store>,
    live: Mutex<HashMap<String, Live>>,
    wake: (Mutex<bool>, Condvar),
    version: AtomicU64,
    repaint: Repaint,
    mcp_exe: Option<std::path::PathBuf>,
}

impl Runtime {
    pub fn start(store: Arc<Store>, repaint: Repaint) -> Arc<Runtime> {
        store.recover_queue();
        let rt = Arc::new(Runtime {
            store,
            live: Mutex::new(HashMap::new()),
            wake: (Mutex::new(false), Condvar::new()),
            version: AtomicU64::new(1),
            repaint,
            mcp_exe: std::env::current_exe().ok(),
        });
        let worker = rt.clone();
        std::thread::Builder::new()
            .name("scheduler".into())
            .spawn(move || worker.schedule_loop())
            .expect("scheduler thread");
        rt
    }

    /// Bumped on every change the UI should reload from the database.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    pub fn changed(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
        (self.repaint)();
    }

    pub fn notify(&self) {
        let (lock, cv) = &self.wake;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    pub fn send(&self, agent_id: &str, text: &str) {
        self.store.enqueue(agent_id, "Você", "user", text);
        self.changed();
        self.notify();
    }

    pub fn cancel(&self, agent_id: &str) {
        if let Some(l) = self.live.lock().unwrap_or_else(|e| e.into_inner()).get(agent_id) {
            l.cancel.cancel();
        }
    }

    pub fn live(&self, agent_id: &str) -> Option<Live> {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).get(agent_id).cloned()
    }

    pub fn running(&self) -> Vec<String> {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect()
    }

    fn schedule_loop(self: Arc<Self>) {
        let mut last_data_version = self.store.data_version();
        loop {
            // Another process (an `openrust mcp` helper) wrote to the database.
            let dv = self.store.data_version();
            if dv != last_data_version {
                last_data_version = dv;
                self.changed();
            }
            let busy: Vec<String> = self.running();
            for agent in self.store.agents() {
                if agent.paused || busy.contains(&agent.id) {
                    continue;
                }
                if let Some(item) = self.store.claim_next(&agent.id) {
                    let rt = self.clone();
                    self.live.lock().unwrap_or_else(|e| e.into_inner()).insert(
                        agent.id.clone(),
                        Live {
                            started: Instant::now(),
                            text: String::new(),
                            thought: String::new(),
                            tools: Vec::new(),
                            notes: Vec::new(),
                            cancel: Cancel::default(),
                        },
                    );
                    std::thread::spawn(move || rt.run_item(item));
                }
            }
            let (lock, cv) = &self.wake;
            let mut woke = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !*woke {
                woke = cv
                    .wait_timeout(woke, Duration::from_millis(1000))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            *woke = false;
        }
    }

    fn with_live(&self, agent_id: &str, f: impl FnOnce(&mut Live)) {
        if let Some(l) = self.live.lock().unwrap_or_else(|e| e.into_inner()).get_mut(agent_id) {
            f(l);
        }
        (self.repaint)();
    }

    fn run_item(self: Arc<Self>, item: QueueItem) {
        let id = item.agent_id.clone();
        let Some(agent) = self.store.agent(&id) else {
            self.store.finish_item(item.id);
            self.live.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return;
        };
        let history = self.store.messages(&id, HISTORY);
        let (role, prompt) = if item.kind == "agent" {
            ("agent", format!("[Message from {}]\n{}", item.author, item.content))
        } else {
            ("user", item.content.clone())
        };
        self.store.add_message(&id, role, &item.author, &item.content);
        self.changed();

        let cancel = self
            .live(&id)
            .map(|l| l.cancel)
            .unwrap_or_default();
        let input = TurnInput { agent: &agent, prompt, history, mcp_exe: self.mcp_exe.clone() };
        let store = self.store.clone();
        let mut sink = |ev: Ev| match ev {
            Ev::Text(t) => self.with_live(&id, |l| l.text.push_str(&t)),
            Ev::Thought(t) => self.with_live(&id, |l| l.thought.push_str(&t)),
            Ev::Tool(t) => self.with_live(&id, |l| l.tools.push(t)),
            Ev::Note(t) => self.with_live(&id, |l| l.notes.push(t)),
            Ev::Session(s) => store.set_session(&id, Some(&s)),
        };
        let result = providers::run_turn(&input, &mut sink, &cancel);

        let live = self.live(&id);
        if let Some(l) = &live {
            let mut lines: Vec<String> = l.tools.iter().map(|t| format!("› {t}")).collect();
            lines.extend(l.notes.iter().map(|n| format!("· {n}")));
            if !lines.is_empty() {
                self.store.add_message(&id, "tool", "", &lines.join("\n"));
            }
        }
        match result {
            Ok(text) if !text.trim().is_empty() => {
                self.store.add_message(&id, "assistant", &agent.name, text.trim());
            }
            Ok(_) => {}
            Err(e) => {
                // Keep any partial answer, then the error.
                if let Some(l) = &live {
                    if !l.text.trim().is_empty() {
                        self.store.add_message(&id, "assistant", &agent.name, l.text.trim());
                    }
                }
                self.store.add_message(&id, "error", "", e.trim());
            }
        }
        self.store.finish_item(item.id);
        self.live.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        self.changed();
        self.notify();
    }
}
