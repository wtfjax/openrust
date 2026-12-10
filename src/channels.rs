//! Local shared channel settings, conversation history and lifecycle. The conversation controller and
//! settings dialogs call this through the existing scoped IPC contract.
// coverage-partial: agent:channels:list — lista histórico, sessões e tarefas de rotinas locais; faltam outras tarefas e remoto
// coverage-partial: agent:channels:read — pagina histórico, menções e tarefas de rotinas locais; faltam outras tarefas e remoto
// coverage-partial: agent:channels:command — executa menções e controla tarefas de rotinas locais; faltam outras tarefas, anexos, roteamento automático e remoto
// coverage-partial: agent:channels:delete-message — protege os registros de tarefas de rotinas locais; faltam outras tarefas e servidores remotos
// coverage-partial: agent:channels:delete-history — apaga o histórico, encerra tarefas de rotinas locais e desvincula sessões; faltam outras tarefas e remoto
// coverage-partial: agent:channels:clear-context — marca o novo contexto e desvincula sessões de menções e rotinas locais; faltam outras tarefas e remoto
// coverage-partial: agent:channels:compact-availability — detecta membros locais compatíveis, inclusive em canais isolados; falta consultar servidores remotos
// coverage-partial: agent:channels:compact-context — compacta sessões locais de menções e rotinas, inclusive isoladas; faltam outras tarefas e remoto
// coverage-partial: agent:channel-folders:choose — salva a seleção, sem conceder acesso aos membros
// coverage-partial: agent:channel-folders:add — salva a pasta, sem conceder acesso aos membros
// coverage-partial: agent:channel-folders:remove — remove a pasta das configurações; a concessão aos membros ainda falta

use crate::agent_folders::{inside, is_directory, is_protected, pick_folder, real_folder};
use crate::ipc::Backend;
use crate::store::{Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use uuid::Uuid;

mod compaction;
mod history;
pub(crate) mod history_tool;
mod routine_tasks;
pub(crate) mod routines;
pub(crate) mod turns;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS channels (
    id TEXT PRIMARY KEY,
    document TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS channel_commands (
    operation_id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS channel_images (
    channel_id TEXT PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
    version TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    content BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS channel_memories (
    id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    text TEXT NOT NULL,
    origin TEXT NOT NULL,
    source_turn_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(channel_id, text)
);
CREATE TABLE IF NOT EXISTS channel_routines (
    id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    updated_at INTEGER NOT NULL,
    document TEXT NOT NULL CHECK(json_valid(document)),
    UNIQUE(channel_id, id)
);
CREATE INDEX IF NOT EXISTS channel_routines_owner ON channel_routines(channel_id, updated_at DESC, id);
CREATE TABLE IF NOT EXISTS channel_routine_runs (
    id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL,
    routine_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    document TEXT NOT NULL CHECK(json_valid(document)),
    FOREIGN KEY (channel_id, routine_id) REFERENCES channel_routines(channel_id, id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS channel_routine_runs_owner
    ON channel_routine_runs(channel_id, routine_id, created_at DESC, id DESC);
CREATE TABLE IF NOT EXISTS channel_history (
    channel_id TEXT PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
    last_sequence INTEGER NOT NULL DEFAULT 0,
    read_sequence INTEGER NOT NULL DEFAULT 0,
    reset_sequence INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS channel_messages (
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    sequence INTEGER NOT NULL,
    id TEXT NOT NULL,
    document TEXT NOT NULL,
    PRIMARY KEY(channel_id, sequence),
    UNIQUE(channel_id, id)
);
CREATE TABLE IF NOT EXISTS channel_threads (
    id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    provider TEXT,
    session_id TEXT,
    UNIQUE(channel_id, agent_id)
);
CREATE INDEX IF NOT EXISTS channel_threads_agent ON channel_threads(agent_id);
CREATE TABLE IF NOT EXISTS channel_turns (
    queue_id INTEGER PRIMARY KEY REFERENCES queue(id) ON DELETE CASCADE,
    thread_id TEXT NOT NULL REFERENCES channel_threads(id) ON DELETE CASCADE,
    request_id TEXT NOT NULL,
    operation_id TEXT NOT NULL UNIQUE
);
CREATE INDEX IF NOT EXISTS channel_turns_thread ON channel_turns(thread_id);
CREATE TABLE IF NOT EXISTS channel_routine_jobs (
    queue_id INTEGER PRIMARY KEY REFERENCES channel_turns(queue_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL UNIQUE REFERENCES channel_routine_runs(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS channel_routine_tasks (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL UNIQUE REFERENCES channel_routine_runs(id) ON DELETE CASCADE,
    channel_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    assignment_count INTEGER NOT NULL DEFAULT 0,
    UNIQUE(channel_id, request_id),
    FOREIGN KEY(channel_id, request_id) REFERENCES channel_messages(channel_id, id) ON DELETE CASCADE
);
CREATE TRIGGER IF NOT EXISTS channel_routine_update_task AFTER UPDATE OF document ON channel_routine_runs
WHEN json_extract(NEW.document, '$.status') IS NOT json_extract(OLD.document, '$.status')
  OR json_extract(NEW.document, '$.error') IS NOT json_extract(OLD.document, '$.error')
BEGIN
    UPDATE channel_routine_tasks
    SET revision = revision + 1,
        assignment_count = assignment_count + CASE WHEN json_extract(NEW.document, '$.status') = 'running'
            AND json_extract(OLD.document, '$.status') IS NOT 'running' THEN 1 ELSE 0 END
    WHERE run_id = NEW.id AND channel_id = NEW.channel_id;
END;
CREATE TRIGGER IF NOT EXISTS channel_routine_delete_job BEFORE DELETE ON channel_routine_runs
BEGIN
    DELETE FROM queue WHERE id IN (SELECT queue_id FROM channel_routine_jobs WHERE run_id = OLD.id);
END;
CREATE TRIGGER IF NOT EXISTS channel_routine_cancel_job BEFORE DELETE ON channel_turns
BEGIN
    UPDATE channel_routine_runs SET document = json_set(document, '$.status', 'cancelled', '$.error', NULL,
        '$.updatedAt', strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    WHERE id = (SELECT run_id FROM channel_routine_jobs WHERE queue_id = OLD.queue_id)
      AND json_extract(document, '$.status') IN ('queued', 'running');
END;
CREATE TRIGGER IF NOT EXISTS channel_thread_delete_queue BEFORE DELETE ON channel_threads
BEGIN
    DELETE FROM queue WHERE id IN (SELECT queue_id FROM channel_turns WHERE thread_id = OLD.id);
END;
CREATE TRIGGER IF NOT EXISTS channel_turn_interrupt_reply BEFORE DELETE ON channel_turns
BEGIN
    DELETE FROM channel_messages
    WHERE channel_id = (SELECT channel_id FROM channel_threads WHERE id = OLD.thread_id)
      AND id = 'channel-reply-' || OLD.request_id AND json_extract(document, '$.message.status') = 'streaming'
      AND trim(json_extract(document, '$.message.text')) = '';
    UPDATE channel_messages SET document = json_set(document, '$.message.status', 'interrupted')
    WHERE channel_id = (SELECT channel_id FROM channel_threads WHERE id = OLD.thread_id)
      AND id = 'channel-reply-' || OLD.request_id AND json_extract(document, '$.message.status') = 'streaming';
    UPDATE channel_messages SET document = json_set(document, '$.message.delivery',
        json_object('id', 'q' || OLD.queue_id, 'status', 'cancelled', 'position', NULL))
    WHERE channel_id = (SELECT channel_id FROM channel_threads WHERE id = OLD.thread_id) AND id = OLD.request_id
      AND COALESCE(json_extract(document, '$.message.delivery.status'), 'queued') IN ('queued', 'running');
END;
"#;

const NOT_FOUND: &str = "Channel not found.";
const BAD_COMMAND: &str = "Provide a valid channel command.";
const BAD_CURSOR: &str = "Provide a valid channel and message cursor.";
const BAD_FOLDER: &str = "Invalid channel folder input.";
const BAD_IMAGE: &str = "Choose a valid PNG, JPEG, or WebP image up to 512 KB.";
const EXECUTION_UNAVAILABLE: &str = "Channel task execution is not yet available in OpenRust.";
const ARCHIVED: &str = "Restore this channel before sending messages or changing tasks.";
const FOLDER_LIMIT: usize = 8;
const PATH_LIMIT: usize = 4096;

fn bounded(value: &Value, max: usize) -> Option<&str> {
    value.as_str().filter(|text| crate::js::len(text) <= max)
}

pub(super) fn required<'a>(value: &'a Value, field: &str, max: usize) -> Result<&'a str, String> {
    let text = value
        .as_str()
        .filter(|text| !crate::js::trim(text).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(text) > max {
        return Err(format!("{field} is too long."));
    }
    Ok(text)
}

fn identifier(value: &Value) -> Option<&str> {
    bounded(value, 128).filter(|text| !text.is_empty())
}

fn sequence(value: &Value) -> Option<u64> {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    let number = value.as_f64()?;
    (number.is_finite()
        && number >= 0.0
        && number <= MAX_SAFE_INTEGER as f64
        && number.fract() == 0.0)
        .then_some(number as u64)
}

fn nullable_identifier(payload: &Value, field: &str) -> bool {
    payload
        .get(field)
        .is_some_and(|value| value.is_null() || identifier(value).is_some())
}

fn valid_execution_command(kind: &str, payload: &Value) -> bool {
    if !nullable_identifier(payload, "recipientAgentId") {
        return false;
    }
    match kind {
        "stop" | "resume" | "reassign" | "cancel" => identifier(&payload["taskId"]).is_some(),
        "send" => {
            let Some(text) = bounded(&payload["text"], 100_000) else {
                return false;
            };
            let Some(drafts) = payload["attachmentDraftIds"].as_array() else {
                return false;
            };
            let ids: HashSet<&str> = drafts.iter().filter_map(identifier).collect();
            drafts.len() <= 100
                && ids.len() == drafts.len()
                && (!crate::js::trim(text).is_empty() || !drafts.is_empty())
                && nullable_identifier(payload, "replyToMessageId")
        }
        "request" => {
            let origin = &payload["origin"];
            bounded(&payload["text"], 100_000).is_some_and(|text| !crate::js::trim(text).is_empty())
                && identifier(&payload["requestMessageId"]).is_some()
                && origin["kind"] == "routine"
                && identifier(&origin["routineId"]).is_some()
                && bounded(&origin["routineName"], 80).is_some()
                && identifier(&origin["runId"]).is_some()
        }
        _ => false,
    }
}

fn draft(value: &Value) -> Option<Map<String, Value>> {
    let mut fields = value.as_object()?.clone();
    if let Some(purpose) = fields.remove("purpose") {
        fields.entry("title").or_insert(json!(""));
        fields
            .entry("instructions")
            .or_insert_with(|| json!(purpose.as_str().unwrap_or("")));
    }
    let name = bounded(fields.get("name")?, 80)?;
    if crate::js::trim(name).is_empty() {
        return None;
    }
    bounded(fields.get("title")?, 120)?;
    bounded(fields.get("instructions")?, 32_000)?;
    let members = fields.get("members")?.as_array()?;
    let ids: HashSet<&str> = members
        .iter()
        .map(|member| member.get("agentId").and_then(identifier))
        .collect::<Option<_>>()?;
    if members.len() > 500 || ids.len() != members.len() {
        return None;
    }
    let lead = fields.get("leadAgentId")?;
    if !lead.is_null() && !identifier(lead).is_some_and(|id| ids.contains(id)) {
        return None;
    }
    if fields
        .get("isolated")
        .is_some_and(|value| !value.is_boolean())
    {
        return None;
    }
    if let Some(browser) = fields.get("browser") {
        let browser = browser.as_object()?;
        match browser.get("kind").and_then(Value::as_str) {
            Some("members" | "none") if browser.len() == 1 => {}
            Some("member")
                if browser.len() == 2
                    && browser
                        .get("agentId")
                        .and_then(identifier)
                        .is_some_and(|id| ids.contains(id)) => {}
            _ => return None,
        }
    }
    if let Some(icon) = fields.get("icon").filter(|value| !value.is_null()) {
        let icon_name = bounded(&icon["name"], 40)?;
        let mut name_bytes = icon_name.bytes();
        if !name_bytes.next().is_some_and(|c| c.is_ascii_lowercase())
            || !name_bytes.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            || !sequence(&icon["hue"]).is_some_and(|hue| hue < 360)
        {
            return None;
        }
    }
    fields.retain(|key, _| {
        matches!(
            key.as_str(),
            "name"
                | "title"
                | "instructions"
                | "members"
                | "leadAgentId"
                | "isolated"
                | "browser"
                | "icon"
        )
    });
    Some(fields)
}

pub(super) fn db_error(error: rusqlite::Error) -> String {
    error.to_string()
}

fn decode_document(text: &str) -> Result<Map<String, Value>, String> {
    serde_json::from_str(text).map_err(|_| "Invalid stored channel.".into())
}

pub(crate) fn get(db: &Connection, id: &str) -> Result<Option<Map<String, Value>>, String> {
    db.query_row("SELECT document FROM channels WHERE id = ?1", [id], |row| {
        row.get::<_, String>(0)
    })
    .optional()
    .map_err(db_error)?
    .as_deref()
    .map(decode_document)
    .transpose()
}

fn require(db: &Connection, id: &str) -> Result<Map<String, Value>, String> {
    get(db, id)?.ok_or_else(|| NOT_FOUND.into())
}

pub(super) fn require_exists(db: &Connection, id: &str) -> Result<(), String> {
    if db
        .query_row("SELECT 1 FROM channels WHERE id = ?1", [id], |_| Ok(()))
        .optional()
        .map_err(db_error)?
        .is_none()
    {
        return Err(NOT_FOUND.into());
    }
    Ok(())
}

fn revision(channel: &Map<String, Value>) -> u64 {
    channel.get("revision").and_then(Value::as_u64).unwrap_or(0)
}

fn write(db: &Connection, id: &str, channel: &mut Map<String, Value>) -> Result<(), String> {
    channel.insert("revision".into(), json!(revision(channel) + 1));
    db.execute(
        "INSERT INTO channels(id, document) VALUES (?1, ?2)
         ON CONFLICT(id) DO UPDATE SET document = excluded.document",
        params![
            id,
            serde_json::to_string(channel).map_err(|error| error.to_string())?
        ],
    )
    .map_err(db_error)?;
    Ok(())
}

/// Creates a new, validated channel as part of an agent import transaction.
pub(crate) fn insert_import(db: &Connection, id: &str, fields: &Value) -> Result<u64, String> {
    let draft = draft(fields).ok_or(BAD_COMMAND)?;
    if get(db, id)?.is_some() {
        return Err(BAD_COMMAND.into());
    }
    let mut channel = update_draft(db, id, None, draft, false)?;
    write(db, id, &mut channel)?;
    Ok(revision(&channel))
}

pub(crate) use routines::insert_in as insert_import_routine;

fn list(store: &Store) -> Result<Value, String> {
    let db = store.db();
    let mut statement = db
        .prepare("SELECT document FROM channels ORDER BY rowid")
        .map_err(db_error)?;
    let mut result = Vec::new();
    for row in statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error)?
    {
        let mut channel = decode_document(&row.map_err(db_error)?)?;
        let id = channel
            .get("id")
            .and_then(Value::as_str)
            .ok_or("Invalid stored channel.")?;
        let (last_message, unread) = history::summary(&db, id)?;
        let (active_tasks, open_tasks) = routine_tasks::counts(&db, id)?;
        channel.extend([
            ("unreadCount".into(), json!(unread)),
            ("activeTasks".into(), json!(active_tasks)),
            ("openTasks".into(), json!(open_tasks)),
            ("lastMessage".into(), last_message),
            ("threads".into(), turns::threads(&db, id)?),
        ]);
        result.push(channel);
    }
    Ok(json!(result))
}

fn page(store: &Store, payload: &Value) -> Result<Value, String> {
    let id = identifier(&payload["channelId"]).ok_or(BAD_CURSOR)?;
    let before = match payload.get("beforeSequence") {
        Some(value) => Some(sequence(value).ok_or(BAD_CURSOR)? as i64),
        None => None,
    };
    let mut db = store.db();
    let tx = db.transaction().map_err(db_error)?;
    let result = history::page(&tx, id, require(&tx, id)?, before)?;
    tx.commit().map_err(db_error)?;
    Ok(result)
}

fn changed(b: &Backend, id: &str, revision: u64) {
    b.ob.event(json!({ "type": "channels-changed", "channelId": id, "revision": revision }));
}

fn update_draft(
    db: &Connection,
    id: &str,
    existing: Option<Map<String, Value>>,
    draft: Map<String, Value>,
    update_only: bool,
) -> Result<Map<String, Value>, String> {
    if existing.is_none() && update_only {
        return Err(NOT_FOUND.into());
    }
    let mut channel = existing.unwrap_or_else(|| {
        json!({
            "id": id,
            "createdAt": crate::ob::iso(now_ms()),
            "archived": false,
            "revision": 0,
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    });
    let instructions = draft["instructions"].as_str().unwrap_or_default();
    if crate::js::len(instructions) > 2_000
        && channel.get("instructions").and_then(Value::as_str) != Some(instructions)
    {
        return Err(
            "Shorten the instructions to 2,000 characters. Longer instructions are not saved."
                .into(),
        );
    }
    let old_members = channel.get("members").and_then(Value::as_array);
    for member in draft["members"].as_array().into_iter().flatten() {
        let member_id = &member["agentId"];
        if old_members.is_some_and(|old| old.iter().any(|item| item["agentId"] == *member_id)) {
            continue;
        }
        let found = db
            .query_row(
                "SELECT 1 FROM agents WHERE id = ?1",
                [member_id.as_str().unwrap_or_default()],
                |_| Ok(()),
            )
            .optional()
            .map_err(db_error)?
            .is_some();
        if !found {
            return Err("A channel member is unavailable.".into());
        }
    }
    let was_isolated = turns::is_isolated(&channel);
    channel.extend(draft);
    turns::retain_members(db, id, &channel, was_isolated)?;
    // An omitted browser preference is retained on edit. Removing that member disables it.
    if let Some(browser) = channel
        .get("browser")
        .filter(|browser| browser["kind"] == "member")
    {
        let member_present = channel
            .get("members")
            .and_then(Value::as_array)
            .is_some_and(|members| {
                members
                    .iter()
                    .any(|member| member["agentId"] == browser["agentId"])
            });
        if !member_present {
            channel.insert("browser".into(), json!({ "kind": "none" }));
        }
    }
    Ok(channel)
}

#[cfg(test)]
fn command(store: &Store, payload: &Value) -> Result<(String, Map<String, Value>), String> {
    apply_command(store, payload).map(|(id, channel, _)| (id, channel))
}

type CommandResult = (
    String,
    Map<String, Value>,
    Option<routine_tasks::InterruptedDelivery>,
);

fn apply_command(store: &Store, payload: &Value) -> Result<CommandResult, String> {
    let id = identifier(&payload["channelId"]).ok_or(BAD_COMMAND)?;
    let operation = identifier(&payload["operationId"]).ok_or(BAD_COMMAND)?;
    let kind = payload["type"].as_str().ok_or(BAD_COMMAND)?;
    let draft = match kind {
        "save" => Some(draft(&payload["draft"]).ok_or(BAD_COMMAND)?),
        "restore" | "archive" => None,
        "read" if sequence(&payload["throughSequence"]).is_some() => None,
        "send" | "request" if valid_execution_command(kind, payload) => None,
        _ if routine_tasks::is_control(kind) && valid_execution_command(kind, payload) => None,
        _ => return Err(BAD_COMMAND.into()),
    };

    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    if kind == "request" {
        let mut channel = require(&tx, id)?;
        if routine_tasks::bind_request(&tx, &channel, id, operation, payload)? {
            write(&tx, id, &mut channel)?;
        }
        tx.commit().map_err(db_error)?;
        return Ok((id.into(), channel, None));
    }
    let applied_channel = tx
        .query_row(
            "SELECT channel_id FROM channel_commands WHERE operation_id = ?1",
            [operation],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(db_error)?;
    if let Some(applied_channel) = applied_channel {
        if applied_channel != id {
            return Err(BAD_COMMAND.into());
        }
        let mut channel = require(&tx, id)?;
        if kind == "send" && turns::retry(&tx, id, operation, payload)? {
            write(&tx, id, &mut channel)?;
        }
        tx.commit().map_err(db_error)?;
        return Ok((id.into(), channel, None));
    }
    let mut interrupted = None;
    let mut channel = if let Some(draft) = draft {
        update_draft(&tx, id, get(&tx, id)?, draft, payload["update"] == true)?
    } else {
        let mut channel = require(&tx, id)?;
        match kind {
            "send" => history::send(&tx, id, &channel, operation, payload)?,
            "read" => history::mark_read(
                &tx,
                id,
                sequence(&payload["throughSequence"]).ok_or(BAD_COMMAND)? as i64,
            )?,
            "archive" | "restore" => {
                if kind == "archive" && turns::busy(&tx, id, None, true)? {
                    return Err(
                        "Wait until the work in this channel stops before archiving it.".into(),
                    );
                }
                channel.insert("archived".into(), json!(kind == "archive"));
            }
            _ if routine_tasks::is_control(kind) => {
                interrupted = routine_tasks::control(&tx, &channel, id, operation, kind, payload)?;
            }
            _ => return Err(BAD_COMMAND.into()),
        }
        channel
    };
    if kind != "read" {
        write(&tx, id, &mut channel)?;
    }
    tx.execute(
        "INSERT INTO channel_commands(operation_id, channel_id) VALUES (?1, ?2)",
        params![operation, id],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok((id.into(), channel, interrupted))
}

fn delete(store: &Store, id: &str) -> Result<u64, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let channel = require(&tx, id)?;
    if compaction::has_reserved_session(&tx, id)? {
        return Err("Wait until the channel finishes compacting before deleting it.".into());
    }
    tx.execute("DELETE FROM channels WHERE id = ?1", [id])
        .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(revision(&channel) + 1)
}

fn folder_input(payload: &Value) -> Result<(&str, &str), String> {
    let id = identifier(&payload["channelId"]).ok_or(BAD_FOLDER)?;
    let path = bounded(&payload["path"], PATH_LIMIT)
        .filter(|path| !path.is_empty())
        .ok_or(BAD_FOLDER)?;
    Ok((id, path))
}

fn folder_paths(channel: &Map<String, Value>) -> Vec<String> {
    channel
        .get("folders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect()
}

fn folder_list(paths: &[String]) -> Value {
    let folders: Vec<Value> = paths
        .iter()
        .map(|path| json!({ "path": path, "found": is_directory(path) }))
        .collect();
    json!({ "folders": folders })
}

/// Atomically update the current folder list after checking permissions against the latest channel.
fn change_folders(
    store: &Store,
    id: &str,
    picked: &str,
    add: bool,
) -> Result<(Value, Option<u64>), String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut channel = require(&tx, id)?;
    let old = folder_paths(&channel);
    let (mut result, folders) = if add {
        let (result, folders) = check_folder_add(&tx, &channel, &old, picked)?;
        let Some(folders) = folders else {
            return Ok((result, None));
        };
        (result, folders)
    } else {
        let result = json!({ "outcome": "removed", "path": picked });
        let folders: Vec<_> = old
            .iter()
            .filter(|path| path.as_str() != picked)
            .cloned()
            .collect();
        if folders == old {
            return Ok((with_folder_list(result, &old), None));
        }
        (result, folders)
    };
    if folders.is_empty() {
        channel.remove("folders");
    } else {
        channel.insert("folders".into(), json!(folders));
    }
    write(&tx, id, &mut channel)?;
    tx.commit().map_err(db_error)?;
    result["list"] = folder_list(&folders);
    Ok((result, Some(revision(&channel))))
}

fn with_folder_list(mut outcome: Value, paths: &[String]) -> Value {
    outcome["list"] = folder_list(paths);
    outcome
}

fn check_folder_add(
    db: &Connection,
    channel: &Map<String, Value>,
    current: &[String],
    picked: &str,
) -> Result<(Value, Option<Vec<String>>), String> {
    if !is_directory(picked) {
        let change = json!({ "outcome": "refused", "path": picked, "refusal": "missing" });
        return Ok((with_folder_list(change, current), None));
    }
    let path = real_folder(picked);
    if let Some(parent) = current.iter().find(|parent| inside(parent, &path)) {
        let change = json!({ "outcome": "covered", "path": path, "folder": parent });
        return Ok((with_folder_list(change, current), None));
    }
    let mut roots = vec![real_folder(&crate::paths::shared().to_string_lossy())];
    let mut workspace = db
        .prepare("SELECT workspace FROM agents WHERE id = ?1")
        .map_err(db_error)?;
    for member in channel
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(root) = workspace
            .query_row([member["agentId"].as_str().unwrap_or_default()], |row| {
                row.get::<_, String>(0)
            })
            .optional()
            .map_err(db_error)?
        {
            roots.push(real_folder(&root));
        }
    }
    if is_protected(&path, &roots) {
        let change = json!({ "outcome": "refused", "path": path, "refusal": "protected" });
        return Ok((with_folder_list(change, current), None));
    }
    let (replaced, mut kept): (Vec<_>, Vec<_>) = current
        .iter()
        .cloned()
        .partition(|existing| inside(&path, existing));
    if kept.len() >= FOLDER_LIMIT {
        let change = json!({ "outcome": "refused", "path": path, "refusal": "limit" });
        return Ok((with_folder_list(change, current), None));
    }
    let change = json!({ "outcome": "added", "path": path, "replaced": replaced });
    kept.push(path);
    Ok((change, Some(kept)))
}

fn folder_change(b: &Backend, id: &str, path: &str, add: bool) -> Result<Value, String> {
    let (result, revision) = change_folders(&b.store, id, path, add)?;
    if let Some(revision) = revision {
        changed(b, id, revision);
    }
    Ok(result)
}

fn choose_folder(b: &Backend, id: &str) -> Result<Value, String> {
    let channel = require(&b.store.db(), id)?;
    let name = channel
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let title = if crate::tray::portuguese_in(&b.store) {
        format!("Escolha uma pasta para {name}")
    } else {
        format!("Choose a folder for {name}")
    };
    if let Some(path) = pick_folder(b, &title, None) {
        return folder_change(b, id, &path, true);
    }
    let current = require(&b.store.db(), id)?;
    Ok(json!({ "outcome": "cancelled", "list": folder_list(&folder_paths(&current)) }))
}

fn image_url(id: &str, version: &str, mime: &str) -> String {
    let base = if cfg!(windows) {
        "http://openbot-avatar.localhost"
    } else {
        "openbot-avatar://localhost"
    };
    // Put the identifier in the query so punctuation, Unicode, dots and slashes round-trip.
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("id", id)
        .append_pair("v", version)
        .append_pair("type", mime)
        .finish();
    format!("{base}/channel?{query}")
}

fn set_image(store: &Store, id: &str, input: &Value) -> Result<Map<String, Value>, String> {
    let parsed = if input.is_null() {
        None
    } else {
        let mime = input["mimeType"].as_str().ok_or(BAD_IMAGE)?;
        let content = crate::js::bytes(&input["bytes"]).ok_or(BAD_IMAGE)?;
        if !crate::agent_duplicate::valid_image(mime, &content) {
            return Err(BAD_IMAGE.into());
        }
        Some((mime, content))
    };
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut channel = require(&tx, id)?;
    let image = if let Some((mime, content)) = parsed {
        let version = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO channel_images(channel_id, version, mime_type, content) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(channel_id) DO UPDATE SET version = excluded.version,
             mime_type = excluded.mime_type, content = excluded.content",
            params![id, version, mime, content],
        )
        .map_err(db_error)?;
        json!(image_url(id, &version, mime))
    } else {
        tx.execute("DELETE FROM channel_images WHERE channel_id = ?1", [id])
            .map_err(db_error)?;
        Value::Null
    };
    channel.insert("imageUrl".into(), image);
    write(&tx, id, &mut channel)?;
    tx.commit().map_err(db_error)?;
    Ok(channel)
}

pub fn serve_image(store: &Store, uri: &str) -> Option<(u16, Option<String>, Vec<u8>)> {
    let url = url::Url::parse(uri).ok()?;
    if url.path() != "/channel" {
        return None;
    }
    let pairs: std::collections::HashMap<_, _> = url.query_pairs().collect();
    if let Some(((id, version), mime)) = pairs.get("id").zip(pairs.get("v")).zip(pairs.get("type"))
        && let Ok((mime, content)) = store.db().query_row(
            "SELECT mime_type, content FROM channel_images WHERE channel_id = ?1 AND version = ?2 AND mime_type = ?3",
            params![id.as_ref(), version.as_ref(), mime.as_ref()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
    {
        return Some((200, Some(mime), content));
    }
    Some((404, None, b"Not found".to_vec()))
}

pub fn handle(
    b: &Backend,
    name: &str,
    payload: &Value,
    server_id: Option<&Value>,
) -> Option<Result<Value, String>> {
    if !name.starts_with("agent:channels:")
        && !name.starts_with("agent:channel-folders:")
        && !name.starts_with("agent:channel-memories:")
        && !name.starts_with("agent:channel-routines:")
    {
        return None;
    }
    if let Some(server_id) = server_id {
        match required(server_id, "serverId", 128) {
            Ok("local") => {}
            Ok(_) => return Some(Err("Remote server not found.".into())),
            Err(error) => return Some(Err(error)),
        }
    }
    Some(match name {
        "agent:channels:list" => list(&b.store),
        "agent:channels:read" => page(&b.store, payload),
        "agent:channels:command" => {
            let kind = payload["type"].as_str().unwrap_or_default();
            let task_control = routine_tasks::is_control(kind);
            let result = {
                let _dispatch = task_control.then(|| b.ob.rt.dispatch());
                apply_command(&b.store, payload).map(|(id, channel, interrupted)| {
                    if let Some(delivery) = interrupted {
                        b.ob.rt.cancel_delivery(&delivery.lane, delivery.item);
                    }
                    (id, channel)
                })
            };
            result.map(|(id, channel)| {
                changed(b, &id, revision(&channel));
                if kind == "save" || task_control {
                    b.ob.event(json!({ "type": "channel-routines-changed", "channelId": id }));
                }
                if matches!(kind, "send" | "restore") || task_control {
                    b.ob.rt.notify();
                }
                if matches!(kind, "save" | "archive" | "restore") || task_control {
                    crate::routines::arm();
                }
                Value::Object(channel)
            })
        }
        "agent:channels:delete-message" => {
            history::delete_message(&b.store, payload).map(|(id, revision)| {
                changed(b, id, revision);
                Value::Null
            })
        }
        "agent:channels:clear-context" | "agent:channels:delete-history" => {
            required(payload, "channelId", 128).and_then(|id| {
                let revision = if name == "agent:channels:clear-context" {
                    history::clear_context(&b.store, id)?
                } else {
                    history::delete_history(&b.store, id)?
                };
                if let Some(revision) = revision {
                    changed(b, id, revision);
                    if name == "agent:channels:delete-history" {
                        b.ob.event(json!({ "type": "channel-routines-changed", "channelId": id }));
                    }
                }
                Ok(Value::Null)
            })
        }
        "agent:channels:compact-availability" => {
            required(payload, "channelId", 128).and_then(|id| {
                compaction::available(&b.store, id)
                    .map(|available| json!({ "available": available }))
            })
        }
        "agent:channels:compact-context" => required(payload, "channelId", 128)
            .and_then(|id| compaction::compact(&b.ob.rt, id).map(|()| Value::Null)),
        "agent:channels:delete" => required(payload, "channelId", 128).and_then(|id| {
            changed(b, id, delete(&b.store, id)?);
            Ok(Value::Null)
        }),
        "agent:channels:set-image" => (|| {
            if !payload.is_object() {
                return Err("Invalid channel image request.".into());
            }
            let id = required(&payload["channelId"], "channelId", 128)?;
            let input = payload.get("image").ok_or(BAD_IMAGE)?;
            let channel = set_image(&b.store, id, input)?;
            changed(b, id, revision(&channel));
            Ok(Value::Object(channel))
        })(),
        "agent:channel-folders:list" => required(payload, "channelId", 128).and_then(|id| {
            let channel = require(&b.store.db(), id)?;
            Ok(folder_list(&folder_paths(&channel)))
        }),
        "agent:channel-folders:choose" => {
            required(payload, "channelId", 128).and_then(|id| choose_folder(b, id))
        }
        "agent:channel-folders:add" => {
            folder_input(payload).and_then(|(id, path)| folder_change(b, id, path, true))
        }
        "agent:channel-folders:remove" => {
            folder_input(payload).and_then(|(id, path)| folder_change(b, id, path, false))
        }
        "agent:channel-folders:browse" => {
            let valid = identifier(&payload["channelId"]).is_some()
                && payload.get("path").is_some_and(|path| {
                    path.is_null() || bounded(path, PATH_LIMIT).is_some_and(|path| !path.is_empty())
                });
            Err(if valid {
                "This folder is not available on the host computer."
            } else {
                BAD_FOLDER
            }
            .into())
        }
        _ => {
            if name.starts_with("agent:channel-routines:") {
                return routines::handle(b, name, payload);
            }
            return crate::channel_memories::handle(b, name, payload);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn channel_draft() -> Value {
        json!({
            "name": "project",
            "title": "Project",
            "instructions": "Keep decisions up to date.",
            "members": [],
            "leadAgentId": null,
        })
    }

    fn save(store: &Store, draft: Value, operation: &str) -> Result<Map<String, Value>, String> {
        command(
            store,
            &json!({ "type": "save", "channelId": "channel-1", "operationId": operation, "draft": draft }),
        )
        .map(|(_, channel)| channel)
    }

    fn text_command(operation: &str, text: &str) -> Value {
        json!({
            "type": "send", "channelId": "channel-1", "operationId": operation,
            "text": text, "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [],
        })
    }

    #[test]
    fn sends_replies_and_applies_history_actions_to_the_same_local_history() {
        let store = Store::memory();
        save(&store, channel_draft(), "create").unwrap();
        let read = json!({ "channelId": "channel-1" });
        let first_post = text_command("post-1", "First post");
        command(&store, &first_post).unwrap();
        command(&store, &first_post).unwrap();
        let first = page(&store, &read).unwrap()["messages"][0].clone();
        let first_id = first["id"].as_str().unwrap();
        let mut reply = text_command("post-2", "A reply");
        reply["replyToMessageId"] = json!(first_id);
        command(&store, &reply).unwrap();
        let before = page(&store, &read).unwrap();
        assert_eq!(before["messages"].as_array().unwrap().len(), 2);
        assert_eq!(
            before["messages"][1]["message"]["replyToMessageId"],
            first_id
        );
        assert_eq!(list(&store).unwrap()[0]["lastMessage"]["text"], "A reply");

        let revision = history::clear_context(&store, "channel-1")
            .unwrap()
            .unwrap();
        assert_eq!(history::clear_context(&store, "channel-1").unwrap(), None);
        let reset = page(&store, &read).unwrap();
        assert_eq!(reset["channel"]["revision"], revision);
        assert_eq!(reset["messages"][0], first);
        assert_eq!(
            reset["messages"][2]["message"]["itemType"],
            crate::ob::CONTEXT_RESET
        );
        assert_eq!(reset["throughSequence"], 3);
        assert_eq!(list(&store).unwrap()[0]["unreadCount"], 0);

        let target = json!({ "channelId": "channel-1", "messageId": first_id });
        history::delete_message(&store, &target).unwrap();
        assert!(history::delete_message(&store, &target).is_err());
        assert_eq!(
            page(&store, &read).unwrap()["messages"][0]["id"],
            before["messages"][1]["id"]
        );
        reply["operationId"] = json!("post-3");
        assert!(command(&store, &reply).is_err());

        history::delete_history(&store, "channel-1")
            .unwrap()
            .unwrap();
        assert_eq!(history::delete_history(&store, "channel-1").unwrap(), None);
        let empty = page(&store, &read).unwrap();
        assert_eq!(empty["messages"], json!([]));
        assert_eq!(empty["throughSequence"], 0);
        assert_eq!(list(&store).unwrap()[0]["lastMessage"], Value::Null);
        command(&store, &first_post).unwrap();
        assert_eq!(page(&store, &read).unwrap()["messages"], json!([]));
        command(&store, &text_command("post-4", "After deletion")).unwrap();
        assert_eq!(page(&store, &read).unwrap()["messages"][0]["sequence"], 4);
    }

    #[test]
    fn pages_history_and_rejects_cross_channel_and_archived_changes() {
        let store = Store::memory();
        save(&store, channel_draft(), "create").unwrap();
        command(&store, &json!({ "type": "save", "channelId": "other", "operationId": "create-other", "draft": channel_draft() })).unwrap();
        for sequence in 1..=102 {
            command(&store, &text_command(&format!("post-{sequence}"), "Text")).unwrap();
        }
        let first = page(&store, &json!({ "channelId": "channel-1" })).unwrap();
        assert_eq!(first["olderCursor"], 3);
        assert_eq!(first["olderCount"], 2);
        assert_eq!(first["messages"].as_array().unwrap().len(), 100);
        let older = page(
            &store,
            &json!({ "channelId": "channel-1", "beforeSequence": first["olderCursor"] }),
        )
        .unwrap();
        assert_eq!(older["throughSequence"], 102);
        assert_eq!(older["olderCursor"], Value::Null);
        assert_eq!(older["messages"].as_array().unwrap().len(), 2);

        let target = json!({ "channelId": "other", "messageId": older["messages"][0]["id"] });
        assert!(history::delete_message(&store, &target).is_err());
        let mut send = text_command("post-other", "Text");
        send["channelId"] = json!("other");
        send["replyToMessageId"] = older["messages"][0]["id"].clone();
        assert!(command(&store, &send).is_err());
        send["replyToMessageId"] = Value::Null;
        store
            .db()
            .execute(
                "INSERT INTO agents(id, name, provider, workspace, created_at) VALUES ('worker', 'Worker', 'codex', '.', 0)",
                [],
            )
            .unwrap();
        send["recipientAgentId"] = json!("worker");
        assert_eq!(
            command(&store, &send).unwrap_err(),
            "A channel member is unavailable."
        );
        let mut draft = channel_draft();
        draft["members"] = json!([{ "agentId": "worker" }]);
        command(&store, &json!({ "type": "save", "channelId": "other", "operationId": "add-member", "draft": draft })).unwrap();
        assert!(command(&store, &send).is_ok());
        assert_eq!(
            page(&store, &json!({ "channelId": "other" })).unwrap()["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        command(
            &store,
            &json!({ "type": "archive", "channelId": "channel-1", "operationId": "archive" }),
        )
        .unwrap();
        assert_eq!(
            history::clear_context(&store, "channel-1").unwrap_err(),
            ARCHIVED
        );
        assert_eq!(
            history::delete_history(&store, "channel-1").unwrap_err(),
            ARCHIVED
        );
        assert_eq!(
            command(&store, &text_command("archived-post", "Text")).unwrap_err(),
            ARCHIVED
        );
        assert_eq!(
            page(&store, &json!({ "channelId": "channel-1" })).unwrap()["throughSequence"],
            102
        );
    }

    #[test]
    fn persists_channel_settings_and_deduplicates_replayed_commands() {
        let store = Store::memory();
        let initial = save(&store, channel_draft(), "save-1").unwrap();
        assert_eq!(initial["id"], "channel-1");
        assert_eq!(initial["revision"], 1);
        assert_eq!(initial["archived"], false);
        let mut draft = channel_draft();
        draft["title"] = json!("Current project");
        let changed = save(&store, draft, "save-2").unwrap();
        assert_eq!(changed["title"], "Current project");
        assert_eq!(changed["createdAt"], initial["createdAt"]);
        assert_eq!(changed["revision"], 2);
        assert_eq!(save(&store, channel_draft(), "save-1").unwrap(), changed);
        assert_eq!(list(&store).unwrap()[0]["title"], "Current project");
        let page = page(&store, &json!({ "channelId": "channel-1" })).unwrap();
        assert_eq!(page["channel"], Value::Object(changed));
        assert_eq!(page["throughSequence"], 0);
    }

    #[test]
    fn validates_draft_members_and_legacy_purpose() {
        let store = Store::memory();
        let mut draft = channel_draft();
        draft["members"] = json!([{ "agentId": "unknown" }]);
        assert_eq!(
            save(&store, draft.clone(), "save-1").unwrap_err(),
            "A channel member is unavailable.",
        );
        draft["members"] = json!([]);
        draft["instructions"] = json!("🙂".repeat(1001));
        assert_eq!(
            save(&store, draft, "save-1").unwrap_err(),
            "Shorten the instructions to 2,000 characters. Longer instructions are not saved.",
        );
        let legacy = json!({
            "name": "legacy",
            "purpose": "Legacy instructions",
            "members": [],
            "leadAgentId": null,
            "revision": 9000,
        });
        let channel = save(&store, legacy, "save-1").unwrap();
        assert_eq!(channel["instructions"], "Legacy instructions");
        assert_eq!(channel["title"], "");
        assert_eq!(channel["revision"], 1);
        assert!(!channel.contains_key("purpose"));
    }

    #[test]
    fn archive_restore_and_delete_keep_channel_state_consistent() {
        let store = Store::memory();
        save(&store, channel_draft(), "save-1").unwrap();
        let archive =
            json!({ "type": "archive", "channelId": "channel-1", "operationId": "archive-1" });
        let restore =
            json!({ "type": "restore", "channelId": "channel-1", "operationId": "restore-1" });
        assert_eq!(command(&store, &archive).unwrap().1["archived"], true);
        assert_eq!(command(&store, &restore).unwrap().1["archived"], false);
        assert_eq!(command(&store, &archive).unwrap().1["revision"], 3);
        assert_eq!(delete(&store, "channel-1").unwrap(), 4);
        assert_eq!(delete(&store, "channel-1").unwrap_err(), NOT_FOUND);
        assert!(list(&store).unwrap().as_array().unwrap().is_empty());
        // Resetting this id after deleting its channel must not resurrect a receipt.
        assert_eq!(
            save(&store, channel_draft(), "save-1").unwrap()["revision"],
            1
        );
    }

    #[test]
    fn validates_unavailable_commands_without_changing_channel_state() {
        let store = Store::memory();
        let saved = save(&store, channel_draft(), "save-1").unwrap();
        let mut send = json!({
            "type": "send",
            "channelId": "channel-1",
            "operationId": "send-1",
            "text": "",
            "recipientAgentId": null,
            "replyToMessageId": null,
            "attachmentDraftIds": ["draft-1", "draft-1"],
        });
        assert_eq!(command(&store, &send).unwrap_err(), BAD_COMMAND);
        send["attachmentDraftIds"] = json!(["draft-1"]);
        assert_eq!(command(&store, &send).unwrap_err(), EXECUTION_UNAVAILABLE);
        assert_eq!(require(&store.db(), "channel-1").unwrap(), saved);
    }

    #[test]
    fn versioned_image_survives_restart_and_removal_invalidates_its_url() {
        let root = std::env::temp_dir().join(format!("openrust-channel-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("channels.sqlite");
        let store = Store::open(&path).unwrap();
        let id = "./á/b?#";
        command(
            &store,
            &json!({ "type": "save", "channelId": id, "operationId": "save", "draft": channel_draft() }),
        )
        .unwrap();
        let signature = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        let image = json!({
            "mimeType": "image/png",
            "bytes": { "__openrustBytes": base64::engine::general_purpose::STANDARD.encode(signature) },
        });
        let saved = set_image(&store, id, &image).unwrap();
        let uri = saved["imageUrl"].as_str().unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            serve_image(&store, uri),
            Some((200, Some("image/png".into()), signature.into())),
        );
        assert_eq!(
            set_image(&store, id, &Value::Null).unwrap()["imageUrl"],
            Value::Null
        );
        assert_eq!(serve_image(&store, uri).unwrap().0, 404);
        drop(store);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn adding_a_parent_replaces_the_covered_folders() {
        let store = Store::memory();
        save(&store, channel_draft(), "save-1").unwrap();
        let parent =
            std::env::temp_dir().join(format!("openrust-channel-folders-{}", Uuid::new_v4()));
        let child = parent.join("nested");
        std::fs::create_dir_all(&child).unwrap();
        let parent_input = parent.to_str().unwrap();
        let child_input = child.to_str().unwrap();
        let (added, first_revision) =
            change_folders(&store, "channel-1", child_input, true).unwrap();
        let child_path = added["path"].as_str().unwrap();
        assert_eq!(first_revision, Some(2));
        let (replaced, second_revision) =
            change_folders(&store, "channel-1", parent_input, true).unwrap();
        let parent_path = replaced["path"].as_str().unwrap();
        assert_eq!(second_revision, Some(3));
        assert_eq!(replaced["replaced"], json!([child_path]));
        let (covered, revision) = change_folders(&store, "channel-1", child_input, true).unwrap();
        assert_eq!(revision, None);
        assert_eq!(covered["folder"], parent_path);
        let (removed, third_revision) =
            change_folders(&store, "channel-1", parent_path, false).unwrap();
        assert_eq!(removed["list"]["folders"], json!([]));
        assert_eq!(third_revision, Some(4));
        std::fs::remove_dir(child).unwrap();
        std::fs::remove_dir(parent).unwrap();
    }
}
