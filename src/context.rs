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
//! OpenBot's automatic compaction before a full context, its loop and timeout guards and the
//! compaction before the prompt cache expires are not ported yet.

use crate::ob::Ob;
use crate::store::{Agent, Store};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

/// CONTEXT_COMPACTION_THRESHOLD.
pub const THRESHOLD: f64 = 0.8;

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
    while_compacting: Option<f64>,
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
fn compacts_on_request(provider: &str) -> bool {
    matches!(mode(provider), "events" | "request" | "handoff")
}

/// `autoCompactAt`: the share of the window where compaction starts.
fn auto_compact_at(store: &Store, provider: &str, window: f64) -> f64 {
    match crate::host_settings::compaction_size(store, provider) {
        Some(size) if window > 0.0 => THRESHOLD.min(size as f64 / window),
        _ => THRESHOLD,
    }
}

/// A turn went on in a provider session: a new session drops the meter of the old one.
pub fn bind(lane: &str, session: &str) {
    let mut s = state();
    let d = s.display.entry(lane.to_string()).or_default();
    if d.session.as_deref() != Some(session) {
        *d = Display {
            session: Some(session.to_string()),
            ..Default::default()
        };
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
    let auto = compacts_on_request(provider).then(|| auto_compact_at(store, provider, window));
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
    d.usage = Some(usage);
    if d.compaction
        .as_ref()
        .is_some_and(|c| c["status"] == "running")
    {
        d.while_compacting = Some(used);
    }
    if d.awaiting_after {
        d.awaiting_after = false;
        if let Some(c) = d.compaction.as_mut() {
            c["afterTokens"] = json!(used);
        }
    }
}

/// `observeCompaction`: `compare` keeps the tokens before and after it.
pub fn observe_compaction(lane: &str, status: &str, compare: bool) {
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
    let o = c.as_object_mut().expect("compaction is an object");
    if !compare {
        o.remove("beforeTokens");
        o.remove("afterTokens");
    } else if let Some(b) = before {
        o.insert("beforeTokens".into(), b);
    }
    let replay = d.while_compacting.take().filter(|_| status == "completed");
    if let (true, Some(used)) = (compare, replay) {
        o.insert("afterTokens".into(), json!(used));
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

/// The meter of one lane in the provider session it runs now, as `AgentContextState` fields.
fn display_for(lane: &str, session: Option<&str>, offers: bool) -> Option<Value> {
    let session = session?;
    let s = state();
    match s.display.get(lane) {
        Some(d) if d.session.as_deref() == Some(session) => Some(json!({
            "usage": d.usage, "compaction": d.compaction,
        })),
        _ => offers.then(|| json!({ "usage": null, "compaction": null })),
    }
}

/// `snapshot`: each agent's chat meter.
pub fn snapshot(store: &Store) -> Vec<Value> {
    store
        .agents()
        .iter()
        .filter_map(|a| {
            let mut d = display_for(
                &a.id,
                a.session_id.as_deref(),
                compacts_on_request(&a.provider),
            )?;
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
        let offers = compacts_on_request(&a.provider);
        for t in crate::tasks::open(store, &a.id) {
            if let Some(mut d) = display_for(&t.id, t.session_id.as_deref(), offers) {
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
    start(ob, agent_id, agent, None)
}

/// `compactTaskContext`.
fn compact_task(ob: &Arc<Ob>, agent_id: &str, task_id: &str) -> Result<(), String> {
    let agent = ob
        .store
        .agent(agent_id)
        .ok_or_else(|| "Agent not found.".to_string())?;
    let task = crate::tasks::require_open(&ob.store, agent_id, task_id)?;
    if ob.rt.live(&task.id).is_some()
        || ob.store.peek_next(&task.id).is_some()
        || is_compacting(&task.id)
    {
        return Err(WAIT_BEFORE_COMPACT.into());
    }
    let mut agent = agent;
    agent.session_id = task.session_id.clone();
    start(ob, &task.id, agent, Some(task.id.clone()))
}

/// `reserve` and `request`: holds the lane, then compacts in the background.
fn start(ob: &Arc<Ob>, lane: &str, agent: Agent, task: Option<String>) -> Result<(), String> {
    let Some(session) = agent.session_id.clone() else {
        return Err(COMPACT_UNAVAILABLE.into());
    };
    if !compacts_on_request(&agent.provider) {
        return Err(COMPACT_UNAVAILABLE.into());
    }
    if !state().compacting.insert(lane.to_string()) {
        return Err(COMPACT_UNAVAILABLE.into());
    }
    bind(lane, &session);
    observe_compaction(lane, "running", true);
    crate::turn_state::emit(ob);
    let ob = ob.clone();
    let lane = lane.to_string();
    std::thread::spawn(move || {
        let store: Arc<Store> = ob.store.clone();
        let mut sink = |ev: crate::providers::Ev| match ev {
            crate::providers::Ev::Context {
                used,
                window,
                estimated,
            } => observe_usage(&store, &lane, &agent.provider, used, window, estimated),
            crate::providers::Ev::Session(s) => {
                bind(&lane, &s);
                match &task {
                    Some(t) => crate::tasks::set_session(&store, t, Some(&s)),
                    None => store.set_session(&agent.id, Some(&s)),
                }
            }
            _ => {}
        };
        let result = crate::providers::compact(&store, &agent, task.clone(), &mut sink);
        let status = if result.is_ok() {
            "completed"
        } else {
            "failed"
        };
        observe_compaction(&lane, status, true);
        state().compacting.remove(&lane);
        crate::turn_state::emit(&ob);
        ob.rt.changed();
    });
    Ok(())
}

pub fn handle(ob: &Arc<Ob>, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    let result = match channel {
        "agent:compact-context" => {
            let id = p.as_str().unwrap_or_default();
            if id.trim().is_empty() {
                return Some(Err("agentId is required.".into()));
            }
            compact_agent(ob, id)
        }
        "agent:tasks:compact-context" => {
            let agent = p["agentId"].as_str().unwrap_or_default();
            let task = p["taskId"].as_str().unwrap_or_default();
            if agent.trim().is_empty() {
                return Some(Err("agentId is required.".into()));
            }
            if task.trim().is_empty() {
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

    #[test]
    fn compaction_keeps_before_and_after() {
        let lane = "test-lane-compaction";
        bind(lane, "s1");
        {
            let mut s = state();
            s.display.get_mut(lane).unwrap().usage =
                Some(json!({ "usedTokens": 150000.0, "windowTokens": 200000.0 }));
        }
        observe_compaction(lane, "running", true);
        let c = state().display[lane].compaction.clone().unwrap();
        assert_eq!(c["status"], "running");
        assert_eq!(c["beforeTokens"], 150000.0);
        observe_compaction(lane, "completed", true);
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
        observe_compaction(lane, "completed", false);
        let c = state().display[lane].compaction.clone().unwrap();
        assert_eq!(c["status"], "completed");
        assert!(c.get("beforeTokens").is_none());
        assert_eq!(uuid().len(), 36);
    }
}
