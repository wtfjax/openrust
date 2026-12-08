//! Notification rules of the local server (notification-rules-store.ts,
//! team-client/notification-rules.ts and contracts/ipc-notification-rules.ts):
//! `agent:notification-rules:get`, `set-defaults`, `set-exception` and
//! `remove-exception`. The rules are the owner's, kept beside the older per-agent
//! notification levels: saving rules rewrites those levels, and a level set the old
//! way updates saved rules.

use crate::ob::Ob;
use serde_json::{Map, Value, json};
use std::sync::Mutex;

const KEY: &str = "notification-rules";
const OWNER: &str = "owner";
const KINDS: [&str; 9] = [
    "input", "approval", "sign-in", "browser", "reply", "failed", "workflow", "channel", "thread",
];
const NEEDS_ME: [&str; 4] = ["input", "approval", "sign-in", "browser"];
const UPDATE_KINDS: [&str; 5] = ["reply", "failed", "workflow", "channel", "thread"];
const LEVELS: [&str; 5] = ["default", "all", "needs-me", "nothing", "custom"];
const SCOPES: [&str; 3] = ["server", "agent", "channel"];
const SERVER_ID: &str = "server";
const AWAY_SECONDS: [i64; 5] = [30, 60, 120, 300, 600];
const EXCEPTION_LIMIT: usize = 1000;
const IDENTIFIER_LIMIT: usize = 128;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

static WRITES: Mutex<()> = Mutex::new(());

fn safe_integer(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= MAX_SAFE).then_some(n as i64)
}

fn is_identifier(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= IDENTIFIER_LIMIT)
}

/// knownNotificationKinds: the known kinds the list names, in their own order.
fn known_kinds(v: &Value) -> Option<Vec<Value>> {
    let list = v.as_array().filter(|l| l.len() <= 64)?;
    Some(
        KINDS
            .iter()
            .filter(|k| list.iter().any(|x| x == *k))
            .map(|k| json!(k))
            .collect(),
    )
}

fn decode_devices(v: &Value) -> Option<Value> {
    let (computer, phone) = (v.get("computer")?.as_bool()?, v.get("phone")?.as_bool()?);
    v.is_object()
        .then(|| json!({"computer": computer, "phone": phone}))
}

/// decodeMute: `Some(Null)` for no mute, `None` when invalid.
fn decode_mute(v: Option<&Value>) -> Option<Value> {
    match v? {
        Value::Null => Some(Value::Null),
        Value::Object(o) => match o.get("until") {
            Some(Value::Null) => Some(json!({"until": null})),
            Some(u) => safe_integer(u)
                .filter(|n| *n > 0)
                .map(|n| json!({"until": n})),
            None => None,
        },
        _ => None,
    }
}

fn scope_id_valid(scope: &str, id: &Value) -> bool {
    if scope == SERVER_ID {
        id == SERVER_ID
    } else {
        is_identifier(id)
    }
}

/// decodeNotificationException.
fn decode_exception(v: &Value) -> Option<Value> {
    let o = v.as_object()?;
    let scope = o.get("scope")?.as_str().filter(|s| SCOPES.contains(s))?;
    let level = o.get("level")?.as_str().filter(|l| LEVELS.contains(l))?;
    let id = o.get("id")?;
    if !scope_id_valid(scope, id) {
        return None;
    }
    let kinds = known_kinds(o.get("kinds")?)?;
    let devices = decode_devices(o.get("devices")?)?;
    let mute = decode_mute(o.get("mute"))?;
    Some(
        json!({"scope": scope, "id": id, "level": level, "kinds": kinds, "devices": devices, "mute": mute}),
    )
}

/// decodeNotificationDefaults.
fn decode_defaults(v: &Value) -> Option<Value> {
    let o = v.as_object()?;
    let kinds = known_kinds(o.get("kinds")?)?;
    let phone_only = o.get("phoneOnlyWhenAway")?.as_bool()?;
    let away = o
        .get("awayAfterSeconds")
        .and_then(safe_integer)
        .filter(|s| AWAY_SECONDS.contains(s))?;
    let updated = o
        .get("updatedAt")
        .and_then(safe_integer)
        .filter(|n| *n >= 0)?;
    Some(
        json!({"kinds": kinds, "phoneOnlyWhenAway": phone_only, "awayAfterSeconds": away, "updatedAt": updated}),
    )
}

fn scope_key(e: &Value) -> String {
    format!(
        "{}:{}",
        e["scope"].as_str().unwrap_or_default(),
        e["id"].as_str().unwrap_or_default()
    )
}

fn default_defaults() -> Value {
    json!({"kinds": KINDS, "phoneOnlyWhenAway": true, "awayAfterSeconds": 30, "updatedAt": 0})
}

fn exception(scope: &str, id: &str, level: &str) -> Value {
    json!({"scope": scope, "id": id, "level": level, "kinds": [], "devices": {"computer": true, "phone": true}, "mute": null})
}

/// limitExceptions: the oldest exceptions that are not the server's go first.
fn limit_exceptions(mut kept: Vec<Value>) -> Vec<Value> {
    while kept.len() > EXCEPTION_LIMIT {
        let oldest = kept
            .iter()
            .position(|e| e["scope"] != SERVER_ID)
            .unwrap_or(0);
        kept.remove(oldest);
    }
    kept
}

/// The owner's saved rules (decodeSaved), if any.
fn saved(ob: &Ob) -> Option<(Value, Vec<Value>)> {
    let file: Value = ob
        .store
        .setting(KEY)
        .and_then(|s| serde_json::from_str(&s).ok())?;
    if file["version"] != 1 {
        return None;
    }
    let member = file["members"].get(OWNER)?;
    let defaults = decode_defaults(&member["defaults"])?;
    let mut exceptions: Vec<Value> = Vec::new();
    for e in member["exceptions"]
        .as_array()?
        .iter()
        .filter_map(decode_exception)
    {
        let key = scope_key(&e);
        exceptions.retain(|x| scope_key(x) != key);
        exceptions.push(e);
    }
    Some((defaults, limit_exceptions(exceptions)))
}

/// NotificationRulesStore.rules: the saved rules, or the ones the older levels give.
pub fn rules(ob: &Ob) -> Value {
    if let Some((defaults, exceptions)) = saved(ob) {
        return json!({"saved": true, "defaults": defaults, "exceptions": exceptions});
    }
    // notificationRulesFromLegacy
    let levels = crate::sidebar::levels_snapshot(ob);
    let mut exceptions = Vec::new();
    if let Some(server) = levels["server"].as_str().filter(|l| *l != "all") {
        exceptions.push(exception("server", SERVER_ID, server));
    }
    for entry in levels["agents"].as_array().into_iter().flatten() {
        exceptions.push(exception(
            "agent",
            entry["agentId"].as_str().unwrap_or_default(),
            entry["level"].as_str().unwrap_or("all"),
        ));
    }
    json!({"saved": false, "defaults": default_defaults(), "exceptions": exceptions})
}

/// Resolve a desktop delivery with the same exception order as notificationRulesAllow.
pub(crate) fn allows_computer(
    rules: &Value,
    kind: &str,
    agent: Option<&str>,
    channel: Option<&str>,
    hidden_agent: bool,
    now: i64,
) -> bool {
    let exceptions = &rules["exceptions"];
    let find = |scope: &str, id: &str| {
        exceptions
            .as_array()?
            .iter()
            .find(|entry| entry["scope"] == scope && entry["id"] == id)
    };
    let own = agent.and_then(|id| find("agent", id));
    let chain = [
        channel.and_then(|id| find("channel", id)),
        own,
        find("server", SERVER_ID),
    ];
    let mute_exempt = matches!(kind, "input" | "approval");
    if chain.iter().flatten().any(|entry| {
        entry["devices"]["computer"] != true
            || !mute_exempt
                && entry["mute"].as_object().is_some_and(|mute| {
                    mute.get("until").is_some_and(|time| {
                        time.is_null() || time.as_i64().is_some_and(|end| end > now)
                    })
                })
    }) {
        return false;
    }
    if hidden_agent
        && !NEEDS_ME.contains(&kind)
        && own.is_none_or(|entry| entry["level"] == "default")
    {
        return false;
    }
    let includes = |kinds: &Value| {
        kinds
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|name| name == kind))
    };
    chain
        .into_iter()
        .flatten()
        .find_map(|entry| match entry["level"].as_str()? {
            "default" => None,
            "custom" => Some(includes(&entry["kinds"])),
            level => Some(kinds_for_level(level).contains(&kind)),
        })
        .unwrap_or_else(|| includes(&rules["defaults"]["kinds"]))
}

fn kinds_for_level(level: &str) -> Vec<&'static str> {
    match level {
        "all" => KINDS.to_vec(),
        "needs-me" => NEEDS_ME.to_vec(),
        _ => vec![],
    }
}

fn level_for_kinds(kinds: &[&str]) -> &'static str {
    if kinds.iter().any(|k| UPDATE_KINDS.contains(k)) {
        "all"
    } else if kinds.iter().any(|k| NEEDS_ME.contains(k)) {
        "needs-me"
    } else {
        "nothing"
    }
}

fn strings(v: &Value) -> Vec<&str> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// exceptionKinds: `None` for an exception that follows the defaults.
fn exception_kinds(e: &Value) -> Option<Vec<&str>> {
    match e["level"].as_str().unwrap_or("default") {
        "default" => None,
        "custom" => Some(strings(&e["kinds"])),
        level => Some(kinds_for_level(level)),
    }
}

/// legacyLevelsFromNotificationRules: `(server level, [(agentId, level)])`.
fn legacy_levels(rules: &Value) -> (String, Vec<(String, String)>) {
    let exceptions = rules["exceptions"].as_array().cloned().unwrap_or_default();
    let server = exceptions
        .iter()
        .find(|e| e["scope"] == "server" && e["id"] == SERVER_ID)
        .and_then(|e| exception_kinds(e).map(|k| level_for_kinds(&k)))
        .unwrap_or_else(|| level_for_kinds(&strings(&rules["defaults"]["kinds"])));
    let agents = exceptions
        .iter()
        .filter(|e| e["scope"] == "agent")
        .filter_map(|e| {
            Some((
                e["id"].as_str()?.to_string(),
                level_for_kinds(&exception_kinds(e)?).to_string(),
            ))
        })
        .collect();
    (server.to_string(), agents)
}

/// NotificationRules.#change: saves the next rules, rewrites the older levels and
/// tells the renderer.
fn change(ob: &Ob, update: impl FnOnce(&Value) -> Option<Value>) -> Value {
    let written = {
        let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
        match update(&rules(ob)) {
            None => false,
            Some(next) => {
                let exceptions =
                    limit_exceptions(next["exceptions"].as_array().cloned().unwrap_or_default());
                let file = json!({"version": 1, "members": {OWNER: {"defaults": next["defaults"], "exceptions": exceptions}}});
                ob.store.set_setting(KEY, &file.to_string());
                true
            }
        }
    };
    let current = rules(ob);
    if written {
        let (server, agents) = legacy_levels(&current);
        crate::sidebar::replace_levels(ob, &server, &agents);
        ob.event(json!({"type": "notification-rules-changed", "rules": current}));
    }
    current
}

fn put_exception(current: &Value, e: Value) -> Value {
    let key = scope_key(&e);
    let mut exceptions: Vec<Value> = current["exceptions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|x| scope_key(x) != key)
        .cloned()
        .collect();
    exceptions.push(e);
    json!({"saved": true, "defaults": current["defaults"], "exceptions": exceptions})
}

/// applyLegacyNotificationLevel: a level set the old way, for saved rules only.
pub fn apply_legacy(ob: &Ob, scope: &str, id: &str, level: Option<&str>) {
    if saved(ob).is_none() {
        return;
    }
    change(ob, |current| {
        let found = current["exceptions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| e["scope"] == scope && e["id"] == id)
            .cloned();
        let mut updated = found.unwrap_or_else(|| exception(scope, id, "default"));
        updated["level"] = json!(level.unwrap_or("default"));
        updated["kinds"] = json!([]);
        let plain = updated["level"] == "default"
            && updated["mute"].is_null()
            && updated["devices"]["computer"] == true
            && updated["devices"]["phone"] == true;
        let mut next = put_exception(current, updated);
        if plain {
            let key = format!("{scope}:{id}");
            if let Some(list) = next["exceptions"].as_array_mut() {
                list.retain(|e| scope_key(e) != key);
            }
        }
        Some(next)
    });
}

fn single_key<'a>(p: &'a Value, key: &str) -> Option<&'a Value> {
    p.as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get(key))
}

fn set_defaults(ob: &Ob, p: &Value) -> Result<Value, String> {
    let defaults = single_key(p, "defaults")
        .and_then(decode_defaults)
        .ok_or("Invalid notification defaults request.")?;
    Ok(change(ob, |current| {
        let older = current["saved"] == true
            && defaults["updatedAt"].as_i64().unwrap_or(0)
                < current["defaults"]["updatedAt"].as_i64().unwrap_or(0);
        (!older).then(
            || json!({"saved": true, "defaults": defaults, "exceptions": current["exceptions"]}),
        )
    }))
}

/// requireLocalNotificationTarget: an agent or channel of this computer.
fn require_target(ob: &Ob, scope: &str, id: &str) -> Result<(), String> {
    match scope {
        "agent" if ob.store.agent(id).is_none() => Err("Agent not found.".into()),
        // OpenRust has no shared channels yet.
        "channel" => Err("Channel not found.".into()),
        _ => Ok(()),
    }
}

fn set_exception(ob: &Ob, p: &Value) -> Result<Value, String> {
    let e = single_key(p, "exception")
        .and_then(decode_exception)
        .ok_or("Invalid notification exception request.")?;
    require_target(
        ob,
        e["scope"].as_str().unwrap_or_default(),
        e["id"].as_str().unwrap_or_default(),
    )?;
    Ok(change(ob, |current| Some(put_exception(current, e))))
}

fn remove_exception(ob: &Ob, p: &Value) -> Result<Value, String> {
    const INVALID: &str = "Invalid notification exception request.";
    let o: &Map<String, Value> = p.as_object().ok_or(INVALID)?;
    if o.keys().any(|k| k != "scope" && k != "id") {
        return Err(INVALID.into());
    }
    let scope = o
        .get("scope")
        .and_then(Value::as_str)
        .filter(|s| SCOPES.contains(s))
        .ok_or(INVALID)?;
    let id = o
        .get("id")
        .filter(|id| scope_id_valid(scope, id))
        .and_then(Value::as_str)
        .ok_or(INVALID)?;
    Ok(change(ob, |current| {
        let exceptions: Vec<Value> = current["exceptions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["scope"] != scope || e["id"] != id)
            .cloned()
            .collect();
        Some(json!({"saved": true, "defaults": current["defaults"], "exceptions": exceptions}))
    }))
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:notification-rules:get" => Ok(rules(ob)),
        "agent:notification-rules:set-defaults" => set_defaults(ob, p),
        "agent:notification-rules:set-exception" => set_exception(ob, p),
        "agent:notification-rules:remove-exception" => remove_exception(ob, p),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoding() {
        let e = json!({"scope": "agent", "id": "a1", "level": "custom", "kinds": ["reply", "x", "input", "reply"],
            "devices": {"computer": true, "phone": false}, "mute": {"until": null}});
        let d = decode_exception(&e).unwrap_or_default();
        assert_eq!(d["kinds"], json!(["input", "reply"]));
        assert_eq!(d["mute"], json!({"until": null}));
        assert!(decode_exception(&json!({"scope": "server", "id": "x", "level": "all", "kinds": [], "devices": {"computer": true, "phone": true}, "mute": null})).is_none());
        assert!(decode_exception(&json!({"scope": "agent", "id": "a", "level": "all", "kinds": [], "devices": {"computer": true, "phone": true}})).is_none());
        assert!(decode_exception(&json!({"scope": "agent", "id": "a", "level": "all", "kinds": [], "devices": {"computer": true, "phone": true}, "mute": {"until": 0}})).is_none());
        assert!(decode_defaults(&json!({"kinds": [], "phoneOnlyWhenAway": true, "awayAfterSeconds": 45, "updatedAt": 1})).is_none());
        assert!(decode_defaults(&json!({"kinds": [], "phoneOnlyWhenAway": true, "awayAfterSeconds": 60, "updatedAt": 1.0})).is_some());
    }

    #[test]
    fn legacy() {
        let rules = json!({"defaults": {"kinds": ["input"]}, "exceptions": [
            {"scope": "agent", "id": "a1", "level": "custom", "kinds": ["failed"]},
            {"scope": "agent", "id": "a2", "level": "default", "kinds": []},
            {"scope": "agent", "id": "a3", "level": "nothing", "kinds": []}]});
        let (server, agents) = legacy_levels(&rules);
        assert_eq!(server, "needs-me");
        assert_eq!(
            agents,
            vec![
                ("a1".to_string(), "all".to_string()),
                ("a3".to_string(), "nothing".to_string())
            ]
        );
        let many: Vec<Value> = (0..EXCEPTION_LIMIT + 2)
            .map(|i| exception("agent", &format!("a{i}"), "all"))
            .collect();
        let mut with_server = vec![exception("server", SERVER_ID, "nothing")];
        with_server.extend(many);
        let kept = limit_exceptions(with_server);
        assert_eq!(kept.len(), EXCEPTION_LIMIT);
        assert_eq!(kept[0]["scope"], "server");
        assert_eq!(kept[1]["id"], "a3");
    }
}
