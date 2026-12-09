//! Local link and settings for Telegram chat records.

mod link;

use super::{CONNECTORS_UNSUPPORTED, INVALID, identifier};
use crate::store::Store;
use rusqlite::params;
use serde_json::{Value, json};

const CHAT_LIMIT: usize = 64;
const NOT_CONNECTED: &str = "This Telegram chat is not connected.";

// coverage-partial: messaging:get-telegram-overview — consulta apenas os chats registrados no banco local, sem estado do transporte.
// coverage-partial: messaging:connect-telegram-chat — cadastra por um conector de loopback, sem abrir o Telegram ou vincular pelo relay.
// coverage-partial: messaging:host-connect — aceita apenas Telegram no servidor local, por um conector de loopback.
// coverage-partial: messaging:disconnect-telegram-chat — desativa e oculta o chat local, sem desvincular pelo relay.
// coverage-partial: messaging:reconnect-telegram-chat — reativa a configuração local, sem abrir o transporte ou renovar o vínculo.
// coverage-partial: messaging:set-telegram-enabled — persiste a pausa ou a reativação local, sem controlar um transporte.
pub(super) fn handle(store: &Store, channel: &str, arg: &Value) -> Option<Result<Value, String>> {
    handle_with_link(store, channel, arg, link::request)
}

fn handle_with_link(
    store: &Store,
    channel: &str,
    arg: &Value,
    request: impl FnOnce(link::Place) -> Result<link::Chat, &'static str>,
) -> Option<Result<Value, String>> {
    enum Action {
        Overview,
        Connect,
        Disconnect,
        SetEnabled,
        Reconnect,
    }

    let scoped = channel.starts_with("messaging:host-");
    let payload = if scoped { &arg["payload"] } else { arg };
    if scoped && payload["platform"] != "telegram" {
        return None;
    }
    let action = match channel {
        "messaging:get-telegram-overview" | "messaging:host-overview" => Action::Overview,
        "messaging:connect-telegram-chat" | "messaging:host-connect" => Action::Connect,
        "messaging:disconnect-telegram-chat" | "messaging:host-disconnect" => Action::Disconnect,
        "messaging:set-telegram-enabled" | "messaging:host-set-enabled" => Action::SetEnabled,
        "messaging:reconnect-telegram-chat" | "messaging:host-reconnect" => Action::Reconnect,
        _ => return None,
    };

    Some((|| {
        if scoped && identifier(&arg["serverId"], "serverId")? != crate::ob::LOCAL_SERVER {
            return Err(CONNECTORS_UNSUPPORTED.into());
        }
        if matches!(action, Action::Overview) {
            return overview(store).map_err(database_error);
        }
        if !payload.is_object() {
            return Err(INVALID.into());
        }
        if matches!(action, Action::Connect) {
            let place = link::Place::parse(payload.get("place"), scoped)?;
            link::connect(store, place, request)?;
            return Ok(Value::Null);
        }
        let workspace = identifier(&payload["workspaceId"], "Workspace id")?;
        let changed = match action {
            Action::Disconnect => store.db().execute(
                "UPDATE messaging_telegram_chats SET enabled = 0, disconnected = 1
                 WHERE workspace_id = ?1",
                [workspace],
            ),
            Action::Reconnect => set_enabled(store, workspace, true),
            Action::SetEnabled => {
                let enabled = payload["enabled"].as_bool().ok_or(INVALID)?;
                set_enabled(store, workspace, enabled)
            }
            Action::Overview | Action::Connect => unreachable!(),
        }
        .map_err(database_error)?;
        if changed == 0 {
            return Err(NOT_CONNECTED.into());
        }
        Ok(Value::Null)
    })())
}

fn overview(store: &Store) -> rusqlite::Result<Value> {
    let db = store.db();
    let mut stmt = db.prepare(
        "SELECT workspace_id, name, bot_user_id, enabled FROM messaging_telegram_chats
         WHERE disconnected = 0 ORDER BY created_at, workspace_id LIMIT ?1",
    )?;
    let connections = stmt
        .query_map([CHAT_LIMIT as i64], |row| {
            let enabled: bool = row.get(3)?;
            Ok(json!({
                "workspaceId": row.get::<_, String>(0)?,
                "platform": "telegram",
                "enabled": enabled,
                "state": if enabled { "relay_unavailable" } else { "paused" },
                "workspaceName": row.get::<_, String>(1)?,
                "botUserId": row.get::<_, Option<String>>(2)?,
                "missingScopes": [],
                "retryAt": null,
                "credentials": "missing",
                "orchestratorAgentId": null,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({ "connections": connections }))
}

fn set_enabled(store: &Store, workspace: &str, enabled: bool) -> rusqlite::Result<usize> {
    store.db().execute(
        "UPDATE messaging_telegram_chats SET enabled = ?2
         WHERE workspace_id = ?1 AND disconnected = 0",
        params![workspace, enabled],
    )
}

fn database_error(error: rusqlite::Error) -> String {
    format!("Could not access local Telegram settings: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const GROUP: &str = "-100123";

    fn dispatch(store: &Store, channel: &str, arg: Value) -> Result<Value, String> {
        super::super::handle(store, channel, &arg).unwrap()
    }

    fn host(server: &str, payload: Value) -> Value {
        json!({ "serverId": server, "payload": payload })
    }

    fn register_chat(store: &Store, id: &str, name: &str, created_at: i64) {
        store
            .db()
            .execute(
                "INSERT INTO messaging_telegram_chats (workspace_id, name, bot_user_id, created_at)
                 VALUES (?1, ?2, '42', ?3)",
                params![id, name, created_at],
            )
            .unwrap();
    }

    #[test]
    fn local_overview_tracks_pause_resume_and_disconnect() {
        let store = Store::memory();
        let overview = || dispatch(&store, "messaging:get-telegram-overview", Value::Null).unwrap();
        assert_eq!(overview(), json!({ "connections": [] }));
        register_chat(&store, GROUP, "Test group", 0);
        register_chat(&store, "123", "Test direct chat", 1);
        let initial = json!({
            "workspaceId": GROUP, "platform": "telegram", "enabled": true,
            "state": "relay_unavailable", "workspaceName": "Test group", "botUserId": "42",
            "missingScopes": [], "retryAt": null, "credentials": "missing", "orchestratorAgentId": null,
        });
        assert_eq!(overview()["connections"][0], initial);

        let local = crate::ob::LOCAL_SERVER;
        let telegram = |enabled| {
            host(
                local,
                json!({ "platform": "telegram", "workspaceId": GROUP, "enabled": enabled }),
            )
        };
        assert_eq!(
            dispatch(&store, "messaging:host-set-enabled", telegram(false)),
            Ok(Value::Null)
        );
        let paused = dispatch(&store, "messaging:host-overview", telegram(false)).unwrap();
        assert_eq!(paused["connections"][0]["state"], "paused");
        assert_eq!(paused["connections"][0]["enabled"], false);
        assert_eq!(paused["connections"][1]["enabled"], true);
        assert_eq!(
            dispatch(&store, "messaging:host-set-enabled", telegram(true)),
            Ok(Value::Null)
        );
        assert_eq!(overview()["connections"][0], initial);
        assert_eq!(
            dispatch(
                &store,
                "messaging:set-telegram-enabled",
                json!({ "workspaceId": GROUP, "enabled": false }),
            ),
            Ok(Value::Null)
        );
        assert_eq!(
            dispatch(
                &store,
                "messaging:reconnect-telegram-chat",
                json!({ "workspaceId": GROUP })
            ),
            Ok(Value::Null)
        );
        assert_eq!(overview()["connections"][0], initial);

        let chat = json!({ "workspaceId": GROUP });
        assert_eq!(
            dispatch(&store, "messaging:host-disconnect", telegram(false)),
            Ok(Value::Null)
        );
        assert_eq!(
            dispatch(&store, "messaging:disconnect-telegram-chat", chat.clone()),
            Ok(Value::Null)
        );
        assert_eq!(overview()["connections"].as_array().unwrap().len(), 1);
        assert_eq!(overview()["connections"][0]["workspaceId"], "123");
        assert_eq!(
            dispatch(&store, "messaging:host-reconnect", telegram(true)),
            Err(NOT_CONNECTED.into())
        );
        assert_eq!(
            dispatch(
                &store,
                "messaging:set-telegram-enabled",
                json!({ "workspaceId": GROUP, "enabled": true })
            ),
            Err(NOT_CONNECTED.into())
        );
    }

    #[test]
    fn remote_and_invalid_requests_leave_local_state_intact() {
        let store = Store::memory();
        register_chat(&store, GROUP, "Test group", 0);
        let payload = json!({ "platform": "telegram", "workspaceId": GROUP, "enabled": false });
        for channel in [
            "messaging:host-overview",
            "messaging:host-set-enabled",
            "messaging:host-disconnect",
            "messaging:host-reconnect",
        ] {
            assert_eq!(
                dispatch(&store, channel, host("different-host", payload.clone())),
                Err(CONNECTORS_UNSUPPORTED.into())
            );
        }
        assert!(
            dispatch(
                &store,
                "messaging:host-disconnect",
                json!({ "payload": payload })
            )
            .is_err()
        );
        assert!(
            dispatch(
                &store,
                "messaging:set-telegram-enabled",
                json!({ "workspaceId": GROUP, "enabled": "false" })
            )
            .is_err()
        );
        assert_eq!(
            dispatch(
                &store,
                "messaging:disconnect-telegram-chat",
                json!({ "workspaceId": "unknown" })
            ),
            Err(NOT_CONNECTED.into())
        );
        let local = crate::ob::LOCAL_SERVER;
        assert_eq!(
            dispatch(
                &store,
                "messaging:host-overview",
                host(local, json!({ "platform": "discord" }))
            ),
            Ok(json!({ "connections": [] }))
        );
        let overview = dispatch(&store, "messaging:get-telegram-overview", Value::Null).unwrap();
        assert_eq!(overview["connections"][0]["enabled"], true);
    }

    #[test]
    fn overview_is_ordered_and_bounded_by_the_contract() {
        let store = Store::memory();
        for index in (0..=CHAT_LIMIT).rev() {
            register_chat(&store, &format!("{index:02}"), "Test chat", 0);
        }
        let overview = dispatch(&store, "messaging:get-telegram-overview", Value::Null).unwrap();
        let connections = overview["connections"].as_array().unwrap();
        assert_eq!(connections.len(), CHAT_LIMIT);
        assert_eq!(connections[0]["workspaceId"], "00");
        assert_eq!(connections[CHAT_LIMIT - 1]["workspaceId"], "63");
    }
}
