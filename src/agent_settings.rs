//! Provider session settings of an agent (`agent:session-settings:read`, `set`, `reset`): a port
//! of OpenBot's SessionSettings (session-settings.ts) and its input checks
//! (ipc-agent-session-settings.ts).
//!
//! In OpenBot only ACP providers offer session settings, read from their live session. OpenRust
//! starts each turn's provider fresh and keeps no live ACP session, so every provider offers no
//! options here; the saved overrides are kept per provider identity as OpenBot keeps them.

use crate::ob::Ob;
use crate::store::Agent;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

const GONE: &str = "The selected agent no longer exists.";
const UNAVAILABLE: &str = "This setting is not available in the current provider session.";
const OVERRIDES: &str = "sessionSettingOverrides";

fn meta(a: &Agent) -> Map<String, Value> {
    serde_json::from_str::<Value>(&a.meta)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// sessionSettingsIdentity.
fn identity(a: &Agent) -> String {
    if a.provider == "acp" {
        let id = a
            .model
            .find('/')
            .filter(|i| *i > 0)
            .map(|i| &a.model[..i])
            .unwrap_or("");
        format!("acp:{id}")
    } else {
        a.provider.clone()
    }
}

fn overrides(a: &Agent) -> Map<String, Value> {
    meta(a)
        .get(OVERRIDES)
        .and_then(|o| o.get(identity(a)))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// The snapshot: no options, so any saved override is still pending.
fn read(a: &Agent) -> Value {
    let overrides = overrides(a);
    json!({
        "agentId": a.id,
        "providerIdentity": identity(a),
        "overrides": overrides,
        "pending": !overrides.is_empty(),
        "options": [],
    })
}

fn nonempty(v: &Value, max: usize) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && crate::js::len(s) <= max)
}

fn valid_value(v: &Value) -> bool {
    v.is_boolean() || v.as_str().is_some_and(|s| crate::js::len(s) <= 4096)
}

fn only_keys(p: &Value, keys: &[&str]) -> bool {
    p.as_object()
        .is_some_and(|o| o.keys().all(|k| keys.contains(&k.as_str())))
}

fn agent_of(ob: &Ob, id: &str) -> Result<Agent, String> {
    ob.store.agent(id).ok_or_else(|| GONE.to_string())
}

/// `parseAgentVoiceChanges`: validate the entire batch before updating any agent.
fn voice_updates(p: &Value) -> Result<Vec<Value>, String> {
    const INVALID: &str = "Invalid agent voices.";
    const LIVE: &[&str] = &[
        "juniper", "maple", "spruce", "ember", "vale", "breeze", "arbor", "sol", "cove", "aube",
        "bubbie", "haetsal", "hanul", "himari", "leher", "miko", "neer", "porto", "rindo", "rio",
        "rivage", "selva", "sonna", "tinta", "viola",
    ];
    const SPOKEN: &[&str] = &["F1", "F2", "F3", "F4", "F5", "M1", "M2", "M3", "M4", "M5"];
    let entries = p["agents"]
        .as_array()
        .filter(|entries| entries.len() <= 1000 && only_keys(p, &["agents"]))
        .ok_or(INVALID)?;
    let mut seen = HashSet::with_capacity(entries.len());
    entries
        .iter()
        .map(|entry| {
            if !only_keys(entry, &["agentId", "live", "spoken"])
                || !nonempty(&entry["agentId"], 128)
            {
                return Err(INVALID.into());
            }
            let id = entry["agentId"].as_str().unwrap_or_default();
            if !seen.insert(id) {
                return Err(INVALID.into());
            }
            let mut update = Map::new();
            for (key, field, voices) in [
                ("live", "liveVoice", LIVE),
                ("spoken", "spokenVoice", SPOKEN),
            ] {
                if let Some(value) = entry.get(key).filter(|v| !crate::js::is_undefined(v)) {
                    if !value.is_null() && !value.as_str().is_some_and(|v| voices.contains(&v)) {
                        return Err(INVALID.into());
                    }
                    update.insert(field.into(), value.clone());
                }
            }
            if update.is_empty() {
                return Err(INVALID.into());
            }
            update.insert("agentId".into(), json!(id));
            Ok(Value::Object(update))
        })
        .collect()
}

fn set_voices(ob: &Ob, p: &Value) -> Result<Value, String> {
    for update in voice_updates(p)? {
        let id = update["agentId"].as_str().unwrap_or_default();
        if ob.store.agent(id).is_none() {
            return Err(format!("Unknown agent: {id}"));
        }
        ob.update_agent(&update, false)?;
    }
    Ok(Value::Null)
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:set-voices" => set_voices(ob, p),
        "agent:session-settings:read" => (|| {
            let id = p
                .as_str()
                .filter(|s| !crate::js::trim(s).is_empty())
                .ok_or("agentId is required.")?;
            if crate::js::len(id) > 128 {
                return Err("agentId is too long.".to_string());
            }
            Ok(read(&agent_of(ob, id)?))
        })(),
        "agent:session-settings:set" => (|| {
            let valid = only_keys(p, &["agentId", "settingId", "value"])
                && nonempty(&p["agentId"], 128)
                && nonempty(&p["settingId"], 256)
                && valid_value(&p["value"]);
            if !valid {
                return Err("Invalid session setting request.".to_string());
            }
            agent_of(ob, p["agentId"].as_str().unwrap_or_default())?;
            Err(UNAVAILABLE.to_string())
        })(),
        "agent:session-settings:reset" => (|| {
            let valid = only_keys(p, &["agentId", "settingId"])
                && nonempty(&p["agentId"], 128)
                && nonempty(&p["settingId"], 256);
            if !valid {
                return Err("Invalid session setting reset.".to_string());
            }
            let mut a = agent_of(ob, p["agentId"].as_str().unwrap_or_default())?;
            let ident = identity(&a);
            let mut m = meta(&a);
            let mut all = m
                .get(OVERRIDES)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let mut values = all
                .get(&ident)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            values.shift_remove(p["settingId"].as_str().unwrap_or_default());
            if values.is_empty() {
                all.shift_remove(&ident);
            } else {
                all.insert(ident, Value::Object(values));
            }
            m.insert(OVERRIDES.into(), Value::Object(all));
            a.meta = Value::Object(m).to_string();
            ob.store.update_agent(&a).map_err(|e| e.to_string())?;
            ob.event(json!({ "type": "agent-session-settings-changed", "agentId": a.id }));
            Ok(read(&a))
        })(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_updates_distinguish_missing_and_reset_fields() {
        assert_eq!(
            voice_updates(&json!({ "agents": [
                { "agentId": "a", "live": "sonna" },
                { "agentId": "b", "live": null, "spoken": "F3" }
            ] }))
            .unwrap(),
            vec![
                json!({ "agentId": "a", "liveVoice": "sonna" }),
                json!({ "agentId": "b", "liveVoice": null, "spokenVoice": "F3" }),
            ]
        );
        for invalid in [
            json!({ "agents": [{ "agentId": "a" }] }),
            json!({ "agents": [{ "agentId": "a", "spoken": "f3" }] }),
            json!({ "agents": [{ "agentId": "a", "live": null, "unknown": true }] }),
            json!({ "agents": [{ "agentId": "a", "live": null }, { "agentId": "a", "spoken": null }] }),
        ] {
            assert_eq!(voice_updates(&invalid), Err("Invalid agent voices.".into()));
        }
    }

    #[test]
    fn identity_and_snapshot() {
        let mut a = Agent {
            id: "a".into(),
            provider: "claude".into(),
            meta: "{}".into(),
            ..Default::default()
        };
        assert_eq!(identity(&a), "claude");
        assert_eq!(read(&a)["pending"], false);
        a.meta = json!({ "sessionSettingOverrides": { "claude": { "mode": "plan" } } }).to_string();
        assert_eq!(read(&a)["overrides"]["mode"], "plan");
        assert_eq!(read(&a)["pending"], true);
        a.provider = "acp".into();
        a.model = "my-agent/model".into();
        assert_eq!(identity(&a), "acp:my-agent");
    }
}
