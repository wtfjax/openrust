//! The Rust port of `packages/contracts/src/ipc-agent-notification-levels.ts`.
//!
//! OpenRust's `src/sidebar.rs` uses the same rules for `agent:notification-levels:*`.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

const LEVELS: [&str; 3] = ["all", "needs-me", "nothing"];
const AGENT_NOTIFICATION_LEVEL_LIMIT: usize = 1000;
const IDENTIFIER_LIMIT: usize = 128;

fn is_level(value: &Value) -> bool {
    value.as_str().is_some_and(|s| LEVELS.contains(&s))
}

/// `isDynamicRecord`: a non-null object that is not an array. The `$undefined` and `$num`
/// markers stand for JS primitives, not objects.
fn record(value: &Value) -> Option<&Map<String, Value>> {
    value
        .as_object()
        .filter(|o| !crate::js::is_undefined(value) && !is_num_marker(o))
}

fn is_num_marker(o: &Map<String, Value>) -> bool {
    o.len() == 1 && o.get("$num").is_some_and(Value::is_string)
}

/// `isIdentifier`: a non-empty string of at most 128 UTF-16 units.
fn is_identifier(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= IDENTIFIER_LIMIT)
}

fn only_keys(o: &Map<String, Value>, allowed: &[&str]) -> bool {
    o.keys().all(|k| allowed.contains(&k.as_str()))
}

fn is_entry(value: &Value) -> bool {
    record(value).is_some_and(|o| {
        only_keys(o, &["agentId", "level"])
            && o.get("agentId").is_some_and(is_identifier)
            && o.get("level").is_some_and(is_level)
    })
}

/// Port of `isServerNotificationLevel` (`packages/contracts/src/ipc-agent-notification-levels.ts:28`).
pub fn is_server_notification_level(value: serde_json::Value) -> Result<bool, String> {
    Ok(is_level(&value))
}

/// Port of `isAgentNotificationLevelsSnapshot` (`packages/contracts/src/ipc-agent-notification-levels.ts:41`).
pub fn is_agent_notification_levels_snapshot(value: serde_json::Value) -> Result<bool, String> {
    let Some(o) = record(&value) else {
        return Ok(false);
    };
    let server_ok =
        matches!(o.get("server"), Some(Value::Null)) || o.get("server").is_some_and(is_level);
    let Some(agents) = o.get("agents").and_then(Value::as_array) else {
        return Ok(false);
    };
    if !server_ok || agents.len() > AGENT_NOTIFICATION_LEVEL_LIMIT || !agents.iter().all(is_entry) {
        return Ok(false);
    }
    let mut ids: Vec<&str> = agents
        .iter()
        .filter_map(|a| a["agentId"].as_str())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids.len() == agents.len())
}

/// Port of `parseSetAgentNotificationLevelInput` (`packages/contracts/src/ipc-agent-notification-levels.ts:52`).
pub fn parse_set_agent_notification_level_input(
    value: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let valid = record(&value).is_some_and(|o| {
        only_keys(o, &["agentId", "level"])
            && o.get("agentId").is_some_and(is_identifier)
            && o.get("level").is_some_and(|l| l.is_null() || is_level(l))
    });
    if !valid {
        return Err("Invalid agent notification level request.".into());
    }
    Ok(json!({ "agentId": value["agentId"], "level": value["level"] }))
}

/// Port of `parseSetOwnServerNotificationLevelInput` (`packages/contracts/src/ipc-agent-notification-levels.ts:63`).
pub fn parse_set_own_server_notification_level_input(
    value: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let valid = record(&value).is_some_and(|o| {
        only_keys(o, &["level"]) && o.get("level").is_some_and(|l| l.is_null() || is_level(l))
    });
    if !valid {
        return Err("Invalid server notification level request.".into());
    }
    Ok(json!({ "level": value["level"] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_rules() {
        let ok = json!({ "server": null, "agents": [{ "agentId": "a", "level": "all" }] });
        assert_eq!(is_agent_notification_levels_snapshot(ok), Ok(true));
        let dup = json!({ "server": "all", "agents": [{ "agentId": "a", "level": "all" }, { "agentId": "a", "level": "nothing" }] });
        assert_eq!(is_agent_notification_levels_snapshot(dup), Ok(false));
        assert_eq!(
            is_agent_notification_levels_snapshot(json!({ "agents": [] })),
            Ok(false)
        );
        assert_eq!(is_server_notification_level(json!("needs-me")), Ok(true));
        assert_eq!(is_server_notification_level(json!("loud")), Ok(false));
    }

    #[test]
    fn parse_rules() {
        assert_eq!(
            parse_set_agent_notification_level_input(json!({ "level": null, "agentId": "z" })),
            Ok(json!({ "agentId": "z", "level": null }))
        );
        assert!(parse_set_agent_notification_level_input(json!({ "agentId": "z" })).is_err());
        assert!(parse_set_own_server_notification_level_input(json!({ "level": "x" })).is_err());
        assert_eq!(
            parse_set_own_server_notification_level_input(json!({ "level": "all" })),
            Ok(json!({ "level": "all" }))
        );
    }
}
