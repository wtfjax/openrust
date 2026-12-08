//! An agent's settings page and the defaults every agent follows (`agent:admin:get-settings`,
//! `update-settings`, `get-host-settings`, `update-host-settings`, `get-backup-models`,
//! `update-backup-models`, `get-new-chat`, `update-new-chat`, `get-plan-card`, `update-plan-card`,
//! `get-builtin-memory`, `update-builtin-memory`, `get-fast-mode`, `update-fast-mode`,
//! `get-agent-defaults`, `update-agent-defaults`, `set-agent-default-choice`): ports of OpenBot's
//! agent-admin-settings.ts, agent-host-settings.ts, agent-defaults-settings.ts, the approval
//! automation store (approval-automation-store.ts), AgentStore.updateAgent's rules for these
//! fields and the input parsers of ipc-agent-admin.ts.
//!
//! The defaults, the busy-message mode and the approval automation are the values the interface
//! reads at start (`app:get-agent-defaults`, `app:get-busy-message-mode`,
//! `app:get-approval-automation`), saved here when they change.

use crate::ob::Ob;
use crate::prefs::{current_in, save_in};
use crate::store::Agent;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::Mutex;

const NOT_FOUND: &str = "Agent not found.";
const DEFAULTS: &str = "app:get-agent-defaults";
const BUSY: &str = "app:get-busy-message-mode";
const APPROVALS: &str = "app:get-approval-automation";
/// AGENT_DEFAULT_KEYS, AGENT_BACKUP_MODEL_LIMIT, AGENT_DEFAULTS_MAX_AGENTS, plan and rate bounds.
const DEFAULT_KEYS: [&str; 3] = ["allowAutomation", "allowNewChat", "quickAcknowledgement"];
const BACKUP_LIMIT: usize = 8;
const MAX_AGENTS: usize = 1000;
const EFFORTS: [&str; 8] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

/// The settings services' write semaphores.
static WRITES: Mutex<()> = Mutex::new(());

fn require(ob: &Ob, id: &str) -> Result<Agent, String> {
    ob.store
        .agent(id)
        .filter(|a| !crate::agent_duplicate::is_pending(&a.id))
        .ok_or_else(|| NOT_FOUND.to_string())
}

/// Writes profile fields (`None` removes one) and tells the interface (AgentService.updateAgent).
fn patch(ob: &Ob, agent: &Agent, changes: &[(&str, Option<Value>)]) -> Result<Agent, String> {
    let mut a = agent.clone();
    let mut m = crate::ob::meta(&a);
    for (key, value) in changes {
        match value {
            Some(v) => m.insert((*key).into(), v.clone()),
            None => m.remove(*key),
        };
    }
    // `if (!next.fastMode) delete next.ultrafast`.
    if m.get("fastMode") != Some(&Value::Bool(true)) {
        m.remove("ultrafast");
    }
    a.meta = Value::Object(m).to_string();
    ob.store.update_agent(&a).map_err(|e| e.to_string())?;
    ob.event(json!({ "type": "agents-changed", "agents": ob.agents() }));
    Ok(a)
}

fn field<'a>(a: &'a Map<String, Value>, key: &str) -> &'a Value {
    a.get(key).unwrap_or(&Value::Null)
}

fn defaults(ob: &Ob) -> Value {
    current_in(&ob.store, DEFAULTS).unwrap_or_else(|| json!({}))
}

fn busy_mode(ob: &Ob) -> Value {
    current_in(&ob.store, BUSY)
        .map(|v| v["mode"].clone())
        .filter(Value::is_string)
        .unwrap_or(json!("steer"))
}

/// `agent.x ?? defaults.x`.
fn own_or_default(m: &Map<String, Value>, defaults: &Value, key: &str) -> bool {
    m.get(key)
        .and_then(Value::as_bool)
        .or_else(|| defaults[key].as_bool())
        .unwrap_or(false)
}

// ---- approval automation ---------------------------------------------------------------

/// ApprovalAutomation.current: overrides of agents that still exist.
fn approvals(ob: &Ob) -> Value {
    let stored = current_in(&ob.store, APPROVALS).unwrap_or_else(|| json!({}));
    let known: HashSet<String> = ob.store.agents().into_iter().map(|a| a.id).collect();
    let overrides: Map<String, Value> = stored["autoApproveOverrides"]
        .as_object()
        .map(|o| {
            o.iter()
                .filter(|(id, _)| known.contains(*id))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    json!({
        "defaultAutoApprove": stored["defaultAutoApprove"].as_bool().unwrap_or(true),
        "autoApproveOverrides": overrides,
    })
}

/// agentAutoApprovalEnabled.
fn auto_approves(preference: &Value, agent: &str) -> bool {
    match preference["autoApproveOverrides"].get(agent) {
        Some(v) => v == &Value::Bool(true),
        None => preference["defaultAutoApprove"].as_bool().unwrap_or(true),
    }
}

/// approvalAutomation.autoApproves: whether the agent's approvals answer themselves.
pub fn auto_approves_agent(store: &crate::store::Store, agent: &str) -> bool {
    auto_approves_agent_in(&store.db(), agent)
}

pub(crate) fn auto_approves_agent_in(db: &rusqlite::Connection, agent: &str) -> bool {
    auto_approves(
        &crate::prefs::current_db(db, APPROVALS).unwrap_or_else(|| json!({})),
        agent,
    )
}

/// ApprovalAutomation.set.
fn set_auto_approve(ob: &Ob, agent: &str, on: bool) {
    let mut next = approvals(ob);
    if ob.store.agent(agent).is_some() {
        next["autoApproveOverrides"][agent] = json!(on);
    }
    save_in(&ob.store, APPROVALS, &next);
    ob.emit_channel("app:approval-automation", next);
    crate::attention::answer_granted_requests(ob);
    ob.event(json!({ "type": "agents-changed", "agents": ob.agents() }));
}

// ---- settings shapes -------------------------------------------------------------------

fn admin_settings(ob: &Ob, a: &Agent) -> Value {
    let m = crate::ob::meta(a);
    json!({
        "access": m.get("access").and_then(Value::as_str).unwrap_or("full"),
        "autoApprove": auto_approves(&approvals(ob), &a.id),
        "autoApproveLocked": false,
    })
}

fn host_settings(ob: &Ob, a: &Agent) -> Value {
    let m = crate::ob::meta(a);
    json!({
        "computerUse": m.get("computerUse") != Some(&Value::Bool(false)),
        "allowAutomation": own_or_default(&m, &defaults(ob), "allowAutomation"),
        "busyMessageMode": field(&m, "busyMessageMode"),
        "defaultBusyMessageMode": busy_mode(ob),
    })
}

fn backup_models(a: &Agent) -> Value {
    let m = crate::ob::meta(a);
    json!({ "backupModels": field(&m, "backupModels"), "usageLimitReturn": field(&m, "usageLimitReturn") })
}

fn new_chat(ob: &Ob, a: &Agent) -> Value {
    json!({ "allowNewChat": own_or_default(&crate::ob::meta(a), &defaults(ob), "allowNewChat") })
}

fn plan_card(ob: &Ob, a: &Agent) -> Value {
    json!({ "quickAcknowledgement": own_or_default(&crate::ob::meta(a), &defaults(ob), "quickAcknowledgement") })
}

fn builtin_memory(a: &Agent) -> Value {
    json!({ "memory": crate::memories::enabled(a) })
}

fn fast_mode(a: &Agent) -> Value {
    json!({ "fastMode": field(&crate::ob::meta(a), "fastMode") })
}

/// AgentDefaultsSettings.read.
fn overview(ob: &Ob) -> Value {
    let agents: Vec<Value> = ob
        .store
        .agents()
        .iter()
        .filter(|a| !crate::agent_duplicate::is_pending(&a.id))
        .map(|a| {
            let m = crate::ob::meta(a);
            json!({
                "agentId": a.id,
                "allowAutomation": field(&m, "allowAutomation"),
                "allowNewChat": field(&m, "allowNewChat"),
                "quickAcknowledgement": field(&m, "quickAcknowledgement"),
                "busyMessageMode": field(&m, "busyMessageMode"),
            })
        })
        .collect();
    json!({ "defaults": defaults(ob), "busyMessageMode": busy_mode(ob), "agents": agents })
}

// ---- input checks (ipc-agent-admin.ts) ---------------------------------------------------

/// isIdentifier.
fn identifier(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && crate::js::len(s) <= 128)
}

fn present<'a>(p: &'a Value, key: &str) -> Option<&'a Value> {
    p.get(key).filter(|v| !crate::js::is_undefined(v))
}

fn is_busy_mode(v: &Value) -> bool {
    matches!(v.as_str(), Some("queue" | "steer"))
}

fn is_access(v: &Value) -> bool {
    matches!(v.as_str(), Some("full" | "workspace"))
}

/// isAgentModelChoice.
fn model_choice(v: &Value) -> bool {
    let model_ok = v["model"].as_str().is_some_and(|m| {
        !m.is_empty()
            && m.len() <= 160
            && m.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && m.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._:/[],=-".contains(c))
    });
    let account_ok = match present(v, "providerAccountId") {
        None => true,
        Some(a) => a.as_str().is_some_and(|s| {
            s == "default"
                || (s.len() == 17
                    && s.starts_with('a')
                    && s[1..].chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')))
        }),
    };
    v.is_object()
        && v["provider"]
            .as_str()
            .is_some_and(|p| crate::providers::PROVIDERS.iter().any(|d| d.id == p))
        && model_ok
        && account_ok
}

/// decodeBackupModels: copies only the known fields.
fn decode_backup_models(v: &Value) -> Result<Option<Value>, String> {
    let invalid = || "Invalid backup models.".to_string();
    if v.is_null() {
        return Ok(None);
    }
    let order = v["order"]
        .as_array()
        .filter(|o| o.len() <= BACKUP_LIMIT)
        .ok_or_else(invalid)?;
    let automatic = v["automatic"]
        .as_bool()
        .filter(|_| v.is_object())
        .ok_or_else(invalid)?;
    let mut copied = Vec::new();
    for choice in order {
        let effort = present(choice, "reasoningEffort");
        if !model_choice(choice)
            || effort.is_some_and(|e| !e.as_str().is_some_and(|e| EFFORTS.contains(&e)))
        {
            return Err(invalid());
        }
        let mut c = json!({ "provider": choice["provider"], "model": choice["model"] });
        if let Some(a) = present(choice, "providerAccountId") {
            c["providerAccountId"] = a.clone();
        }
        if let Some(e) = effort {
            c["reasoningEffort"] = e.clone();
        }
        copied.push(c);
    }
    Ok(Some(json!({ "automatic": automatic, "order": copied })))
}

/// One `agentId` plus one required boolean (new chat, plan card, memory).
fn flag_input<'a>(p: &'a Value, key: &str, invalid: &str) -> Result<(&'a str, bool), String> {
    let id = identifier(&p["agentId"]).filter(|_| p.is_object());
    match (id, p[key].as_bool()) {
        (Some(id), Some(on)) => Ok((id, on)),
        _ => Err(invalid.to_string()),
    }
}

fn agent_id_arg(p: &Value) -> Result<String, String> {
    let s = p
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or("agentId is required.")?;
    if crate::js::len(s) > 128 {
        return Err("agentId is too long.".into());
    }
    Ok(s.to_string())
}

// ---- updates -----------------------------------------------------------------------------

/// AgentAdminSettings.update: narrowing access is written before the approval grant, widening
/// after it, so an agent never holds more than it is being given.
fn update_settings(ob: &Ob, p: &Value) -> Result<Value, String> {
    let invalid = || "Invalid agent settings update.".to_string();
    let id = identifier(&p["agentId"])
        .filter(|_| p.is_object())
        .ok_or_else(invalid)?;
    let access = present(p, "access");
    let auto = present(p, "autoApprove");
    if access.is_some_and(|a| !is_access(a))
        || auto.is_some_and(|a| !a.is_boolean())
        || (access.is_none() && auto.is_none())
    {
        return Err(invalid());
    }
    let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let mut agent = require(ob, id)?;
    let write_access = |agent: &Agent| -> Result<Agent, String> {
        match access {
            Some(a) => patch(ob, agent, &[("access", Some(a.clone()))]),
            None => Ok(agent.clone()),
        }
    };
    let write_grant = || {
        if let Some(on) = auto.and_then(Value::as_bool) {
            set_auto_approve(ob, id, on);
        }
    };
    if access.and_then(Value::as_str) == Some("workspace") {
        agent = write_access(&agent)?;
        write_grant();
    } else {
        write_grant();
        agent = write_access(&agent)?;
    }
    Ok(admin_settings(ob, &agent))
}

fn update_host_settings(ob: &Ob, p: &Value) -> Result<Value, String> {
    let invalid = || "Invalid agent settings update.".to_string();
    let id = identifier(&p["agentId"])
        .filter(|_| p.is_object())
        .ok_or_else(invalid)?;
    let computer = present(p, "computerUse");
    let automation = present(p, "allowAutomation");
    let busy = present(p, "busyMessageMode");
    if computer.is_some_and(|v| !v.is_boolean())
        || automation.is_some_and(|v| !v.is_boolean())
        || busy.is_some_and(|v| !v.is_null() && !is_busy_mode(v))
        || (computer.is_none() && automation.is_none() && busy.is_none())
    {
        return Err(invalid());
    }
    let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let agent = require(ob, id)?;
    let mut changes = Vec::new();
    if let Some(v) = computer {
        changes.push(("computerUse", Some(v.clone())));
    }
    if let Some(v) = automation {
        changes.push(("allowAutomation", Some(v.clone())));
    }
    if let Some(v) = busy {
        changes.push(("busyMessageMode", (!v.is_null()).then(|| v.clone())));
    }
    let agent = patch(ob, &agent, &changes)?;
    Ok(host_settings(ob, &agent))
}

fn update_fast_mode(ob: &Ob, p: &Value) -> Result<Value, String> {
    let invalid = || "Invalid fast mode setting.".to_string();
    let id = identifier(&p["agentId"])
        .filter(|_| p.is_object())
        .ok_or_else(invalid)?;
    let on = p["fastMode"].as_bool().ok_or_else(invalid)?;
    let ultra = present(p, "ultrafast");
    if ultra.is_some_and(|u| !u.is_boolean()) {
        return Err(invalid());
    }
    let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let agent = require(ob, id)?;
    let ultrafast = (on && ultra == Some(&Value::Bool(true))).then(|| json!(true));
    let agent = patch(
        ob,
        &agent,
        &[("fastMode", Some(json!(on))), ("ultrafast", ultrafast)],
    )?;
    Ok(fast_mode(&agent))
}

/// parseUpdateAgentDefaultsInput, then AgentDefaultsSettings.update.
fn update_defaults(ob: &Ob, p: &Value) -> Result<Value, String> {
    let invalid = || "Invalid agent defaults.".to_string();
    if !p.is_object() {
        return Err(invalid());
    }
    let mut changes = Map::new();
    for key in DEFAULT_KEYS.iter().chain(&["commitCoAuthor"]) {
        if let Some(v) = present(p, key) {
            changes.insert((*key).into(), json!(v.as_bool().ok_or_else(invalid)?));
        }
    }
    if let Some(v) = present(p, "planStartAfterMs") {
        // isPlanStartAfterMs: whole seconds from 5 s up.
        let ok = v.is_null()
            || v.as_f64().is_some_and(|n| {
                n.fract() == 0.0
                    && (5_000.0..=2_147_483_647.0).contains(&n)
                    && (n as i64) % 1000 == 0
            });
        if !ok {
            return Err(invalid());
        }
        changes.insert("planStartAfterMs".into(), v.clone());
    }
    if let Some(v) = present(p, "automationRunsPerHour") {
        if !v
            .as_f64()
            .is_some_and(|n| n.fract() == 0.0 && (1.0..=10_000.0).contains(&n))
        {
            return Err(invalid());
        }
        changes.insert("automationRunsPerHour".into(), v.clone());
    }
    let mode = match present(p, "busyMessageMode") {
        Some(v) if is_busy_mode(v) => Some(v.clone()),
        Some(_) => return Err(invalid()),
        None => None,
    };
    let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let previous = defaults(ob);
    let mode_changed = mode.as_ref().is_some_and(|m| *m != busy_mode(ob));
    let mut next = previous.clone();
    if let Some(o) = next.as_object_mut() {
        o.extend(changes);
    }
    let defaults_changed = next != previous;
    if !mode_changed && !defaults_changed {
        return Ok(overview(ob));
    }
    if let (true, Some(m)) = (mode_changed, mode) {
        save_in(&ob.store, BUSY, &json!({ "mode": m }));
    }
    if defaults_changed {
        save_in(&ob.store, DEFAULTS, &next);
    }
    // agentDefaultsChanged.
    ob.event(json!({ "type": "agents-changed", "agents": ob.agents() }));
    Ok(overview(ob))
}

/// AgentDefaultsSettings.setChoice: one setting of many agents back to the default, on or off.
fn set_default_choice(ob: &Ob, p: &Value) -> Result<Value, String> {
    let invalid = || "Invalid agent default choice.".to_string();
    let ids = p["agentIds"]
        .as_array()
        .filter(|l| p.is_object() && l.len() <= MAX_AGENTS)
        .ok_or_else(invalid)?;
    let ids: Vec<&str> = ids
        .iter()
        .map(identifier)
        .collect::<Option<_>>()
        .ok_or_else(invalid)?;
    let setting = p["setting"]
        .as_str()
        .filter(|s| DEFAULT_KEYS.contains(s) || *s == "busyMessageMode")
        .ok_or_else(invalid)?;
    let choice = p["choice"]
        .as_str()
        .filter(|c| matches!(*c, "default" | "on" | "off"))
        .ok_or_else(invalid)?;
    let known: HashSet<String> = ob.store.agents().into_iter().map(|a| a.id).collect();
    if ids.iter().any(|id| !known.contains(*id)) {
        return Err(NOT_FOUND.into());
    }
    // agentDefaultChoiceValues.
    let value = match (setting, choice) {
        (_, "default") => None,
        ("busyMessageMode", "on") => Some(json!("steer")),
        ("busyMessageMode", _) => Some(json!("queue")),
        (_, c) => Some(json!(c == "on")),
    };
    for id in ids {
        let agent = require(ob, id)?;
        patch(ob, &agent, &[(setting, value.clone())])?;
    }
    Ok(overview(ob))
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    let read = |f: &dyn Fn(&Agent) -> Value| {
        agent_id_arg(p)
            .and_then(|id| require(ob, &id))
            .map(|a| f(&a))
    };
    Some(match channel {
        "agent:admin:get-settings" => read(&|a| admin_settings(ob, a)),
        "agent:admin:update-settings" => update_settings(ob, p),
        "agent:admin:get-host-settings" => read(&|a| host_settings(ob, a)),
        "agent:admin:update-host-settings" => update_host_settings(ob, p),
        "agent:admin:get-backup-models" => read(&backup_models),
        "agent:admin:update-backup-models" => (|| {
            let id = identifier(&p["agentId"])
                .filter(|_| p.is_object())
                .ok_or("Invalid backup models.")?;
            let models = decode_backup_models(&p["backupModels"])?;
            let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
            let agent = require(ob, id)?;
            Ok(backup_models(&patch(
                ob,
                &agent,
                &[("backupModels", models)],
            )?))
        })(),
        "agent:admin:get-new-chat" => read(&|a| new_chat(ob, a)),
        "agent:admin:update-new-chat" => flag_input(p, "allowNewChat", "Invalid new chat setting.")
            .and_then(|(id, on)| {
                let agent = require(ob, id)?;
                Ok(new_chat(
                    ob,
                    &patch(ob, &agent, &[("allowNewChat", Some(json!(on)))])?,
                ))
            }),
        "agent:admin:get-plan-card" => read(&|a| plan_card(ob, a)),
        "agent:admin:update-plan-card" => {
            flag_input(p, "quickAcknowledgement", "Invalid plan card setting.").and_then(
                |(id, on)| {
                    let agent = require(ob, id)?;
                    Ok(plan_card(
                        ob,
                        &patch(ob, &agent, &[("quickAcknowledgement", Some(json!(on)))])?,
                    ))
                },
            )
        }
        "agent:admin:get-builtin-memory" => read(&builtin_memory),
        "agent:admin:update-builtin-memory" => flag_input(p, "memory", "Invalid memory setting.")
            .and_then(|(id, on)| {
                let agent = require(ob, id)?;
                // `if (input.memory) delete next.memory; else next.memory = false`.
                Ok(builtin_memory(&patch(
                    ob,
                    &agent,
                    &[("memory", (!on).then(|| json!(false)))],
                )?))
            }),
        "agent:admin:get-fast-mode" => read(&fast_mode),
        "agent:admin:update-fast-mode" => update_fast_mode(ob, p),
        "agent:admin:get-agent-defaults" => Ok(overview(ob)),
        "agent:admin:update-agent-defaults" => update_defaults(ob, p),
        "agent:admin:set-agent-default-choice" => set_default_choice(ob, p),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_inputs() {
        let ok = json!({ "automatic": true, "order": [{ "provider": "claude", "model": "opus", "reasoningEffort": "high", "extra": 1 }] });
        assert_eq!(
            decode_backup_models(&ok).unwrap(),
            Some(
                json!({ "automatic": true, "order": [{ "provider": "claude", "model": "opus", "reasoningEffort": "high" }] })
            )
        );
        assert_eq!(decode_backup_models(&Value::Null).unwrap(), None);
        let bad = json!({ "automatic": true, "order": [{ "provider": "claude", "model": "-x" }] });
        assert_eq!(
            decode_backup_models(&bad).unwrap_err(),
            "Invalid backup models."
        );
        let account = json!({ "automatic": false, "order": [{ "provider": "codex", "model": "gpt-5", "providerAccountId": "a0123456789abcdef" }] });
        assert!(decode_backup_models(&account).is_ok());
        assert!(auto_approves(
            &json!({ "defaultAutoApprove": true, "autoApproveOverrides": {} }),
            "x"
        ));
        assert!(!auto_approves(
            &json!({ "defaultAutoApprove": true, "autoApproveOverrides": { "x": false } }),
            "x"
        ));
        assert_eq!(
            flag_input(
                &json!({ "agentId": "a", "memory": 1 }),
                "memory",
                "Invalid memory setting."
            )
            .unwrap_err(),
            "Invalid memory setting."
        );
    }
}
