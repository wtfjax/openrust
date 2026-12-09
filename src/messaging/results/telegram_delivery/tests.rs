use super::*;
use crate::messaging::results::{
    Choice, deliveries, queue_routine, resend as resend_result, save_destination,
    tests::{another_run, fixture, register_telegram},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::TcpListener,
    num::NonZeroU16,
    thread::{self, JoinHandle},
    time::Instant,
};

fn choose(store: &Store, routine: &str, chat: &str) {
    let bot = if chat == "42" { 32 } else { 31 };
    save_destination(
        store,
        "agent-a",
        routine,
        Some(Choice::Telegram {
            connection: &format!("telegram:{chat}:{bot}"),
            place: chat,
        }),
    )
    .unwrap();
}

fn state(store: &Store, run: &str) -> (String, Option<String>, u32, u32) {
    store.db().query_row(
        "SELECT status, reason, next_part, attempts FROM messaging_telegram_results WHERE run_id = ?",
        [run],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap()
}

fn due(store: &Store, run: &str) {
    store
        .db()
        .execute(
            "UPDATE messaging_telegram_results SET retry_at = 0 WHERE run_id = ?",
            [run],
        )
        .unwrap();
}

fn connector(statuses: Vec<Option<u16>>) -> (Loopback, JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
    listener.set_nonblocking(true).unwrap();
    let fixture = thread::spawn(move || {
        let mut bodies = Vec::new();
        for status in statuses {
            let deadline = Instant::now() + Duration::from_secs(6);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("Missing fixture request: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), "POST /telegram/replies HTTP/1.1");
            let mut length = None;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    assert!(!name.eq_ignore_ascii_case("authorization"));
                    if name.eq_ignore_ascii_case("content-length") {
                        length = Some(value.trim().parse().unwrap());
                    }
                }
            }
            let mut body = vec![0; length.unwrap()];
            reader.read_exact(&mut body).unwrap();
            bodies.push(serde_json::from_slice::<Value>(&body).unwrap());
            if let Some(code) = status {
                write!(
                    socket,
                    "HTTP/1.1 {code} Fixture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
        }
        bodies
    });
    (Loopback::new(port), fixture)
}

#[test]
fn routine_retry_resumes_only_the_remaining_parts_in_the_verified_chat() {
    let (store, run, _) = fixture();
    register_telegram(&store);
    choose(&store, "routine", "-101");
    queue_routine(&store.db(), &run, Some("[[no-update]]")).unwrap();
    assert!(
        deliveries(&store, "agent-a", "routine")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    let text = format!("@fixturebot {}", "a".repeat(4_200));
    queue_routine(&store.db(), &run, Some(&text)).unwrap();
    queue_routine(&store.db(), &run, Some("duplicate")).unwrap();
    let (client, fixture) = connector(vec![Some(200), Some(403), Some(200)]);
    assert_eq!(
        deliver_next(&store, Some(&client)).unwrap().as_deref(),
        Some("agent-a")
    );
    assert_eq!(
        state(&store, "run"),
        ("failed".into(), Some("refused".into()), 1, 1)
    );
    assert!(resend_result(&store, "agent-b", "run").is_err());
    assert_eq!(
        resend_result(&store, "agent-a", "run").unwrap(),
        Value::Null
    );
    assert!(deliver_next(&store, Some(&client)).unwrap().is_some());
    assert_eq!(state(&store, "run"), ("sent".into(), None, 2, 1));
    assert_eq!(
        resend_result(&store, "agent-a", "run").unwrap(),
        Value::Null
    );
    assert!(deliver_next(&store, Some(&client)).unwrap().is_none());
    let history = deliveries(&store, "agent-a", "routine").unwrap();
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert_eq!(history[0]["destination"]["platform"], "telegram");
    assert_eq!(
        history[0]["destination"]["connectionId"],
        "telegram:-101:31"
    );
    assert!(history[0]["sentAt"].is_string());
    let bodies = fixture.join().unwrap();
    assert_eq!(bodies[0]["idempotencyKey"], "telegram:routine:run:0");
    assert_eq!(bodies[1]["idempotencyKey"], "telegram:routine:run:1");
    assert_eq!(bodies[2], bodies[1]);
    assert!(
        bodies[0]["text"]
            .as_str()
            .unwrap()
            .contains("@\u{2060}fixturebot")
    );
    for body in bodies {
        assert_eq!(body["chatId"], "-101");
        assert_eq!(body["botId"], "31");
        assert!(body.get("replyToMessageId").is_none());
        assert!(body.get("topicId").is_none());
        assert!(body["text"].as_str().unwrap().encode_utf16().count() <= 3_800);
    }
}

#[test]
fn pause_and_connector_retry_preserve_order_without_blocking_other_chats() {
    let (store, run, _) = fixture();
    register_telegram(&store);
    choose(&store, "routine", "-101");
    let later = another_run(&store, "later", "routine");
    store.db().execute(
        "INSERT INTO routines
           (id, agent_id, name, instruction, active, timezone, limit_policy, missed_policy,
            created_at, updated_at, trigger_id, schedule_json, next_run_at, trigger_created_at, trigger_updated_at)
         SELECT 'other', agent_id, name, instruction, active, timezone, limit_policy, missed_policy,
            created_at, updated_at, 'other-trigger', schedule_json, next_run_at, trigger_created_at, trigger_updated_at
         FROM routines WHERE id = 'routine'",
        [],
    ).unwrap();
    choose(&store, "other", "42");
    let other = another_run(&store, "unrelated", "other");
    for run in [&run, &later, &other] {
        queue_routine(&store.db(), run, Some("fixture answer")).unwrap();
    }

    store
        .db()
        .execute(
            "UPDATE messaging_telegram_chats SET enabled = 0 WHERE workspace_id = '-101'",
            [],
        )
        .unwrap();
    let (client, fixture) = connector(vec![Some(200), Some(429), Some(200), Some(200)]);
    assert!(deliver_next(&store, Some(&client)).unwrap().is_none());
    assert_eq!(state(&store, "run"), ("pending".into(), None, 0, 0));
    assert!(deliver_next(&store, Some(&client)).unwrap().is_some());
    assert_eq!(state(&store, "unrelated").0, "sent");
    store
        .db()
        .execute(
            "UPDATE messaging_telegram_chats SET enabled = 1 WHERE workspace_id = '-101'",
            [],
        )
        .unwrap();
    due(&store, "run");
    assert!(deliver_next(&store, Some(&client)).unwrap().is_some());
    assert_eq!(state(&store, "run"), ("pending".into(), None, 0, 1));
    assert!(deliver_next(&store, Some(&client)).unwrap().is_none());
    assert_eq!(state(&store, "later").3, 0);
    due(&store, "run");
    assert!(deliver_next(&store, Some(&client)).unwrap().is_some());
    assert!(deliver_next(&store, Some(&client)).unwrap().is_some());
    let bodies = fixture.join().unwrap();
    assert_eq!(bodies[0]["chatId"], "42");
    assert_eq!(bodies[1]["idempotencyKey"], "telegram:routine:run:0");
    assert_eq!(bodies[2], bodies[1]);
    assert_eq!(bodies[3]["idempotencyKey"], "telegram:routine:later:0");
}

#[test]
fn an_unknown_outcome_blocks_repetition_and_recovery_preserves_that_rule() {
    let (store, run, _) = fixture();
    register_telegram(&store);
    choose(&store, "routine", "-101");
    queue_routine(&store.db(), &run, Some("fixture answer")).unwrap();
    let (client, fixture) = connector(vec![None]);
    assert!(deliver_next(&store, Some(&client)).unwrap().is_some());
    assert_eq!(fixture.join().unwrap().len(), 1);
    assert_eq!(
        state(&store, "run"),
        ("uncertain".into(), Some("send-failed".into()), 0, 1)
    );
    assert_eq!(
        resend_result(&store, "agent-a", "run"),
        Err(UNCERTAIN.into())
    );

    let later = another_run(&store, "later", "routine");
    queue_routine(&store.db(), &later, Some("fixture restart")).unwrap();
    store
        .db()
        .execute(
            "UPDATE messaging_telegram_results SET status = 'sending' WHERE run_id = 'later'",
            [],
        )
        .unwrap();
    assert_eq!(recover(&store).unwrap(), ["agent-a"]);
    assert_eq!(
        state(&store, "later"),
        ("uncertain".into(), Some("restart".into()), 0, 0)
    );
    assert_eq!(
        resend_result(&store, "agent-a", "later"),
        Err(UNCERTAIN.into())
    );
    assert!(deliver_next(&store, Some(&client)).unwrap().is_none());
}

struct NeverSend;
impl Transport for NeverSend {
    fn send(&self, _: &Part<'_>) -> Result<(), Failure> {
        panic!("An unverified destination must not be sent a routine result");
    }
}

#[test]
fn invalidated_destinations_and_expired_jobs_are_not_sent() {
    let (store, run, _) = fixture();
    register_telegram(&store);
    choose(&store, "routine", "-101");
    queue_routine(&store.db(), &run, Some("fixture answer")).unwrap();
    store
        .db()
        .execute(
            "UPDATE messaging_telegram_chats SET bot_user_id = '99' WHERE workspace_id = '-101'",
            [],
        )
        .unwrap();
    assert!(deliver_next(&store, Some(&NeverSend)).unwrap().is_some());
    assert_eq!(
        state(&store, "run"),
        ("failed".into(), Some("connection-gone".into()), 0, 0)
    );
    assert_eq!(
        resend_result(&store, "agent-a", "run"),
        Err(CONNECTION_OFF.into())
    );

    let later = another_run(&store, "later", "routine");
    queue_routine(&store.db(), &later, Some("fixture expiry")).unwrap();
    store
        .db()
        .execute(
            "UPDATE messaging_telegram_results SET expires_at = 0 WHERE run_id = 'later'",
            [],
        )
        .unwrap();
    assert!(deliver_next(&store, None).unwrap().is_some());
    assert_eq!(
        state(&store, "later"),
        ("failed".into(), Some("expired".into()), 0, 0)
    );
}

#[test]
fn disconnect_cancels_pending_work_even_if_the_same_chat_is_linked_again() {
    let (store, run, _) = fixture();
    register_telegram(&store);
    choose(&store, "routine", "-101");
    let inflight = another_run(&store, "inflight", "routine");
    for run in [&run, &inflight] {
        queue_routine(&store.db(), run, Some("fixture answer")).unwrap();
    }
    store
        .db()
        .execute(
            "UPDATE messaging_telegram_results SET status = 'sending' WHERE run_id = 'inflight'",
            [],
        )
        .unwrap();
    assert_eq!(
        crate::messaging::handle(
            &store,
            "messaging:disconnect-telegram-chat",
            &json!({ "workspaceId": "-101" }),
            |_| panic!("unexpected link"),
            None,
        ),
        Some(Ok(Value::Null)),
    );
    store.db().execute(
        "UPDATE messaging_telegram_chats SET enabled = 1, disconnected = 0 WHERE workspace_id = '-101'", [],
    ).unwrap();
    assert_eq!(
        state(&store, "run"),
        ("failed".into(), Some("connection-gone".into()), 0, 0)
    );
    assert_eq!(
        state(&store, "inflight"),
        ("uncertain".into(), Some("stopped".into()), 0, 0)
    );
    assert!(deliver_next(&store, Some(&NeverSend)).unwrap().is_none());
    assert_eq!(
        resend_result(&store, "agent-a", "inflight"),
        Err(UNCERTAIN.into())
    );
}
