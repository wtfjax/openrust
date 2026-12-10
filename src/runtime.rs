//! Agent runtime: one scheduler thread drains each lane's FIFO queue, one turn at a time per
//! lane, all lanes in parallel. Lanes include an agent's main chat, tasks and local channel
//! sessions. An agent runs at most its task limit of task turns
//! beside its chat. Live turn state is shared with the UI behind a mutex; the UI only reads it.

use crate::proc::Cancel;
use crate::providers::{self, Ev, TurnInput};
use crate::store::{QueueItem, Store};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const HISTORY: usize = 40;

#[derive(Clone)]
pub struct Live {
    provider: String,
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
    /// Set when the turn stopped at the usage limit: the reset in seconds when known.
    pub limit: Option<Option<f64>>,
}

/// What changed, so the interface can refresh just that.
#[derive(Clone, Debug)]
pub enum RtEvent {
    ExternalWrite,
    ContextChanged,
    ChannelChanged {
        channel_id: String,
        revision: u64,
    },
    ChannelRoutinesChanged {
        channel_id: String,
    },
    /// Database changed (agents, queue or messages), possibly by another process.
    Changed,
    TurnStarted {
        agent_id: String,
    },
    /// The queued item became the turn's opening message.
    Claimed {
        agent_id: String,
        item_id: i64,
    },
    /// Streaming text, reasoning, tool lines or notes changed.
    Progress {
        agent_id: String,
    },
    TurnEnded {
        agent_id: String,
        turn_id: String,
        item_id: i64,
        status: &'static str,
        error: Option<String>,
        answer: Option<String>,
        /// The queue kind of the message the turn answered.
        kind: String,
    },
}

pub type Repaint = Arc<dyn Fn(RtEvent) + Send + Sync>;

pub struct Runtime {
    pub store: Arc<Store>,
    live: Mutex<HashMap<String, Live>>,
    dispatch: Mutex<()>,
    stopping: AtomicBool,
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
            dispatch: Mutex::new(()),
            stopping: AtomicBool::new(false),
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

    /// Serializes compaction reservations and queue claims for idle lanes.
    pub(crate) fn dispatch(&self) -> std::sync::MutexGuard<'_, ()> {
        self.dispatch.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn context_changed(&self) {
        (self.repaint)(RtEvent::ContextChanged);
    }

    pub fn send(&self, agent_id: &str, text: &str) {
        self.store.enqueue(agent_id, "Você", "user", text);
        self.changed();
        self.notify();
    }

    pub fn cancel(&self, agent_id: &str) {
        if let Some(l) = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
        {
            l.cancel.cancel();
        }
    }

    #[cfg(windows)]
    pub(crate) fn cancel_overlay_turn(&self, agent: &str, turn_id: &str) -> bool {
        let Some(lane) = self.lane_of_turn(turn_id) else {
            return false;
        };
        if crate::tasks::owner(&self.store, &lane) != agent {
            return false;
        }
        let live = self.live.lock().unwrap_or_else(|error| error.into_inner());
        let Some(turn) = live.get(&lane).filter(|turn| turn.turn_id == turn_id) else {
            return false;
        };
        turn.cancel.cancel();
        true
    }

    pub(crate) fn cancel_delivery(&self, lane: &str, item_id: i64) {
        let live = self.live.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(turn) = live.get(lane).filter(|turn| turn.item_id == item_id) {
            turn.cancel.cancel();
        }
    }

    pub fn live(&self, agent_id: &str) -> Option<Live> {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .cloned()
    }

    /// The lane running a turn.
    pub fn lane_of_turn(&self, turn_id: &str) -> Option<String> {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(_, l)| l.turn_id == turn_id)
            .map(|(lane, _)| lane.clone())
    }

    pub fn running(&self) -> Vec<String> {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    pub fn has_provider_turn(&self, provider: &str) -> bool {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|turn| turn.provider == provider)
    }

    pub fn has_queued_work(&self) -> bool {
        let pending = self.store.pending_counts();
        let off = crate::provider_use::off_providers(&self.store);
        !pending.is_empty()
            && self.store.agents().iter().any(|agent| {
                !agent.paused
                    && !off.contains(&agent.provider)
                    && crate::agent_duplicate::may_drain(&agent.id)
                    && (crate::usage_limits::may_drain(agent)
                        || crate::usage_limits::may_try(agent))
                    && (pending.contains_key(&agent.id)
                        || (crate::tasks::limit(agent) > 0
                            && crate::tasks::open(&self.store, &agent.id)
                                .iter()
                                .any(|task| pending.contains_key(&task.id))))
            })
    }

    pub fn shutdown(&self) {
        let cancels: Vec<_> = {
            let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            self.stopping.store(true, Ordering::Release);
            live.values().map(|turn| turn.cancel.clone()).collect()
        };
        self.notify();
        for cancel in cancels {
            cancel.cancel();
        }
    }

    fn schedule_loop(self: Arc<Self>) {
        let mut last_data_version = self.store.data_version();
        while !self.stopping.load(Ordering::Acquire) {
            // Another process (an `openrust mcp` helper) wrote to the database.
            let dv = self.store.data_version();
            if dv != last_data_version {
                last_data_version = dv;
                // close_task from a bridge stops the task's running turn.
                crate::tasks::stop_requested(&self, &self.store);
                (self.repaint)(RtEvent::ExternalWrite);
                self.changed();
            }
            let busy: Vec<String> = self.running();
            // Lanes that may start a turn now, with the item each would start.
            let mut waiting: Vec<(crate::store::Agent, QueueItem)> = Vec::new();
            let off = crate::provider_use::off_providers(&self.store);
            for agent in self.store.agents() {
                if agent.paused
                    || off.contains(&agent.provider)
                    || !crate::agent_duplicate::may_drain(&agent.id)
                {
                    continue;
                }
                // followUsageLimit: move to a backup model or back before draining.
                if crate::usage_limits::follow(&agent) {
                    continue;
                }
                if !crate::usage_limits::may_drain(&agent) && !crate::usage_limits::may_try(&agent)
                {
                    crate::usage_limits::announce_held(&agent);
                    continue;
                }
                // A lane that compacts its context waits (ContextCompaction `heldThreads`).
                if !busy.contains(&agent.id) && !crate::context::is_compacting(&agent.id) {
                    if let Some(item) = self.store.peek_next(&agent.id) {
                        waiting.push((agent.clone(), item));
                    } else {
                        self.compact_idle_cache(&agent.id, &agent, None);
                    }
                }
                for lane in
                    crate::channels::turns::ready_lanes(&self.store, &agent.id).unwrap_or_default()
                {
                    if !busy.contains(&lane) {
                        if let Some(item) = self.store.peek_next(&lane) {
                            waiting.push((agent.clone(), item));
                        }
                    }
                }
                // Task lanes: up to the agent's task limit at once (DrainScheduler "task-limit").
                let tasks = crate::tasks::open(&self.store, &agent.id);
                let limit = crate::tasks::limit(&agent) as usize;
                let mut running = tasks.iter().filter(|t| self.is_running(&t.id)).count();
                for t in &tasks {
                    if running >= limit {
                        break;
                    }
                    if self.is_running(&t.id) || crate::context::is_compacting(&t.id) {
                        continue;
                    }
                    if let Some(item) = self.store.peek_next(&t.id) {
                        waiting.push((agent.clone(), item));
                        running += 1;
                    } else {
                        self.compact_idle_cache(&t.id, &agent, Some(t));
                    }
                }
            }
            self.start_waiting(waiting);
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

    fn compact_idle_cache(
        self: &Arc<Self>,
        lane: &str,
        agent: &crate::store::Agent,
        task: Option<&crate::tasks::Task>,
    ) {
        if crate::providers::def(&agent.provider).kind != providers::Kind::Claude {
            return;
        }
        let session = match task {
            Some(t) => t.session_id.as_deref(),
            None => agent.session_id.as_deref(),
        };
        if !crate::context::Compaction::cache_due(&self.store, lane, session, Instant::now()) {
            return;
        }
        let dispatch = self.dispatch();
        if self.is_running(lane) || !self.store.queue(lane).is_empty() {
            return;
        }
        let Some((agent, task)) = crate::tasks::lane_agent(&self.store, lane) else {
            return;
        };
        if agent.paused
            || agent.session_id.as_deref() != session
            || task.as_ref().is_some_and(|t| t.closed_at.is_some())
        {
            return;
        }
        let work = crate::context::Compaction::reserve(
            &self.store,
            lane,
            agent,
            task.map(|t| t.id),
            crate::context::Trigger::CacheExpiry,
        );
        drop(dispatch);
        if let Ok(work) = work {
            work.start(self);
        }
    }

    /// TurnSlots: with a server turn limit, only as many lanes start as there are free places,
    /// a person's message before an agent's, then the oldest first.
    fn start_waiting(self: &Arc<Self>, mut waiting: Vec<(crate::store::Agent, QueueItem)>) {
        let mut free = match crate::host_settings::turn_limit() {
            Some(limit) => limit.saturating_sub(self.running().len()),
            None => usize::MAX,
        };
        if waiting.len() > free {
            waiting.sort_by(|(_, a), (_, b)| {
                (
                    !matches!(a.kind.as_str(), "user" | crate::channels::turns::KIND),
                    a.created_at,
                    &a.agent_id,
                )
                    .cmp(&(
                        !matches!(b.kind.as_str(), "user" | crate::channels::turns::KIND),
                        b.created_at,
                        &b.agent_id,
                    ))
            });
        }
        for (agent, head) in waiting {
            if free == 0 || self.stopping.load(Ordering::Acquire) {
                break;
            }
            let dispatch = self.dispatch();
            let lane = &head.agent_id;
            if self.is_running(lane) || crate::context::is_compacting(lane) {
                continue;
            }
            if head.kind == crate::channels::turns::KIND {
                if !crate::usage_limits::may_drain(&agent) && !crate::usage_limits::may_try(&agent)
                {
                    continue;
                }
                if let Some(work) = crate::channels::turns::reserve_compaction(&self.store, lane) {
                    drop(dispatch);
                    work.start(self);
                    continue;
                }
                if let Ok(Some(item)) = crate::channels::turns::claim(&self.store, lane) {
                    self.begin(&agent, item);
                    free -= 1;
                }
                continue;
            }
            let Some(head) = self.store.peek_next(lane) else {
                continue;
            };
            let Some((session_agent, task)) = crate::tasks::lane_agent(&self.store, lane) else {
                continue;
            };
            if session_agent.paused || task.as_ref().is_some_and(|t| t.closed_at.is_some()) {
                continue;
            }
            if let Ok(work) = crate::context::Compaction::reserve(
                &self.store,
                lane,
                session_agent,
                task.map(|t| t.id),
                crate::context::Trigger::Size {
                    input_characters: head.content.encode_utf16().count(),
                },
            ) {
                drop(dispatch);
                work.start(self);
                self.notify();
                continue;
            }
            if let Some(item) = self.store.claim_next(lane) {
                self.begin(&agent, item);
                free -= 1;
            }
        }
    }

    /// The server runs as many turns as its turn limit allows (the "machine" hold).
    pub fn server_full(&self) -> bool {
        crate::host_settings::turn_limit().is_some_and(|limit| self.running().len() >= limit)
    }

    fn is_running(&self, lane: &str) -> bool {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(lane)
    }

    /// Starts a claimed item's turn in its lane.
    fn begin(self: &Arc<Self>, agent: &crate::store::Agent, item: QueueItem) {
        crate::usage_limits::try_started(agent);
        let rt = self.clone();
        let lane = item.agent_id.clone();
        crate::context::cancel_cache_compaction(&lane);
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        live.insert(
            lane.clone(),
            Live {
                provider: agent.provider.clone(),
                started: Instant::now(),
                turn_id: format!("turn-{}", item.id),
                item_id: item.id,
                kind: item.kind.clone(),
                text: String::new(),
                thought: String::new(),
                tools: Vec::new(),
                notes: Vec::new(),
                cancel: Cancel::default(),
                limit: None,
            },
        );
        drop(live);
        if item.kind != crate::channels::turns::KIND {
            (self.repaint)(RtEvent::TurnStarted { agent_id: lane });
        }
        std::thread::spawn(move || rt.run_item(item));
    }

    fn with_live(&self, agent_id: &str, f: impl FnOnce(&mut Live)) {
        if let Some(l) = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(agent_id)
        {
            f(l);
        }
        (self.repaint)(RtEvent::Progress {
            agent_id: agent_id.to_string(),
        });
    }

    fn run_item(self: Arc<Self>, item: QueueItem) {
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        if item.kind == crate::channels::turns::KIND {
            self.run_channel_item(&item);
            return;
        }
        // `id` is the lane: the agent's chat, or one of its tasks with the task's own session.
        let id = item.agent_id.clone();
        let Some((mut agent, task)) = crate::tasks::lane_agent(&self.store, &id) else {
            self.store.finish_item(item.id);
            self.live
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return;
        };
        let owner = agent.id.clone();
        let turn_model = agent.model.clone();
        if agent.model == "default" {
            agent.model.clear();
        }
        let history = self.store.messages(&id, HISTORY);
        let (role, prompt) = match item.kind.as_str() {
            "agent" => (
                "agent",
                format!("[Message from {}]\n{}", item.author, item.content),
            ),
            crate::routines::ROUTINE_ROLE => (
                crate::routines::ROUTINE_ROLE,
                crate::routines::prompt(&self.store, &item.author, &item.content),
            ),
            crate::agent_waits::KIND => (crate::agent_waits::KIND, item.content.clone()),
            crate::workflow_runs::ROLE => (
                crate::routines::ROUTINE_ROLE,
                crate::workflow_runs::prompt(&self.store, &item.author, &item.content),
            ),
            crate::tasks::BRIEF_KIND => ("agent", crate::tasks::brief_prompt(&item.content)),
            crate::tasks::REPORT_KIND => (
                crate::tasks::REPORT_KIND,
                crate::tasks::report_prompt(&self.store, &item.author, &item.content),
            ),
            _ => ("user", item.content.clone()),
        };
        let row = self.store.add_message_ext(
            &id,
            role,
            &item.author,
            &item.content,
            Some(&format!("q{}", item.id)),
        );
        let prompt = match crate::message_marks::claimed(&self.store, item.id, row) {
            Some(reply) if role == "user" => {
                crate::message_marks::reply_prompt(&self.store, &id, &reply, &item.content)
            }
            _ => prompt,
        };
        // The message's files, listed with their paths (deliveryPromptInput).
        let attached = crate::attachments::of_queue_item(&self.store, item.id);
        let prompt = crate::attachments::prompt_with_files(&prompt, &attached);
        let prompt = crate::agent_waits::prompt(&self.store, &owner, item.id, prompt);
        // Work that stopped at a usage limit goes on from where it stopped.
        let prompt = match crate::usage_limits::continuation(&self.store, item.id) {
            Some(resume) => crate::usage_limits::continuation_prompt(&resume, &prompt),
            None => prompt,
        };
        (self.repaint)(RtEvent::Claimed {
            agent_id: id.clone(),
            item_id: item.id,
        });
        self.changed();

        let cancel = self.live(&id).map(|l| l.cancel).unwrap_or_default();
        if item.kind == crate::messaging::DISCORD_KIND
            && crate::messaging::stopped(&self.store, item.id)
        {
            cancel.cancel();
        }
        let telegram = item.kind == crate::messaging::TELEGRAM_KIND;
        let input = TurnInput {
            agent: &agent,
            store: Some(&self.store),
            prompt,
            history,
            mcp_exe: if telegram || item.kind == crate::messaging::DISCORD_KIND {
                None
            } else {
                self.mcp_exe.clone()
            },
            attachments: attached,
            lane: task.as_ref().map(|t| t.id.clone()),
            turn_id: self.live(&id).map(|l| l.turn_id).unwrap_or_default(),
            compact: false,
            text_only: telegram,
        };
        let store = self.store.clone();
        let mut long_cache_write = false;
        let mut sink = |ev: Ev| match ev {
            Ev::Text(t) => self.with_live(&id, |l| l.text.push_str(&t)),
            Ev::Thought(t) => self.with_live(&id, |l| l.thought.push_str(&t)),
            Ev::Tool(t) => self.with_live(&id, |l| l.tools.push(t)),
            Ev::Note(t) => self.with_live(&id, |l| l.notes.push(t)),
            Ev::Session(s) => {
                crate::context::bind(&id, &s);
                match &task {
                    Some(t) => crate::tasks::set_session(&store, &t.id, &agent.provider, &s),
                    None => store.set_session(&id, Some(&s)),
                }
            }
            Ev::UsageLimit(r) => self.with_live(&id, |l| l.limit = Some(r)),
            Ev::ClaudeCacheWrite { long } => long_cache_write = long,
            Ev::Context {
                used,
                window,
                estimated,
            } => {
                crate::context::observe_usage(&store, &id, &agent.provider, used, window, estimated)
            }
            Ev::Compaction { status, compare } => {
                crate::context::observe_compaction(&store, &id, &agent.provider, status, compare)
            }
        };
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        let result = if telegram {
            providers::run_text_only(
                &input,
                &mut sink,
                &cancel,
                agent.session_id.as_deref().as_slice(),
            )
        } else if item.kind == crate::messaging::DISCORD_KIND && cancel.is_cancelled() {
            Ok(String::new())
        } else {
            providers::run_turn(&input, &mut sink, &cancel)
        };
        crate::context::finish_provider_turn(&self.store, &id, &agent.provider);
        let status: &'static str = if cancel.is_cancelled() {
            "interrupted"
        } else if result.is_err() {
            "failed"
        } else {
            "completed"
        };

        let live = self.live(&id);
        // A turn that stopped at the usage limit (turn-lifecycle.ts): the provider said so, or the
        // error is a plan-limit diagnostic.
        // Limits collected here belong to the provider's default account.
        let default_account = crate::provider_admin::explicit_account(&agent).is_none();
        let limit = match (&result, status) {
            (Err(e), "failed") if default_account => live
                .as_ref()
                .and_then(|l| l.limit)
                .or_else(|| crate::usage_limits::limit_from_error(&agent.provider, e)),
            _ => None,
        };
        if let Some(resets_at) = limit {
            let acted = live
                .as_ref()
                .is_some_and(|l| !l.tools.is_empty() || !l.text.trim().is_empty());
            // An untouched message runs again; started work goes on only on another model.
            if !acted || crate::usage_limits::may_continue_on_backup(&agent) {
                self.requeue_at_limit(
                    &id,
                    &agent,
                    &item,
                    live.as_ref(),
                    acted,
                    resets_at,
                    &turn_model,
                );
                return;
            }
        }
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
                    self.store
                        .add_message(&id, "assistant", &agent.name, text.trim());
                }
            }
            Ok(_) => {}
            Err(e) => {
                // Keep any partial answer, then the error.
                if let Some(l) = &live {
                    if !l.text.trim().is_empty() {
                        self.store
                            .add_message(&id, "assistant", &agent.name, l.text.trim());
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
        // Reserve at turn end even when the queue is empty. The scheduler can only see
        // the lane idle after the reservation has been made.
        let dispatch = self.dispatch();
        if status == "completed" && long_cache_write {
            crate::context::arm_cache_compaction(&id, Instant::now());
        }
        let compaction = if status == "completed" && !cancel.is_cancelled() {
            crate::tasks::lane_agent(&self.store, &id)
                .filter(|(agent, task)| {
                    !agent.paused && task.as_ref().is_none_or(|t| t.closed_at.is_none())
                })
                .and_then(|(agent, task)| {
                    crate::context::Compaction::reserve(
                        &self.store,
                        &id,
                        agent,
                        task.map(|t| t.id),
                        crate::context::Trigger::Size {
                            input_characters: 0,
                        },
                    )
                    .ok()
                })
        } else {
            None
        };
        let turn_id = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
            .map(|l| l.turn_id)
            .unwrap_or_default();
        drop(dispatch);
        self.version.fetch_add(1, Ordering::SeqCst);
        match limit {
            Some(resets_at) => crate::usage_limits::reached(&owner, resets_at, Some(&turn_model)),
            None if status == "completed" && default_account => {
                crate::usage_limits::completed(&owner, Some(&turn_model))
            }
            None => {}
        }
        (self.repaint)(RtEvent::TurnEnded {
            agent_id: id.clone(),
            turn_id,
            item_id: item.id,
            status,
            error,
            answer,
            kind: item.kind.clone(),
        });
        if let Some(work) = compaction {
            work.start(&self);
        }
        self.notify();
    }

    fn run_channel_item(self: &Arc<Self>, item: &QueueItem) {
        let routine =
            crate::channels::routines::job_channel(&self.store, item.id).unwrap_or_default();
        if let Some(channel_id) = &routine {
            (self.repaint)(RtEvent::ChannelRoutinesChanged {
                channel_id: channel_id.clone(),
            });
        }
        let cancel = self
            .live(&item.agent_id)
            .map(|live| live.cancel)
            .unwrap_or_default();
        let publish = |(channel_id, revision)| {
            (self.repaint)(RtEvent::ChannelChanged {
                channel_id,
                revision,
            });
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::channels::turns::run(&self.store, item, &cancel, publish, providers::run_turn)
        }));
        let changed = match outcome {
            Ok(Ok(changed)) => changed,
            _ => match crate::channels::turns::fail(&self.store, item) {
                Ok(changed) => changed,
                Err(error) => {
                    eprintln!("[channels] could not settle local reply: {error}");
                    None
                }
            },
        };
        let compaction = {
            let _dispatch = self.dispatch();
            let work = if changed.is_some()
                && !cancel.is_cancelled()
                && !self.stopping.load(Ordering::Acquire)
            {
                crate::channels::turns::reserve_compaction(&self.store, &item.agent_id)
            } else {
                None
            };
            self.live
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&item.agent_id);
            work
        };
        if let Some(change) = changed {
            publish(change);
        }
        if let Some(channel_id) = routine {
            (self.repaint)(RtEvent::ChannelRoutinesChanged { channel_id });
        }
        if let Some(work) = compaction {
            work.start(self);
        }
        self.notify();
    }

    /// requeueTurn: the message goes back to the head of the queue (with the stopped work's
    /// progress when the turn had acted) and the turn ends interrupted; then the limit holds the
    /// agent until it resets or a backup model takes over.
    #[expect(clippy::too_many_arguments, reason = "one turn's state")]
    fn requeue_at_limit(
        &self,
        id: &str,
        agent: &crate::store::Agent,
        item: &QueueItem,
        live: Option<&Live>,
        acted: bool,
        resets_at: Option<f64>,
        turn_model: &str,
    ) {
        let resume = match live.filter(|_| acted) {
            Some(l) => {
                if !l.text.trim().is_empty() {
                    self.store
                        .add_message(id, "assistant", &agent.name, l.text.trim());
                }
                let lines: Vec<String> = l.tools.iter().map(|t| format!("› {t}")).collect();
                if !lines.is_empty() {
                    self.store.add_message(id, "tool", "", &lines.join("\n"));
                }
                Some(
                    serde_json::json!({ "progress": l.text.trim(), "workSteps": lines.join("\n") }),
                )
            }
            None => None,
        };
        crate::usage_limits::requeue(&self.store, item.id, resume);
        let turn_id = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id)
            .map(|l| l.turn_id)
            .unwrap_or_default();
        self.version.fetch_add(1, Ordering::SeqCst);
        crate::usage_limits::reached(&agent.id, resets_at, Some(turn_model));
        (self.repaint)(RtEvent::TurnEnded {
            agent_id: id.to_string(),
            turn_id,
            item_id: item.id,
            status: "interrupted",
            error: None,
            kind: item.kind.clone(),
            answer: None,
        });
        self.changed();
        self.notify();
    }
}
