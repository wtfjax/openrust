//! OpenBot v1 history index and text messages for the local main conversation.

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const PART_MESSAGES: usize = 200;
const PART_BYTES: u64 = 64 * 1024 * 1024;
const MESSAGE_LIMIT: usize = 200_000;

pub(super) fn export(
    db: &Connection,
    agent: &str,
    prefix: &str,
    mut entry: impl FnMut(String, &Value) -> Result<(), String>,
) -> Result<Option<String>, String> {
    let mut stmt = db
        .prepare(
            "SELECT id, role, CASE WHEN length(CAST(content AS BLOB)) <= ?2 THEN content END,
                    created_at, ext_id, reply_to FROM messages
             WHERE agent_id=?1 AND role IN ('user', 'assistant', 'agent', 'error')
             ORDER BY id",
        )
        .map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query(params![agent, PART_BYTES as i64])
        .map_err(|e| e.to_string())?;
    let folder = format!("{prefix}/history");
    let mut parts = Vec::new();
    let mut messages = Vec::with_capacity(PART_MESSAGES);
    let mut bytes = 2;
    let mut mapped = HashMap::new();
    let mut count = 0;
    let mut flush = |messages: &mut Vec<Value>| -> Result<(), String> {
        if !messages.is_empty() {
            let path = format!("{folder}/chat-1-{}.json", parts.len() + 1);
            entry(path.clone(), &json!(std::mem::take(messages)))?;
            parts.push(path);
        }
        Ok(())
    };
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        count += 1;
        if count > MESSAGE_LIMIT {
            return Err("The main conversation exceeds the transfer message limit.".into());
        }
        let id: i64 = row.get(0).map_err(|e| e.to_string())?;
        let role: String = row.get(1).map_err(|e| e.to_string())?;
        let text: String = row
            .get::<_, Option<String>>(2)
            .map_err(|e| e.to_string())?
            .ok_or("A history message exceeds the transfer entry limit.")?;
        let stamp: i64 = row.get(3).map_err(|e| e.to_string())?;
        let external: Option<String> = row.get(4).map_err(|e| e.to_string())?;
        let reply: Option<String> = row.get(5).map_err(|e| e.to_string())?;
        let message_id = format!("m{id}");
        let author = if role == "error" {
            "assistant"
        } else {
            role.as_str()
        };
        let status = if role == "error" {
            "failed"
        } else {
            "completed"
        };
        let mut message = json!({
            "id": message_id, "author": author, "source": author, "status": status,
            "createdAt": crate::ob::iso(stamp), "text": text,
        });
        if let Some(target) = reply.as_deref().and_then(|reply| mapped.get(reply)) {
            message["replyToMessageId"] = json!(target);
        }
        let old_id = external
            .filter(|id| crate::js::len(id) <= 128)
            .unwrap_or_else(|| message_id.clone());
        let json_bytes = message.to_string().len() as u64;
        if json_bytes + 2 > PART_BYTES {
            return Err("A history message exceeds the transfer entry limit.".into());
        }
        let extra = json_bytes + u64::from(!messages.is_empty());
        if messages.len() == PART_MESSAGES || bytes + extra > PART_BYTES {
            flush(&mut messages)?;
            bytes = 2;
        }
        bytes += json_bytes + u64::from(!messages.is_empty());
        mapped.insert(old_id, message_id);
        messages.push(message);
    }
    flush(&mut messages)?;
    if parts.is_empty() {
        return Ok(None);
    }
    let index = format!("{folder}/index.json");
    entry(
        index.clone(),
        &json!({
            "threads": [{
                "main":true, "title":"", "titleSource":"agent", "origin":"user",
                "archived":false, "routineKey":null, "parts":parts,
            }],
            "files":[],
        }),
    )?;
    Ok(Some(index))
}

fn document(bytes: Vec<u8>) -> Result<Value, String> {
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
        .map_err(|_| "A conversation history entry contains invalid JSON.".into())
}

/// Returns true when the archive contains details outside the local text subset.
pub(crate) fn restore(
    db: &Connection,
    agent: &str,
    key: &str,
    index: &str,
    mut read: impl FnMut(&str, u64) -> Result<Option<Vec<u8>>, String>,
) -> Result<bool, String> {
    let folder = format!("agents/{key}/history/");
    let in_folder = |path: &str| path.starts_with(&folder) && super::transfer_path(path);
    if !in_folder(index) {
        return Err("The history index is outside the selected agent's history folder.".into());
    }
    let mut read_document = |path: &str| {
        let bytes = read(path, PART_BYTES)?
            .ok_or("A conversation history entry is missing or too large.")?;
        document(bytes)
    };
    let index = read_document(index)?;
    let threads = index["threads"]
        .as_array()
        .ok_or("Invalid conversation history index.")?;
    let files = index["files"]
        .as_array()
        .ok_or("Invalid conversation history file list.")?;
    let mut main = threads.iter().filter(|thread| thread["main"] == true);
    let Some(thread) = main.next() else {
        return Ok(!threads.is_empty() || !files.is_empty());
    };
    if main.next().is_some() {
        return Err(
            "The transfer ZIP has more than one main conversation for the same agent.".into(),
        );
    }
    let parts = thread["parts"]
        .as_array()
        .ok_or("Invalid main conversation parts.")?;
    let mut skipped = threads.len() > 1 || !files.is_empty();
    let mut seen_paths = HashSet::new();
    let mut ids = HashMap::new();
    let mut count = 0;
    let mut insert = db
        .prepare_cached(
            "INSERT INTO messages(agent_id, role, author, content, created_at, ext_id, reply_to)
         VALUES (?1, ?2, '', ?3, ?4, ?5, ?6)",
        )
        .map_err(|e| e.to_string())?;
    for part in parts {
        let path = part
            .as_str()
            .filter(|path| in_folder(path) && *path != folder && seen_paths.insert(*path))
            .ok_or("A conversation history part is unsafe or duplicated.")?;
        let values = read_document(path)?;
        let messages = values
            .as_array()
            .ok_or("A conversation history part is not a list.")?;
        count += messages.len();
        if count > MESSAGE_LIMIT {
            return Err("The main conversation exceeds the transfer message limit.".into());
        }
        for message in messages {
            let status = message["status"].as_str();
            let role = match (message["author"].as_str(), status) {
                (Some("assistant"), Some("failed" | "interrupted")) => "error",
                (Some(role @ ("user" | "assistant" | "agent")), Some("completed")) => role,
                _ => {
                    skipped = true;
                    continue;
                }
            };
            let old = crate::agent_profile::identifier(&message["id"])
                .ok_or("A history message has an invalid ID.")?;
            let text = message["text"]
                .as_str()
                .ok_or("A history message has invalid text.")?;
            let stamp = message["createdAt"]
                .as_str()
                .and_then(crate::schedule::parse_instant)
                .ok_or("A history message has an invalid timestamp.")?;
            let reply = message["replyToMessageId"]
                .as_str()
                .and_then(|target| ids.get(target));
            skipped |= message["replyToMessageId"].is_string() && reply.is_none()
                || message.get("attachments").is_some()
                || message.get("voiceRecording").is_some()
                || message.get("exchange").is_some()
                || message.get("trace").is_some();
            let new_id = format!("history-{}", uuid::Uuid::new_v4());
            insert
                .execute(params![agent, role, text, stamp, new_id, reply])
                .map_err(|e| e.to_string())?;
            if ids.insert(old.to_owned(), new_id).is_some() {
                return Err("A conversation contains a duplicate message ID.".into());
            }
        }
    }
    Ok(skipped)
}
