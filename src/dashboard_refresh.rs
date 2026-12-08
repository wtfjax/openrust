//! Host-owned Dashboard commands. The MCP bridge only configures the schedule.

use crate::dashboard::{self, Body, Card, Change};
use crate::ob::Ob;
use crate::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::Manager;

pub const COMMAND_LIMIT: usize = 4_000;
pub const MIN_SECONDS: u32 = 10;
pub const MAX_SECONDS: u32 = 86_400;
pub(crate) const TIMEOUT: Duration = Duration::from_secs(20);
const FIRST_WAIT: Duration = Duration::from_secs(24);
const POLL: Duration = Duration::from_millis(400);
const SPACING: Duration = Duration::from_millis(500);
const MAX_RUNNING: usize = 2;
const MAX_BACKOFF_SECONDS: u64 = 3_600;

pub struct RefreshPlan {
    command: String,
    every_seconds: u32,
}

impl RefreshPlan {
    pub fn parse(value: &Value) -> Result<Self, String> {
        dashboard::exact(value, &["command", "everySeconds"], "dashboard card update")?;
        let command = value["command"]
            .as_str()
            .filter(|command| crate::js::len(command) <= COMMAND_LIMIT && !command.contains('\0'))
            .map(crate::js::trim)
            .filter(|command| !command.is_empty())
            .ok_or("Invalid dashboard card update command.")?;
        let every_seconds = value["everySeconds"]
            .as_f64()
            .filter(|n| {
                n.fract() == 0.0 && (f64::from(MIN_SECONDS)..=f64::from(MAX_SECONDS)).contains(n)
            })
            .ok_or("Invalid dashboard card update interval.")?;
        Ok(Self {
            command: command.into(),
            every_seconds: every_seconds as u32,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Refresh {
    pub generation: String,
    command: String,
    every_seconds: u32,
    failure: Option<Failure>,
    first_attempt: Option<Attempt>,
}

impl Refresh {
    pub fn new(plan: RefreshPlan) -> Self {
        Self {
            generation: crate::store::new_id(),
            command: plan.command,
            every_seconds: plan.every_seconds,
            failure: None,
            first_attempt: None,
        }
    }

    pub fn view(&self, owner: bool) -> Value {
        let mut view = json!({"everySeconds": self.every_seconds});
        if owner {
            view["command"] = json!(self.command);
        }
        if let Some(failure) = self.failure {
            view["failure"] = json!(failure);
        }
        view
    }

    pub fn tool_view(&self, owner: bool) -> Value {
        let mut view = self.view(owner);
        if let Some(failure) = self.failure {
            let fields = view.as_object_mut().expect("Dashboard refresh view");
            fields.remove("failure");
            fields.insert("lastRunFailed".into(), json!(failure.message()));
        }
        view
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Failure {
    Exit,
    Timeout,
    Output,
    Start,
}

impl Failure {
    fn message(self) -> &'static str {
        match self {
            Self::Exit => "The command exited with an error.",
            Self::Timeout => "The command did not end in 20 seconds.",
            Self::Output => "The command output did not fit the card.",
            Self::Start => "The command could not start.",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
enum Attempt {
    Done,
    Failed(Failure),
}

fn authorized_workspace(store: &Store, id: &str) -> Option<PathBuf> {
    authorized_workspace_in(&store.db(), id)
}

pub(crate) fn authorized_workspace_in(db: &rusqlite::Connection, id: &str) -> Option<PathBuf> {
    let agent = Store::agent_in(db, id).ok().flatten()?;
    if crate::providers::workspace_only(&agent)
        || !crate::agent_admin::auto_approves_agent_in(db, id)
        || agent.workspace.is_empty()
    {
        return None;
    }
    Some(PathBuf::from(agent.workspace))
}

fn lock_file(create: bool) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .open(
            crate::paths::root()
                .join(".openrust")
                .join("dashboard-refresh.lock"),
        )
}

fn host_running() -> bool {
    lock_file(false)
        .and_then(|file| fs4::fs_std::FileExt::try_lock_exclusive(&file))
        .is_ok_and(|locked| !locked)
}

pub fn first_result(store: &Store, id: &str, generation: &str, response: &mut Value) {
    let deadline = Instant::now() + FIRST_WAIT;
    let reason = loop {
        let Ok(state) = dashboard::snapshot(store) else {
            break "The first Dashboard update could not be read.";
        };
        let Some(refresh) = state
            .cards
            .iter()
            .find(|card| card.id == id)
            .and_then(|card| card.refresh.as_ref())
            .filter(|refresh| refresh.generation == generation)
        else {
            break "The card or its update changed before the run ended.";
        };
        match refresh.first_attempt {
            Some(Attempt::Done) => {
                response["firstUpdate"] = json!("done");
                return;
            }
            Some(Attempt::Failed(failure)) => break failure.message(),
            None => {}
        }
        // The bridge may run without an app, for example with the local CLI.
        let running = !cfg!(test) && host_running();
        if !running {
            break "Open the OpenRust app to run the scheduled update.";
        }
        if Instant::now() >= deadline {
            break "The first update is still scheduled.";
        }
        thread::sleep(POLL);
    };
    response["firstUpdateFailed"] = json!(reason);
}

struct Work {
    id: String,
    owner: String,
    generation: String,
    command: String,
    body: Body,
}

impl Work {
    fn from_card(card: &Card, refresh: &Refresh) -> Self {
        Self {
            id: card.id.clone(),
            owner: card.agent_id.clone(),
            generation: refresh.generation.clone(),
            command: refresh.command.clone(),
            body: card.body.clone(),
        }
    }

    fn matches(&self, card: &Card) -> bool {
        card.id == self.id
            && card.body == self.body
            && card
                .refresh
                .as_ref()
                .is_some_and(|refresh| refresh.generation == self.generation)
    }
}

fn output_body(previous: &Body, output: &str) -> Result<Body, Failure> {
    use crate::js::{slice, trim};
    let body = match previous {
        Body::Chart { .. } => Body::Chart {
            source: trim(crate::dashboard_chart::source(output)).into(),
        },
        Body::Stat { caption, .. } => {
            let mut lines = output.lines().map(trim).filter(|line| !line.is_empty());
            let value = slice(
                lines.next().ok_or(Failure::Output)?,
                dashboard::NUMBER_LIMIT,
            );
            let caption = lines
                .next()
                .map(|line| slice(line, dashboard::CAPTION_LIMIT))
                .or_else(|| caption.clone());
            Body::Stat { value, caption }
        }
        Body::Text { .. } => Body::Text {
            text: slice(trim(output), dashboard::TEXT_LIMIT),
        },
    };
    body.clean().map_err(|_| Failure::Output)
}

fn finish(
    store: &Store,
    work: &Work,
    workspace: Option<&Path>,
    result: Result<Body, Failure>,
) -> Option<Attempt> {
    let mut outcome = None;
    dashboard::mutate_state(store, |db, snapshot| {
        if let Some(workspace) = workspace
            && authorized_workspace_in(db, &work.owner).as_deref() != Some(workspace)
        {
            return Ok(Change::None);
        }
        let Some(card) = snapshot.cards.iter_mut().find(|card| work.matches(card)) else {
            return Ok(Change::None);
        };
        let refresh = card.refresh.as_mut().expect("matched Dashboard refresh");
        let old_failure = refresh.failure;
        let mut body_changed = false;
        let updated = match result {
            Ok(body) => match Body::nearest(body.chart_type(), card.cols, card.rows) {
                Ok((cols, rows)) => {
                    body_changed = card.body != body;
                    if body_changed || old_failure.is_some() {
                        (card.cols, card.rows) = (cols, rows);
                        card.body = body;
                        card.updated_at = crate::ob::iso(crate::store::now_ms());
                    }
                    Attempt::Done
                }
                Err(_) => Attempt::Failed(Failure::Output),
            },
            Err(failure) => Attempt::Failed(failure),
        };
        refresh.failure = match updated {
            Attempt::Done => None,
            Attempt::Failed(failure) => Some(failure),
        };
        outcome = Some(updated);
        let first = refresh.first_attempt.is_none();
        if first {
            refresh.first_attempt = Some(updated);
        }
        if body_changed || refresh.failure != old_failure {
            Ok(Change::Visible)
        } else if first {
            Ok(Change::Internal)
        } else {
            Ok(Change::None)
        }
    })
    .ok()?;
    outcome
}

fn execute(
    store: &Store,
    work: &Work,
    stop: &AtomicBool,
    run: impl FnOnce(&str, &Path, &dyn Fn() -> bool) -> Result<String, Failure>,
) -> Option<Attempt> {
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    let Some(workspace) = authorized_workspace(store, &work.owner) else {
        return finish(store, work, None, Err(Failure::Start));
    };
    let current = || {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let db = store.db();
        authorized_workspace_in(&db, &work.owner).as_ref() == Some(&workspace)
            && dashboard::load(&db)
                .is_ok_and(|snapshot| snapshot.cards.iter().any(|card| work.matches(card)))
    };
    if !current() {
        return None;
    }
    let result = run(&work.command, &workspace, &current);
    if !current() {
        return None;
    }
    let body = result.and_then(|output| output_body(&work.body, &output));
    finish(store, work, Some(&workspace), body)
}

struct Slot {
    generation: String,
    every_seconds: u32,
    next: Instant,
    failures: u32,
}

impl Slot {
    fn new(refresh: &Refresh, now: Instant) -> Self {
        Self {
            generation: refresh.generation.clone(),
            every_seconds: refresh.every_seconds,
            next: now,
            failures: 0,
        }
    }

    fn finished(&mut self, outcome: Option<Attempt>, now: Instant) {
        match outcome {
            Some(Attempt::Done) => self.failures = 0,
            Some(Attempt::Failed(_)) => self.failures = self.failures.saturating_add(1),
            None => {}
        }
        self.next = now + delay(self.every_seconds, self.failures);
    }
}

fn delay(seconds: u32, failures: u32) -> Duration {
    let seconds = u64::from(seconds);
    Duration::from_secs((seconds << failures.min(9)).min(seconds.max(MAX_BACKOFF_SECONDS)))
}

fn schedule(ob: &Arc<Ob>, stop: &Arc<AtomicBool>, _lock: File) {
    let mut slots = HashMap::<String, Slot>::new();
    let mut workers = Vec::<(String, JoinHandle<()>)>::new();
    let (tx, rx) = std::sync::mpsc::channel::<(String, String, Option<Attempt>)>();
    let mut next_start = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        workers.retain(|(_, thread)| !thread.is_finished());
        for (id, generation, outcome) in rx.try_iter() {
            if let Some(slot) = slots
                .get_mut(&id)
                .filter(|slot| slot.generation == generation)
            {
                slot.finished(outcome, Instant::now());
            }
        }
        if let Ok(state) = dashboard::snapshot(&ob.store) {
            slots.retain(|id, _| {
                state
                    .cards
                    .iter()
                    .any(|card| card.id == *id && card.refresh.is_some())
            });
            let now = Instant::now();
            for card in &state.cards {
                let Some(refresh) = &card.refresh else {
                    continue;
                };
                let slot = slots
                    .entry(card.id.clone())
                    .or_insert_with(|| Slot::new(refresh, now));
                if slot.generation != refresh.generation {
                    *slot = Slot::new(refresh, now);
                }
            }
            let due = state
                .cards
                .iter()
                .filter(|card| {
                    slots.get(&card.id).is_some_and(|slot| slot.next <= now)
                        && !workers.iter().any(|(id, _)| *id == card.id)
                })
                .min_by_key(|card| slots[&card.id].next);
            if workers.len() < MAX_RUNNING
                && now >= next_start
                && let Some(card) = due
                && let Some(refresh) = &card.refresh
            {
                next_start = now + SPACING;
                let work = Work::from_card(card, refresh);
                let thread_ob = ob.clone();
                let thread_stop = stop.clone();
                let thread_tx = tx.clone();
                if let Ok(worker) = thread::Builder::new()
                    .name("dashboard-command".into())
                    .spawn(move || {
                        let outcome = execute(
                            &thread_ob.store,
                            &work,
                            &thread_stop,
                            crate::dashboard_command::run,
                        );
                        dashboard::refresh_event(&thread_ob);
                        let _ = thread_tx.send((work.id, work.generation, outcome));
                    })
                {
                    workers.push((card.id.clone(), worker));
                }
            }
        }
        thread::sleep(POLL);
    }
    for (_, worker) in workers {
        let _ = worker.join();
    }
}

struct Service {
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Service {
    fn start(ob: Arc<Ob>) -> std::io::Result<Option<Self>> {
        let lock = lock_file(true)?;
        if !fs4::fs_std::FileExt::try_lock_exclusive(&lock)? {
            return Ok(None);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread = thread::Builder::new()
            .name("dashboard-refresh".into())
            .spawn(move || schedule(&ob, &thread_stop, lock))?;
        Ok(Some(Self {
            stop,
            thread: Mutex::new(Some(thread)),
        }))
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self
            .thread
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = thread.join();
        }
    }
}

pub fn plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("dashboard-refresh")
        .on_event(|app, event| match event {
            tauri::RunEvent::Ready => {
                if let Some(backend) = app.try_state::<Arc<crate::ipc::Backend>>() {
                    match Service::start(backend.ob.clone()) {
                        Ok(Some(service)) => {
                            app.manage(service);
                        }
                        Ok(None) => {}
                        Err(error) => backend.log(&format!("Dashboard refresh: {error}")),
                    }
                }
            }
            tauri::RunEvent::Exit => {
                if let Some(service) = app.try_state::<Service>() {
                    service.stop();
                }
            }
            _ => {}
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard_tool;

    fn setup() -> Store {
        let store = Store::memory();
        crate::prefs::save_in(
            &store,
            "app:get-approval-automation",
            &json!({"defaultAutoApprove":true}),
        );
        for id in ["owner", "other"] {
            store
                .insert_agent(&crate::store::Agent {
                    id: id.into(),
                    name: id.into(),
                    workspace: std::env::temp_dir().to_string_lossy().into(),
                    ..Default::default()
                })
                .unwrap();
        }
        store
    }

    fn call(store: &Store, agent: &str, args: Value) -> Value {
        let (text, error) = dashboard_tool::call(store, agent, &args);
        assert!(!error, "{text}");
        serde_json::from_str(&text).unwrap()
    }

    fn card(store: &Store) -> String {
        let response = call(
            store,
            "owner",
            json!({
                "action": "add", "title": "Count", "number": "5", "caption": "Old caption",
                "refresh": {"command": "simulated update", "everySeconds": 10}
            }),
        );
        assert!(response.get("firstUpdateFailed").is_some());
        response["cardId"].as_str().unwrap().into()
    }

    fn work(store: &Store, id: &str) -> Work {
        let state = dashboard::snapshot(store).unwrap();
        let card = &state.cards[state.index(id).unwrap()];
        Work::from_card(card, card.refresh.as_ref().unwrap())
    }

    #[test]
    fn dashboard_refresh_simulates_success_failure_and_recovery() {
        let store = setup();
        let id = card(&store);
        let stop = AtomicBool::new(false);
        let before = dashboard::snapshot(&store).unwrap().revision;
        let job = work(&store, &id);
        let unchanged = execute(&store, &job, &stop, |command, cwd, current| {
            assert_eq!(command, "simulated update");
            assert_eq!(cwd, std::env::temp_dir());
            assert!(current());
            Ok("5\n".into())
        });
        assert!(matches!(unchanged, Some(Attempt::Done)));
        assert_eq!(dashboard::snapshot(&store).unwrap().revision, before);
        let mut result = json!({});
        first_result(&store, &id, &job.generation, &mut result);
        assert_eq!(result["firstUpdate"], "done");

        let failure = execute(&store, &job, &stop, |_, _, _| Ok("   ".into()));
        assert!(matches!(failure, Some(Attempt::Failed(Failure::Output))));
        let failed = dashboard::snapshot(&store).unwrap();
        assert_eq!(failed.revision, before + 1);
        let card = &failed.cards[failed.index(&id).unwrap()];
        assert_eq!(
            card.refresh.as_ref().unwrap().view(false),
            json!({"everySeconds":10,"failure":"output"})
        );
        assert!(card.body == job.body);
        let _ = execute(&store, &job, &stop, |_, _, _| Err(Failure::Output));
        assert_eq!(
            dashboard::snapshot(&store).unwrap().revision,
            failed.revision
        );

        let success = execute(&store, &job, &stop, |_, _, _| {
            Ok("8\r\nNew caption\nUnused".into())
        });
        assert!(matches!(success, Some(Attempt::Done)));
        let updated = call(&store, "owner", json!({"action":"list","cardId":id}));
        assert_eq!(updated["card"]["number"], "8");
        assert_eq!(updated["card"]["caption"], "New caption");
        assert_eq!(
            updated["card"]["refresh"],
            json!({"everySeconds":10,"command":"simulated update"})
        );
        let other = call(&store, "other", json!({"action":"list","cardId":id}));
        assert_eq!(other["card"]["refresh"], json!({"everySeconds":10}));
    }

    #[test]
    fn dashboard_refresh_rejects_unauthorized_and_stale_work() {
        let store = setup();
        let id = card(&store);
        let stop = AtomicBool::new(false);
        let job = work(&store, &id);
        assert!(
            dashboard_tool::call(
                &store,
                "other",
                &json!({
                    "action":"update","cardId":id,"refresh":null
                })
            )
            .1
        );
        let stale = execute(&store, &job, &stop, |_, _, current| {
            call(
                &store,
                "owner",
                json!({
                    "action":"update","cardId":id,"refresh":{"command":"new simulated update","everySeconds":60}
                }),
            );
            assert!(!current());
            Ok("stale value".into())
        });
        assert!(stale.is_none());
        assert_eq!(
            call(&store, "owner", json!({"action":"list","cardId":id}))["card"]["number"],
            "5"
        );
        let blocked = execute(&store, &work(&store, &id), &stop, |_, _, current| {
            crate::prefs::save_in(
                &store,
                "app:get-approval-automation",
                &json!({"defaultAutoApprove":false}),
            );
            assert!(!current());
            Ok("revoked value".into())
        });
        assert!(blocked.is_none());
        let blocked = execute(&store, &work(&store, &id), &stop, |_, _, _| {
            panic!("An agent that asks first cannot start a dashboard command");
        });
        assert!(matches!(blocked, Some(Attempt::Failed(Failure::Start))));
        call(
            &store,
            "owner",
            json!({"action":"update","cardId":id,"refresh":null}),
        );
        assert!(
            call(&store, "owner", json!({"action":"list","cardId":id}))["card"]
                .get("refresh")
                .is_none()
        );
        let mut agent = store.agent("owner").unwrap();
        agent.meta = json!({"access":"workspace"}).to_string();
        store.update_agent(&agent).unwrap();
        crate::prefs::save_in(
            &store,
            "app:get-approval-automation",
            &json!({"defaultAutoApprove":true}),
        );
        assert!(dashboard_tool::call(&store, "owner", &json!({
            "action":"update","cardId":id,"refresh":{"command":"forbidden","everySeconds":10}
        })).1);
    }

    #[test]
    fn dashboard_refresh_backs_off_and_bounds_output() {
        let now = Instant::now();
        let plan = RefreshPlan::parse(&json!({"command":"simulated","everySeconds":10})).unwrap();
        let mut slot = Slot::new(&Refresh::new(plan), now);
        slot.finished(Some(Attempt::Failed(Failure::Timeout)), now);
        assert_eq!(slot.next - now, Duration::from_secs(20));
        slot.finished(Some(Attempt::Failed(Failure::Exit)), now);
        assert_eq!(slot.next - now, Duration::from_secs(40));
        slot.finished(Some(Attempt::Done), now);
        assert_eq!(slot.next - now, Duration::from_secs(10));
        assert_eq!(delay(10, 100), Duration::from_secs(3600));
        assert_eq!(delay(86_400, 4), Duration::from_secs(86_400));
        let text = Body::Text { text: "old".into() };
        let Body::Text { text } = output_body(&text, &"é".repeat(2500)).ok().unwrap() else {
            panic!()
        };
        assert_eq!(crate::js::len(&text), dashboard::TEXT_LIMIT);
        let chart = Body::Chart {
            source: "old".into(),
        };
        assert!(output_body(&chart, "uncharted").is_err());
        assert!(output_body(&chart, "```chart\ntype: line\nName,Count\nA,1\n```").is_ok());
    }
}
