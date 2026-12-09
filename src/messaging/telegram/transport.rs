use super::{inbound, link, replies};
use crate::{ob::Ob, store::Store};
use std::{
    num::NonZeroU16,
    sync::{Arc, OnceLock},
    time::Duration,
};

const POLL_LIMIT: u64 = 68 * 1024;
const UNAVAILABLE: &str = "The local Telegram update connector is unavailable.";
const INVALID_UPDATE: &str = "The local Telegram connector returned an invalid update.";

trait Transport {
    fn next(&self) -> Result<Option<inbound::Delivery>, &'static str>;
    fn acknowledge(&self, delivery: &str) -> Result<(), &'static str>;
}

pub(in crate::messaging) struct Loopback {
    updates: String,
    replies: String,
    client: ureq::Agent,
}

impl Loopback {
    pub(in crate::messaging) fn new(port: NonZeroU16) -> Self {
        Self {
            updates: format!("http://127.0.0.1:{port}/telegram/updates"),
            replies: format!("http://127.0.0.1:{port}/telegram/replies"),
            client: link::local_client(),
        }
    }

    pub(in crate::messaging) fn configured() -> Option<Self> {
        link::configured_port().map(Self::new)
    }
}

impl replies::Transport for Loopback {
    fn send(&self, part: &replies::Part<'_>) -> Result<(), replies::Failure> {
        let body = serde_json::to_string(part).map_err(|_| replies::Failure::Refused)?;
        let response = self
            .client
            .post(&self.replies)
            .header("content-type", "application/json")
            .send(body)
            .map_err(|_| replies::Failure::Uncertain)?;
        match response.status().as_u16() {
            200..=299 => Ok(()),
            429 => Err(replies::Failure::Retry),
            408 => Err(replies::Failure::Uncertain),
            400..=499 => Err(replies::Failure::Refused),
            _ => Err(replies::Failure::Uncertain),
        }
    }
}

impl Transport for Loopback {
    fn next(&self) -> Result<Option<inbound::Delivery>, &'static str> {
        let mut response = self
            .client
            .get(&self.updates)
            .call()
            .map_err(|_| UNAVAILABLE)?;
        match response.status().as_u16() {
            204 => Ok(None),
            200 => serde_json::from_reader(
                response.body_mut().with_config().limit(POLL_LIMIT).reader(),
            )
            .map_err(|_| INVALID_UPDATE),
            _ => Err(UNAVAILABLE),
        }
    }

    fn acknowledge(&self, delivery: &str) -> Result<(), &'static str> {
        let response = self
            .client
            .post(format!("{}/ack", self.updates))
            .header("content-type", "application/json")
            .send(serde_json::json!({ "deliveryId": delivery }).to_string())
            .map_err(|_| UNAVAILABLE)?;
        if !response.status().is_success() {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }
}

fn poll(
    store: &Store,
    transport: &impl Transport,
    queued: impl FnOnce(&str),
) -> Result<bool, String> {
    let Some(delivery) = transport.next()? else {
        return Ok(false);
    };
    if delivery.delivery_id.is_empty()
        || delivery.delivery_id.len() > 128
        || !delivery
            .delivery_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        return Err(INVALID_UPDATE.into());
    }
    if delivery.linked {
        link::confirm(store, &delivery)?;
    } else if let Some(lane) = inbound::enqueue(store, &delivery)? {
        queued(&lane);
    }
    transport.acknowledge(&delivery.delivery_id)?;
    Ok(true)
}

pub(super) fn start(ob: Arc<Ob>) {
    static STARTED: OnceLock<()> = OnceLock::new();
    let Some(port) = link::configured_port() else {
        return;
    };
    if STARTED.set(()).is_err() {
        return;
    }
    replies::start(ob.store.clone(), Loopback::new(port));
    std::thread::spawn(move || {
        let transport = Loopback::new(port);
        loop {
            let result = poll(&ob.store, &transport, |lane| {
                ob.queue_changed(lane);
                ob.rt.notify();
            });
            let delay = if matches!(result, Ok(true)) {
                100
            } else {
                2_000
            };
            std::thread::sleep(Duration::from_millis(delay));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::cell::{Cell, RefCell};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    struct Fake {
        delivery: RefCell<Option<inbound::Delivery>>,
        ack_error: bool,
        acknowledged: Cell<bool>,
    }

    impl Fake {
        fn new(chat: &str, update: Value, ack_error: bool) -> Self {
            Self {
                delivery: RefCell::new(Some(inbound::Delivery {
                    delivery_id: "test-1".into(),
                    chat_id: chat.into(),
                    bot_id: "42".into(),
                    bot_username: Some("TestBot".into()),
                    linked: false,
                    update,
                })),
                ack_error,
                acknowledged: Cell::new(false),
            }
        }
    }

    impl Transport for Fake {
        fn next(&self) -> Result<Option<inbound::Delivery>, &'static str> {
            Ok(self.delivery.borrow_mut().take())
        }

        fn acknowledge(&self, delivery: &str) -> Result<(), &'static str> {
            assert_eq!(delivery, "test-1");
            if self.ack_error {
                return Err(UNAVAILABLE);
            }
            self.acknowledged.set(true);
            Ok(())
        }
    }

    fn fixture() -> Store {
        let store = Store::memory();
        store.db().execute_batch("
            INSERT INTO agents (id, name, provider, workspace, created_at)
            VALUES ('tg-agent', 'Test Telegram agent', 'test', 'test', 0);
            INSERT INTO messaging_telegram_orchestrator VALUES (1, 'tg-agent');
            INSERT INTO messaging_telegram_chats (workspace_id, name, bot_user_id, created_at) VALUES
            ('-101', 'Group 1', '42', 0), ('-102', 'Group 2', '42', 0), ('123', 'Direct', '42', 0);
        ").unwrap();
        store
    }

    fn message(chat: i64, id: i64, text: &str) -> Value {
        json!({ "update_id": id + 100, "message": {
            "message_id": id,
            "chat": { "id": chat, "type": if chat < 0 { "supergroup" } else { "private" } },
            "from": { "id": if chat < 0 { 123 } else { chat }, "is_bot": false },
            "text": text,
        }})
    }

    fn mentioned(chat: i64, id: i64) -> Value {
        let mut update = message(chat, id, "🌱 @tEsTbOt check this");
        update["message"]["entities"] = json!([{ "type": "mention", "offset": 3, "length": 8 }]);
        update
    }

    fn dispatch(store: &Store, chat: &str, update: Value) -> Option<String> {
        let transport = Fake::new(chat, update, false);
        let mut lane = None;
        assert_eq!(
            poll(store, &transport, |value| lane = Some(value.to_owned())),
            Ok(true)
        );
        assert!(transport.acknowledged.get());
        lane
    }

    #[test]
    fn replay_after_ack_loss_does_not_enqueue_twice_and_chat_ids_isolate_lanes() {
        let store = fixture();
        let failed_ack = Fake::new("-101", mentioned(-101, 9), true);
        let mut first = String::new();
        assert!(poll(&store, &failed_ack, |lane| first = lane.to_owned()).is_err());
        assert!(!first.is_empty());
        let mut replay = mentioned(-101, 9);
        replay["update_id"] = json!(999);
        assert_eq!(dispatch(&store, "-101", replay), None);
        let second = dispatch(&store, "-102", mentioned(-102, 9)).unwrap();
        let direct = dispatch(&store, "123", message(123, 9, "direct")).unwrap();
        assert_ne!(first, second);
        assert_ne!(direct, second);
        assert_eq!(
            dispatch(&store, "123", message(123, 10, "direct again")),
            Some(direct)
        );
        let mut reply = message(-101, 10, "follow-up");
        reply["message"]["reply_to_message"] = json!({ "message_id": 9 });
        assert_eq!(dispatch(&store, "-101", reply), Some(first.clone()));
        let db = store.db();
        let (kind, content): (String, String) = db
            .query_row(
                "SELECT kind, content FROM queue WHERE agent_id = ?1 ORDER BY id LIMIT 1",
                [first],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(kind, super::super::KIND);
        let payload: Value = serde_json::from_str(content.lines().last().unwrap()).unwrap();
        assert_eq!(payload["text"], "🌱  check this");
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM queue", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 5);
    }

    #[test]
    fn ignores_unlinked_paused_and_unaddressed_updates() {
        let store = fixture();
        let mut bot = message(123, 1, "bot");
        bot["message"]["from"]["is_bot"] = json!(true);
        let mut unknown_reply = message(-101, 11, "reply");
        unknown_reply["message"]["reply_to_message"] = json!({ "message_id": 99 });
        for (chat, update) in [
            ("123", bot),
            ("123", message(123, 2, "/start synthetic")),
            ("-101", message(-101, 11, "@TestBot without an entity")),
            ("-101", unknown_reply),
            ("-101", mentioned(-102, 8)),
            ("-103", mentioned(-103, 8)),
        ] {
            assert_eq!(dispatch(&store, chat, update), None);
        }
        let wrong_bot = Fake::new("-101", mentioned(-101, 12), false);
        wrong_bot.delivery.borrow_mut().as_mut().unwrap().bot_id = "99".into();
        assert_eq!(
            poll(&store, &wrong_bot, |_| panic!("wrong bot queued")),
            Ok(true)
        );
        store
            .db()
            .execute(
                "UPDATE messaging_telegram_chats SET enabled = 0 WHERE workspace_id = '-101'",
                [],
            )
            .unwrap();
        assert_eq!(dispatch(&store, "-101", mentioned(-101, 12)), None);
        store.db().execute("UPDATE messaging_telegram_chats SET enabled = 1, disconnected = 1 WHERE workspace_id = '-101'", []).unwrap();
        assert_eq!(dispatch(&store, "-101", mentioned(-101, 13)), None);
        let count: i64 = store
            .db()
            .query_row("SELECT COUNT(*) FROM queue", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn repeated_update_id_is_ignored_without_sharing_ids_between_chats() {
        let store = fixture();
        let first = dispatch(&store, "-101", mentioned(-101, 9)).unwrap();
        let mut replay = mentioned(-101, 10);
        replay["update_id"] = json!(109);
        assert_eq!(dispatch(&store, "-101", replay), None);
        let second = dispatch(&store, "-102", mentioned(-102, 9)).unwrap();
        assert_ne!(first, second);
        assert!(dispatch(&store, "-101", mentioned(-101, 11)).is_some());
    }

    #[test]
    fn bounds_the_recent_update_window_without_pruning_other_chats() {
        let store = fixture();
        store
            .db()
            .execute_batch(
                "
            WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM ids WHERE n < 2000)
            INSERT INTO messaging_telegram_updates (chat_id, bot_id, update_id)
            SELECT '123', '42', n FROM ids;
            INSERT INTO messaging_telegram_updates (chat_id, bot_id, update_id)
            VALUES ('-101', '42', 1);
        ",
            )
            .unwrap();
        assert!(dispatch(&store, "123", message(123, 2_100, "new update")).is_some());
        let db = store.db();
        let recent: (i64, i64) = db.query_row(
            "SELECT COUNT(*), MIN(update_id) FROM messaging_telegram_updates WHERE chat_id = '123'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(recent, (2_000, 2));
        let other: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM messaging_telegram_updates WHERE chat_id = '-101'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(other, 1);
    }

    #[test]
    fn failed_queue_write_rolls_back_and_leaves_delivery_unacknowledged() {
        let store = fixture();
        store
            .db()
            .execute_batch(
                "CREATE TRIGGER reject_fixture_queue BEFORE INSERT ON queue
            BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
            )
            .unwrap();
        let connector = Fake::new("123", message(123, 1, "retry"), false);
        assert!(poll(&store, &connector, |_| panic!("rolled-back lane notified")).is_err());
        assert!(!connector.acknowledged.get());
        let count: i64 = store
            .db()
            .query_row("SELECT COUNT(*) FROM agent_tasks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
        store
            .db()
            .execute_batch("DROP TRIGGER reject_fixture_queue")
            .unwrap();
        assert!(dispatch(&store, "123", message(123, 1, "retry")).is_some());
    }

    #[test]
    fn confirmed_start_needs_the_current_unexpired_code_and_is_consumed_once() {
        const FIRST: &str = "abcdefghijklmnopqrstuvwxyz-12345";
        const SECOND: &str = "abcdefghijklmnopqrstuvwxyz_67890";
        let store = Store::memory();
        let start = |code| {
            link::connect(
                &store,
                link::Place::Group,
                |_| {
                    Ok(
                        serde_json::from_value(json!({"botUsername":"TestBot", "code": code}))
                            .unwrap(),
                    )
                },
                |_| Ok(()),
            )
            .unwrap();
        };
        let delivery = |chat: i64, command, code, linked, ack_error| {
            let mut update = message(chat, 1, &format!("{command} {code}"));
            update["message"]["chat"]["title"] = json!("  Group title  ");
            let transport = Fake::new(&chat.to_string(), update, ack_error);
            transport.delivery.borrow_mut().as_mut().unwrap().linked = linked;
            transport
        };
        let chats = || {
            super::super::overview(&store, None).unwrap()["connections"]
                .as_array()
                .unwrap()
                .clone()
        };
        let handle = |transport: &Fake| poll(&store, transport, |_| panic!("link command queued"));

        start(FIRST);
        start(SECOND);
        for transport in [
            delivery(-101, "/start", FIRST, true, false),
            delivery(-101, "/start", SECOND, false, false),
            delivery(-101, "/start@WrongBot", SECOND, true, false),
            delivery(123, "/start", SECOND, true, false),
        ] {
            assert_eq!(handle(&transport), Ok(true));
            assert!(transport.acknowledged.get());
            assert!(chats().is_empty());
        }

        store
            .db()
            .execute(
                "UPDATE messaging_telegram_pending_link SET expires_at = 0",
                [],
            )
            .unwrap();
        assert_eq!(
            handle(&delivery(-101, "/start", SECOND, true, false)),
            Ok(true)
        );
        assert!(chats().is_empty());
        start(SECOND);
        store
            .db()
            .execute_batch(
                "CREATE TRIGGER reject_fixture_chat BEFORE INSERT ON messaging_telegram_chats
            BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
            )
            .unwrap();
        let failed = delivery(-101, "/start@TESTBOT", SECOND, true, false);
        assert!(handle(&failed).is_err());
        assert!(!failed.acknowledged.get());
        store
            .db()
            .execute_batch("DROP TRIGGER reject_fixture_chat")
            .unwrap();

        assert!(handle(&delivery(-101, "/start@TESTBOT", SECOND, true, true)).is_err());
        assert_eq!(chats()[0]["workspaceId"], "-101");
        assert_eq!(chats()[0]["workspaceName"], "Group title");
        assert_eq!(chats()[0]["botUserId"], "42");
        super::super::disconnect(&store, "-101", None).unwrap();
        assert_eq!(
            handle(&delivery(-101, "/start", SECOND, true, false)),
            Ok(true)
        );
        assert_eq!(
            handle(&delivery(-102, "/start", SECOND, true, false)),
            Ok(true)
        );
        assert!(chats().is_empty());
    }

    #[test]
    fn direct_confirmation_requires_the_chat_owner_and_preserves_their_display_name() {
        const CODE: &str = "abcdefghijklmnopqrstuvwxyz_12345";
        let store = Store::memory();
        link::connect(
            &store,
            link::Place::Direct,
            |_| Ok(serde_json::from_value(json!({"botUsername":"TestBot", "code": CODE})).unwrap()),
            |_| Ok(()),
        )
        .unwrap();

        let mut update = message(123, 1, &format!("/start {CODE}"));
        update["message"]["chat"]["first_name"] = json!("  Ana  ");
        update["message"]["chat"]["last_name"] = json!("Costa");
        for sender in [456, 123] {
            update["message"]["from"]["id"] = json!(sender);
            let transport = Fake::new("123", update.clone(), false);
            transport.delivery.borrow_mut().as_mut().unwrap().linked = true;
            assert_eq!(
                poll(&store, &transport, |_| panic!("link command queued")),
                Ok(true)
            );
            assert!(transport.acknowledged.get());
            let overview = super::super::overview(&store, None).unwrap();
            if sender == 123 {
                assert_eq!(overview["connections"][0]["workspaceName"], "Ana Costa");
            } else {
                assert_eq!(overview["connections"], json!([]));
            }
        }
    }

    #[test]
    fn loopback_connector_pulls_and_acknowledges_an_update_and_posts_a_reply_part() {
        let store = fixture();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
        let fixture = std::thread::spawn(move || {
            let mut reply_attempt = 0;
            for expected in [
                "GET /telegram/updates HTTP/1.1",
                "POST /telegram/updates/ack HTTP/1.1",
                "POST /telegram/replies HTTP/1.1",
                "POST /telegram/replies HTTP/1.1",
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), expected);
                let mut length = 0;
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        assert!(!name.eq_ignore_ascii_case("authorization"));
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                if expected.starts_with("GET") {
                    let update = json!({
                        "deliveryId": "fixture-9", "chatId": "123", "botId": "42",
                        "update": message(123, 1, "local only")
                    })
                    .to_string();
                    write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{update}", update.len()).unwrap();
                } else if expected.contains("/ack") {
                    assert_eq!(
                        serde_json::from_slice::<Value>(&body).unwrap(),
                        json!({ "deliveryId": "fixture-9" })
                    );
                    write!(
                        socket,
                        "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                } else {
                    assert_eq!(
                        serde_json::from_slice::<Value>(&body).unwrap(),
                        json!({
                            "idempotencyKey": "telegram:123:42:1:0",
                            "chatId": "123", "botId": "42",
                            "replyToMessageId": 1, "text": "response",
                        })
                    );
                    let status = if reply_attempt == 0 {
                        "429 Too Many Requests"
                    } else {
                        "204 No Content"
                    };
                    reply_attempt += 1;
                    write!(
                        socket,
                        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                }
            }
        });
        let mut lane = None;
        let transport = Loopback::new(port);
        assert_eq!(
            poll(&store, &transport, |value| lane = Some(value.to_owned())),
            Ok(true)
        );
        let part = replies::Part {
            idempotency_key: "telegram:123:42:1:0".into(),
            chat_id: "123",
            bot_id: "42",
            reply_to_message_id: Some(1),
            topic_id: None,
            text: "response",
        };
        assert!(matches!(
            replies::Transport::send(&transport, &part),
            Err(replies::Failure::Retry)
        ));
        assert!(replies::Transport::send(&transport, &part).is_ok());
        fixture.join().unwrap();
        assert!(lane.is_some());
    }
}
