use super::{ARCHIVED, EXECUTION_UNAVAILABLE, db_error, require, required, revision, write};
use crate::ob::{CONTEXT_RESET, LOCAL_SERVER, iso};
use crate::store::{Agent, Message, Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use uuid::Uuid;

const PAGE_SIZE: usize = 100;
const MESSAGE_MISSING: &str = "This message is not in the chat.";
const MESSAGE_BUSY: &str = "This message is part of a running turn. Delete it when the turn ends.";

fn decode(document: String) -> Result<Value, String> {
    serde_json::from_str(&document).map_err(|_| "Invalid stored channel message.".into())
}

pub(super) fn last_visible_sequence(db: &Connection, id: &str) -> Result<i64, String> {
    db.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM channel_messages WHERE channel_id = ?1",
        [id],
        |row| row.get(0),
    )
    .map_err(db_error)
}

pub(super) fn window(
    db: &Connection,
    id: &str,
    before: Option<i64>,
    after: i64,
) -> Result<(Vec<Value>, bool), String> {
    let mut statement = db
        .prepare(
            "SELECT document FROM channel_messages WHERE channel_id = ?1 AND sequence < ?2
             AND sequence > ?3 ORDER BY sequence DESC LIMIT ?4",
        )
        .map_err(db_error)?;
    let mut messages = statement
        .query_map(
            params![id, before.unwrap_or(i64::MAX), after, PAGE_SIZE as i64 + 1],
            |row| row.get(0),
        )
        .map_err(db_error)?
        .map(|row| decode(row.map_err(db_error)?))
        .collect::<Result<Vec<_>, _>>()?;
    let has_older = messages.len() > PAGE_SIZE;
    if has_older {
        messages.pop();
    }
    messages.reverse();
    Ok((messages, has_older))
}

pub(super) fn page(
    db: &Connection,
    id: &str,
    channel: Map<String, Value>,
    before: Option<i64>,
) -> Result<Value, String> {
    let (mut messages, has_older) = window(db, id, before, 0)?;
    if messages
        .iter()
        .any(|entry| entry["message"]["delivery"]["status"] == "queued")
    {
        let positions = super::turns::queue_positions(db, id)?;
        for entry in &mut messages {
            let delivery = &mut entry["message"];
            if let Some(position) = delivery["delivery"]["id"]
                .as_str()
                .and_then(|id| positions.get(id))
            {
                delivery["delivery"]["position"] = json!(position);
            }
        }
    }
    let tasks = super::routine_tasks::for_page(db, id, &mut messages, true)?;
    let mut page = json!({
        "channel": channel,
        "messages": messages,
        "tasks": tasks,
        "olderCursor": null,
        "throughSequence": last_visible_sequence(db, id)?,
    });
    if has_older {
        let cursor = messages[0]["sequence"]
            .as_i64()
            .ok_or("Invalid message sequence.")?;
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM channel_messages WHERE channel_id = ?1 AND sequence < ?2",
                params![id, cursor],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        let oldest_at: String = db
            .query_row(
                "SELECT json_extract(document, '$.message.createdAt') FROM channel_messages
             WHERE channel_id = ?1 ORDER BY sequence LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        page["olderCursor"] = json!(cursor);
        page["olderCount"] = json!(count);
        page["oldestAt"] = json!(oldest_at);
    }
    Ok(page)
}

pub(super) fn summary(db: &Connection, id: &str) -> Result<(Value, i64), String> {
    let latest = db
        .query_row(
            "SELECT document FROM channel_messages WHERE channel_id = ?1 ORDER BY sequence DESC LIMIT 1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    let Some(document) = latest else {
        return Ok((Value::Null, 0));
    };
    let latest = decode(document)?;
    let author = &latest["author"];
    let message = &latest["message"];
    let text = message["text"].as_str().unwrap_or_default();
    let unread = db
        .query_row(
            "SELECT COUNT(*) FROM channel_messages AS message JOIN channel_history AS history
         ON history.channel_id = message.channel_id
         WHERE message.channel_id = ?1 AND message.sequence > history.read_sequence
         AND NOT (json_extract(message.document, '$.author.kind') = 'member'
                  AND json_extract(message.document, '$.author.id') = ?2)
         AND json_extract(message.document, '$.message.itemType') IS NOT ?3",
            params![id, LOCAL_SERVER, CONTEXT_RESET],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    Ok((
        json!({
            "authorName": author["name"],
            "author": { "kind": author["kind"], "id": author["id"] },
            "status": message["status"],
            "text": crate::js::slice(text, 160),
            "at": message["createdAt"],
        }),
        unread,
    ))
}

fn require_open(channel: &Map<String, Value>) -> Result<(), String> {
    if channel.get("archived").and_then(Value::as_bool) == Some(true) {
        return Err(ARCHIVED.into());
    }
    Ok(())
}

fn require_idle(db: &Connection, id: &str, error: &str) -> Result<(), String> {
    let running: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_messages WHERE channel_id = ?1
                       AND json_extract(document, '$.message.status') = 'streaming')",
            [id],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if running || super::turns::busy(db, id, None, false)? {
        return Err(error.into());
    }
    Ok(())
}

pub(super) fn message(
    db: &Connection,
    id: &str,
    message_id: &str,
) -> Result<Option<Value>, String> {
    db.query_row(
        "SELECT document FROM channel_messages WHERE channel_id = ?1 AND id = ?2",
        params![id, message_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(db_error)?
    .map(decode)
    .transpose()
}

pub(super) fn append(
    db: &Connection,
    id: &str,
    message_id: &str,
    author: Value,
    message: Value,
) -> Result<i64, String> {
    let sequence: i64 = db
        .query_row(
            "INSERT INTO channel_history (channel_id, last_sequence) VALUES (?1, 1)
         ON CONFLICT (channel_id) DO UPDATE SET last_sequence = last_sequence + 1
         RETURNING last_sequence",
            [id],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    let document = json!({
        "id": message_id,
        "channelId": id,
        "sequence": sequence,
        "author": author,
        "taskId": null,
        "superseded": false,
        "message": message,
    });
    db.execute(
        "INSERT INTO channel_messages (channel_id, sequence, id, document) VALUES (?1, ?2, ?3, ?4)",
        params![id, sequence, message_id, document.to_string()],
    )
    .map_err(db_error)?;
    Ok(sequence)
}

fn local_author() -> Value {
    json!({ "kind": "member", "id": LOCAL_SERVER, "name": "You" })
}

pub(super) fn send(
    db: &Connection,
    id: &str,
    channel: &Map<String, Value>,
    operation: &str,
    payload: &Value,
) -> Result<(), String> {
    require_open(channel)?;
    if payload["attachmentDraftIds"]
        .as_array()
        .is_some_and(|ids| !ids.is_empty())
    {
        return Err(EXECUTION_UNAVAILABLE.into());
    }
    if let Some(reply) = payload["replyToMessageId"].as_str() {
        if message(db, id, reply)?.is_none() {
            return Err("The referenced channel message is unavailable.".into());
        }
    }
    let message_id = Uuid::new_v4().to_string();
    append(
        db,
        id,
        &message_id,
        local_author(),
        json!({
            "id": message_id,
            "author": "user",
            "source": "user",
            "text": payload["text"],
            "createdAt": iso(now_ms()),
            "status": "completed",
            "replyToMessageId": payload["replyToMessageId"],
        }),
    )?;
    if let Some(agent) = payload["recipientAgentId"].as_str() {
        super::turns::enqueue(db, channel, id, agent, &message_id, operation)?;
    }
    Ok(())
}

pub(super) fn recent_for_turn(
    db: &Connection,
    channel: &str,
    agent: &str,
    before: i64,
) -> Result<Vec<Message>, String> {
    let mut statement = db.prepare(
        "SELECT entry.document FROM channel_messages AS entry WHERE entry.channel_id = ?1
         AND entry.sequence > COALESCE((SELECT reset_sequence FROM channel_history WHERE channel_id = ?1), 0)
         AND json_extract(entry.document, '$.message.status') = 'completed'
         AND json_extract(entry.document, '$.message.author') IN ('user', 'assistant')
         AND (entry.sequence < ?2 OR (
             json_extract(entry.document, '$.message.author') = 'assistant' AND EXISTS (
                 SELECT 1 FROM channel_messages AS request WHERE request.channel_id = entry.channel_id
                 AND request.id = json_extract(entry.document, '$.message.replyToMessageId') AND request.sequence < ?2
             )
         )) ORDER BY entry.sequence DESC LIMIT 40",
    ).map_err(db_error)?;
    let mut recent = Vec::new();
    for row in statement
        .query_map(params![channel, before], |row| row.get(0))
        .map_err(db_error)?
    {
        let entry = decode(row.map_err(db_error)?)?;
        let author = entry["author"]["name"].as_str().unwrap_or_default();
        let text = crate::js::slice(entry["message"]["text"].as_str().unwrap_or_default(), 2000);
        let (role, content) = match entry["message"]["author"].as_str() {
            Some("assistant") if entry["author"]["id"] == agent => ("assistant", text),
            Some("assistant") => ("agent", format!("[{author}] {text}")),
            _ => ("user", text),
        };
        recent.push(Message {
            id: entry["sequence"].as_i64().unwrap_or_default(),
            agent_id: agent.into(),
            role: role.into(),
            author: author.into(),
            content,
            created_at: 0,
            ext_id: None,
            reply_to: None,
        });
    }
    recent.reverse();
    Ok(recent)
}

pub(super) fn answer(
    db: &Connection,
    channel: &str,
    agent: &Agent,
    request: &str,
    queue_id: i64,
    text: &str,
    status: &str,
) -> Result<(), String> {
    let response = reply_id(request);
    let mut body = json!({
        "id": response, "author": "assistant", "source": "assistant", "text": text,
        "createdAt": iso(now_ms()), "status": status, "replyToMessageId": request,
        "turnId": format!("turn-{queue_id}"),
    });
    let author = json!({"kind": "agent", "id": agent.id, "name": agent.name});
    if let Some(mut entry) = message(db, channel, &response)? {
        body["createdAt"] = entry["message"]["createdAt"].take();
        entry["author"] = author;
        entry["message"] = body;
        db.execute(
            "UPDATE channel_messages SET document = ?3 WHERE channel_id = ?1 AND id = ?2",
            params![channel, response, entry.to_string()],
        )
        .map_err(db_error)?;
    } else {
        append(db, channel, &response, author, body)?;
    }
    Ok(())
}

pub(super) const REPLY_PREFIX: &str = "channel-reply-";

pub(super) fn reply_id(request: &str) -> String {
    format!("{REPLY_PREFIX}{request}")
}

pub(super) fn mark_read(db: &Connection, id: &str, through: i64) -> Result<(), String> {
    db.execute(
        "UPDATE channel_history SET read_sequence = MAX(read_sequence, MIN(last_sequence, ?2))
         WHERE channel_id = ?1",
        params![id, through],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(super) fn delete_message<'a>(
    store: &Store,
    payload: &'a Value,
) -> Result<(&'a str, u64), String> {
    if !payload.is_object() {
        return Err("Invalid message delete request.".into());
    }
    let id = required(&payload["channelId"], "channelId", 128)?;
    let message_id = required(&payload["messageId"], "messageId", 128)?;
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let entry = message(&tx, id, message_id)?.ok_or(MESSAGE_MISSING)?;
    if entry["message"]["status"] == "streaming"
        || super::turns::busy(&tx, id, Some(message_id), false)?
        || super::routine_tasks::protects_message(&tx, id, message_id)?
    {
        return Err(MESSAGE_BUSY.into());
    }
    let mut channel = require(&tx, id)?;
    super::turns::forget_failed(&tx, id, Some(message_id))?;
    tx.execute(
        "DELETE FROM channel_messages WHERE channel_id = ?1 AND id = ?2",
        params![id, message_id],
    )
    .map_err(db_error)?;
    write(&tx, id, &mut channel)?;
    tx.commit().map_err(db_error)?;
    Ok((id, revision(&channel)))
}

pub(super) fn clear_context(store: &Store, id: &str) -> Result<Option<u64>, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut channel = require(&tx, id)?;
    require_open(&channel)?;
    require_idle(
        &tx,
        id,
        "Wait until the work in this channel stops, then start a new conversation.",
    )?;
    let reset: i64 = tx
        .query_row(
            "SELECT reset_sequence FROM channel_history WHERE channel_id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?
        .unwrap_or(0);
    let latest = last_visible_sequence(&tx, id)?;
    super::turns::reset(&tx, id)?;
    if latest == 0 || latest == reset {
        tx.commit().map_err(db_error)?;
        return Ok(None);
    }
    let marker = format!("context-reset-{}", Uuid::new_v4());
    let sequence = append(
        &tx,
        id,
        &marker,
        local_author(),
        json!({
            "id": marker,
            "author": "system",
            "source": "system",
            "text": "Context cleared. A new chat starts here.",
            "createdAt": iso(now_ms()),
            "status": "completed",
            "itemType": CONTEXT_RESET,
        }),
    )?;
    tx.execute(
        "UPDATE channel_history SET reset_sequence = ?2 WHERE channel_id = ?1",
        params![id, sequence],
    )
    .map_err(db_error)?;
    write(&tx, id, &mut channel)?;
    tx.commit().map_err(db_error)?;
    Ok(Some(revision(&channel)))
}

pub(super) fn delete_history(store: &Store, id: &str) -> Result<Option<u64>, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut channel = require(&tx, id)?;
    require_open(&channel)?;
    require_idle(
        &tx,
        id,
        "Wait until the work in this channel stops, then delete its history.",
    )?;
    super::routine_tasks::finish_cleared_history(&tx, id)?;
    let removed = tx
        .execute("DELETE FROM channel_messages WHERE channel_id = ?1", [id])
        .map_err(db_error)?;
    super::turns::reset(&tx, id)?;
    if removed == 0 {
        tx.commit().map_err(db_error)?;
        return Ok(None);
    }
    tx.execute(
        "UPDATE channel_history SET read_sequence = last_sequence, reset_sequence = last_sequence
         WHERE channel_id = ?1",
        [id],
    )
    .map_err(db_error)?;
    write(&tx, id, &mut channel)?;
    tx.commit().map_err(db_error)?;
    Ok(Some(revision(&channel)))
}
