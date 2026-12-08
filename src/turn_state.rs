//! What the renderer knows about running and failed turns: a port of OpenBot's runtime snapshot
//! (runtime-snapshot.ts `buildRuntimeSnapshot`, MailboxStore `listRuntimeWork`), failed-turn
//! acknowledgement (turn-lifecycle.ts `acknowledgeFailedTurn`) and `AgentService.retryTurn` with
//! `TurnLifecycle.requeueFailedTurn`.
//!
//! A failed turn keeps its queued message, marked failed, so the turn can be retried: retrying puts
//! the same message back in the queue and the agent answers it again. OpenRust has no approvals,
//! prompts, browser takeovers, subagents or usage-limit waits yet, so those parts
//! of the snapshot are empty. OpenBot lists a failed turn only after a restart cut an answer short;
//! OpenRust does not keep a streaming answer across a restart and runs the message again instead,
//! so its failed-turn list stays empty until such a recovery exists.

use crate::ob::Ob;
use crate::store::Store;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// AGENT_RUNTIME_TEXT_LIMIT, AGENT_RUNTIME_WORKING_ITEMS_LIMIT, AGENT_RUNTIME_ATTENTION_LIMIT.
const TEXT_LIMIT: usize = 240;
const WORKING_LIMIT: usize = 3;
const ATTENTION_LIMIT: usize = 4;
const IDENTIFIER_LIMIT: usize = 128;

const RETRY_UNAVAILABLE: &str = "This turn cannot be retried now.";
const RETRY_MODEL_UNAVAILABLE: &str = "This model is not available for this agent now.";

/// Adds the failure column to queues made before retries.
pub fn migrate(conn: &Connection) {
    if conn.prepare("SELECT error FROM queue LIMIT 0").is_err() {
        let _ = conn.execute_batch("ALTER TABLE queue ADD COLUMN error TEXT;");
    }
}

/// The failed turn of each agent (TurnLifecycle `#failedTurns`).
fn failed_turns() -> &'static Mutex<HashMap<String, String>> {
    static FAILED: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    FAILED.get_or_init(Default::default)
}

fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Keeps a failed turn's message, marked failed, so the turn can be retried.
pub fn turn_failed(store: &Store, item_id: i64, error: &str) {
    let _ = store.db().execute(
        "UPDATE queue SET state = 'failed', error = ?2 WHERE id = ?1",
        params![item_id, error],
    );
}

fn turn_item(turn_id: &str) -> Option<i64> {
    turn_id.strip_prefix("turn-")?.parse().ok()
}

/// listRuntimeWork: each agent's running message, and the messages of its failed turn.
fn work(ob: &Ob, agents: &[Value]) -> Vec<Value> {
    let failed = failed_turns()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut failures = Vec::new();
    let mut working = Vec::new();
    for agent in agents {
        let id = agent["id"].as_str().unwrap_or_default();
        if let Some(n) = failed.get(id).and_then(|t| turn_item(t)) {
            let row: Option<(String, Option<String>)> = ob
                .store
                .db()
                .query_row(
                    "SELECT content, error FROM queue WHERE id = ?1 AND agent_id = ?2 AND state = 'failed'",
                    params![n, id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok();
            if let Some((text, error)) = row {
                failures.push(json!({
                    "id": format!("q{n}"), "agentId": id, "turnId": format!("turn-{n}"), "status": "failed",
                    "text": cut(&text, TEXT_LIMIT), "error": error.map(|e| cut(&e, TEXT_LIMIT)),
                }));
            }
        }
        if let Some(live) = ob.rt.live(id) {
            let text: String = ob
                .store
                .db()
                .query_row(
                    "SELECT content FROM queue WHERE id = ?1",
                    [live.item_id],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            working.push(json!({
                "id": format!("q{}", live.item_id), "agentId": id, "turnId": live.turn_id, "status": "running",
                "text": cut(&text, TEXT_LIMIT), "error": Value::Null,
            }));
        }
    }
    failures.truncate(ATTENTION_LIMIT);
    working.truncate(WORKING_LIMIT);
    failures.extend(working);
    failures
}

/// buildRuntimeSnapshot.
pub fn snapshot(ob: &Ob) -> Value {
    let agents = ob.agents().as_array().cloned().unwrap_or_default();
    let roster: Vec<Value> = agents
        .iter()
        .map(|a| {
            json!({
                "id": a["id"], "name": a["name"], "notifications": a["notifications"],
                "preview": cut(a["preview"].as_str().unwrap_or_default(), TEXT_LIMIT), "updatedAt": a["updatedAt"],
                "avatarSeed": a["avatarSeed"], "avatarHue": a["avatarHue"], "avatarUrl": a["avatarUrl"],
            })
        })
        .collect();
    let mut active = Vec::new();
    let mut latest = Vec::new();
    for a in &agents {
        let id = a["id"].as_str().unwrap_or_default();
        if let Some(live) = ob.rt.live(id) {
            active
                .push(json!({ "agentId": id, "threadId": a["threadId"], "turnId": live.turn_id }));
        }
        let last = ob
            .store
            .messages(id, 40)
            .into_iter()
            .rev()
            .find(|m| m.role == "assistant");
        if let Some(m) = last {
            latest.push(json!({
                "agentId": id,
                "id": m.ext_id.clone().unwrap_or_else(|| format!("m{}", m.id)),
                "text": cut(&m.content, TEXT_LIMIT),
                "createdAt": crate::ob::iso(m.created_at),
            }));
        }
    }
    let failed: Vec<Value> = failed_turns()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(agent, turn)| json!({ "agentId": agent, "turnId": turn }))
        .collect();
    let (complete, prompts, approvals) = crate::attention::runtime_attention();
    json!({
        "agents": roster,
        "activeTurns": active,
        "work": work(ob, &agents),
        "latestMessages": latest,
        "attentionComplete": complete,
        "pendingPrompts": prompts,
        "pendingApprovals": approvals,
        "pendingBrowserTakeovers": [],
        "failedTurns": failed,
        "usageLimits": crate::usage_limits::limited_agents(),
        "usageLimitedModels": crate::usage_limits::limited_models(),
        "failedModels": [],
        "subagentTurns": [],
        "backgroundWork": [],
        "planSteps": [],
        "contextStates": crate::context::snapshot(&ob.store),
        "threadContextStates": crate::context::thread_snapshot(&ob.store),
    })
}

/// `#emitRuntimeSnapshot`.
pub fn emit(ob: &Ob) {
    ob.event(json!({ "type": "runtime-snapshot", "snapshot": snapshot(ob) }));
}

fn required(v: &Value, field: &str) -> Result<String, String> {
    let s = v
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(s) > IDENTIFIER_LIMIT {
        return Err(format!("{field} is too long."));
    }
    Ok(s.to_string())
}

/// isAgentModelChoice.
fn model_choice(v: &Value) -> Option<(String, String)> {
    let o = v.as_object()?;
    let provider = o
        .get("provider")?
        .as_str()
        .filter(|p| crate::providers::PROVIDERS.iter().any(|d| d.id == *p))?;
    let model = o
        .get("model")?
        .as_str()
        .filter(|m| !m.is_empty() && crate::js::len(m) <= 256)?;
    if o.get("providerAccountId").is_some_and(|a| !a.is_string()) {
        return None;
    }
    Some((provider.to_string(), model.to_string()))
}

/// AgentService.retryTurn: puts the failed turn's message back in the queue, on another model of
/// the same provider when one is chosen (OpenRust keeps no backup models).
fn retry(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid retry request.".into());
    }
    let model = match p.get("model") {
        None | Some(Value::Null) => None,
        Some(m) => Some(model_choice(m).ok_or("Invalid retry model.")?),
    };
    let agent_id = required(&p["agentId"], "agentId")?;
    let turn_id = required(&p["turnId"], "turnId")?;
    let mut agent = ob
        .store
        .agent(&agent_id)
        .ok_or_else(|| format!("Unknown agent: {agent_id}"))?;
    let item = turn_item(&turn_id).filter(|n| {
        ob.store
            .db()
            .query_row(
                "SELECT 1 FROM queue WHERE id = ?1 AND agent_id = ?2 AND state = 'failed'",
                params![n, agent_id],
                |_| Ok(()),
            )
            .is_ok()
    });
    let Some(item) = item else {
        return Err(RETRY_UNAVAILABLE.into());
    };
    if let Some((provider, model)) = model {
        if provider != agent.provider || model == agent.model {
            return Err(RETRY_MODEL_UNAVAILABLE.into());
        }
        agent.model = model;
        ob.store.update_agent(&agent).map_err(|e| e.to_string())?;
        ob.event(json!({ "type": "agents-changed", "agents": ob.agents() }));
    }
    let _ = ob.store.db().execute(
        "UPDATE queue SET state = 'pending', error = NULL WHERE id = ?1 AND state = 'failed'",
        [item],
    );
    acknowledge(&agent_id, &turn_id);
    ob.event(json!({ "type": "conversation", "snapshot": ob.snapshot(&agent_id) }));
    ob.event(json!({ "type": "queue-changed", "snapshot": ob.queue(&agent_id) }));
    emit(ob);
    ob.rt.notify();
    Ok(Value::Null)
}

/// acknowledgeFailedTurn: true when it was the agent's failed turn.
fn acknowledge(agent: &str, turn: &str) -> bool {
    let mut failed = failed_turns().lock().unwrap_or_else(|e| e.into_inner());
    if failed.get(agent).map(String::as_str) != Some(turn) {
        return false;
    }
    failed.remove(agent);
    true
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:get-runtime-snapshot" => Ok(snapshot(ob)),
        "agent:retry-turn" => retry(ob, p),
        "agent:acknowledge-failed-turn" => (|| {
            if !p.is_object() {
                return Err("Invalid failed turn acknowledgement.".to_string());
            }
            let agent = required(&p["agentId"], "agentId")?;
            let turn = required(&p["turnId"], "turnId")?;
            if acknowledge(&agent, &turn) {
                emit(ob);
            }
            Ok(Value::Null)
        })(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_choices_and_turns() {
        assert_eq!(
            model_choice(&json!({ "provider": "claude", "model": "opus" })),
            Some(("claude".into(), "opus".into()))
        );
        assert_eq!(
            model_choice(&json!({ "provider": "nope", "model": "x" })),
            None
        );
        assert_eq!(
            model_choice(&json!({ "provider": "claude", "model": "" })),
            None
        );
        assert_eq!(turn_item("turn-42"), Some(42));
        assert_eq!(turn_item("turn-m42"), None);
        failed_turns()
            .lock()
            .unwrap()
            .insert("a".into(), "turn-1".into());
        assert!(!acknowledge("a", "turn-2"));
        assert!(acknowledge("a", "turn-1"));
        assert!(!acknowledge("a", "turn-1"));
    }
}
