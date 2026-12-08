//! What the person has read, deleting a chat message, and searching chats: a port of OpenBot's
//! ConversationReadStore and ConversationReader (conversation-read-store.ts,
//! conversation-reader.ts, conversation-read.ts), MessageDeletion (message-deletion.ts with the
//! refusal texts of message-delete-refusal.ts) and the message search (conversation-message-search.ts)
//! with their input checks (agent-inputs.ts).
//!
//! OpenRust has one local reader, so each agent's chat keeps one read cursor: the id of the last
//! message read. Chats from before this cursor existed start as read up to their latest message,
//! as OpenBot's migration baseline does.

use crate::ob::Ob;
use crate::store::{Message, Store};
use base64::Engine;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS conversation_reads (
    agent_id TEXT PRIMARY KEY,
    through_message_id TEXT,
    updated_at TEXT NOT NULL
);
"#;

const IDENTIFIER_LIMIT: usize = 128;
const MESSAGE_TEXT_LIMIT: usize = 100_000;
const BOUNDARY_UNAVAILABLE: &str = "The read boundary is no longer available.";

/// Creates the cursor table; chats that already exist start read up to their latest message.
pub fn migrate(conn: &Connection) {
    let fresh = conn
        .prepare("SELECT 1 FROM conversation_reads LIMIT 0")
        .is_err();
    let _ = conn.execute_batch(SCHEMA);
    if fresh {
        let _ = conn.execute(
            "INSERT OR IGNORE INTO conversation_reads (agent_id, through_message_id, updated_at)
             SELECT a.id, (SELECT COALESCE(m.ext_id, 'm' || m.id) FROM messages m WHERE m.agent_id = a.id ORDER BY m.id DESC LIMIT 1), ?1
             FROM agents a",
            [crate::ob::iso(crate::store::now_ms())],
        );
    }
}

pub fn forget(conn: &Connection, agent: &str) {
    let _ = conn.execute(
        "DELETE FROM conversation_reads WHERE agent_id = ?1",
        [agent],
    );
}

/// The stored cursor: `None` when none was saved, `Some(None)` when nothing was read.
fn stored(store: &Store, agent: &str) -> Option<Option<String>> {
    store
        .db()
        .query_row(
            "SELECT through_message_id FROM conversation_reads WHERE agent_id = ?1",
            [agent],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
}

fn save(store: &Store, agent: &str, through: Option<&str>) {
    if stored(store, agent).as_ref().map(|s| s.as_deref()) == Some(through) {
        return;
    }
    let _ = store.db().execute(
        "INSERT INTO conversation_reads (agent_id, through_message_id, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (agent_id) DO UPDATE SET through_message_id = excluded.through_message_id, updated_at = excluded.updated_at",
        params![agent, through, crate::ob::iso(crate::store::now_ms())],
    );
}

/// itemTypeCountsAsUnread for the item types OpenRust shows.
fn counts_as_unread(item_type: Option<&str>) -> bool {
    const EXCLUDED: [&str; 2] = ["commentary", crate::ob::CONTEXT_RESET];
    const PREFIXES: [&str; 2] = ["routine-event:", "routine-run-event:"];
    match item_type {
        None => true,
        Some(t) => !EXCLUDED.contains(&t) && !PREFIXES.iter().any(|p| t.starts_with(p)),
    }
}

/// stateFromSnapshot.
fn state_of(messages: &[Value], through: Option<&str>) -> Value {
    let start = through
        .and_then(|t| messages.iter().position(|m| m["id"] == t))
        .map(|i| i + 1)
        .unwrap_or(0);
    let unread: Vec<&Value> = messages[start.min(messages.len())..]
        .iter()
        .filter(|m| {
            m["author"] != "user"
                && m["status"] != "streaming"
                && counts_as_unread(m["itemType"].as_str())
        })
        .collect();
    json!({
        "unreadCount": unread.len(),
        "firstUnreadMessageId": unread.first().map(|m| m["id"].clone()),
        "throughMessageId": through,
    })
}

fn messages_of(ob: &Ob, agent: &str) -> Vec<Value> {
    ob.snapshot(agent)["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// readStateForThread: a cursor on a message that is gone moves to the latest message.
pub fn read_state(ob: &Ob, agent: &str) -> Value {
    let messages = messages_of(ob, agent);
    read_state_in(ob, agent, &messages)
}

fn read_state_in(ob: &Ob, agent: &str, messages: &[Value]) -> Value {
    if crate::tasks::lane_agent(&ob.store, agent).is_none() {
        return json!({ "unreadCount": 0, "firstUnreadMessageId": Value::Null, "throughMessageId": Value::Null });
    }
    let latest = messages
        .last()
        .and_then(|m| m["id"].as_str())
        .map(str::to_string);
    let through = match stored(&ob.store, agent) {
        None => {
            save(&ob.store, agent, None);
            None
        }
        Some(Some(id))
            if !messages.iter().any(|m| m["id"] == id.as_str())
                && message_exists(&ob.store, agent, &id) =>
        {
            Some(id)
        }
        Some(Some(id)) if !messages.iter().any(|m| m["id"] == id.as_str()) => {
            save(&ob.store, agent, latest.as_deref());
            latest
        }
        Some(through) => through,
    };
    state_of(messages, through.as_deref())
}

fn message_exists(store: &Store, agent: &str, id: &str) -> bool {
    crate::message_marks::message(store, agent, id).is_some()
}

fn invalidated(ob: &Ob, agent: &str) {
    // A task's read cursor changes go out as agent-thread-reads-changed, by its caller.
    if crate::tasks::task(&ob.store, agent).is_some() {
        return;
    }
    let revision = ob.snapshot(agent)["revision"].clone();
    ob.event(json!({ "type": "conversation-invalidated", "agentId": agent, "revision": revision }));
}

/// markThreadRead for a chat or a task's lane.
pub fn mark_lane_read(ob: &Ob, lane: &str, through: Option<&str>) -> Result<Value, String> {
    mark_read(ob, lane, through)
}

/// ConversationReader.markRead: the cursor never moves back.
fn mark_read(ob: &Ob, agent: &str, through: Option<&str>) -> Result<Value, String> {
    crate::tasks::lane_agent(&ob.store, agent).ok_or_else(|| format!("Unknown agent: {agent}"))?;
    let messages = messages_of(ob, agent);
    let previous = read_state_in(ob, agent, &messages)["throughMessageId"]
        .as_str()
        .map(str::to_string);
    let position = |id: &str| messages.iter().position(|m| m["id"] == id);
    if let Some(t) = through {
        if position(t).is_none() {
            return Ok(read_state_in(ob, agent, &messages));
        }
    }
    let requested = through.and_then(position);
    let kept = previous
        .as_deref()
        .filter(|p| match (position(p), requested) {
            (Some(_), None) => true,
            (Some(s), Some(r)) => s > r,
            _ => false,
        });
    let next = kept
        .map(str::to_string)
        .or_else(|| through.map(str::to_string));
    save(&ob.store, agent, next.as_deref());
    if next != previous {
        invalidated(ob, agent);
    }
    Ok(state_of(&messages, next.as_deref()))
}

/// ConversationReader.markUnread: unread from a message on.
fn mark_unread(ob: &Ob, agent: &str, from: &str) -> Result<Value, String> {
    ob.store
        .agent(agent)
        .ok_or_else(|| format!("Unknown agent: {agent}"))?;
    let messages = messages_of(ob, agent);
    let index = messages
        .iter()
        .position(|m| m["id"] == from)
        .ok_or(BOUNDARY_UNAVAILABLE)?;
    let through = index
        .checked_sub(1)
        .and_then(|i| messages[i]["id"].as_str())
        .map(str::to_string);
    save(&ob.store, agent, through.as_deref());
    invalidated(ob, agent);
    Ok(state_of(&messages, through.as_deref()))
}

fn list_reads(ob: &Ob) -> Value {
    let mut out = serde_json::Map::new();
    for agent in ob.store.agents() {
        out.insert(agent.id.clone(), read_state(ob, &agent.id));
    }
    Value::Object(out)
}

// ---- deleting a message --------------------------------------------------------

/// MessageDeletion.delete for the person, who may delete any message.
fn delete_message(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid message delete request.".into());
    }
    let agent = required(&p["agentId"], "agentId", IDENTIFIER_LIMIT)?;
    let message_id = required(&p["messageId"], "messageId", IDENTIFIER_LIMIT)?;
    let task = match p.get("taskId") {
        None => None,
        Some(t) => Some(required(t, "taskId", IDENTIFIER_LIMIT)?),
    };
    let not_found = || "This message is not in the chat.".to_string();
    if ob.store.agent(&agent).is_none() {
        return Err(not_found());
    }
    // A task's message is kept under the task's lane.
    let owner = agent.clone();
    let agent = match &task {
        Some(t) => {
            crate::tasks::require(&ob.store, &owner, t)
                .map_err(|_| not_found())?
                .id
        }
        None => agent,
    };
    let message = crate::message_marks::message(&ob.store, &agent, &message_id)
        .filter(|m| m.role != "tool")
        .ok_or_else(not_found)?;
    if busy(ob, &agent, &message) {
        return Err("This message is part of a running turn. Delete it when the turn ends.".into());
    }
    let _ = ob
        .store
        .db()
        .execute("DELETE FROM messages WHERE id = ?1", [message.id]);
    {
        let db = ob.store.db();
        let _ = db.execute(
            "DELETE FROM message_reactions WHERE agent_id = ?1 AND message_id = ?2",
            params![agent, message_id],
        );
        let _ = db.execute(
            "DELETE FROM message_pins WHERE agent_id = ?1 AND message_id = ?2",
            params![agent, message_id],
        );
        if let Some(n) = message_id
            .strip_prefix('q')
            .and_then(|n| n.parse::<i64>().ok())
        {
            let _ = db.execute(
                "DELETE FROM queue WHERE id = ?1 AND agent_id = ?2 AND state = 'failed'",
                params![n, agent],
            );
        }
    }
    match crate::tasks::task(&ob.store, &agent) {
        Some(t) => crate::tasks::conversation(ob, &t),
        None => ob.event(json!({ "type": "conversation", "snapshot": ob.snapshot(&agent) })),
    }
    ob.event(json!({ "type": "message-pins-changed", "agentId": owner }));
    Ok(Value::Null)
}

/// `#busy`: the running turn's own messages, and messages still waiting to run.
fn busy(ob: &Ob, agent: &str, message: &Message) -> bool {
    let live = ob.rt.live(agent);
    let id = message
        .ext_id
        .clone()
        .unwrap_or_else(|| format!("m{}", message.id));
    if live
        .as_ref()
        .is_some_and(|l| id == format!("q{}", l.item_id))
    {
        return true;
    }
    // Lines after the running turn's message belong to that turn.
    if let Some(l) = &live {
        let started: Option<i64> = ob
            .store
            .db()
            .query_row(
                "SELECT id FROM messages WHERE agent_id = ?1 AND ext_id = ?2",
                params![agent, format!("q{}", l.item_id)],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if started.is_some_and(|s| message.id > s) {
            return true;
        }
    }
    id.strip_prefix('q')
        .and_then(|n| n.parse::<i64>().ok())
        .is_some_and(|n| {
            ob.store
                .db()
                .query_row(
                    "SELECT 1 FROM queue WHERE id = ?1 AND state IN ('pending', 'running')",
                    [n],
                    |_| Ok(()),
                )
                .is_ok()
        })
}

// ---- search --------------------------------------------------------------------

pub(crate) fn encode_cursor(offset: usize) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(json!({ "version": 1, "offset": offset }).to_string())
}

pub(crate) fn decode_cursor(cursor: &str) -> Result<usize, String> {
    let invalid = || "The conversation search cursor is invalid.".to_string();
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor.trim_end_matches('='))
        .map_err(|_| invalid())?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if v["version"] != 1 {
        return Err(invalid());
    }
    v["offset"]
        .as_u64()
        .filter(|o| *o <= 9_007_199_254_740_991)
        .map(|o| o as usize)
        .ok_or_else(invalid)
}

fn escape_like(s: &str) -> String {
    s.chars().fold(String::new(), |mut out, c| {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

/// normalizeSearchQuery.
fn normalize(query: &str) -> String {
    crate::js::trim(query)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// runMessageSearch over the chat lines a person can read; newest first.
fn search(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid conversation search request.".into());
    }
    let query = p["query"].as_str().ok_or("query is required.")?;
    if crate::js::len(query) > MESSAGE_TEXT_LIMIT {
        return Err("query is too long.".into());
    }
    if crate::js::trim(query).is_empty() {
        return Err("A search query is required.".into());
    }
    let limit = match &p["limit"] {
        Value::Null => 100,
        v => v
            .as_u64()
            .filter(|n| (1..=100).contains(n) && v.as_f64().is_some_and(|f| f.fract() == 0.0))
            .ok_or("The conversation page limit must be between 1 and 100.")? as usize,
    };
    let agent = match p.get("agentId") {
        None => None,
        Some(a) => Some(required(a, "agentId", IDENTIFIER_LIMIT)?),
    };
    let offset = match p.get("cursor") {
        None => 0,
        Some(c) => decode_cursor(&required(c, "cursor", 2048)?)?,
    };
    let normalized = normalize(query);
    let longest = normalized.split(' ').fold("", |a, t| {
        if t.chars().count() > a.chars().count() {
            t
        } else {
            a
        }
    });
    let rows: Vec<Message> = {
        let db = ob.store.db();
        let mut st = db
            .prepare(
                "SELECT id, agent_id, role, author, content, created_at, ext_id, reply_to FROM messages
                 WHERE role IN ('user', 'agent', 'assistant', 'error', 'system')
                   AND LOWER(content) LIKE ?1 ESCAPE '\\'
                   AND (?2 IS NULL OR agent_id = ?2)
                 ORDER BY created_at DESC, id DESC",
            )
            .map_err(|e| e.to_string())?;
        st.query_map(params![format!("%{}%", escape_like(longest)), agent], |r| {
            Ok(Message {
                id: r.get(0)?,
                agent_id: r.get(1)?,
                role: r.get(2)?,
                author: r.get(3)?,
                content: r.get(4)?,
                created_at: r.get(5)?,
                ext_id: r.get(6)?,
                reply_to: r.get(7)?,
            })
        })
        .map_err(|e| e.to_string())?
        .flatten()
        .collect()
    };
    let matches: Vec<Message> = rows
        .into_iter()
        .filter(|m| {
            let content = crate::attention::plain(m);
            let collapsed = content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            content.to_ascii_lowercase().contains(&normalized) || collapsed.contains(&normalized)
        })
        .filter(|m| !(m.role == "system" && m.content == crate::ob::CONTEXT_RESET))
        .collect();
    let total = matches.len();
    let results: Vec<Value> = matches
        .iter()
        .skip(offset)
        .take(limit)
        .filter_map(|m| {
            let agent = ob.store.agent(&m.agent_id)?;
            let message = ob.convert(&agent, m, "")?;
            Some(json!({ "agentId": m.agent_id, "message": message }))
        })
        .collect();
    let next = offset + results.len();
    Ok(
        json!({ "results": results, "total": total, "nextCursor": (next < total).then(|| encode_cursor(next)) }),
    )
}

fn required(v: &Value, field: &str, max: usize) -> Result<String, String> {
    let s = v
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(s) > max {
        return Err(format!("{field} is too long."));
    }
    Ok(s.to_string())
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:list-conversation-reads" => Ok(list_reads(ob)),
        "agent:mark-conversation-read" => (|| {
            if !p.is_object() {
                return Err("Invalid conversation read request.".to_string());
            }
            let through = match &p["throughMessageId"] {
                Value::Null => None,
                Value::String(_) => Some(required(
                    &p["throughMessageId"],
                    "throughMessageId",
                    IDENTIFIER_LIMIT,
                )?),
                _ => return Err("Invalid conversation read boundary.".into()),
            };
            let agent = required(&p["agentId"], "agentId", IDENTIFIER_LIMIT)?;
            mark_read(ob, &agent, through.as_deref())
        })(),
        "agent:mark-conversation-unread" => (|| {
            if !p.is_object() {
                return Err("Invalid conversation unread request.".to_string());
            }
            let agent = required(&p["agentId"], "agentId", IDENTIFIER_LIMIT)?;
            let from = required(&p["fromMessageId"], "fromMessageId", IDENTIFIER_LIMIT)?;
            mark_unread(ob, &agent, &from)
        })(),
        "agent:delete-conversation-message" => delete_message(ob, p),
        "agent:search-conversation-messages" => search(ob, p),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_counts_and_cursors() {
        let msgs = vec![
            json!({ "id": "q1", "author": "user", "status": "completed" }),
            json!({ "id": "m2", "author": "assistant", "status": "completed" }),
            json!({ "id": "m3", "author": "system", "status": "completed", "itemType": "routine-event:x" }),
            json!({ "id": "m4", "author": "assistant", "status": "completed" }),
        ];
        assert_eq!(state_of(&msgs, None)["unreadCount"], 2);
        assert_eq!(state_of(&msgs, None)["firstUnreadMessageId"], "m2");
        assert_eq!(state_of(&msgs, Some("m2"))["unreadCount"], 1);
        assert_eq!(state_of(&msgs, Some("m4"))["unreadCount"], 0);
        assert_eq!(decode_cursor(&encode_cursor(40)).unwrap(), 40);
        assert!(decode_cursor("nope").is_err());
        assert_eq!(normalize("  Olá   Mundo "), "olá mundo");
        assert_eq!(escape_like("50%_a\\"), "50\\%\\_a\\\\");
    }
}
