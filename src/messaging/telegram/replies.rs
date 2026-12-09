use crate::messaging::post;
use crate::store::{Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::{sync::Arc, time::Duration};

const PART_LIMIT: usize = 3_800;
const RETRY_DELAY_MS: i64 = 2_000;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::messaging) struct Part<'a> {
    pub idempotency_key: String,
    pub chat_id: &'a str,
    pub bot_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<i64>,
    pub text: &'a str,
}

#[derive(Clone, Copy)]
pub(in crate::messaging) enum Failure {
    Retry,
    Refused,
    Uncertain,
}

pub(in crate::messaging) trait Transport {
    fn send(&self, part: &Part<'_>) -> Result<(), Failure>;
}

pub(super) fn register(
    db: &Connection,
    item: i64,
    chat: &str,
    bot: &str,
    message: i64,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO messaging_telegram_replies (queue_id, chat_id, bot_id, message_id)
         VALUES (?1, ?2, ?3, ?4)",
        params![item, chat, bot, message],
    )?;
    Ok(())
}

pub(super) fn stop_chat(db: &Connection, chat: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE messaging_telegram_replies SET state = 'stopped', parts = NULL
         WHERE chat_id = ?1 AND state IN ('queued', 'ready', 'sending')",
        [chat],
    )?;
    Ok(())
}

pub(crate) fn delivery_cancelled(store: &Store, item: i64) {
    let _ = store.db().execute(
        "UPDATE messaging_telegram_replies SET state = 'stopped'
         WHERE queue_id = ?1 AND state = 'queued'",
        [item],
    );
}

pub(crate) fn turn_ended(store: &Store, item: i64, status: &str, answer: Option<&str>) {
    let answer = answer.map(str::trim).filter(|value| !value.is_empty());
    if let ("completed", Some(answer)) = (status, answer) {
        let Ok(parts) = encode_parts(answer) else {
            return;
        };
        let _ = store.db().execute(
            "UPDATE messaging_telegram_replies SET state = 'ready', parts = ?1
             WHERE queue_id = ?2 AND state = 'queued'",
            params![parts, item],
        );
    } else {
        let state = if status == "failed" {
            "failed"
        } else {
            "stopped"
        };
        let _ = store.db().execute(
            "UPDATE messaging_telegram_replies SET state = ?1
             WHERE queue_id = ?2 AND state = 'queued'
               AND NOT EXISTS (SELECT 1 FROM queue WHERE id = ?2 AND state = 'pending')",
            params![state, item],
        );
    }
}

pub(in crate::messaging) fn encode_parts(text: &str) -> serde_json::Result<String> {
    let text = inert_mentions(text);
    serde_json::to_string(&post::chunks_with_limit(&text, PART_LIMIT).collect::<Vec<_>>())
}

fn inert_mentions(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        output.push(ch);
        if ch == '@'
            && chars
                .peek()
                .is_some_and(|next| next.is_ascii_alphanumeric() || *next == '_')
        {
            output.push('\u{2060}');
        }
    }
    output
}

struct Delivery {
    item: i64,
    chat: String,
    bot: String,
    message: i64,
    parts: String,
    index: i64,
    thread: String,
}

enum Claim {
    Empty,
    Dropped,
    Part(Delivery),
}

fn claim(store: &Store) -> rusqlite::Result<Claim> {
    let mut db = store.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let item = tx
        .query_row(
            "UPDATE messaging_telegram_replies SET state = 'sending'
         WHERE queue_id = (
            SELECT r.queue_id FROM messaging_telegram_replies r
            WHERE r.state = 'ready' AND r.retry_at <= ?1 AND NOT EXISTS (
                SELECT 1 FROM messaging_telegram_replies earlier
                WHERE earlier.chat_id = r.chat_id AND earlier.bot_id = r.bot_id
                      AND earlier.queue_id < r.queue_id AND earlier.state IN ('ready', 'sending')
            )
            ORDER BY r.queue_id LIMIT 1
         )
         RETURNING queue_id",
            [now_ms()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(item) = item else {
        return Ok(Claim::Empty);
    };
    let delivery = tx
        .query_row(
            "SELECT r.chat_id, r.bot_id, r.message_id, r.parts, r.next_part, m.thread_key
         FROM messaging_telegram_replies r
         JOIN messaging_telegram_messages m USING(chat_id, bot_id, message_id)
         JOIN messaging_telegram_chats c ON c.workspace_id = r.chat_id AND c.bot_user_id = r.bot_id
         JOIN agent_tasks t ON t.id = m.lane_id AND t.closed_at IS NULL
         JOIN messaging_telegram_orchestrator o ON o.singleton = 1 AND o.agent_id = t.agent_id
         JOIN agents a ON a.id = o.agent_id
         WHERE r.queue_id = ?1 AND c.enabled = 1 AND c.disconnected = 0",
            [item],
            |row| {
                Ok(Delivery {
                    item,
                    chat: row.get(0)?,
                    bot: row.get(1)?,
                    message: row.get(2)?,
                    parts: row.get(3)?,
                    index: row.get(4)?,
                    thread: row.get(5)?,
                })
            },
        )
        .optional()?;
    if delivery.is_none() {
        tx.execute(
            "UPDATE messaging_telegram_replies SET state = 'stopped', parts = NULL WHERE queue_id = ?1",
            [item],
        )?;
    }
    tx.commit()?;
    Ok(delivery.map_or(Claim::Dropped, Claim::Part))
}

fn send_next(store: &Store, transport: &impl Transport) -> rusqlite::Result<bool> {
    let delivery = match claim(store)? {
        Claim::Empty => return Ok(false),
        Claim::Dropped => return Ok(true),
        Claim::Part(delivery) => delivery,
    };
    let parts = serde_json::from_str::<Vec<String>>(&delivery.parts).unwrap_or_default();
    let index = delivery.index;
    let topic = delivery
        .thread
        .strip_prefix('t')
        .and_then(|id| id.parse().ok())
        .filter(|id: &i64| *id > 0);
    let part = usize::try_from(index)
        .ok()
        .and_then(|index| parts.get(index));
    let outcome = match part {
        Some(text) => transport.send(&Part {
            idempotency_key: format!(
                "telegram:{}:{}:{}:{index}",
                delivery.chat, delivery.bot, delivery.message
            ),
            chat_id: &delivery.chat,
            bot_id: &delivery.bot,
            reply_to_message_id: Some(delivery.message),
            topic_id: topic,
            text,
        }),
        None => Err(Failure::Refused),
    };
    let (state, next, retry_at) = match outcome {
        Ok(()) if index as usize + 1 == parts.len() => ("sent", index + 1, 0),
        Ok(()) => ("ready", index + 1, 0),
        Err(Failure::Retry) => ("ready", index, now_ms() + RETRY_DELAY_MS),
        Err(Failure::Refused) => ("failed", index, 0),
        Err(Failure::Uncertain) => ("uncertain", index, 0),
    };
    store.db().execute(
        "UPDATE messaging_telegram_replies SET state = ?1, next_part = ?2, retry_at = ?3,
            parts = CASE WHEN ?1 = 'ready' THEN parts ELSE NULL END
         WHERE queue_id = ?4 AND state = 'sending' AND next_part = ?5",
        params![state, next, retry_at, delivery.item, index],
    )?;
    Ok(true)
}

fn recover(store: &Store) -> rusqlite::Result<()> {
    // A part was in flight. The connector may have accepted it before shutdown.
    store.db().execute(
        "UPDATE messaging_telegram_replies SET state = 'uncertain', parts = NULL WHERE state = 'sending'",
        [],
    )?;
    Ok(())
}

pub(super) fn start(store: Arc<Store>, transport: impl Transport + Send + 'static) {
    std::thread::spawn(move || {
        if recover(&store).is_err() {
            return;
        }
        loop {
            if !matches!(send_next(&store, &transport), Ok(true)) {
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messaging::telegram::inbound;
    use serde_json::{Value, json};
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct FakeTransport {
        parts: RefCell<Vec<Value>>,
        failure: Cell<Option<Failure>>,
    }

    impl Transport for FakeTransport {
        fn send(&self, part: &Part<'_>) -> Result<(), Failure> {
            self.parts
                .borrow_mut()
                .push(serde_json::to_value(part).unwrap());
            self.failure.take().map_or(Ok(()), Err)
        }
    }

    fn fixture() -> Store {
        let store = Store::memory();
        store.db().execute_batch("
            INSERT INTO agents (id, name, provider, workspace, created_at)
            VALUES ('agent-fixture', 'Telegram test agent', 'test', 'test', 0);
            INSERT INTO messaging_telegram_orchestrator VALUES (1, 'agent-fixture');
            INSERT INTO messaging_telegram_chats (workspace_id, name, bot_user_id, created_at) VALUES
            ('-101', 'Group 1', '42', 0), ('-102', 'Group 2', '42', 0);
        ").unwrap();
        store
    }

    fn enqueue(store: &Store, chat: i64, message: i64) -> i64 {
        let lane = inbound::enqueue(store, &inbound::Delivery {
            delivery_id: "reply-test".into(),
            chat_id: chat.to_string(),
            bot_id: "42".into(),
            bot_username: None,
            linked: false,
            update: json!({
                "message": {
                    "message_id": message,
                    "chat": { "id": chat, "type": "supergroup", "is_forum": true },
                    "from": { "id": 123, "is_bot": false },
                    "text": "reply to this",
                    "reply_to_message": { "message_id": 5, "from": { "id": 42, "is_bot": true } },
                    "is_topic_message": true, "message_thread_id": 19,
                }
            }),
        }).unwrap().unwrap();
        store
            .db()
            .query_row(
                "SELECT MAX(id) FROM queue WHERE agent_id = ?1",
                [lane],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn state(store: &Store, item: i64) -> (String, i64) {
        store
            .db()
            .query_row(
                "SELECT state, next_part FROM messaging_telegram_replies WHERE queue_id = ?1",
                [item],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    }

    #[test]
    fn attaches_each_part_to_the_original_request_and_resumes_at_the_unaccepted_part() {
        let store = fixture();
        let item = enqueue(&store, -101, 8);
        let answer = format!("{}🌱 @example", "a".repeat(PART_LIMIT));
        turn_ended(&store, item, "completed", Some(&answer));
        let first_session = FakeTransport::default();
        assert!(send_next(&store, &first_session).unwrap());
        assert_eq!(state(&store, item), ("ready".into(), 1));
        first_session.failure.set(Some(Failure::Retry));
        assert!(send_next(&store, &first_session).unwrap());
        assert!(!send_next(&store, &first_session).unwrap());
        assert_eq!(state(&store, item), ("ready".into(), 1));

        store
            .db()
            .execute("UPDATE messaging_telegram_replies SET retry_at = 0", [])
            .unwrap();
        recover(&store).unwrap();
        let next_session = FakeTransport::default();
        assert!(send_next(&store, &next_session).unwrap());
        assert_eq!(state(&store, item), ("sent".into(), 2));
        turn_ended(&store, item, "completed", Some("duplicate runtime event"));
        assert!(!send_next(&store, &next_session).unwrap());
        let attempted = first_session.parts.borrow();
        let resumed = next_session.parts.borrow();
        assert_eq!(resumed.as_slice(), &[attempted[1].clone()]);
        assert_ne!(attempted[0]["idempotencyKey"], resumed[0]["idempotencyKey"]);
        for part in attempted.iter() {
            assert_eq!(part["chatId"], "-101");
            assert_eq!(part["botId"], "42");
            assert_eq!(part["replyToMessageId"], 8);
            assert_eq!(part["topicId"], 19);
            assert!(part["text"].as_str().unwrap().encode_utf16().count() <= PART_LIMIT);
        }
        assert_eq!(resumed[0]["text"], "🌱 @\u{2060}example");
    }

    #[test]
    fn replies_are_scoped_to_the_queued_item_and_suppressed_after_disconnect_or_cancel() {
        let store = fixture();
        let old = enqueue(&store, -101, 8);
        let current = enqueue(&store, -101, 9);
        let other_chat = enqueue(&store, -102, 9);
        let pending = enqueue(&store, -102, 10);
        delivery_cancelled(&store, pending);
        turn_ended(&store, old, "failed", Some("partial"));
        turn_ended(&store, current, "completed", Some("current"));
        turn_ended(&store, other_chat, "completed", Some("other chat"));
        turn_ended(&store, pending, "completed", Some("cancelled"));
        let transport = FakeTransport::default();
        assert!(send_next(&store, &transport).unwrap());
        assert_eq!(transport.parts.borrow()[0]["replyToMessageId"], 9);
        assert_eq!(transport.parts.borrow()[0]["chatId"], "-101");
        assert_eq!(
            super::super::handle(
                &store,
                "messaging:disconnect-telegram-chat",
                &json!({ "workspaceId": "-102" }),
                |_| panic!("unexpected link page"),
                None,
            ),
            Some(Ok(Value::Null))
        );
        store.db().execute(
            "UPDATE messaging_telegram_chats SET enabled = 1, disconnected = 0 WHERE workspace_id = '-102'",
            [],
        ).unwrap();
        assert!(!send_next(&store, &transport).unwrap());
        assert_eq!(state(&store, other_chat), ("stopped".into(), 0));
        assert_eq!(state(&store, pending), ("stopped".into(), 0));
    }

    #[test]
    fn rechecks_the_binding_and_never_replays_an_uncertain_part() {
        let store = fixture();
        let old_bot = enqueue(&store, -101, 8);
        let ambiguous = enqueue(&store, -102, 8);
        let interrupted = enqueue(&store, -102, 9);
        for item in [old_bot, ambiguous, interrupted] {
            turn_ended(&store, item, "completed", Some("answer"));
        }
        store.db().execute("UPDATE messaging_telegram_chats SET bot_user_id = '24' WHERE workspace_id = '-101'", []).unwrap();
        let transport = FakeTransport::default();
        transport.failure.set(Some(Failure::Uncertain));
        assert!(send_next(&store, &transport).unwrap());
        assert_eq!(state(&store, old_bot), ("stopped".into(), 0));
        assert!(transport.parts.borrow().is_empty());
        assert!(send_next(&store, &transport).unwrap());
        assert_eq!(state(&store, ambiguous), ("uncertain".into(), 0));
        assert!(
            matches!(claim(&store).unwrap(), Claim::Part(delivery) if delivery.item == interrupted)
        );
        recover(&store).unwrap();
        assert_eq!(state(&store, interrupted), ("uncertain".into(), 0));
        assert!(!send_next(&store, &transport).unwrap());
        assert_eq!(transport.parts.borrow().len(), 1);
    }
}
