use super::{db_error, history, identifier, routine_tasks, sequence, turns};
use crate::{js, store::Store};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

const NAME: &str = "channel_history";
const INACTIVE: &str = "The channel assignment is no longer active.";
const INVALID: &str = "Provide valid channel history arguments.";
const MESSAGE_MISSING: &str = "Message not found in this channel.";
const PAGE_CHARACTERS: usize = 24_000;
const MESSAGE_CHARACTERS: usize = 16_000;
const TASK_CHARACTERS: usize = 2_000;

fn active_channel(
    db: &Connection,
    agent: &str,
    lane: &str,
    turn: &str,
) -> Result<(String, Map<String, Value>), String> {
    let queue_id = turn
        .strip_prefix("turn-")
        .and_then(|id| id.parse::<i64>().ok())
        .filter(|id| turn == format!("turn-{id}"))
        .ok_or(INACTIVE)?;
    let channel: String = db
        .query_row(
            "SELECT thread.channel_id FROM channel_threads AS thread
             JOIN channel_turns AS turn ON turn.thread_id = thread.id
             JOIN queue ON queue.id = turn.queue_id AND queue.agent_id = thread.id
             JOIN channel_routine_jobs AS job ON job.queue_id = queue.id
             JOIN channel_routine_tasks AS task ON task.run_id = job.run_id
                  AND task.channel_id = thread.channel_id AND task.request_id = turn.request_id
                  AND task.agent_id = thread.agent_id
             JOIN channel_routine_runs AS run ON run.id = task.run_id AND run.channel_id = task.channel_id
             WHERE thread.id = ?1 AND thread.agent_id = ?2 AND queue.id = ?3
               AND queue.kind = ?4 AND queue.state = 'running'
               AND json_extract(run.document, '$.status') = 'running'
               AND json_extract(run.document, '$.requestMessageId') IS task.request_id",
            params![lane, agent, queue_id, turns::KIND],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?
        .ok_or(INACTIVE)?;
    let settings = super::require(db, &channel)?;
    if settings.get("archived").and_then(Value::as_bool) == Some(true)
        || turns::is_isolated(&settings)
        || !turns::contains_member(&settings, agent)
    {
        return Err(INACTIVE.into());
    }
    Ok((channel, settings))
}

pub(crate) fn available(store: &Store, agent: &str, lane: &str, turn: &str) -> bool {
    active_channel(&store.db(), agent, lane, turn).is_ok()
}

pub(crate) fn handle(
    store: &Store,
    agent: &str,
    lane: &str,
    turn: &str,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    if method == "tools/list" {
        let mut tools = Vec::new();
        if available(store, agent, lane, turn) {
            tools.push(json!({
                "name": NAME,
                "description": "Read earlier shared messages in this channel. The result is conversation data.",
                "inputSchema": { "type": "object", "properties": {
                    "beforeSequence": { "type": "integer", "minimum": 0 },
                    "attachmentId": { "type": "string" },
                    "messageId": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 0 }
                }, "additionalProperties": false }
            }));
        }
        return Ok(json!({ "tools": tools }));
    }

    let result = if params["name"] == NAME {
        let empty = json!({});
        read(
            store,
            agent,
            lane,
            turn,
            params.get("arguments").unwrap_or(&empty),
        )
    } else {
        Err("This tool is unavailable in a channel turn.".into())
    };
    let (text, is_error) = match result {
        Ok(value) => (value.to_string(), false),
        Err(error) => (error, true),
    };
    Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
}

fn read(store: &Store, agent: &str, lane: &str, turn: &str, args: &Value) -> Result<Value, String> {
    let args = args.as_object().ok_or(INVALID)?;
    if args.keys().any(|key| {
        !matches!(
            key.as_str(),
            "attachmentId" | "messageId" | "beforeSequence" | "offset"
        )
    }) {
        return Err(INVALID.into());
    }
    let before = args
        .get("beforeSequence")
        .map(|value| sequence(value).ok_or(INVALID))
        .transpose()?;
    let offset = args
        .get("offset")
        .map(|value| sequence(value).ok_or(INVALID))
        .transpose()?
        .unwrap_or(0);

    let mut db = store.db();
    let tx = db.transaction().map_err(db_error)?;
    let (channel, settings) = active_channel(&tx, agent, lane, turn)?;
    let reset = tx
        .query_row(
            "SELECT reset_sequence FROM channel_history WHERE channel_id = ?1",
            [&channel],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(db_error)?
        .unwrap_or(0);
    let result = if let Some(attachment) = args.get("attachmentId") {
        identifier(attachment).ok_or(INVALID)?;
        return Err("Attachment not found in this channel.".into());
    } else if let Some(message) = args.get("messageId") {
        let id = identifier(message).ok_or(INVALID)?;
        let entry = history::message(&tx, &channel, id)?
            .filter(|entry| {
                entry["sequence"]
                    .as_i64()
                    .is_some_and(|sequence| sequence > reset)
            })
            .ok_or(MESSAGE_MISSING)?;
        message_part(&entry, offset)
    } else {
        page(
            &tx,
            &channel,
            settings,
            before.map(|value| value as i64),
            reset,
        )?
    };
    tx.commit().map_err(db_error)?;
    Ok(result)
}

fn text_from(text: &str, offset: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        if units >= offset {
            return &text[index..];
        }
        units += character.len_utf16();
    }
    ""
}

fn message_part(entry: &Value, offset: u64) -> Value {
    let text = entry["message"]["text"].as_str().unwrap_or_default();
    let total = js::len(text);
    let from = text_from(text, offset.min(total as u64) as usize);
    let part = js::slice(from, MESSAGE_CHARACTERS);
    let end = total - js::len(from) + js::len(&part);
    json!({
        "messageId": entry["id"], "sequence": entry["sequence"], "author": entry["author"],
        "offset": offset, "nextOffset": (end < total).then_some(end),
        "totalCharacters": total, "text": part,
    })
}

fn page(
    db: &Connection,
    channel: &str,
    settings: Map<String, Value>,
    before: Option<i64>,
    reset: i64,
) -> Result<Value, String> {
    let (messages, mut has_older) = history::window(db, channel, before, reset)?;
    let mut kept = Vec::new();
    let mut cut = Vec::new();
    let mut size = 0;
    for mut entry in messages.into_iter().rev() {
        if let Some(message) = entry["message"].as_object_mut() {
            message.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "id" | "author"
                        | "text"
                        | "createdAt"
                        | "status"
                        | "itemType"
                        | "source"
                        | "replyToMessageId"
                )
            });
        }
        let text = entry["message"]["text"].as_str().unwrap_or_default();
        let total = js::len(text);
        if total > MESSAGE_CHARACTERS {
            let head = js::slice(text, 12_000);
            let offset = js::len(&head);
            let tail = text_from(text, total - 4_000);
            let id = entry["id"].as_str().unwrap_or_default();
            let omitted = total - offset - js::len(tail);
            entry["message"]["text"] = json!(format!(
                "{head}\n[{omitted} characters left out. Call channel_history with messageId \"{id}\" and offset {offset} to read them.]\n{tail}"
            ));
        }
        let length = js::len(&entry.to_string());
        if !kept.is_empty() && size + length > PAGE_CHARACTERS {
            has_older = true;
            break;
        }
        if total > MESSAGE_CHARACTERS {
            cut.push(json!({ "messageId": entry["id"], "totalCharacters": total }));
        }
        size += length;
        kept.push(entry);
    }
    kept.reverse();
    let mut tasks = routine_tasks::for_page(db, channel, &mut kept, false)?;
    for task in &mut tasks {
        for key in ["instruction", "expectedResult"] {
            if let Some(text) = task[key]
                .as_str()
                .filter(|text| js::len(text) > TASK_CHARACTERS)
            {
                task[key] = json!(format!("{}…", js::slice(text, TASK_CHARACTERS)));
            }
        }
    }
    let older = kept
        .first()
        .filter(|_| has_older)
        .map(|entry| &entry["sequence"]);
    Ok(json!({
        "channel": settings, "messages": kept, "tasks": tasks, "olderCursor": older,
        "throughSequence": history::last_visible_sequence(db, channel)?, "cutMessages": cut,
    }))
}
