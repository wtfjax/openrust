//! Reactions, pinned messages and replies in an agent's chat: a port of OpenBot's
//! `AgentService.setMessageReaction` (agent-service.ts), the reaction parts of MailboxStore and
//! MailboxSync (mailbox-store.ts, mailbox-sync.ts), MessagePins (message-pins.ts, its database
//! queries in pinned-thread-messages.ts and the refusal texts in message-pin-refusal.ts), and the
//! reply framing of `deliveryPromptInput` (delivery-content.ts).
//!
//! OpenRust has no tasks yet, so only the agent's own chat holds pins; a pin for a task is
//! refused as a message that is not in the chat, as OpenBot refuses one for an unknown task.

use crate::ob::Ob;
use crate::store::{Message, Store};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS message_reactions (
    agent_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    actor TEXT NOT NULL,
    emoji TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (agent_id, message_id, actor)
);
CREATE TABLE IF NOT EXISTS message_pins (
    agent_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    pinned_at TEXT NOT NULL,
    pinned_by TEXT NOT NULL,
    PRIMARY KEY (agent_id, message_id)
);
"#;

/// MESSAGE_PINS_LIMIT, MESSAGE_PINS_LIST_LIMIT, MESSAGE_PIN_TEXT_LIMIT.
const PINS_LIMIT: i64 = 50;
const PINS_LIST_LIMIT: i64 = 200;
const PIN_TEXT_LIMIT: usize = 1_000;
const IDENTIFIER_LIMIT: usize = 128;

const PIN_NOT_FOUND: &str = "The message to pin is not in this chat.";
const PIN_LIMIT: &str = "This chat has 50 pinned messages. Unpin one before you pin another.";
const MESSAGE_UNAVAILABLE: &str = "The message is no longer available.";

/// Adds the reply columns to databases made before replies.
pub fn migrate(conn: &Connection) {
    let _ = conn.execute_batch(SCHEMA);
    if conn
        .prepare("SELECT reply_to FROM messages LIMIT 0")
        .is_err()
    {
        let _ = conn.execute_batch("ALTER TABLE messages ADD COLUMN reply_to TEXT; ALTER TABLE queue ADD COLUMN reply_to TEXT;");
    }
}

/// The SQL that matches a message row to its conversation id (`q<delivery>` or `m<row>`).
const ID_MATCH: &str = "(m.ext_id = ?2 OR (m.ext_id IS NULL AND 'm' || m.id = ?2))";

/// readConversationMessages for one id.
pub fn message(store: &Store, agent: &str, id: &str) -> Option<Message> {
    let db = store.db();
    db.query_row(
        &format!(
            "SELECT m.id, m.agent_id, m.role, m.author, m.content, m.created_at, m.ext_id, m.reply_to
             FROM messages AS m WHERE m.agent_id = ?1 AND {ID_MATCH} ORDER BY m.id DESC LIMIT 1"
        ),
        params![agent, id],
        |r| {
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
        },
    )
    .optional()
    .ok()
    .flatten()
}

// ---- replies -----------------------------------------------------------------

pub fn set_queue_reply(store: &Store, queue_id: i64, reply_to: &str) {
    let _ = store.db().execute(
        "UPDATE queue SET reply_to = ?2 WHERE id = ?1",
        params![queue_id, reply_to],
    );
}

pub fn queue_reply(store: &Store, queue_id: i64) -> Option<String> {
    store
        .db()
        .query_row(
            "SELECT reply_to FROM queue WHERE id = ?1",
            [queue_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
}

/// Carries a claimed message's reply target onto its chat line.
pub fn claimed(store: &Store, queue_id: i64, message_row: i64) -> Option<String> {
    let reply = queue_reply(store, queue_id)?;
    let _ = store.db().execute(
        "UPDATE messages SET reply_to = ?2 WHERE id = ?1",
        params![message_row, reply],
    );
    Some(reply)
}

/// The prompt for a reply from the user (deliveryPromptInput).
pub fn reply_prompt(store: &Store, agent: &str, reply_to: &str, text: &str) -> String {
    let referenced = message(store, agent, reply_to)
        .filter(|m| m.role != "tool")
        .map(|m| m.content)
        .unwrap_or_else(|| "(The referenced message is unavailable.)".into());
    [
        format!("The user is replying to message {reply_to}."),
        "--- referenced message ---".into(),
        referenced,
        "--- user reply ---".into(),
        if text.is_empty() {
            "(The reply contains attachments only.)".into()
        } else {
            text.to_string()
        },
    ]
    .join("\n")
}

/// The reply target of a message being sent: `replyToMessageId` (parseSendMessage).
pub fn reply_target(p: &Value) -> Result<Option<String>, String> {
    match &p["replyToMessageId"] {
        Value::Null => Ok(None),
        Value::String(s) if crate::js::len(s) <= IDENTIFIER_LIMIT => {
            Ok(Some(crate::js::trim(s).to_string()).filter(|s| !s.is_empty()))
        }
        _ => Err("Invalid reply target.".into()),
    }
}

// ---- reactions ---------------------------------------------------------------

/// isMessageReaction: exactly one emoji.
fn is_reaction(s: &str) -> bool {
    emojis::get(s).is_some()
}

fn actor_json(actor: &str) -> Value {
    match actor.strip_prefix("agent:") {
        Some(id) => json!({ "kind": "agent", "agentId": id }),
        None => json!({ "kind": "user" }),
    }
}

/// reactionsFor: the user's reaction first, then agents by id.
fn reactions_for(store: &Store, agent: &str) -> HashMap<String, Vec<(String, String)>> {
    let mut out: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let db = store.db();
    let Ok(mut st) = db.prepare(
        "SELECT message_id, actor, emoji FROM message_reactions WHERE agent_id = ?1 ORDER BY rowid",
    ) else {
        return out;
    };
    let rows = st.query_map([agent], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    });
    for (message, actor, emoji) in rows.into_iter().flatten().flatten() {
        out.entry(message).or_default().push((actor, emoji));
    }
    for list in out.values_mut() {
        list.sort_by(|a, b| match (a.0 == "user", b.0 == "user") {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (true, true) => std::cmp::Ordering::Equal,
            _ => a.0.cmp(&b.0),
        });
    }
    out
}

/// Puts each message's reactions on it, as MailboxSync does for every snapshot.
pub fn decorate(store: &Store, agent: &str, messages: &mut [Value]) {
    let reactions = reactions_for(store, agent);
    for m in messages {
        let list = m["id"].as_str().and_then(|id| reactions.get(id));
        let mine = list
            .and_then(|l| l.iter().find(|(a, _)| a == "user"))
            .map(|(_, e)| e.clone());
        let json_list: Vec<Value> = list
            .map(|l| {
                l.iter()
                    .map(|(a, e)| json!({ "emoji": e, "actor": actor_json(a) }))
                    .collect()
            })
            .unwrap_or_default();
        m["reactions"] = json!(json_list);
        m["reaction"] = json!(mine);
    }
}

fn reaction_for(store: &Store, agent: &str, message: &str) -> Option<String> {
    store
        .db()
        .query_row(
            "SELECT emoji FROM message_reactions WHERE agent_id = ?1 AND message_id = ?2 AND actor = 'user'",
            params![agent, message],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
}

fn save_reaction(store: &Store, agent: &str, message: &str, emoji: Option<&str>) {
    let db = store.db();
    let _ = match emoji {
        None => db.execute(
            "DELETE FROM message_reactions WHERE agent_id = ?1 AND message_id = ?2 AND actor = 'user'",
            params![agent, message],
        ),
        Some(e) => db.execute(
            "INSERT INTO message_reactions (agent_id, message_id, actor, emoji, updated_at) VALUES (?1, ?2, 'user', ?3, ?4)
             ON CONFLICT (agent_id, message_id, actor) DO UPDATE SET emoji = excluded.emoji, updated_at = excluded.updated_at",
            params![agent, message, e, crate::ob::iso(crate::store::now_ms())],
        ),
    };
}

/// setMessageReaction: a new reaction on a finished answer also goes to the agent, as a reply.
fn set_reaction(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid message reaction request.".into());
    }
    let emoji = match &p["emoji"] {
        Value::Null => None,
        Value::String(s) if is_reaction(s) => Some(s.clone()),
        _ => return Err("Invalid message reaction.".into()),
    };
    let agent = required(&p["agentId"], "agentId", IDENTIFIER_LIMIT)?;
    let message_id = required(&p["messageId"], "messageId", IDENTIFIER_LIMIT)?;
    ob.store
        .agent(&agent)
        .ok_or_else(|| format!("Unknown agent: {agent}"))?;
    let message = message(&ob.store, &agent, &message_id)
        .filter(|m| m.role != "tool")
        .ok_or_else(|| MESSAGE_UNAVAILABLE.to_string())?;
    let previous = reaction_for(&ob.store, &agent, &message_id);
    let answer = (message.role == "assistant" && emoji.is_some() && emoji != previous)
        .then(|| emoji.clone())
        .flatten();
    save_reaction(&ob.store, &agent, &message_id, emoji.as_deref());
    ob.event(json!({ "type": "conversation", "snapshot": ob.snapshot(&agent) }));
    if let Some(answer) = answer {
        let sent =
            ob.send(&json!({ "agentId": agent, "text": answer, "replyToMessageId": message_id }));
        if let Err(e) = sent {
            save_reaction(&ob.store, &agent, &message_id, previous.as_deref());
            ob.event(json!({ "type": "conversation", "snapshot": ob.snapshot(&agent) }));
            return Err(e);
        }
    }
    Ok(Value::Null)
}

// ---- pins --------------------------------------------------------------------

/// canPin: not a system line, not a reply still streaming.
fn can_pin(m: &Message) -> bool {
    matches!(
        m.role.as_str(),
        "user"
            | "agent"
            | "assistant"
            | "error"
            | crate::tasks::REPORT_KIND
            | crate::routines::ROUTINE_ROLE
    )
}

fn message_json_id(m: &Message) -> String {
    m.ext_id.clone().unwrap_or_else(|| format!("m{}", m.id))
}

/// pinnedMessage.
fn pinned_json(m: &Message, pinned_at: &str, pinned_by: &str) -> Value {
    let author = if matches!(m.role.as_str(), "user" | crate::routines::ROUTINE_ROLE) {
        "user"
    } else {
        "agent"
    };
    let sender_agent = (m.role == "agent").then(|| m.author.clone());
    let text: String = crate::js::trim(&m.content)
        .chars()
        .take(PIN_TEXT_LIMIT)
        .collect();
    json!({
        "messageId": message_json_id(m),
        "taskId": Value::Null,
        "threadTitle": Value::Null,
        "pinnedAt": pinned_at,
        "pinnedBy": serde_json::from_str::<Value>(pinned_by).unwrap_or_else(|_| json!({ "kind": "person", "sender": Value::Null })),
        "author": author,
        "sender": Value::Null,
        "senderAgentId": sender_agent,
        "createdAt": crate::ob::iso(m.created_at),
        "text": text,
    })
}

/// MessagePins.list: newest pin first; pins of deleted messages drop out.
pub fn list_pins(store: &Store, agent: &str) -> Value {
    if store.agent(agent).is_none() {
        return json!({ "agentId": agent, "pins": [] });
    }
    let rows: Vec<(String, String, String)> = {
        let db = store.db();
        let Ok(mut st) = db.prepare(
            "SELECT message_id, pinned_at, pinned_by FROM message_pins WHERE agent_id = ?1 ORDER BY pinned_at DESC, rowid DESC LIMIT ?2",
        ) else {
            return json!({ "agentId": agent, "pins": [] });
        };
        st.query_map(params![agent, PINS_LIST_LIMIT], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    };
    let pins: Vec<Value> = rows
        .iter()
        .filter_map(|(id, at, by)| {
            let mut m = message(store, agent, id).filter(can_pin)?;
            if m.role == "agent" {
                m.author = store
                    .agent_by_name(&m.author)
                    .map(|a| a.id)
                    .unwrap_or_default();
                if m.author.is_empty() {
                    m.role = "user".into();
                }
            }
            Some(pinned_json(&m, at, by))
        })
        .collect();
    json!({ "agentId": agent, "pins": pins })
}

fn pin_count(store: &Store, agent: &str) -> i64 {
    let ids: Vec<String> = {
        let db = store.db();
        let Ok(mut st) = db.prepare("SELECT message_id FROM message_pins WHERE agent_id = ?1")
        else {
            return 0;
        };
        st.query_map([agent], |r| r.get(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    };
    ids.iter()
        .filter(|id| message(store, agent, id).is_some())
        .count() as i64
}

/// MessagePins.set for a person.
fn set_pinned(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() || !p["pinned"].is_boolean() {
        return Err("Invalid pinned.".into());
    }
    let agent = required(&p["agentId"], "agentId", IDENTIFIER_LIMIT)?;
    let task = match p.get("taskId") {
        None => None,
        Some(t) => Some(required(t, "taskId", IDENTIFIER_LIMIT)?),
    };
    let message_id = required(&p["messageId"], "messageId", IDENTIFIER_LIMIT)?;
    let pinned = p["pinned"].as_bool().unwrap_or(false);
    if ob.store.agent(&agent).is_none() || task.is_some() {
        return Err(PIN_NOT_FOUND.into());
    }
    let current = ob
        .store
        .db()
        .query_row(
            "SELECT 1 FROM message_pins WHERE agent_id = ?1 AND message_id = ?2",
            params![agent, message_id],
            |_| Ok(()),
        )
        .optional()
        .ok()
        .flatten()
        .is_some();
    if !pinned {
        if current {
            let _ = ob.store.db().execute(
                "DELETE FROM message_pins WHERE agent_id = ?1 AND message_id = ?2",
                params![agent, message_id],
            );
            pins_changed(ob, &agent);
        }
        return Ok(list_pins(&ob.store, &agent));
    }
    let Some(message) = message(&ob.store, &agent, &message_id).filter(can_pin) else {
        return Err(PIN_NOT_FOUND.into());
    };
    if !current {
        if pin_count(&ob.store, &agent) >= PINS_LIMIT {
            return Err(PIN_LIMIT.into());
        }
        let _ = ob.store.db().execute(
            "INSERT INTO message_pins (agent_id, message_id, pinned_at, pinned_by) VALUES (?1, ?2, ?3, ?4)",
            params![
                agent,
                message_json_id(&message),
                crate::ob::iso(crate::store::now_ms()),
                json!({ "kind": "person", "sender": Value::Null }).to_string()
            ],
        );
        pins_changed(ob, &agent);
    }
    Ok(list_pins(&ob.store, &agent))
}

/// The `message-pins-changed` event the renderer listens for.
fn pins_changed(ob: &Ob, agent: &str) {
    ob.event(json!({ "type": "message-pins-changed", "agentId": agent }));
}

/// Forgets an agent's reactions and pins when the agent or its history goes away.
pub fn forget(conn: &Connection, agent: &str) {
    let _ = conn.execute("DELETE FROM message_reactions WHERE agent_id = ?1", [agent]);
    let _ = conn.execute("DELETE FROM message_pins WHERE agent_id = ?1", [agent]);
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
        "agent:set-message-reaction" => set_reaction(ob, p),
        "agent:list-pinned-messages" => Ok(list_pins(&ob.store, p.as_str().unwrap_or_default())),
        "agent:set-message-pinned" => set_pinned(ob, p),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reactions_are_single_emoji() {
        for ok in ["👍", "❤️", "🎉", "👍🏽", "🇧🇷", "👨‍👩‍👧"] {
            assert!(is_reaction(ok), "{ok}");
        }
        for bad in ["", "a", "👍👍", "👍 ", ":+1:"] {
            assert!(!is_reaction(bad), "{bad}");
        }
    }

    #[test]
    fn reply_targets() {
        assert_eq!(reply_target(&json!({})).unwrap(), None);
        assert_eq!(
            reply_target(&json!({ "replyToMessageId": " m3 " })).unwrap(),
            Some("m3".into())
        );
        assert_eq!(
            reply_target(&json!({ "replyToMessageId": "  " })).unwrap(),
            None
        );
        assert_eq!(
            reply_target(&json!({ "replyToMessageId": 3 })).unwrap_err(),
            "Invalid reply target."
        );
    }
}
