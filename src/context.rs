//! How full each conversation's context is, and compacting it: a port of OpenBot's
//! ContextCompaction display (context-compaction.ts `observeUsage`, `observeCompaction`,
//! `snapshot`, `threadSnapshot`) and of `AgentService.compactAgentContext` /
//! `compactTaskContext`.
//!
//! The meter is kept per lane (an agent's chat, keyed by the agent id, or a task, keyed by its
//! thread id) together with the provider session it was measured in, so a new session starts with
//! no meter, as OpenBot keys it by the external session. Claude compacts its context itself
//! (CLAUDE_CONTEXT_COMPACTION "native"): its meter is an estimate and it cannot be compacted on
//! request. Codex compacts when asked (`thread/compact/start`, contextCompaction "events").
//! The queue uses the latest measured usage and the saved size to compact before a turn.
// coverage-partial: agent:compact-context — compacta o chat local; falta encaminhar ao servidor remoto.
// coverage-partial: agent:tasks:compact-context — compacta a sessão da tarefa local; falta encaminhar ao servidor remoto.

use crate::ob::Ob;
use crate::runtime::Runtime;
use crate::store::{Agent, Store};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// CONTEXT_COMPACTION_THRESHOLD.
pub const THRESHOLD: f64 = 0.8;
const INEFFECTIVE_SHARE: f64 = THRESHOLD - 0.1;
const ATTEMPT_LIMIT: u8 = 2;
const CHARACTERS_PER_TOKEN: usize = 4;
const CACHE_COMPACT_AFTER: Duration = Duration::from_secs(54 * 60);
const CACHE_COMPACT_GRACE: Duration = Duration::from_secs(60);
const CACHE_MIN_TOKENS: f64 = 100_000.0;

const WAIT_BEFORE_COMPACT: &str =
    "Wait for the active turn and queue to finish before compacting the context.";
const COMPACT_UNAVAILABLE: &str = "This agent cannot compact its context now.";

#[derive(Clone, Default)]
struct Display {
    /// The provider session the meter belongs to.
    session: Option<String>,
    usage: Option<Value>,
    compaction: Option<Value>,
    /// The compaction finished and waits for the next usage as its result.
    awaiting_after: bool,
    /// Usage that came while compacting (`#usageWhileCompacting`), replayed when it completes.
    while_compacting: Option<Value>,
    last_attempt_tokens: Option<f64>,
    failed_compactions: u8,
    ineffective_compactions: u8,
    cache_due: Option<Instant>,
}

/// Use the cache lifetime reported by Claude. An aggregate token count does not identify it.
pub(crate) fn arm_cache_compaction(lane: &str, now: Instant) {
    if let Some(d) = state().display.get_mut(lane) {
        d.cache_due = Some(now + CACHE_COMPACT_AFTER);
    }
}

pub(crate) fn cancel_cache_compaction(lane: &str) {
    if let Some(d) = state().display.get_mut(lane) {
        d.cache_due = None;
    }
}

impl Display {
    fn account_for_usage(&mut self, size: Option<i64>, used: f64, window: f64, after: bool) {
        let limit = auto_compact_tokens(size, window);
        if used < limit {
            self.failed_compactions = 0;
        }
        if after {
            self.last_attempt_tokens = Some(if used < limit {
                used
            } else {
                self.last_attempt_tokens.unwrap_or(used).max(used)
            });
        }
        if used < limit * INEFFECTIVE_SHARE / THRESHOLD {
            self.ineffective_compactions = 0;
        } else if after {
            self.ineffective_compactions = self.ineffective_compactions.saturating_add(1);
        }
    }

    fn should_compact(&self, size: Option<i64>, characters: usize) -> bool {
        let Some((used, window)) = self.usage.as_ref().and_then(token_counts) else {
            return false;
        };
        if self.awaiting_after {
            return false;
        }
        let limit = auto_compact_tokens(size, window);
        let compaction_window = limit / THRESHOLD;
        let growth = (compaction_window * 0.05).floor().max(1024.0);
        (self.failed_compactions < ATTEMPT_LIMIT || used < limit)
            && (self.ineffective_compactions < ATTEMPT_LIMIT
                || used < limit * INEFFECTIVE_SHARE / THRESHOLD)
            && self
                .last_attempt_tokens
                .is_none_or(|last| used >= last + growth)
            && used + characters.div_ceil(CHARACTERS_PER_TOKEN) as f64 >= limit
    }
}

#[derive(Default)]
struct State {
    display: HashMap<String, Display>,
    /// How long the last compaction of each lane took (`#durations`).
    durations: HashMap<String, i64>,
    /// Lanes compacting now: no turn starts in them.
    compacting: HashSet<String>,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The context compaction mode of a provider (AgentClient `contextCompaction`).
fn mode(provider: &str) -> &'static str {
    match crate::providers::def(provider).kind {
        crate::providers::Kind::Claude => "native",
        crate::providers::Kind::Codex => "events",
        _ => "unsupported",
    }
}

/// compactsOnRequest.
pub(crate) fn compacts_on_request(provider: &str) -> bool {
    matches!(mode(provider), "events" | "request" | "handoff")
}

fn auto_compact_tokens(size: Option<i64>, window: f64) -> f64 {
    (window * THRESHOLD).min(size.map_or(f64::INFINITY, |n| n as f64))
}

fn token_counts(usage: &Value) -> Option<(f64, f64)> {
    Some((
        usage["usedTokens"].as_f64()?,
        usage["windowTokens"].as_f64()?,
    ))
}

/// A turn went on in a provider session: a new session drops the meter of the old one.
pub fn bind(lane: &str, session: &str) {
    let mut s = state();
    if s.display.get(lane).and_then(|d| d.session.as_deref()) != Some(session) {
        s.display.insert(
            lane.to_string(),
            Display {
                session: Some(session.to_string()),
                ..Default::default()
            },
        );
        s.durations.remove(lane);
    }
}

/// `observeUsage`, with the provider's usage line (`thread/tokenUsage/updated`).
pub fn observe_usage(
    store: &Store,
    lane: &str,
    provider: &str,
    used: f64,
    window: f64,
    estimated: bool,
) {
    if !used.is_finite() || used < 0.0 || !window.is_finite() || window <= 0.0 {
        return;
    }
    let native = mode(provider) == "native";
    let size = crate::host_settings::compaction_size(store, provider);
    let auto = compacts_on_request(provider).then(|| auto_compact_tokens(size, window) / window);
    let mut usage = json!({
        "usedTokens": used,
        "windowTokens": window,
        "nativeManaged": native,
        "autoCompactAt": auto,
    });
    if estimated {
        usage["estimated"] = json!(true);
    }
    let mut s = state();
    let d = s.display.entry(lane.to_string()).or_default();
    if d.compaction
        .as_ref()
        .is_some_and(|c| c["status"] == "running")
    {
        d.while_compacting = Some(usage);
        return;
    }
    d.usage = Some(usage);
    d.account_for_usage(size, used, window, d.awaiting_after);
    if d.awaiting_after {
        d.awaiting_after = false;
        if let Some(c) = d.compaction.as_mut() {
            c["afterTokens"] = json!(used);
        }
    }
}

/// `observeCompaction`: `compare` keeps the tokens before and after it.
pub fn observe_compaction(store: &Store, lane: &str, provider: &str, status: &str, compare: bool) {
    update_compaction(
        lane,
        status,
        compare,
        crate::host_settings::compaction_size(store, provider),
    );
}

pub(crate) fn finish_provider_turn(store: &Store, lane: &str, provider: &str) {
    let unfinished = state()
        .display
        .get(lane)
        .and_then(|d| d.compaction.as_ref())
        .is_some_and(|c| c["status"] == "running");
    if unfinished {
        observe_compaction(
            store,
            lane,
            provider,
            "failed",
            compacts_on_request(provider),
        );
    }
}

fn update_compaction(lane: &str, status: &str, compare: bool, size: Option<i64>) {
    let mut s = state();
    let expected = s.durations.get(lane).copied();
    let d = s.display.entry(lane.to_string()).or_default();
    let running = d
        .compaction
        .as_ref()
        .filter(|c| c["status"] == "running")
        .cloned();
    if status == "running" && running.is_some() {
        return;
    }
    let previous = if status == "running" {
        None
    } else {
        d.compaction.clone()
    };
    let started = previous
        .as_ref()
        .and_then(|c| c["startedAt"].as_i64())
        .unwrap_or_else(now_ms);
    let mut c = previous.clone().unwrap_or_else(|| {
        let mut c = json!({ "id": uuid(), "startedAt": started });
        if let Some(ms) = expected {
            c["expectedMs"] = json!(ms);
        }
        c
    });
    c["status"] = json!(status);
    let before = match &previous {
        Some(p) => p.get("beforeTokens").cloned(),
        None => d.usage.as_ref().map(|u| u["usedTokens"].clone()),
    };
    if compare && status == "running" {
        d.last_attempt_tokens = before.as_ref().and_then(Value::as_f64);
    } else if compare && running.is_some() && status == "failed" {
        d.failed_compactions = d.failed_compactions.saturating_add(1);
    }
    let o = c.as_object_mut().expect("compaction is an object");
    if !compare {
        o.remove("beforeTokens");
        o.remove("afterTokens");
    } else if let Some(b) = before {
        o.insert("beforeTokens".into(), b);
    }
    let replay = d.while_compacting.take().filter(|_| status == "completed");
    if let Some(usage) = replay {
        if compare {
            if let Some((used, window)) = token_counts(&usage) {
                o.insert("afterTokens".into(), json!(used));
                d.account_for_usage(size, used, window, true);
            }
        }
        d.usage = Some(usage);
    }
    d.awaiting_after = compare && status == "completed" && !o.contains_key("afterTokens");
    d.compaction = Some(c);
    if status == "completed" && running.is_some() {
        s.durations
            .insert(lane.to_string(), (now_ms() - started).max(1));
    }
}

fn uuid() -> String {
    format!("{:032x}", rand_u128())
        .chars()
        .enumerate()
        .flat_map(|(i, ch)| {
            let dash = matches!(i, 8 | 12 | 16 | 20).then_some('-');
            dash.into_iter().chain(std::iter::once(ch))
        })
        .collect()
}

fn rand_u128() -> u128 {
    use std::hash::{BuildHasher, Hasher};
    let mut out = 0u128;
    for _ in 0..2 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_i64(now_ms());
        out = (out << 64) | h.finish() as u128;
    }
    out
}

/// A lane that compacts now does not start a turn.
pub fn is_compacting(lane: &str) -> bool {
    state().compacting.contains(lane)
}

pub fn any_compacting() -> bool {
    !state().compacting.is_empty()
}

/// The meter of one lane in the provider session it runs now, as `AgentContextState` fields.
fn display_for(store: &Store, lane: &str, session: Option<&str>, provider: &str) -> Option<Value> {
    let session = session?;
    let offers = compacts_on_request(provider);
    let display = state().display.get(lane).cloned();
    match display {
        Some(d) if d.session.as_deref() == Some(session) => {
            let mut usage = d.usage.unwrap_or(Value::Null);
            if let (true, Some((_, window))) = (offers, token_counts(&usage)) {
                let size = crate::host_settings::compaction_size(store, provider);
                usage["autoCompactAt"] = json!(auto_compact_tokens(size, window) / window);
            }
            Some(json!({ "usage": usage, "compaction": d.compaction }))
        }
        _ => offers.then(|| json!({ "usage": null, "compaction": null })),
    }
}

/// `snapshot`: each agent's chat meter.
pub fn snapshot(store: &Store) -> Vec<Value> {
    store
        .agents()
        .iter()
        .filter_map(|a| {
            let mut d = display_for(store, &a.id, a.session_id.as_deref(), &a.provider)?;
            d["agentId"] = json!(a.id);
            d["threadId"] = json!(crate::ob::public_thread(a));
            Some(d)
        })
        .collect()
}

/// `threadSnapshot`: the meter of each open task.
pub fn thread_snapshot(store: &Store) -> Vec<Value> {
    let mut out = Vec::new();
    for a in store.agents() {
        for t in crate::tasks::open(store, &a.id) {
            if let Some(mut d) = display_for(store, &t.id, t.session_id.as_deref(), &a.provider) {
                d["agentId"] = json!(a.id);
                d["threadId"] = json!(t.id);
                out.push(d);
            }
        }
    }
    out
}

/// `compactAgentContext`.
fn compact_agent(ob: &Arc<Ob>, agent_id: &str) -> Result<(), String> {
    let dispatch = ob.rt.dispatch();
    let agent = ob
        .store
        .agent(agent_id)
        .ok_or_else(|| "Agent not found.".to_string())?;
    if ob.rt.live(agent_id).is_some()
        || ob.store.peek_next(agent_id).is_some()
        || is_compacting(agent_id)
    {
        return Err(WAIT_BEFORE_COMPACT.into());
    }
    let work = Compaction::reserve(&ob.store, agent_id, agent, None, Trigger::Manual)?;
    drop(dispatch);
    work.finish(&ob.rt)
}

/// `compactTaskContext`.
fn compact_task(ob: &Arc<Ob>, agent_id: &str, task_id: &str) -> Result<(), String> {
    let dispatch = ob.rt.dispatch();
    if ob.rt.live(task_id).is_some() {
        return Err(WAIT_BEFORE_COMPACT.into());
    }
    let work = reserve_task(&ob.store, agent_id, task_id)?;
    drop(dispatch);
    work.finish(&ob.rt)
}

fn reserve_task(store: &Store, agent_id: &str, task_id: &str) -> Result<Compaction, String> {
    let task = crate::tasks::require_open(store, agent_id, task_id)?;
    let busy = store.db().query_row(
        "SELECT EXISTS(SELECT 1 FROM queue WHERE agent_id = ?1 AND state IN ('pending', 'running'))",
        [&task.id],
        |row| row.get::<_, bool>(0),
    ).map_err(|error| error.to_string())?;
    if busy || is_compacting(&task.id) {
        return Err(WAIT_BEFORE_COMPACT.into());
    }
    let (agent, _) = crate::tasks::lane_agent(store, &task.id)
        .filter(|(agent, current)| {
            agent.id == agent_id && current.as_ref().is_some_and(|t| t.closed_at.is_none())
        })
        .ok_or(COMPACT_UNAVAILABLE)?;
    Ok(Compaction::reserve(
        store,
        &task.id,
        agent,
        Some(task.id.clone()),
        Trigger::Manual,
    )?)
}

pub(crate) struct Compaction {
    lane: String,
    agent: Agent,
    provider_lane: Option<String>,
}

pub(crate) enum Trigger {
    Manual,
    Size { input_characters: usize },
    CacheExpiry,
}

impl Compaction {
    /// Reserves the lane under the same dispatch lock used to claim queue items.
    pub(crate) fn reserve(
        store: &Store,
        lane: &str,
        mut agent: Agent,
        provider_lane: Option<String>,
        trigger: Trigger,
    ) -> Result<Self, &'static str> {
        let session = agent.session_id.as_deref().ok_or(COMPACT_UNAVAILABLE)?;
        let cache_expiry = matches!(trigger, Trigger::CacheExpiry);
        if !(compacts_on_request(&agent.provider)
            || cache_expiry && mode(&agent.provider) == "native")
        {
            return Err(COMPACT_UNAVAILABLE);
        }
        let size = crate::host_settings::compaction_size(store, &agent.provider);
        let _admission = store
            .admit_work()
            .ok_or(crate::idle_restart::ALREADY_RESTARTING)?;
        let mut s = state();
        if let Trigger::Size { input_characters } = trigger {
            if !s.display.get(lane).is_some_and(|d| {
                d.session.as_deref() == Some(session) && d.should_compact(size, input_characters)
            }) {
                return Err(COMPACT_UNAVAILABLE);
            }
        }
        if !s.compacting.insert(lane.to_owned()) {
            return Err(COMPACT_UNAVAILABLE);
        }
        drop(s);
        bind(lane, session);
        update_compaction(lane, "running", !cache_expiry, size);
        if agent.model == "default" {
            agent.model.clear();
        }
        Ok(Self {
            lane: lane.to_owned(),
            agent,
            provider_lane,
        })
    }
    pub(crate) fn cache_due(
        store: &Store,
        lane: &str,
        session: Option<&str>,
        now: Instant,
    ) -> bool {
        let mut s = state();
        let Some(d) = s
            .display
            .get_mut(lane)
            .filter(|d| d.session.as_deref() == session)
        else {
            return false;
        };
        let Some(due) = d.cache_due.filter(|due| *due <= now) else {
            return false;
        };
        d.cache_due = None;
        let eligible = now.duration_since(due) <= CACHE_COMPACT_GRACE
            && d.usage
                .as_ref()
                .and_then(token_counts)
                .is_some_and(|(used, _)| used >= CACHE_MIN_TOKENS);
        drop(s);
        eligible && crate::host_settings::cache_expiry_compaction(store)
    }

    pub(crate) fn start(self, rt: &Arc<Runtime>) {
        rt.context_changed();
        let rt = rt.clone();
        std::thread::spawn(move || {
            let _ = self.run(&rt.store, crate::providers::compact);
            rt.context_changed();
            rt.changed();
            rt.notify();
        });
    }

    fn finish(self, rt: &Runtime) -> Result<(), String> {
        rt.context_changed();
        let result = self.run(&rt.store, crate::providers::compact);
        rt.context_changed();
        rt.changed();
        rt.notify();
        result
    }

    pub(crate) fn run(
        self,
        store: &Store,
        compact: impl FnOnce(
            &Store,
            &Agent,
            Option<String>,
            &mut dyn FnMut(crate::providers::Ev),
        ) -> Result<(), String>,
    ) -> Result<(), String> {
        self.run_using(store, |store, lane, agent, provider_lane, sink| {
            let current = || {
                let current = if crate::channels::turns::is_thread_id(lane) {
                    crate::channels::turns::compaction_agent(&store.db(), lane)
                        .ok()
                        .flatten()
                } else {
                    crate::tasks::lane_agent(store, lane)
                        .filter(|(_, task)| {
                            task.as_ref().is_none_or(|task| task.closed_at.is_none())
                        })
                        .map(|(agent, _)| agent)
                };
                current.is_some_and(|current| same_session(&current, agent))
            };
            if !current() {
                return Err(COMPACT_UNAVAILABLE.into());
            }
            let result = compact(store, agent, provider_lane, sink);
            if !current() {
                return Err(COMPACT_UNAVAILABLE.into());
            }
            result.map_err(|_| COMPACT_UNAVAILABLE.into())
        })
    }

    pub(crate) fn run_using(
        self,
        store: &Store,
        compact: impl FnOnce(
            &Store,
            &str,
            &Agent,
            Option<String>,
            &mut dyn FnMut(crate::providers::Ev),
        ) -> Result<(), String>,
    ) -> Result<(), String> {
        let Self {
            lane,
            agent,
            provider_lane,
        } = &self;
        let mut sink = |ev: crate::providers::Ev| match ev {
            crate::providers::Ev::Context {
                used,
                window,
                estimated,
            } => observe_usage(store, lane, &agent.provider, used, window, estimated),
            _ => {}
        };
        let result = compact(store, lane, agent, provider_lane.clone(), &mut sink);
        let status = if result.is_ok() {
            "completed"
        } else {
            "failed"
        };
        let compare = compacts_on_request(&agent.provider);
        observe_compaction(store, lane, &agent.provider, status, compare);
        result
    }
}

impl Drop for Compaction {
    fn drop(&mut self) {
        let mut state = state();
        state.compacting.remove(&self.lane);
        if let Some(display) = state.display.get_mut(&self.lane)
            && let Some(compaction) = display.compaction.as_mut()
            && compaction["status"] == "running"
        {
            compaction["status"] = json!("failed");
            display.while_compacting = None;
            display.failed_compactions = display.failed_compactions.saturating_add(1);
        }
    }
}

pub(crate) fn same_session(current: &Agent, reserved: &Agent) -> bool {
    current.id == reserved.id
        && current.provider == reserved.provider
        && current.session_id == reserved.session_id
        && current.workspace == reserved.workspace
        && current.endpoint == reserved.endpoint
        && crate::provider_admin::explicit_account(current)
            == crate::provider_admin::explicit_account(reserved)
}

pub fn handle(
    ob: &Arc<Ob>,
    channel: &str,
    p: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    if matches!(
        channel,
        "agent:compact-context" | "agent:tasks:compact-context"
    ) && server.is_some_and(|id| id.as_str() != Some(crate::ob::LOCAL_SERVER))
    {
        return Some(Err("Remote server not found.".into()));
    }
    let result = match channel {
        "agent:compact-context" => {
            let id = p.as_str().unwrap_or_default();
            if crate::js::trim(id).is_empty() || crate::js::len(id) > 128 {
                return Some(Err("agentId is required.".into()));
            }
            compact_agent(ob, id)
        }
        "agent:tasks:compact-context" => {
            let agent = p["agentId"].as_str().unwrap_or_default();
            let task = p["taskId"].as_str().unwrap_or_default();
            if crate::js::trim(agent).is_empty() || crate::js::len(agent) > 128 {
                return Some(Err("agentId is required.".into()));
            }
            if crate::js::trim(task).is_empty() || crate::js::len(task) > 128 {
                return Some(Err("taskId is required.".into()));
            }
            compact_task(ob, agent, task)
        }
        _ => return None,
    };
    Some(result.map(|_| Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Ev;

    fn agent(store: &Store, provider: &str) -> Agent {
        let a = Agent {
            id: crate::store::new_id(),
            provider: provider.into(),
            session_id: Some("main-session".into()),
            ..Default::default()
        };
        store.insert_agent(&a).unwrap();
        a
    }

    #[test]
    fn queued_task_compaction_keeps_fifo_and_does_not_repeat() {
        let store = Store::memory();
        let a = agent(&store, "codex");
        let task = crate::tasks::create(&store, &a.id, "task", "user").unwrap();
        crate::tasks::set_session(&store, &task.id, &a.provider, "task-session");
        let (task_agent, _) = crate::tasks::lane_agent(&store, &task.id).unwrap();
        for message in ["first", "second"] {
            store.enqueue(&task.id, "user", "user", message);
        }
        bind(&task.id, "task-session");
        observe_usage(&store, &task.id, "codex", 100_000.0, 400_000.0, false);
        let reserve = || {
            Compaction::reserve(
                &store,
                &task.id,
                task_agent.clone(),
                Some(task.id.clone()),
                Trigger::Size {
                    input_characters: 0,
                },
            )
        };
        assert!(reserve().is_err());
        store.set_setting(
            "context-compaction-sizes",
            &json!({
                "version": 1, "sizes": { "codex": 100_000 },
            })
            .to_string(),
        );
        assert_eq!(thread_snapshot(&store)[0]["usage"]["autoCompactAt"], 0.25);

        let work = reserve().unwrap();
        assert!(is_compacting(&task.id));
        assert!(!is_compacting(&a.id));
        assert!(reserve().is_err());
        work.run(&store, |store, agent, lane, sink| {
            assert_eq!(agent.session_id.as_deref(), Some("task-session"));
            assert_eq!(lane.as_deref(), Some(task.id.as_str()));
            assert_eq!(store.queue(&task.id).len(), 2);
            assert_eq!(store.peek_next(&task.id).unwrap().content, "first");
            assert!(store.claim_next(&task.id).is_none());
            sink(Ev::Context {
                used: 100_000.0,
                window: 400_000.0,
                estimated: false,
            });
            Ok(())
        })
        .unwrap();
        assert!(!is_compacting(&task.id));
        assert!(reserve().is_err());
        let display = &thread_snapshot(&store)[0]["compaction"];
        assert_eq!(display["status"], "completed");
        assert_eq!(display["afterTokens"], 100_000.0);
        for message in ["first", "second"] {
            let next = store.claim_next(&task.id).unwrap();
            assert_eq!(next.content, message);
            store.finish_item(next.id);
        }
        assert!(store.claim_next(&task.id).is_none());
        assert!(store.messages(&task.id, 10).is_empty());
    }

    #[test]
    fn estimated_input_failure_and_session_change() {
        let store = Store::memory();
        let mut a = agent(&store, "codex");
        bind(&a.id, "main-session");
        observe_usage(&store, &a.id, "codex", 159_999.0, 200_000.0, false);
        let reserve = |a: &Agent, input_characters| {
            Compaction::reserve(
                &store,
                &a.id,
                a.clone(),
                None,
                Trigger::Size { input_characters },
            )
        };
        assert!(reserve(&a, 0).is_err());
        assert!(
            reserve(&a, 1)
                .unwrap()
                .run(&store, |_, _, _, sink| {
                    sink(Ev::Context {
                        used: 190_000.0,
                        window: 200_000.0,
                        estimated: false,
                    });
                    Err("simulated timeout".into())
                })
                .is_err()
        );
        assert!(!is_compacting(&a.id));
        assert_eq!(snapshot(&store)[0]["compaction"]["status"], "failed");
        assert_eq!(snapshot(&store)[0]["usage"]["usedTokens"], 159_999.0);
        assert!(reserve(&a, 1).is_err());

        a.session_id = Some("replacement-session".into());
        assert!(reserve(&a, 100_000).is_err());
        bind(&a.id, "replacement-session");
        observe_usage(&store, &a.id, "codex", 160_000.0, 200_000.0, false);
        let work = reserve(&a, 0).unwrap();
        assert!(
            work.run(&store, |_, _, _, _| {
                panic!("stale session started a provider")
            })
            .is_err()
        );
        assert!(!is_compacting(&a.id));
    }

    #[test]
    fn native_cache_compaction_needs_a_fresh_large_session() {
        let store = Store::memory();
        let a = agent(&store, "claude");
        let session = a.session_id.as_deref();
        let now = Instant::now();
        bind(&a.id, session.unwrap());
        observe_usage(&store, &a.id, "claude", 100_000.0, 200_000.0, true);
        arm_cache_compaction(&a.id, now);
        assert!(!Compaction::cache_due(&store, &a.id, session, now));
        assert!(!Compaction::cache_due(
            &store,
            &a.id,
            Some("old"),
            now + CACHE_COMPACT_AFTER
        ));
        assert!(Compaction::cache_due(
            &store,
            &a.id,
            session,
            now + CACHE_COMPACT_AFTER
        ));
        assert!(!Compaction::cache_due(
            &store,
            &a.id,
            session,
            now + CACHE_COMPACT_AFTER
        ));
        arm_cache_compaction(&a.id, now);
        assert!(!Compaction::cache_due(
            &store,
            &a.id,
            session,
            now + CACHE_COMPACT_AFTER + CACHE_COMPACT_GRACE * 2
        ));
        store.set_setting(
            "cache-expiry-compaction",
            r#"{"version":1,"enabled":false}"#,
        );
        arm_cache_compaction(&a.id, now);
        assert!(!Compaction::cache_due(
            &store,
            &a.id,
            session,
            now + CACHE_COMPACT_AFTER
        ));
        assert!(Compaction::reserve(&store, &a.id, a.clone(), None, Trigger::Manual).is_err());
        Compaction::reserve(&store, &a.id, a.clone(), None, Trigger::CacheExpiry)
            .unwrap()
            .run(&store, |_, agent, _, sink| {
                assert_eq!(agent.session_id.as_deref(), session);
                sink(Ev::Context {
                    used: 10_000.0,
                    window: 200_000.0,
                    estimated: true,
                });
                Ok(())
            })
            .unwrap();
        let display = &snapshot(&store)[0];
        assert_eq!(display["usage"]["usedTokens"], 10_000.0);
        assert_eq!(display["compaction"]["status"], "completed");
        assert!(display["compaction"].get("beforeTokens").is_none());
    }

    #[test]
    fn manual_task_compaction_checks_owner_queue_provider_and_reopened_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("task-session.sqlite");
        let store = Store::open(&path).unwrap();
        let mut a = agent(&store, "codex");
        let other = agent(&store, "codex");
        let task = crate::tasks::create(&store, &a.id, "Synthetic task", "user").unwrap();
        crate::tasks::set_session(&store, &task.id, "codex", "task-session");
        let history_id = store.add_message(&task.id, "user", "User", "Preserved task history");
        assert!(reserve_task(&store, &other.id, &task.id).is_err());
        let queued = store.enqueue(&task.id, "User", "user", "Queued text");
        store
            .db()
            .execute(
                "UPDATE queue SET edit_id = 'fixture', edit_started = ?2 WHERE id = ?1",
                rusqlite::params![queued, crate::store::now_ms()],
            )
            .unwrap();
        assert!(store.peek_next(&task.id).is_none());
        assert_eq!(
            reserve_task(&store, &a.id, &task.id).err().as_deref(),
            Some(WAIT_BEFORE_COMPACT)
        );
        store.cancel_item(queued);

        let work = reserve_task(&store, &a.id, &task.id).unwrap();
        a.provider = "claude".into();
        store.update_agent(&a).unwrap();
        crate::tasks::set_session(&store, &task.id, "codex", "late-session");
        assert_eq!(
            work.run(&store, |_, _, _, _| panic!("stale provider session"))
                .err()
                .as_deref(),
            Some(COMPACT_UNAVAILABLE)
        );
        assert!(
            crate::tasks::task(&store, &task.id)
                .unwrap()
                .session_id
                .is_none()
        );
        a.provider = "codex".into();
        store.update_agent(&a).unwrap();
        assert_eq!(
            crate::tasks::task(&store, &task.id)
                .unwrap()
                .session_id
                .as_deref(),
            Some("task-session")
        );
        store
            .db()
            .execute_batch("ALTER TABLE agent_tasks DROP COLUMN session_provider")
            .unwrap();
        drop(store);

        let store = Store::open(&path).unwrap();
        let work = reserve_task(&store, &a.id, &task.id).unwrap();
        assert!(reserve_task(&store, &a.id, &task.id).is_err());
        work.run(&store, |_, agent, lane, _| {
            assert_eq!(agent.session_id.as_deref(), Some("task-session"));
            assert_eq!(lane.as_deref(), Some(task.id.as_str()));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            store.agent(&a.id).unwrap().session_id.as_deref(),
            Some("main-session")
        );
        assert_eq!(store.messages(&task.id, 10)[0].id, history_id);
        assert!(store.queue(&task.id).is_empty());
        assert!(!is_compacting(&task.id));
    }

    #[test]
    fn compaction_keeps_before_and_after() {
        let lane = "test-lane-compaction";
        bind(lane, "s1");
        {
            let mut s = state();
            s.display.get_mut(lane).unwrap().usage =
                Some(json!({ "usedTokens": 150000.0, "windowTokens": 200000.0 }));
        }
        update_compaction(lane, "running", true, None);
        let c = state().display[lane].compaction.clone().unwrap();
        assert_eq!(c["status"], "running");
        assert_eq!(c["beforeTokens"], 150000.0);
        update_compaction(lane, "completed", true, None);
        assert!(state().display[lane].awaiting_after);
        let id = state().display[lane].compaction.clone().unwrap()["id"].clone();
        assert_eq!(c["id"], id);
        assert!(state().durations.contains_key(lane));
        // A new session drops the meter.
        bind(lane, "s2");
        assert!(state().display[lane].compaction.is_none());
    }

    #[test]
    fn claude_compaction_drops_token_counts() {
        let lane = "test-lane-native";
        bind(lane, "s1");
        update_compaction(lane, "completed", false, None);
        let c = state().display[lane].compaction.clone().unwrap();
        assert_eq!(c["status"], "completed");
        assert!(c.get("beforeTokens").is_none());
        assert_eq!(uuid().len(), 36);
    }
}
