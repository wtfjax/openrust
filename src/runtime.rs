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
    pub turn_id: String,
    pub item_id: i64,
    /// Queue item kind: `user`, `agent` or `routine`.
    pub kind: String,
    pub text: String,
    pub thought: String,
    pub tools: Vec<String>,
    pub notes: Vec<String>,
    pub cancel: Cancel,
}

/// What changed, so the interface can refresh just that.
#[derive(Clone, Debug)]
pub enum RtEvent {
    /// Database changed (agents, queue or messages), possibly by another process.
    Changed,
    TurnStarted { agent_id: String },
    /// The queued item became the turn's opening message.
    Claimed { agent_id: String, item_id: i64 },
    /// Streaming text, reasoning, tool lines or notes changed.
    Progress { agent_id: String },
    TurnEnded { agent_id: String, turn_id: String, item_id: i64, status: &'static str, error: Option<String>, answer: Option<String> },
}

pub type Repaint = Arc<dyn Fn(RtEvent) + Send + Sync>;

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

    pub fn changed(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
        (self.repaint)(RtEvent::Changed);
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
                if agent.paused || busy.contains(&agent.id) || !crate::agent_duplicate::may_drain(&agent.id) {
                    continue;
                }
                if let Some(item) = self.store.claim_next(&agent.id) {
                    let rt = self.clone();
                    self.live.lock().unwrap_or_else(|e| e.into_inner()).insert(
                        agent.id.clone(),
                        Live {
                            started: Instant::now(),
                            turn_id: format!("turn-{}", item.id),
                            item_id: item.id,
                            kind: item.kind.clone(),
                            text: String::new(),
                            thought: String::new(),
                            tools: Vec::new(),
                            notes: Vec::new(),
                            cancel: Cancel::default(),
                        },
                    );
                    (self.repaint)(RtEvent::TurnStarted { agent_id: agent.id.clone() });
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
        (self.repaint)(RtEvent::Progress { agent_id: agent_id.to_string() });
    }

    fn run_item(self: Arc<Self>, item: QueueItem) {
        let id = item.agent_id.clone();
        let Some(mut agent) = self.store.agent(&id) else {
            self.store.finish_item(item.id);
            self.live.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return;
        };
        if agent.model == "default" {
            agent.model.clear();
        }
        let history = self.store.messages(&id, HISTORY);
        let (role, prompt) = match item.kind.as_str() {
            "agent" => ("agent", format!("[Message from {}]\n{}", item.author, item.content)),
            crate::routines::ROUTINE_ROLE => (
                crate::routines::ROUTINE_ROLE,
                crate::routines::prompt(&self.store, &item.author, &item.content),
            ),
            crate::workflow_runs::ROLE => {
                (crate::routines::ROUTINE_ROLE, crate::workflow_runs::prompt(&self.store, &item.author, &item.content))
            }
            _ => ("user", item.content.clone()),
        };
        let row = self.store.add_message_ext(&id, role, &item.author, &item.content, Some(&format!("q{}", item.id)));
        let prompt = match crate::message_marks::claimed(&self.store, item.id, row) {
            Some(reply) if role == "user" => crate::message_marks::reply_prompt(&self.store, &id, &reply, &item.content),
            _ => prompt,
        };
        (self.repaint)(RtEvent::Claimed { agent_id: id.clone(), item_id: item.id });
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
        let status: &'static str = if cancel.is_cancelled() {
            "interrupted"
        } else if result.is_err() {
            "failed"
        } else {
            "completed"
        };

        let live = self.live(&id);
        if let Some(l) = &live {
            let mut lines: Vec<String> = l.tools.iter().map(|t| format!("› {t}")).collect();
            lines.extend(l.notes.iter().map(|n| format!("· {n}")));
            if !lines.is_empty() {
                self.store.add_message(&id, "tool", "", &lines.join("\n"));
            }
        }
        let error = result.as_ref().err().map(|e| e.trim().to_string());
        let answer = result.as_ref().ok().map(|t| t.trim().to_string());
        match result {
            Ok(text) if !text.trim().is_empty() => {
                // A scheduled run with nothing to report answers [[no-update]]: the
                // answer is dropped and the run stays quiet (settleQuietRoutineTurn).
                let quiet = item.kind == crate::routines::ROUTINE_ROLE
                    && crate::routines::is_no_update(&text)
                    && crate::routines::quiet_run(&self.store, &item.author);
                if !quiet {
                    self.store.add_message(&id, "assistant", &agent.name, text.trim());
                }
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
        // A failed message of the user or a teammate stays, marked failed, so the turn can be
        // retried; routine and workflow runs settle their own failures.
        match &error {
            Some(e) if status == "failed" && matches!(item.kind.as_str(), "user" | "agent") => {
                crate::turn_state::turn_failed(&self.store, item.id, e)
            }
            _ => self.store.finish_item(item.id),
        }
        let turn_id = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
            .map(|l| l.turn_id)
            .unwrap_or_default();
        self.version.fetch_add(1, Ordering::SeqCst);
        (self.repaint)(RtEvent::TurnEnded { agent_id: id.clone(), turn_id, item_id: item.id, status, error, answer });
        self.notify();
    }
}
