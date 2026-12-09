//! Sidebar pins, hidden agents, notification levels and the local server's
//! mute/level: ports of OpenBot's sidebar-pin-store.ts,
//! agent-notification-level-store.ts, AgentService.listHiddenAgents /
//! setAgentHidden and the local half of RemoteServerManager (servers:list,
//! set-muted, set-notification-level). OpenRust is one person on one
//! computer, so only OpenBot's "owner" member is kept.

use crate::ob::{Ob, iso};
use crate::store::now_ms;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::Mutex;

const PIN_LIMIT: usize = 1000;
const LEVEL_LIMIT: usize = 1000;
const LEVELS: [&str; 3] = ["all", "needs-me", "nothing"];
const PINS_KEY: &str = "sidebar-pins";
const LEVELS_KEY: &str = "agent-notification-levels";
const SERVER_KEY: &str = "server-notifications";

/// Serializes read-modify-write of these settings (OpenBot's write semaphores).
static WRITES: Mutex<()> = Mutex::new(());

fn load(ob: &Ob, key: &str) -> Value {
    ob.store
        .setting(key)
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

fn save(ob: &Ob, key: &str, v: &Value) {
    ob.store.set_setting(key, &v.to_string());
}

fn is_identifier(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 128)
}

// ---- sidebar pins ----------------------------------------------------------------

fn is_pin(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        o.keys().all(|k| k == "kind" || k == "id")
            && matches!(
                o.get("kind").and_then(Value::as_str),
                Some("agent" | "channel")
            )
            && o.get("id").is_some_and(is_identifier)
    })
}

fn pin_key(p: &Value) -> String {
    format!(
        "{}:{}",
        p["kind"].as_str().unwrap_or(""),
        p["id"].as_str().unwrap_or("")
    )
}

fn pin_list(v: &Value) -> Option<Vec<Value>> {
    let list = v.as_array()?;
    if list.len() > PIN_LIMIT || !list.iter().all(is_pin) {
        return None;
    }
    let keys: HashSet<String> = list.iter().map(pin_key).collect();
    (keys.len() == list.len()).then(|| {
        list.iter()
            .map(|p| json!({ "kind": p["kind"], "id": p["id"] }))
            .collect()
    })
}

/// `merged`: the new order first, then hidden agents' pins kept from before.
fn merged(current: &[Value], items: &[Value], hidden: &HashSet<String>) -> Vec<Value> {
    let kept = current
        .iter()
        .filter(|p| p["kind"] == "agent" && p["id"].as_str().is_some_and(|id| hidden.contains(id)));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in items.iter().chain(kept) {
        if seen.insert(pin_key(p)) {
            out.push(json!({ "kind": p["kind"], "id": p["id"] }));
        }
    }
    out.truncate(PIN_LIMIT);
    out
}

fn stored_pins(ob: &Ob) -> Option<(Vec<Value>, Vec<Value>, String)> {
    let v = load(ob, PINS_KEY);
    let owner = v.get("members")?.get("owner")?;
    let updated = owner["updatedAt"].as_str()?.to_string();
    let filter = |k: &str| -> Vec<Value> {
        owner[k]
            .as_array()
            .map(|a| a.iter().filter(|p| is_pin(p)).cloned().collect::<Vec<_>>())
            .unwrap_or_default()
    };
    let none = HashSet::new();
    Some((
        merged(&[], &filter("items"), &none),
        merged(&[], &filter("folderItems"), &none),
        updated,
    ))
}

fn hidden_ids(ob: &Ob) -> HashSet<String> {
    ob.store
        .agents()
        .into_iter()
        .filter(|a| hidden_at(a).is_some())
        .map(|a| a.id)
        .collect()
}

fn pins_snapshot(ob: &Ob) -> Value {
    let hidden = hidden_ids(ob);
    let visible = |pins: &[Value]| -> Vec<Value> {
        pins.iter()
            .filter(|p| {
                !(p["kind"] == "agent" && p["id"].as_str().is_some_and(|id| hidden.contains(id)))
            })
            .cloned()
            .collect()
    };
    match stored_pins(ob) {
        Some((items, folder, updated)) => {
            json!({ "items": visible(&items), "folderItems": visible(&folder), "updatedAt": updated })
        }
        None => json!({ "items": [], "folderItems": [], "updatedAt": null }),
    }
}

fn set_pins(ob: &Ob, p: &Value, seed: bool) -> Result<Value, String> {
    let invalid = || "Invalid pinned chats request.".to_string();
    let o = p.as_object().ok_or_else(invalid)?;
    if o.keys().any(|k| k != "items" && k != "folderItems") {
        return Err(invalid());
    }
    let items = pin_list(&p["items"]).ok_or_else(invalid)?;
    let folder = match p.get("folderItems") {
        None => None,
        Some(v) => Some(pin_list(v).ok_or_else(invalid)?),
    };
    let changed = {
        let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let current = stored_pins(ob);
        if seed && current.is_some() {
            false
        } else {
            // OpenBot passes no hidden set here, so earlier hidden pins are not kept.
            let none = HashSet::new();
            let (cur_items, cur_folder) = current
                .as_ref()
                .map(|(i, f, _)| (i.clone(), f.clone()))
                .unwrap_or_default();
            let next_items = merged(&cur_items, &items, &none);
            let next_folder = match &folder {
                Some(f) => merged(&cur_folder, f, &none),
                None => cur_folder.clone(),
            };
            let same = |a: &[Value], b: &[Value]| {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| pin_key(x) == pin_key(y))
            };
            if current.is_some() && same(&cur_items, &next_items) && same(&cur_folder, &next_folder)
            {
                false
            } else {
                let file = json!({ "version": 1, "members": { "owner": {
                    "items": next_items, "folderItems": next_folder, "updatedAt": iso(now_ms()),
                } } });
                save(ob, PINS_KEY, &file);
                true
            }
        }
    };
    let snapshot = pins_snapshot(ob);
    if changed {
        let mut event = snapshot.clone();
        event["type"] = json!("sidebar-pins-changed");
        ob.event(event);
    }
    Ok(snapshot)
}

// ---- hidden agents -----------------------------------------------------------------

fn hidden_at(a: &crate::store::Agent) -> Option<String> {
    serde_json::from_str::<Value>(&a.meta)
        .ok()?
        .get("hiddenAt")?
        .as_str()
        .map(str::to_string)
}

fn hidden_snapshot(ob: &Ob) -> Value {
    let mut agents: Vec<(String, String)> = ob
        .store
        .agents()
        .into_iter()
        .filter_map(|a| hidden_at(&a).map(|h| (h, a.id)))
        .collect();
    agents.sort();
    json!({ "agents": agents.into_iter().map(|(h, id)| json!({ "agentId": id, "hiddenAt": h })).collect::<Vec<_>>() })
}

fn set_hidden(ob: &Ob, p: &Value) -> Result<Value, String> {
    let input = crate::ported::hidden_agents::parse_set_agent_hidden_input(p.clone())?;
    let (id, hidden) = (
        input["agentId"].as_str().unwrap_or(""),
        input["hidden"] == true,
    );
    let mut agent = ob
        .store
        .agent(id)
        .ok_or_else(|| format!("Unknown agent: {id}"))?;
    if hidden_at(&agent).is_some() == hidden {
        return Ok(hidden_snapshot(ob));
    }
    let mut meta: Map<String, Value> = serde_json::from_str::<Value>(&agent.meta)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if hidden {
        meta.insert("hiddenAt".into(), json!(iso(now_ms())));
    } else {
        meta.remove("hiddenAt");
    }
    agent.meta = Value::Object(meta).to_string();
    ob.store.update_agent(&agent).map_err(|e| e.to_string())?;
    let snapshot = hidden_snapshot(ob);
    ob.event(json!({ "type": "hidden-agents-changed", "agents": snapshot["agents"] }));
    ob.event(json!({ "type": "agents-changed", "agents": ob.agents() }));
    Ok(snapshot)
}

// ---- notification levels -----------------------------------------------------------

fn is_level(v: &Value) -> bool {
    v.as_str().is_some_and(|s| LEVELS.contains(&s))
}

/// The owner's levels: `(server, [(agentId, level)])` in saved order.
fn stored_levels(ob: &Ob) -> (Value, Vec<(String, String)>) {
    let v = load(ob, LEVELS_KEY);
    let owner = &v["members"]["owner"];
    let server = if is_level(&owner["server"]) {
        owner["server"].clone()
    } else {
        Value::Null
    };
    let agents = owner["agents"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, l)| is_level(l))
                .map(|(id, l)| (id.clone(), l.as_str().unwrap_or("all").to_string()))
                .collect()
        })
        .unwrap_or_default();
    (server, agents)
}

fn save_levels(ob: &Ob, server: &Value, agents: &[(String, String)]) {
    let start = agents.len().saturating_sub(LEVEL_LIMIT);
    let map: Map<String, Value> = agents[start..]
        .iter()
        .map(|(id, l)| (id.clone(), json!(l)))
        .collect();
    let members = if server.is_null() && map.is_empty() {
        json!({})
    } else {
        json!({ "owner": { "server": server, "agents": map } })
    };
    save(ob, LEVELS_KEY, &json!({ "version": 2, "members": members }));
}

pub fn levels_snapshot(ob: &Ob) -> Value {
    let (server, agents) = stored_levels(ob);
    json!({
        "server": server,
        "agents": agents.into_iter().map(|(id, l)| json!({ "agentId": id, "level": l })).collect::<Vec<_>>(),
    })
}

fn levels_changed(ob: &Ob) -> Value {
    let snapshot = levels_snapshot(ob);
    let mut event = snapshot.clone();
    event["type"] = json!("agent-notification-levels-changed");
    ob.event(event);
    ob.emit_channel("servers:event", servers(ob));
    snapshot
}

/// AgentNotificationLevels.replace: the levels saved notification rules give.
pub fn replace_levels(ob: &Ob, server: &str, agents: &[(String, String)]) {
    {
        let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
        save_levels(ob, &json!(server), agents);
    }
    levels_changed(ob);
}

fn set_agent_level(ob: &Ob, p: &Value) -> Result<Value, String> {
    let p =
        &crate::ported::notification_levels::parse_set_agent_notification_level_input(p.clone())?;
    let id = p["agentId"].as_str().unwrap_or("");
    {
        let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let (server, mut agents) = stored_levels(ob);
        agents.retain(|(a, _)| a != id);
        if let Some(level) = p["level"].as_str() {
            agents.push((id.to_string(), level.to_string()));
        }
        save_levels(ob, &server, &agents);
    }
    let snapshot = levels_changed(ob);
    crate::notification_rules::apply_legacy(ob, "agent", id, p["level"].as_str());
    Ok(snapshot)
}

// ---- the local server ----------------------------------------------------------------

fn server_state(ob: &Ob) -> Value {
    let v = load(ob, SERVER_KEY);
    if v.is_object() { v } else { json!({}) }
}

/// RemoteServerStore.muteState for "local".
pub(crate) fn mute_state(ob: &Ob) -> (bool, Value) {
    let s = server_state(ob);
    if s["muted"] == true {
        return (true, Value::Null);
    }
    match s["mutedUntil"].as_i64() {
        Some(until) if until > now_ms() => (true, json!(until)),
        _ => (false, Value::Null),
    }
}

pub(crate) fn servers_with_status(ob: &Ob, status: &Value) -> Value {
    let (muted, until) = mute_state(ob);
    let (level, _) = stored_levels(ob);
    let level = if level.is_null() {
        server_state(ob)["level"]
            .as_str()
            .filter(|l| LEVELS.contains(l))
            .unwrap_or("all")
            .to_string()
    } else {
        level.as_str().unwrap_or("all").to_string()
    };
    json!([{
        "id": crate::ob::LOCAL_SERVER, "notificationsMuted": muted, "notificationsMutedUntil": until,
        "notificationLevel": level, "name": status["serverName"].as_str().unwrap_or("Local"),
        "kind": "local", "state": if status["phase"] == "error" { "error" } else { "online" },
        "appearance": status["appearance"], "apiUrl": status["apiUrl"],
        "remoteDesktopAvailable": status["remoteDesktopReady"], "logoUrl": status["logoUrl"],
        "role": if status["configured"] == true { Some("owner") } else { None },
        "active": true, "compatibility": null, "issue": null,
    }])
}

/// `servers:list`: OpenBot always lists this computer as the "local" server
/// (remote-server-summaries.ts).
pub fn servers(ob: &Ob) -> Value {
    servers_with_status(ob, &crate::host_identity::status(&ob.store))
}

fn server_id(value: &Value) -> Result<&str, String> {
    let id = value.as_str().ok_or("serverId is required.")?;
    let trimmed = crate::js::trim(id);
    if trimmed.is_empty() {
        return Err("serverId is required.".into());
    }
    if crate::js::len(id) > 128 {
        return Err("serverId is too long.".into());
    }
    Ok(id)
}

fn require_local(value: &Value) -> Result<(), String> {
    if server_id(value)? != crate::ob::LOCAL_SERVER {
        return Err("Server not found.".into());
    }
    Ok(())
}

fn reorder_servers(value: &Value) -> Result<(), String> {
    let ids = value["serverIds"]
        .as_array()
        .ok_or("Invalid server order.")?;
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(server_id(id)?) {
            return Err("Duplicate server ids.".into());
        }
    }
    // The upstream order contains only remote servers, not the fixed local row.
    if !ids.is_empty() {
        return Err("The server order is incomplete.".into());
    }
    Ok(())
}

fn local_server(p: &Value) -> Result<(), String> {
    match p["serverId"].as_str() {
        Some("local") => Ok(()),
        _ => Err("Server not found.".into()),
    }
}

fn set_muted(ob: &Ob, p: &Value) -> Result<Value, String> {
    local_server(p)?;
    let muted = p["muted"].as_bool().ok_or("Invalid server mute request.")?;
    let until = p["durationMs"]
        .as_i64()
        .filter(|d| *d > 0)
        .map(|d| now_ms() + d);
    {
        let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = server_state(ob);
        s["muted"] = json!(muted && until.is_none());
        match until.filter(|_| muted) {
            Some(u) => s["mutedUntil"] = json!(u),
            None => {
                if let Some(o) = s.as_object_mut() {
                    o.remove("mutedUntil");
                }
            }
        }
        save(ob, SERVER_KEY, &s);
    }
    let list = servers(ob);
    ob.emit_channel("servers:event", list.clone());
    Ok(list)
}

fn set_server_level(ob: &Ob, p: &Value) -> Result<Value, String> {
    local_server(p)?;
    if !crate::ported::notification_levels::is_server_notification_level(p["level"].clone())? {
        return Err("Invalid server notification level request.".into());
    }
    {
        let _w = WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = server_state(ob);
        if p["level"] == "all" {
            if let Some(o) = s.as_object_mut() {
                o.remove("level");
            }
        } else {
            s["level"] = p["level"].clone();
        }
        save(ob, SERVER_KEY, &s);
        let (_, agents) = stored_levels(ob);
        save_levels(ob, &p["level"], &agents);
    }
    levels_changed(ob);
    crate::notification_rules::apply_legacy(ob, "server", "server", p["level"].as_str());
    Ok(servers(ob))
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:sidebar-pins:get" => Ok(pins_snapshot(ob)),
        "agent:sidebar-pins:set" => set_pins(ob, p, false),
        "agent:sidebar-pins:seed" => set_pins(ob, p, true),
        "agent:hidden:list" => Ok(hidden_snapshot(ob)),
        "agent:hidden:set" => set_hidden(ob, p),
        "agent:notification-levels:list" => Ok(levels_snapshot(ob)),
        "agent:notification-levels:set" => set_agent_level(ob, p),
        "servers:list" => Ok(servers(ob)),
        // coverage-partial: servers:select — apenas o servidor local, sem troca de conexão remota.
        "servers:select" => require_local(p).map(|()| {
            let list = servers(ob);
            ob.emit_channel("servers:event", list.clone());
            list
        }),
        // coverage-partial: servers:reorder — valida a ordem vazia de servidores remotos no modo local.
        "servers:reorder" => reorder_servers(p).map(|()| servers(ob)),
        // coverage-partial: servers:get-presence — presença disponível apenas para o host local.
        "servers:get-presence" => Ok(crate::host_identity::presence(&ob.store)),
        // coverage-partial: servers:get-presence-for — leitura do host local, sem consulta de sessões remotas.
        "servers:get-presence-for" => {
            require_local(p).map(|()| crate::host_identity::presence(&ob.store))
        }
        "servers:set-muted" => set_muted(ob, p),
        "servers:set-notification-level" => set_server_level(ob, p),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_fixed_local_server_is_selectable() {
        assert!(require_local(&json!("local")).is_ok());
        assert!(require_local(&json!(" local ")).is_err());
        assert!(require_local(&json!("remote-server")).is_err());
        assert!(require_local(&json!({"serverId": "local"})).is_err());
        assert!(reorder_servers(&json!({"serverIds": []})).is_ok());
        assert!(reorder_servers(&json!({"serverIds": ["local"]})).is_err());
        assert_eq!(
            reorder_servers(&json!({"serverIds": ["a", "a"]})).unwrap_err(),
            "Duplicate server ids."
        );
    }

    #[test]
    fn merged_keeps_order_and_hidden_pins() {
        let a = json!({ "kind": "agent", "id": "a" });
        let b = json!({ "kind": "channel", "id": "b" });
        let h = json!({ "kind": "agent", "id": "h" });
        let hidden: HashSet<String> = ["h".to_string()].into();
        let out = merged(
            &[h.clone(), a.clone()],
            &[b.clone(), a.clone(), b.clone()],
            &hidden,
        );
        assert_eq!(out, vec![b, a, h]);
        assert!(
            pin_list(&json!([{ "kind": "agent", "id": "x" }, { "kind": "agent", "id": "x" }]))
                .is_none()
        );
        assert!(pin_list(&json!([{ "kind": "folder", "id": "x" }])).is_none());
    }
}
