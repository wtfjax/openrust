//! Discord connections and access settings for locally configured bots.

mod gateway;
mod inbound;
mod places;
mod post;
mod replies;
pub(crate) mod results;
pub(crate) mod telegram;

pub(crate) use inbound::Mention;
pub(crate) use replies::{DISCORD_KIND, receive, stopped, turn_ended};
pub(crate) use telegram::KIND as TELEGRAM_KIND;
pub(crate) use telegram::relay::Linker as TelegramRelay;
pub(crate) use telegram::turn_ended as telegram_turn_ended;

use crate::store::{Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{BufRead, Read};
use std::time::Duration;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS messaging_discord_workspaces (
    workspace_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    bot_user_id TEXT NOT NULL,
    credential TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_discord_allowed_roles (
    workspace_id TEXT NOT NULL REFERENCES messaging_discord_workspaces(workspace_id),
    role_id TEXT NOT NULL,
    role_name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (workspace_id, role_id)
);
CREATE TABLE IF NOT EXISTS messaging_discord_controls (
    workspace_id TEXT PRIMARY KEY REFERENCES messaging_discord_workspaces(workspace_id),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    generation INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS messaging_discord_orchestrators (
    workspace_id TEXT PRIMARY KEY REFERENCES messaging_discord_workspaces(workspace_id),
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS messaging_discord_turns (
    message_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    author_id TEXT NOT NULL,
    lane_id TEXT NOT NULL,
    queue_id INTEGER NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('queued', 'ready', 'sending', 'sent', 'stopped', 'failed')),
    answer TEXT
);
CREATE INDEX IF NOT EXISTS messaging_discord_turns_delivery
    ON messaging_discord_turns(state, queue_id);
CREATE INDEX IF NOT EXISTS messaging_discord_turns_lane
    ON messaging_discord_turns(lane_id, author_id, queue_id);
CREATE TABLE IF NOT EXISTS messaging_discord_posts (
    post_id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES messaging_discord_turns(message_id)
);
CREATE TABLE IF NOT EXISTS messaging_discord_stops (
    message_id TEXT PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS messaging_discord_routine_destinations (
    routine_id TEXT PRIMARY KEY REFERENCES routines(id) ON DELETE CASCADE,
    connection_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    connection_name TEXT NOT NULL,
    place_id TEXT NOT NULL,
    place_name TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_discord_results (
    id TEXT PRIMARY KEY,
    run_id TEXT,
    routine_id TEXT,
    agent_id TEXT,
    connection_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    connection_name TEXT NOT NULL,
    place_id TEXT NOT NULL,
    place_name TEXT NOT NULL,
    reply_to TEXT,
    body TEXT,
    status TEXT NOT NULL CHECK(status IN ('pending', 'sending', 'sent', 'failed', 'uncertain')),
    reason TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_chunk INTEGER NOT NULL DEFAULT 0,
    latest_post TEXT,
    updated_at INTEGER NOT NULL,
    sent_at INTEGER
);
CREATE INDEX IF NOT EXISTS messaging_discord_results_pending ON messaging_discord_results(status, updated_at);
CREATE INDEX IF NOT EXISTS messaging_discord_results_owner ON messaging_discord_results(agent_id, routine_id);
CREATE TABLE IF NOT EXISTS messaging_telegram_chats (
    workspace_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    bot_user_id TEXT,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    disconnected INTEGER NOT NULL DEFAULT 0 CHECK (disconnected IN (0, 1)),
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_telegram_pending_link (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    code_hash BLOB NOT NULL,
    bot_username TEXT NOT NULL,
    place TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_telegram_relay_chats (
    chat_id TEXT PRIMARY KEY REFERENCES messaging_telegram_chats(workspace_id) ON DELETE CASCADE,
    host_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_telegram_routine_destinations (
    routine_id TEXT PRIMARY KEY REFERENCES routines(id) ON DELETE CASCADE,
    chat_id TEXT NOT NULL REFERENCES messaging_telegram_chats(workspace_id),
    bot_id TEXT NOT NULL,
    chat_name TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_telegram_results (
    sequence INTEGER PRIMARY KEY,
    run_id TEXT NOT NULL UNIQUE,
    routine_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    chat_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    chat_name TEXT NOT NULL,
    parts TEXT,
    status TEXT NOT NULL CHECK (status IN ('pending', 'sending', 'sent', 'failed', 'uncertain')),
    reason TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_part INTEGER NOT NULL DEFAULT 0 CHECK (next_part >= 0),
    retry_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    sent_at INTEGER
);
CREATE INDEX IF NOT EXISTS messaging_telegram_results_pending
    ON messaging_telegram_results(status, retry_at, sequence);
CREATE INDEX IF NOT EXISTS messaging_telegram_results_chat
    ON messaging_telegram_results(chat_id, bot_id, status, sequence);
CREATE INDEX IF NOT EXISTS messaging_telegram_results_routine
    ON messaging_telegram_results(agent_id, routine_id, updated_at);
CREATE TABLE IF NOT EXISTS messaging_telegram_orchestrator (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS messaging_telegram_updates (
    sequence INTEGER PRIMARY KEY,
    chat_id TEXT NOT NULL REFERENCES messaging_telegram_chats(workspace_id),
    bot_id TEXT NOT NULL,
    update_id INTEGER NOT NULL,
    UNIQUE (chat_id, bot_id, update_id)
);
CREATE INDEX IF NOT EXISTS messaging_telegram_updates_recent
    ON messaging_telegram_updates(chat_id, bot_id, sequence);
CREATE TABLE IF NOT EXISTS messaging_telegram_messages (
    chat_id TEXT NOT NULL REFERENCES messaging_telegram_chats(workspace_id),
    bot_id TEXT NOT NULL,
    message_id INTEGER NOT NULL,
    thread_key TEXT NOT NULL,
    lane_id TEXT NOT NULL,
    PRIMARY KEY (chat_id, bot_id, message_id)
);
CREATE INDEX IF NOT EXISTS messaging_telegram_threads
    ON messaging_telegram_messages(chat_id, bot_id, thread_key);
CREATE TABLE IF NOT EXISTS messaging_telegram_replies (
    queue_id INTEGER PRIMARY KEY,
    chat_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    message_id INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN ('queued', 'ready', 'sending', 'sent', 'stopped', 'failed', 'uncertain')),
    parts TEXT,
    next_part INTEGER NOT NULL DEFAULT 0 CHECK(next_part >= 0),
    retry_at INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (chat_id, bot_id, message_id) REFERENCES messaging_telegram_messages(chat_id, bot_id, message_id)
);
CREATE INDEX IF NOT EXISTS messaging_telegram_replies_ready
    ON messaging_telegram_replies(state, retry_at, queue_id);
"#;

const DISCORD_API: &str = "https://discord.com/api/v10";
const INVALID: &str = "A messaging request is invalid.";
const NOT_CONNECTED: &str = "This Discord server is not connected.";
const RELAY_UNAVAILABLE: &str = "OpenRust cannot receive Discord events on this computer. Sign in, give this computer a name, and try again.";
const ROLES_UNSUPPORTED: &str = "OpenRust cannot list Discord roles yet. Try again later.";
const ACCESS_UNSUPPORTED: &str = "This server cannot set Discord roles. Update OpenRust on it.";
const CONNECTORS_UNSUPPORTED: &str =
    "This server cannot manage its connections from here. Update OpenRust on the host.";
const MAX_ROLE_NAME: usize = 100;

pub(crate) fn telegram_account_request(channel: &str, arg: &Value) -> bool {
    match channel {
        "messaging:get-telegram-overview"
        | "messaging:connect-telegram-chat"
        | "messaging:disconnect-telegram-chat"
        | "messaging:reconnect-telegram-chat"
        | "messaging:set-telegram-enabled" => true,
        "messaging:host-overview"
        | "messaging:host-connect"
        | "messaging:host-disconnect"
        | "messaging:host-reconnect"
        | "messaging:host-set-enabled" => arg["payload"]["platform"] == "telegram",
        _ => false,
    }
}

pub fn handle(
    store: &Store,
    channel: &str,
    arg: &Value,
    open: impl FnOnce(&url::Url) -> Result<(), String>,
    relay: Option<&TelegramRelay>,
) -> Option<Result<Value, String>> {
    telegram::handle(store, channel, arg, open, relay)
        .or_else(|| handle_with_api(store, channel, arg, DISCORD_API, gateway::status))
}

pub(crate) fn start(
    store: std::sync::Arc<Store>,
    receive: impl Fn(Mention) + Send + Sync + 'static,
) {
    replies::start(store.clone());
    gateway::start(store, receive);
}

pub(crate) fn start_telegram(ob: std::sync::Arc<crate::ob::Ob>) {
    telegram::start(ob);
}

pub(crate) fn delivery_cancelled(store: &Store, item: i64) {
    replies::delivery_cancelled(store, item);
    telegram::delivery_cancelled(store, item);
}

pub(crate) fn add_orchestrator(
    ob: &crate::ob::Ob,
    channel: &str,
    arg: &Value,
) -> Option<Result<Value, String>> {
    telegram::add_orchestrator(ob, channel, arg)
        .or_else(|| replies::add_orchestrator(ob, channel, arg))
}

fn apply_orchestrator_options(profile: &mut Value, input: &Value) -> Result<(), String> {
    if !input.is_object() {
        return Err(INVALID.into());
    }
    for key in ["provider", "model", "reasoningEffort"] {
        if let Some(value) = input.get(key) {
            let value = value.as_str().ok_or(INVALID)?;
            let valid = match key {
                "provider" => crate::providers::PROVIDERS
                    .iter()
                    .any(|provider| provider.id == value),
                "model" => {
                    value.len() <= 160
                        && value
                            .as_bytes()
                            .first()
                            .is_some_and(u8::is_ascii_alphanumeric)
                        && value.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || b"._:/[],=-".contains(&byte)
                        })
                }
                _ => matches!(
                    value,
                    "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
                ),
            };
            if !valid {
                return Err(INVALID.into());
            }
            profile[key] = json!(value);
        }
    }
    Ok(())
}

// coverage-partial: messaging:get-discord-overview — conexão direta de bots locais, sem vínculo pelo relay do OpenBot.
// coverage-partial: messaging:list-discord-roles — consulta direta com bot configurado localmente, sem relay.
// coverage-partial: messaging:disconnect-discord-guild — remove a credencial local, sem desvincular pelo relay do OpenBot.
// coverage-partial: messaging:host-overview — Discord direto e configurações do Telegram local.
// coverage-partial: messaging:host-get-discord-access — somente servidor local.
// coverage-partial: messaging:host-list-discord-roles — somente servidor local, sem relay.
// coverage-partial: messaging:host-set-discord-access — somente servidor local.
// coverage-partial: messaging:host-disconnect — Discord e Telegram locais, sem desvincular pelo relay.
// coverage-partial: messaging:host-reconnect — reinicia a sessão do Discord local e reativa a configuração do Telegram local.
// coverage-partial: messaging:host-set-enabled — Discord local e configuração do Telegram local.
// coverage-partial: messaging:reconnect-discord-guild — reinicia a sessão local sem renovar o vínculo pelo relay.
fn handle_with_api(
    store: &Store,
    channel: &str,
    arg: &Value,
    api: &str,
    status: impl Fn(&str, &str) -> &'static str,
) -> Option<Result<Value, String>> {
    enum Action {
        Overview,
        GetAccess,
        SetAccess,
        ListRoles,
        Disconnect,
        SetEnabled,
        Reconnect,
    }
    let action = match channel {
        "messaging:get-discord-overview" | "messaging:host-overview" => Action::Overview,
        "messaging:get-discord-access" | "messaging:host-get-discord-access" => Action::GetAccess,
        "messaging:set-discord-access" | "messaging:host-set-discord-access" => Action::SetAccess,
        "messaging:list-discord-roles" | "messaging:host-list-discord-roles" => Action::ListRoles,
        "messaging:disconnect-discord-guild" | "messaging:host-disconnect" => Action::Disconnect,
        "messaging:set-discord-enabled" | "messaging:host-set-enabled" => Action::SetEnabled,
        "messaging:reconnect-discord-guild" | "messaging:host-reconnect" => Action::Reconnect,
        _ => return None,
    };
    Some((|| {
        let scoped = channel.starts_with("messaging:host-");
        let (server, payload) = if scoped {
            if !arg.is_object() {
                return Err("Invalid agent request.".into());
            }
            (identifier(&arg["serverId"], "serverId")?, &arg["payload"])
        } else {
            (crate::ob::LOCAL_SERVER, arg)
        };
        if scoped
            && !matches!(
                action,
                Action::GetAccess | Action::SetAccess | Action::ListRoles
            )
        {
            match payload["platform"].as_str() {
                Some("discord") => (),
                Some("slack" | "telegram") => return Err(CONNECTORS_UNSUPPORTED.into()),
                _ => return Err(INVALID.into()),
            }
        }
        let roles = match action {
            Action::SetAccess => parse_allowed_roles(&payload["allowedRoles"])?,
            _ => Vec::new(),
        };
        let workspace = if matches!(action, Action::Overview) {
            ""
        } else {
            if !payload.is_object() {
                return Err(INVALID.into());
            }
            identifier(&payload["workspaceId"], "Workspace id")?
        };
        if server != crate::ob::LOCAL_SERVER {
            return Err(if matches!(
                action,
                Action::GetAccess | Action::SetAccess | Action::ListRoles
            ) {
                ACCESS_UNSUPPORTED
            } else {
                CONNECTORS_UNSUPPORTED
            }
            .into());
        }
        match action {
            Action::Overview => overview(store, status).map_err(database_error),
            Action::GetAccess => {
                let db = store.db();
                credential(&db, workspace)?;
                read_access(&db, workspace).map_err(database_error)
            }
            Action::SetAccess => replace_access(store, workspace, &roles),
            Action::ListRoles => {
                let encrypted = credential(&store.db(), workspace)?;
                let token = encrypted
                    .and_then(|value| crate::secret::unprotect(&value))
                    .ok_or(RELAY_UNAVAILABLE)?;
                list_roles(api, workspace, &token)
            }
            Action::Disconnect => {
                let rows = store
                    .db()
                    .execute(
                        "UPDATE messaging_discord_workspaces SET credential = NULL WHERE workspace_id = ?",
                        [workspace],
                    )
                    .map_err(database_error)?;
                if rows == 0 {
                    return Err(NOT_CONNECTED.into());
                }
                Ok(Value::Null)
            }
            Action::SetEnabled | Action::Reconnect => {
                let enabled = match action {
                    Action::SetEnabled => payload["enabled"].as_bool().ok_or(INVALID)?,
                    _ => true,
                };
                let db = store.db();
                if credential(&db, workspace)?.is_none() {
                    return Err(NOT_CONNECTED.into());
                }
                db.execute(
                    "INSERT INTO messaging_discord_controls (workspace_id, enabled, generation)
                     VALUES (?1, ?2, ?3) ON CONFLICT(workspace_id) DO UPDATE SET
                     enabled = excluded.enabled, generation = generation + excluded.generation",
                    params![workspace, enabled, matches!(action, Action::Reconnect)],
                )
                .map_err(database_error)?;
                Ok(Value::Null)
            }
        }
    })())
}

fn identifier<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    let Some(text) = value
        .as_str()
        .filter(|text| !crate::js::trim(text).is_empty())
    else {
        return Err(format!("{field} is required."));
    };
    if crate::js::len(text) > 128 {
        return Err(format!("{field} is too long."));
    }
    Ok(text)
}

fn snowflake(text: &str) -> bool {
    !text.is_empty() && text.len() <= 24 && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn parse_allowed_roles(value: &Value) -> Result<Vec<(&str, &str)>, String> {
    let roles = value
        .as_array()
        .filter(|roles| roles.len() <= 50)
        .ok_or(INVALID)?;
    let mut ids = HashSet::new();
    roles
        .iter()
        .map(|role| {
            let id = role["id"]
                .as_str()
                .filter(|id| snowflake(id))
                .ok_or(INVALID)?;
            let name = role["name"]
                .as_str()
                .filter(|name| crate::js::len(name) <= MAX_ROLE_NAME)
                .ok_or(INVALID)?;
            if !ids.insert(id) {
                return Err(INVALID);
            }
            Ok((id, name))
        })
        .collect::<Result<_, _>>()
        .map_err(str::to_owned)
}

fn database_error(error: rusqlite::Error) -> String {
    format!("Could not access local Discord settings: {error}")
}

fn credential(db: &Connection, workspace: &str) -> Result<Option<String>, String> {
    db.query_row(
        "SELECT credential FROM messaging_discord_workspaces WHERE workspace_id = ?",
        [workspace],
        |row| row.get(0),
    )
    .optional()
    .map_err(database_error)?
    .ok_or_else(|| NOT_CONNECTED.into())
}

fn overview(store: &Store, status: impl Fn(&str, &str) -> &'static str) -> rusqlite::Result<Value> {
    let db = store.db();
    let mut stmt = db.prepare(
        "SELECT w.workspace_id, w.name, w.bot_user_id, w.credential, COALESCE(c.enabled, 1), a.id
         FROM messaging_discord_workspaces w LEFT JOIN messaging_discord_controls c USING(workspace_id)
         LEFT JOIN messaging_discord_orchestrators o USING(workspace_id)
         LEFT JOIN agents a ON a.id = o.agent_id
         WHERE w.credential IS NOT NULL ORDER BY w.created_at, w.workspace_id",
    )?;
    let connections = stmt
        .query_map([], |row| {
            let encrypted = row.get::<_, String>(3)?;
            let workspace = row.get::<_, String>(0)?;
            let bot = row.get::<_, String>(2)?;
            let enabled = row.get::<_, bool>(4)?;
            let readable = crate::secret::unprotect(&encrypted).is_some();
            let (credentials, state) = if !readable {
                ("unreadable", "secret_storage_unavailable")
            } else if !enabled {
                ("saved", "paused")
            } else {
                ("saved", status(&bot, &workspace))
            };
            Ok(json!({
                "workspaceId": workspace,
                "platform": "discord",
                "workspaceName": row.get::<_, String>(1)?,
                "botUserId": bot,
                "enabled": enabled,
                "state": state,
                "credentials": credentials,
                "missingScopes": [],
                "retryAt": null,
                "orchestratorAgentId": row.get::<_, Option<String>>(5)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({ "connections": connections }))
}

fn read_access(db: &Connection, workspace: &str) -> rusqlite::Result<Value> {
    let mut stmt = db.prepare(
        "SELECT role_id, role_name FROM messaging_discord_allowed_roles WHERE workspace_id = ?
         ORDER BY created_at, role_name, role_id",
    )?;
    let roles = stmt
        .query_map([workspace], |row| {
            Ok(json!({ "id": row.get::<_, String>(0)?, "name": row.get::<_, String>(1)? }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({ "allowedRoles": roles }))
}

fn replace_access(store: &Store, workspace: &str, roles: &[(&str, &str)]) -> Result<Value, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    credential(&tx, workspace)?;
    let kept: Vec<_> = roles.iter().map(|(id, _)| *id).collect();
    tx.execute(
        "DELETE FROM messaging_discord_allowed_roles WHERE workspace_id = ?
         AND role_id NOT IN (SELECT value FROM json_each(?))",
        params![workspace, json!(kept).to_string()],
    )
    .map_err(database_error)?;
    let now = now_ms();
    for (id, name) in roles {
        tx.execute(
            "INSERT INTO messaging_discord_allowed_roles (workspace_id, role_id, role_name, created_at)
             VALUES (?, ?, ?, ?) ON CONFLICT(workspace_id, role_id) DO UPDATE SET role_name = excluded.role_name",
            params![workspace, id, name, now],
        )
        .map_err(database_error)?;
    }
    let access = read_access(&tx, workspace).map_err(database_error)?;
    tx.commit().map_err(database_error)?;
    Ok(access)
}

fn http_agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .build();
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .max_redirects(0)
        .http_status_as_error(false)
        .tls_config(tls)
        .build()
        .into()
}

const USER_AGENT: &str = concat!(
    "DiscordBot (https://github.com/wtfjax/openrust, ",
    env!("CARGO_PKG_VERSION"),
    ")"
);

fn discord_get(api: &str, path: &str, token: &str) -> Option<Value> {
    let mut response = http_agent()
        .get(format!("{api}{path}"))
        .header("Authorization", format!("Bot {token}"))
        .header("User-Agent", USER_AGENT)
        .call()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .read_to_vec()
        .ok()?;
    serde_json::from_slice(&body).ok()
}

fn list_roles(api: &str, workspace: &str, token: &str) -> Result<Value, String> {
    if !snowflake(workspace) {
        return Err(NOT_CONNECTED.into());
    }
    let response =
        discord_get(api, &format!("/guilds/{workspace}/roles"), token).ok_or(RELAY_UNAVAILABLE)?;
    let roles = response
        .as_array()
        .filter(|roles| roles.len() <= 250)
        .ok_or(ROLES_UNSUPPORTED)?;
    let roles = roles
        .iter()
        .map(|role| {
            let id = role["id"]
                .as_str()
                .filter(|id| snowflake(id))
                .ok_or(ROLES_UNSUPPORTED)?;
            let name = role["name"].as_str().ok_or(ROLES_UNSUPPORTED)?;
            let name = crate::js::slice(name, MAX_ROLE_NAME);
            Ok(json!({ "id": id, "name": name }))
        })
        .collect::<Result<Vec<_>, &str>>()?;
    Ok(json!({ "roles": roles }))
}

fn configure(store: &Store, workspace: &str, token: &str, api: &str) -> Result<(), String> {
    if !snowflake(workspace) {
        return Err("A Discord server id must contain 1 to 24 digits.".into());
    }
    if token.is_empty()
        || token.len() > 512
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("Provide a Discord bot token on standard input.".into());
    }
    let bot =
        discord_get(api, "/users/@me", token).ok_or("Could not verify the Discord bot token.")?;
    let bot_id = bot["id"]
        .as_str()
        .filter(|id| snowflake(id) && bot["bot"].as_bool() == Some(true))
        .ok_or("This credential does not identify a Discord bot.")?;
    let guild = discord_get(api, &format!("/guilds/{workspace}"), token)
        .ok_or("The Discord bot could not read this server.")?;
    let name = guild["name"]
        .as_str()
        .filter(|name| !name.is_empty() && crate::js::len(name) <= 256)
        .filter(|_| guild["id"].as_str() == Some(workspace))
        .ok_or("Discord returned invalid server metadata.")?;
    let encrypted =
        crate::secret::protect(token).ok_or("Could not protect the Discord bot token.")?;
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    tx
        .execute(
            "INSERT INTO messaging_discord_workspaces (workspace_id, name, bot_user_id, credential, created_at)
             VALUES (?, ?, ?, ?, ?) ON CONFLICT(workspace_id) DO UPDATE SET name = excluded.name,
             bot_user_id = excluded.bot_user_id, credential = excluded.credential",
            params![workspace, name, bot_id, encrypted, now_ms()],
        )
        .map_err(database_error)?;
    tx.execute(
        "UPDATE messaging_discord_workspaces SET credential = ?1
         WHERE bot_user_id = ?2 AND workspace_id <> ?3 AND credential IS NOT NULL",
        params![encrypted, bot_id, workspace],
    )
    .map_err(database_error)?;
    tx.commit().map_err(database_error)?;
    Ok(())
}

pub fn configure_cli(args: &[String]) -> Result<(), String> {
    let [workspace] = args else {
        return Err(
            "Usage: openrust discord-configure <server-id> (bot token on standard input)".into(),
        );
    };
    if !cfg!(windows) {
        return Err("Protecting Discord bot tokens currently requires Windows.".into());
    }
    // Read only from a pipeline so the token cannot be echoed by the terminal.
    use std::io::IsTerminal;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err("Pipe the Discord bot token to standard input.".into());
    }
    let mut token = String::new();
    stdin
        .lock()
        .take(515)
        .read_line(&mut token)
        .map_err(|_| "Could not read the Discord bot token.")?;
    if token.len() >= 515 {
        return Err("Provide a Discord bot token on standard input.".into());
    }
    let store = Store::open(&crate::paths::database()).map_err(database_error)?;
    configure(&store, workspace, token.trim(), DISCORD_API)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Instant;

    const TEST_TOKEN: &str = "discord-test-token";

    fn handle_with_api(
        store: &Store,
        channel: &str,
        arg: &Value,
        api: &str,
    ) -> Option<Result<Value, String>> {
        super::handle_with_api(store, channel, arg, api, |_, _| "relay_unavailable")
    }

    #[test]
    fn local_discord_ipcs_pause_and_reconnect_a_configured_bot() {
        let store = Store::memory();
        store.db().execute(
            "INSERT INTO messaging_discord_workspaces VALUES ('42', 'Fixture', '31', 'fixture', 0)",
            [],
        ).unwrap();
        assert_eq!(
            call(
                &store,
                "set-discord-enabled",
                json!({"workspaceId": "42", "enabled": false})
            ),
            Ok(Value::Null)
        );
        let control = || {
            store.db().query_row(
            "SELECT enabled, generation FROM messaging_discord_controls WHERE workspace_id = '42'",
            [],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, i64>(1)?)),
        ).unwrap()
        };
        assert_eq!(control(), (false, 0));
        let payload = json!({"platform": "discord", "workspaceId": "42"});
        assert_eq!(
            call(&store, "host-reconnect", local(payload.clone())),
            Ok(Value::Null)
        );
        assert_eq!(control(), (true, 1));
        assert_eq!(
            call(
                &store,
                "reconnect-discord-guild",
                json!({"workspaceId": "42"})
            ),
            Ok(Value::Null)
        );
        assert_eq!(control(), (true, 2));
        assert_eq!(
            call(
                &store,
                "host-set-enabled",
                local(json!({
                    "platform": "discord", "workspaceId": "42", "enabled": false
                }))
            ),
            Ok(Value::Null)
        );
        assert_eq!(control(), (false, 2));
        assert!(
            call(
                &store,
                "host-reconnect",
                json!({"serverId": "remote", "payload": payload})
            )
            .is_err()
        );
        assert!(
            call(
                &store,
                "set-discord-enabled",
                json!({"workspaceId": "42", "enabled": "yes"})
            )
            .is_err()
        );
        call(
            &store,
            "disconnect-discord-guild",
            json!({"workspaceId": "42"}),
        )
        .unwrap();
        assert_eq!(
            call(
                &store,
                "reconnect-discord-guild",
                json!({"workspaceId": "42"})
            ),
            Err(NOT_CONNECTED.into())
        );
    }

    fn test_api(replies: Vec<(&'static str, u16, Value)>) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/api/v10", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for (path, status, body) in replies {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "No request for {path}");
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("Could not accept request: {error}"),
                    }
                };
                // Accepted sockets can inherit the listener's nonblocking mode on Windows.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), format!("GET /api/v10{path} HTTP/1.1"));
                let mut authorized = false;
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        if key.eq_ignore_ascii_case("authorization") {
                            authorized = value.trim() == format!("Bot {TEST_TOKEN}");
                        }
                    }
                }
                assert!(authorized);
                let body = body.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                )
                .unwrap();
            }
        });
        (url, server)
    }

    #[cfg(windows)]
    #[test]
    fn discord_catalog_lists_only_postable_local_text_channels() {
        let store = Store::memory();
        let encrypted = crate::secret::protect(TEST_TOKEN).unwrap();
        store
            .db()
            .execute(
                "INSERT INTO messaging_discord_workspaces VALUES ('42', 'Fixture', '31', ?, 0)",
                [encrypted],
            )
            .unwrap();
        let (api, server) = test_api(vec![
            (
                "/guilds/42/roles",
                200,
                json!([{"id": "42", "permissions": "3072"}]),
            ),
            ("/guilds/42/members/31", 200, json!({"roles": []})),
            (
                "/guilds/42/channels",
                200,
                json!([
                    {"id": "51", "type": 0, "name": "general"},
                    {"id": "52", "type": 2, "name": "voice"},
                    {"id": "53", "type": 0, "name": "hidden", "permission_overwrites": [
                        {"id": "31", "type": 1, "deny": "1024", "allow": "0"}
                    ]}
                ]),
            ),
        ]);
        assert_eq!(
            places::options(&store, &api).unwrap(),
            vec![json!({
                "connectionId": "42", "platform": "discord", "connectionName": "Fixture",
                "places": [{"id": "51", "name": "#general"}], "placesFailed": false
            })]
        );
        server.join().unwrap();
    }

    fn local(payload: Value) -> Value {
        json!({"serverId": "local", "payload": payload})
    }

    fn call(store: &Store, channel: &str, arg: Value) -> Result<Value, String> {
        handle(
            store,
            &format!("messaging:{channel}"),
            &arg,
            |_| panic!("unexpected link page"),
            None,
        )
        .unwrap()
    }

    #[test]
    fn discord_access_flow_lists_real_http_roles_and_reopens_saved_choices() {
        let path =
            std::env::temp_dir().join(format!("openrust-discord-{}.db", uuid::Uuid::new_v4()));
        struct DeleteDb(std::path::PathBuf);
        impl Drop for DeleteDb {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _cleanup = DeleteDb(path.clone());
        let store = Store::open(&path).unwrap();
        let long_name = format!("{}😀", "x".repeat(99));
        let listed = json!([
            {"id": "71", "name": "Members", "position": 1},
            {"id": "72", "name": long_name, "position": 2},
        ]);
        let (api, server) = test_api(vec![
            ("/users/@me", 200, json!({"id": "31", "bot": true})),
            ("/guilds/42", 200, json!({"id": "42", "name": "Test guild"})),
            ("/guilds/42/roles", 200, listed.clone()),
            ("/guilds/42/roles", 200, listed),
            (
                "/guilds/42/roles",
                503,
                json!({"message": "Service unavailable"}),
            ),
        ]);
        configure(&store, "42", TEST_TOKEN, &api).unwrap();
        let encrypted = credential(&store.db(), "42").unwrap().unwrap();
        assert!(!encrypted.contains(TEST_TOKEN));

        let expected_overview = json!({"connections": [{
            "workspaceId": "42", "platform": "discord", "workspaceName": "Test guild",
            "botUserId": "31", "enabled": true, "state": "relay_unavailable", "credentials": "saved",
            "missingScopes": [], "retryAt": null, "orchestratorAgentId": null,
        }]});
        assert_eq!(
            call(&store, "get-discord-overview", Value::Null).unwrap(),
            expected_overview
        );
        assert_eq!(
            call(
                &store,
                "host-overview",
                local(json!({"platform": "discord"}))
            )
            .unwrap(),
            expected_overview
        );
        let workspace = json!({"workspaceId": "42"});
        let expected_roles = json!({"roles": [{"id": "71", "name": "Members"}, {"id": "72", "name": "x".repeat(99)}]});
        assert_eq!(
            handle_with_api(&store, "messaging:list-discord-roles", &workspace, &api)
                .unwrap()
                .unwrap(),
            expected_roles
        );
        assert_eq!(
            handle_with_api(
                &store,
                "messaging:host-list-discord-roles",
                &local(workspace.clone()),
                &api
            )
            .unwrap()
            .unwrap(),
            expected_roles
        );
        assert_eq!(
            handle_with_api(&store, "messaging:list-discord-roles", &workspace, &api).unwrap(),
            Err(RELAY_UNAVAILABLE.into())
        );
        server.join().unwrap();

        assert_eq!(
            call(&store, "get-discord-access", workspace.clone()).unwrap(),
            json!({"allowedRoles": []})
        );
        let roles = json!([{"id": "72", "name": "Z"}, {"id": "71", "name": "A"}]);
        assert_eq!(
            call(
                &store,
                "set-discord-access",
                json!({"workspaceId": "42", "allowedRoles": roles})
            )
            .unwrap(),
            json!({"allowedRoles": [{"id": "71", "name": "A"}, {"id": "72", "name": "Z"}]})
        );
        let selected = json!([{"id": "71", "name": "Renamed"}]);
        let access = json!({"allowedRoles": selected});
        assert_eq!(
            call(
                &store,
                "host-set-discord-access",
                local(json!({"workspaceId": "42", "allowedRoles": selected}))
            )
            .unwrap(),
            access
        );
        drop(store);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(
            call(
                &reopened,
                "host-get-discord-access",
                local(workspace.clone())
            )
            .unwrap(),
            access
        );
        assert_eq!(
            call(
                &reopened,
                "host-disconnect",
                local(json!({"platform": "discord", "workspaceId": "42"}))
            )
            .unwrap(),
            Value::Null
        );
        assert_eq!(
            call(&reopened, "get-discord-overview", Value::Null).unwrap(),
            json!({"connections": []})
        );
        assert_eq!(
            handle_with_api(&reopened, "messaging:list-discord-roles", &workspace, &api).unwrap(),
            Err(RELAY_UNAVAILABLE.into())
        );
        assert_eq!(
            call(&reopened, "get-discord-access", workspace).unwrap(),
            access
        );
    }

    #[test]
    fn discord_access_rejects_invalid_input_and_remote_scope() {
        let store = Store::memory();
        assert_eq!(
            call(&store, "get-discord-access", json!({"workspaceId": "42"})),
            Err(NOT_CONNECTED.into())
        );
        assert_eq!(
            call(
                &store,
                "get-discord-access",
                json!({"workspaceId": "\u{feff}"})
            ),
            Err("Workspace id is required.".into())
        );
        assert_eq!(
            call(
                &store,
                "get-discord-access",
                json!({"workspaceId": "😀".repeat(65)})
            ),
            Err("Workspace id is too long.".into())
        );
        assert_eq!(
            call(
                &store,
                "host-get-discord-access",
                json!({"workspaceId": "42"})
            ),
            Err("serverId is required.".into())
        );
        assert_eq!(
            call(
                &store,
                "host-get-discord-access",
                json!({"serverId": "other", "payload": {"workspaceId": "42"}})
            ),
            Err(ACCESS_UNSUPPORTED.into())
        );
        for invalid_roles in [
            json!([{"id": "71", "name": "duplicate"}, {"id": "71", "name": "duplicate"}]),
            json!([{"id": "not-a-snowflake", "name": "Everyone"}]),
            json!([{"id": "71", "name": "😀".repeat(51)}]),
            json!(
                (1..=51)
                    .map(|id| json!({"id": id.to_string(), "name": "Role"}))
                    .collect::<Vec<_>>()
            ),
        ] {
            assert_eq!(
                call(
                    &store,
                    "set-discord-access",
                    json!({"workspaceId": "unknown", "allowedRoles": invalid_roles})
                ),
                Err(INVALID.into())
            );
        }
    }

    #[test]
    fn discord_access_rolls_back_if_replacement_cannot_finish() {
        let store = Store::memory();
        store
            .db()
            .execute_batch(
                "INSERT INTO messaging_discord_workspaces VALUES ('42', 'Test', '31', NULL, 0);
             INSERT INTO messaging_discord_allowed_roles VALUES ('42', '71', 'Existing', 0);
             CREATE TRIGGER reject_role BEFORE INSERT ON messaging_discord_allowed_roles
             WHEN NEW.role_id = '72' BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
            )
            .unwrap();
        let result = call(
            &store,
            "set-discord-access",
            json!({"workspaceId": "42", "allowedRoles": [{"id": "72", "name": "New"}]}),
        );
        assert!(result.unwrap_err().contains("test failure"));
        assert_eq!(
            call(&store, "get-discord-access", json!({"workspaceId": "42"})).unwrap(),
            json!({"allowedRoles": [{"id": "71", "name": "Existing"}]})
        );
        assert_eq!(
            call(
                &store,
                "set-discord-access",
                json!({"workspaceId": "42", "allowedRoles": []})
            )
            .unwrap(),
            json!({"allowedRoles": []})
        );
    }

    #[test]
    fn discord_http_failures_do_not_provision_a_fake_workspace() {
        let store = Store::memory();
        let (api, server) = test_api(vec![
            ("/users/@me", 200, json!({"id": "31", "bot": true})),
            ("/guilds/42", 403, json!({"message": "Missing access"})),
        ]);
        assert_eq!(
            configure(&store, "42", TEST_TOKEN, &api),
            Err("The Discord bot could not read this server.".into())
        );
        server.join().unwrap();
        assert_eq!(
            call(&store, "get-discord-overview", Value::Null).unwrap(),
            json!({"connections": []})
        );
        assert_eq!(
            call(
                &store,
                "disconnect-discord-guild",
                json!({"workspaceId": "42"})
            ),
            Err(NOT_CONNECTED.into())
        );
    }
}
