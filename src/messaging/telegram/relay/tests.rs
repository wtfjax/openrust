use super::*;
use rusqlite::{OptionalExtension, params};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
};

const HOST: &str = "fixture-host";
const AUTH: &str = "fixture-machine";
const CODE: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
const WRONG: &str = "0123456789abcdefghijklmnopqrstuvwxyz";
const GROUP: &str = "-100123";
const OTHER_HOST: &str = "other-fixture-host";

fn delivery(chat: i64, envelope_chat: &str, text: &str, linked: bool) -> Value {
    let kind = if chat < 0 { "supergroup" } else { "private" };
    let body = json!({
        "update_id": 7,
        "message": {
            "message_id": 12,
            "chat": { "id": chat, "type": kind, "title": "Fixture chat" },
            "from": { "id": chat.abs(), "is_bot": false },
            "text": text,
        },
    });
    json!({
        "type": "telegram-delivery", "version": VERSION, "botId": "42",
        "chatId": envelope_chat, "linked": linked, "bodyBase64": STANDARD.encode(body.to_string()),
    })
}

fn listen() -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn accept(listener: &TcpListener) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                return socket;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("Fixture failed to accept a connection: {error}"),
        }
    }
}

fn respond(listener: &TcpListener, route: &str, request: Value, status: &str, body: Value) {
    let mut socket = accept(listener);
    let mut reader = BufReader::new(&mut socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(
        line.trim_end(),
        format!("POST /v2/remote/hosts/{HOST}/{route} HTTP/1.1")
    );
    let mut length = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = Some(value.trim().parse().unwrap());
            }
        }
    }
    let mut bytes = vec![0; length.unwrap()];
    reader.read_exact(&mut bytes).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), request);
    let body = body.to_string();
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn set_authority(db: &Connection, credentials: Option<(&str, &str, i64)>) {
    db.execute("DELETE FROM fixture_telegram_authority", [])
        .unwrap();
    if let Some((host, token, epoch)) = credentials {
        db.execute(
            "INSERT INTO fixture_telegram_authority VALUES (?1, ?2, ?3)",
            params![host, token, epoch],
        )
        .unwrap();
    }
}

fn linker(store: Arc<Store>, listener: &TcpListener) -> Linker {
    let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    {
        let db = store.db();
        db.execute_batch(
            "CREATE TABLE fixture_telegram_authority (host TEXT, token TEXT, epoch INTEGER)",
        )
        .unwrap();
        set_authority(&db, Some((HOST, AUTH, 1)));
    }
    let linker = Linker::new(store);
    let source: Arc<CredentialSource> = Arc::new(move |db| {
        db.query_row(
            "SELECT host, token, epoch FROM fixture_telegram_authority",
            [],
            |row| {
                Ok(Credentials {
                    auth_origin: base.clone(),
                    host_id: row.get(0)?,
                    machine_token: row.get(1)?,
                    auth_epoch: u64::try_from(row.get::<_, i64>(2)?).unwrap(),
                })
            },
        )
        .optional()
        .unwrap()
    });
    assert!(linker.credentials.set(source).is_ok());
    linker
}

fn tickets(signal: &TcpListener, telegram: Value) -> Value {
    json!({
        "ticket": "fixture-ingress", "expiresAt": now_ms() + 60_000,
        "signalUrl": format!("ws://{}/v1/signal", signal.local_addr().unwrap()),
        "routes": { "telegram": telegram },
    })
}

fn ingress_request() -> Value {
    json!({ "machineToken": AUTH, "ingressHome": "place", "routes": ["telegram"] })
}

fn start_fixture(
    auth: TcpListener,
    signal: TcpListener,
    ready: Value,
    page: Option<Value>,
    frames: Vec<Value>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        respond(
            &auth,
            "ingress-tickets",
            ingress_request(),
            "200 OK",
            tickets(
                &signal,
                json!({
                    "ticket": "fixture-telegram", "chats": [],
                }),
            ),
        );
        let mut ws = tungstenite::accept(accept(&signal)).unwrap();
        let hello: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(
            hello,
            json!({
                "type": "hello", "version": 1, "peer": "ingress",
                "token": "fixture-ingress", "telegramRoute": "fixture-telegram",
            })
        );
        ws.send(Message::text(ready.to_string())).unwrap();
        if let Some(page) = page {
            respond(
                &auth,
                "telegram-link",
                json!({ "machineToken": AUTH }),
                "200 OK",
                page,
            );
            // The client opens the link before accepting the queued frames from this socket.
            for frame in frames {
                if ws.send(Message::text(frame.to_string())).is_err() {
                    break;
                }
            }
        }
        let _ = ws.close(None);
    })
}

fn ready() -> Value {
    json!({
        "type": "ready", "version": VERSION, "capabilities": ["telegram"],
        "connectionId": null, "resumeToken": "fixture-resume", "iceServers": [],
    })
}

fn page() -> Value {
    json!({ "botUsername": "FixtureBot", "code": CODE })
}

fn count(store: &Store) -> i64 {
    store
        .db()
        .query_row("SELECT COUNT(*) FROM messaging_telegram_chats", [], |row| {
            row.get(0)
        })
        .unwrap()
}

fn finish(linker: &Linker) {
    linker
        .pending
        .lock()
        .unwrap()
        .take()
        .unwrap()
        .task
        .join()
        .unwrap();
}

fn new_attempt() -> Attempt {
    let prepared = link::prepare_page(
        link::Place::Group,
        serde_json::from_value(page()).unwrap(),
        now_ms(),
    )
    .unwrap();
    Attempt {
        place: link::Place::Group,
        code_hash: prepared.code_hash,
        username: prepared.bot_username,
        expires_at: prepared.expires_at,
    }
}

fn chat(id: i64) -> link::Chat {
    let frame = delivery(id, &id.to_string(), &format!("/start {CODE}"), true);
    new_attempt().confirmation(&frame, now_ms()).unwrap()
}

fn save(store: &Store, host: Option<&str>, id: i64) {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    assert!(link::save_chat(&tx, &chat(id), host).unwrap());
    tx.commit().unwrap();
}

fn dispatch(linker: &Linker, channel: &str, arg: Value) -> Result<Value, String> {
    crate::messaging::handle(
        &linker.store,
        channel,
        &arg,
        |_| panic!("unexpected link page"),
        Some(linker),
    )
    .unwrap()
}

fn visible(linker: &Linker) -> Vec<String> {
    let chats = dispatch(linker, "messaging:get-telegram-overview", Value::Null).unwrap();
    let mut ids = chats["connections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| chat["workspaceId"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

#[test]
fn settings_apply_only_to_the_active_host_and_the_local_connector() {
    let store = Arc::new(Store::memory());
    let linker = linker(store.clone(), &listen());
    save(&store, Some(HOST), -101);
    save(&store, Some(OTHER_HOST), -102);
    save(&store, None, -103);

    let control = |channel, workspace, enabled| {
        dispatch(
            &linker,
            channel,
            json!({
                "workspaceId": workspace, "enabled": enabled,
            }),
        )
    };
    let denied: Result<Value, String> = Err("This Telegram chat is not connected.".into());
    assert_eq!(visible(&linker), ["-101", "-103"]);
    assert_eq!(
        control("messaging:set-telegram-enabled", "-102", false),
        denied
    );
    assert_eq!(
        control("messaging:reconnect-telegram-chat", "-102", true),
        denied
    );
    assert_eq!(
        control("messaging:disconnect-telegram-chat", "-102", false),
        denied
    );
    assert!(control("messaging:set-telegram-enabled", "-101", false).is_ok());

    set_authority(&store.db(), None);
    assert_eq!(visible(&linker), ["-103"]);
    assert_eq!(
        linker.connect(link::Place::Group, |_| panic!("unexpected link page")),
        Err(MISSING_CREDENTIAL.into())
    );
    assert_eq!(
        control("messaging:disconnect-telegram-chat", "-101", false),
        denied
    );
    assert!(control("messaging:set-telegram-enabled", "-103", false).is_ok());

    set_authority(&store.db(), Some((OTHER_HOST, "fixture-other-token", 1)));
    assert_eq!(visible(&linker), ["-102", "-103"]);
    let overview = dispatch(
        &linker,
        "messaging:host-overview",
        json!({
            "serverId": "local", "payload": { "platform": "telegram" },
        }),
    )
    .unwrap();
    assert!(
        overview["connections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|chat| chat["workspaceId"] == "-102" && chat["enabled"] == true)
    );
    assert!(
        dispatch(
            &linker,
            "messaging:host-disconnect",
            json!({
                "serverId": "local", "payload": { "platform": "telegram", "workspaceId": "-102" },
            })
        )
        .is_ok()
    );
    assert_eq!(visible(&linker), ["-103"]);

    set_authority(&store.db(), Some((HOST, "fixture-rotated-token", 2)));
    assert_eq!(visible(&linker), ["-101", "-103"]);
    assert!(control("messaging:reconnect-telegram-chat", "-101", true).is_ok());
    assert!(control("messaging:disconnect-telegram-chat", "-103", false).is_ok());
    assert_eq!(visible(&linker), ["-101"]);
}

#[test]
fn the_link_limit_is_per_relay_host_and_the_local_connector_has_its_own_limit() {
    let store = Arc::new(Store::memory());
    let linker = linker(store.clone(), &listen());
    for offset in 0..CHAT_LIMIT as i64 {
        save(&store, Some(HOST), -1000 - offset);
    }
    assert_eq!(
        linker.connect(link::Place::Group, |_| panic!("unexpected link page")),
        Err(LIMIT_REACHED.into())
    );
    let source = linker.credentials.get().unwrap().as_ref();
    let attempt = new_attempt();
    let expected = source(&store.db()).unwrap();
    assert!(!record(&store, source, &expected, &attempt, &chat(-2000)).unwrap());
    assert!(record(&store, source, &expected, &attempt, &chat(-1000)).unwrap());

    set_authority(&store.db(), Some((OTHER_HOST, "fixture-other-token", 1)));
    let other = source(&store.db()).unwrap();
    assert!(record(&store, source, &other, &attempt, &chat(-2000)).unwrap());
    assert!(
        link::connect(
            &store,
            link::Place::Group,
            |_| Ok(serde_json::from_value(page()).unwrap()),
            |url| {
                assert_eq!(url.host_str(), Some("t.me"));
                Ok(())
            },
        )
        .is_ok()
    );
    save(&store, None, -3000);
    let db = store.db();
    assert_eq!(
        link::active_chat_count(&db, Some(HOST)).unwrap(),
        CHAT_LIMIT as i64
    );
    assert_eq!(link::active_chat_count(&db, Some(OTHER_HOST)).unwrap(), 1);
    assert_eq!(link::active_chat_count(&db, None).unwrap(), 1);
}

#[test]
fn a_confirmation_rechecks_logout_switch_and_rotation_inside_the_write_transaction() {
    let store = Arc::new(Store::memory());
    let linker = linker(store.clone(), &listen());
    let source = linker.credentials.get().unwrap().clone();
    let expected = source(&store.db()).unwrap();
    let current_in_transaction = move |db: &Connection| {
        assert!(!db.is_autocommit());
        source(db)
    };
    let attempt = new_attempt();
    let candidate = chat(-101);
    for active in [
        None,
        Some((OTHER_HOST, "fixture-other-token", 1)),
        Some((HOST, "fixture-rotated-token", 2)),
    ] {
        set_authority(&store.db(), Some((HOST, AUTH, 1)));
        let db = store.db();
        thread::scope(|scope| {
            let (starting, ready) = std::sync::mpsc::channel();
            let store = &store;
            let source = &current_in_transaction;
            let expected = &expected;
            let attempt = &attempt;
            let candidate = &candidate;
            let task = scope.spawn(move || {
                starting.send(()).unwrap();
                record(store, source, expected, attempt, candidate)
            });
            ready.recv_timeout(Duration::from_secs(1)).unwrap();
            set_authority(&db, active);
            drop(db);
            assert_eq!(task.join().unwrap(), Err(MISSING_CREDENTIAL.into()));
        });
        assert_eq!(count(&store), 0);
    }
}

#[test]
fn invokes_the_ipc_and_persists_only_the_matching_completion() {
    let store = Arc::new(Store::memory());
    let auth = listen();
    let signal = listen();
    let linker = linker(store.clone(), &auth);
    let start = format!("/start@fixturebot {CODE}");
    let frames = vec![
        delivery(-100123, GROUP, &start, false),
        delivery(-100123, "-100987", &start, true),
        delivery(-100123, GROUP, &format!("/start@OtherBot {CODE}"), true),
        delivery(-100123, GROUP, &format!("/start {WRONG}"), true),
        delivery(123, "123", &start, true),
        delivery(-100123, GROUP, &start, true),
        delivery(-100999, "-100999", &start, true),
    ];
    let fixture = start_fixture(auth, signal, ready(), Some(page()), frames);
    let args = json!({ "serverId": "local", "payload": { "platform": "telegram", "place": null } });
    let result = super::super::handle_with_connect(
        &store,
        "messaging:host-connect",
        &args,
        Some(&linker),
        |place| {
            linker.connect(place, |url| {
                assert_eq!(
                    url.as_str(),
                    format!("https://t.me/FixtureBot?startgroup={CODE}")
                );
                assert_eq!(count(&store), 0);
                Ok(())
            })
        },
    );
    assert_eq!(result, Some(Ok(Value::Null)));
    finish(&linker);
    fixture.join().unwrap();

    assert_eq!(count(&store), 1);
    let db = store.db();
    let saved: (String, String, String, String) = db.query_row(
        "SELECT workspace_id, name, bot_user_id, host_id
         FROM messaging_telegram_chats JOIN messaging_telegram_relay_chats ON chat_id = workspace_id",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    assert_eq!(
        saved,
        (
            GROUP.into(),
            "Fixture chat".into(),
            "42".into(),
            HOST.into()
        )
    );
    assert!(
        super::super::routine_destinations::options(&db)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn refuses_http_route_denial_before_opening_signal_or_the_page() {
    let store = Arc::new(Store::memory());
    let auth = listen();
    let signal = listen();
    let linker = linker(store.clone(), &auth);
    let denied = tickets(&signal, json!({ "error": "telegram_unavailable" }));
    let fixture = thread::spawn(move || {
        respond(
            &auth,
            "ingress-tickets",
            ingress_request(),
            "200 OK",
            denied,
        )
    });
    assert_eq!(
        linker.connect(link::Place::Direct, |_| panic!("unexpected link")),
        Err(REFUSED.into())
    );
    fixture.join().unwrap();
    assert_eq!(signal.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert_eq!(count(&store), 0);
}

#[test]
fn refuses_signal_authentication_failure_before_issuing_the_code() {
    let store = Arc::new(Store::memory());
    let auth = listen();
    let signal = listen();
    let linker = linker(store.clone(), &auth);
    let fixture = start_fixture(
        auth,
        signal,
        json!({
            "type": "error", "version": VERSION, "code": "permission_denied", "message": "Denied",
        }),
        None,
        vec![],
    );
    assert_eq!(
        linker.connect(link::Place::Direct, |_| panic!("unexpected link")),
        Err(REFUSED.into())
    );
    fixture.join().unwrap();
    assert_eq!(count(&store), 0);
}

#[test]
fn an_already_expired_code_never_opens_a_link() {
    let store = Arc::new(Store::memory());
    let auth = listen();
    let signal = listen();
    let linker = linker(store.clone(), &auth);
    let mut expired = page();
    expired["expiresAt"] = json!(now_ms() - 1_000);
    let fixture = start_fixture(auth, signal, ready(), Some(expired), vec![]);
    assert_eq!(
        linker.connect(link::Place::Direct, |_| panic!("unexpected link")),
        Err("The Telegram link has expired.".into()),
    );
    fixture.join().unwrap();
    assert_eq!(count(&store), 0);
}

#[test]
fn expires_at_the_boundary_and_ignores_completion_after_sign_out() {
    let prepared = link::prepare_page(
        link::Place::Direct,
        serde_json::from_value(page()).unwrap(),
        100,
    )
    .unwrap();
    let attempt = Attempt {
        place: link::Place::Direct,
        code_hash: prepared.code_hash,
        username: prepared.bot_username,
        expires_at: prepared.expires_at,
    };
    let frame = delivery(123, "123", &format!("/start {CODE}"), true);
    assert!(
        attempt
            .confirmation(&frame, attempt.expires_at - 1)
            .is_some()
    );
    assert!(attempt.confirmation(&frame, attempt.expires_at).is_none());

    let store = Arc::new(Store::memory());
    let auth = listen();
    let signal = listen();
    let linker = linker(store.clone(), &auth);
    let fixture = start_fixture(auth, signal, ready(), Some(page()), vec![frame]);
    linker
        .connect(link::Place::Direct, |url| {
            assert_eq!(
                url.as_str(),
                format!("https://t.me/FixtureBot?start={CODE}")
            );
            set_authority(&store.db(), None);
            Ok(())
        })
        .unwrap();
    finish(&linker);
    fixture.join().unwrap();
    assert_eq!(count(&store), 0);
}

#[test]
fn local_and_relay_confirmations_cannot_claim_each_others_chats() {
    let store = Arc::new(Store::memory());
    let frame = delivery(-100123, GROUP, &format!("/start {CODE}"), true);
    let body = STANDARD
        .decode(frame["bodyBase64"].as_str().unwrap())
        .unwrap();
    let update = serde_json::from_slice(&body).unwrap();
    let parsed = link::parse_confirmation(GROUP, "42", &update).unwrap();
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    assert!(link::save_chat(&tx, &parsed.chat, None).unwrap());
    assert!(!link::save_chat(&tx, &parsed.chat, Some(HOST)).unwrap());
    tx.rollback().unwrap();
    drop(db);
    let linker = linker(store.clone(), &listen());
    let source = linker.credentials.get().unwrap().as_ref();
    let attempt = new_attempt();
    let expected = source(&store.db()).unwrap();
    assert!(record(&store, source, &expected, &attempt, &parsed.chat).unwrap());
    set_authority(&store.db(), Some((OTHER_HOST, AUTH, 1)));
    let other = source(&store.db()).unwrap();
    assert!(!record(&store, source, &other, &attempt, &parsed.chat).unwrap());
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    assert!(!link::save_chat(&tx, &parsed.chat, None).unwrap());
    tx.rollback().unwrap();
    db.execute_batch(
        "
        INSERT INTO agents (id, name, provider, workspace, created_at)
        VALUES ('fixture-agent', 'Fixture agent', 'test', 'test', 0);
        INSERT INTO messaging_telegram_orchestrator VALUES (1, 'fixture-agent');
    ",
    )
    .unwrap();
    drop(db);
    let input = super::super::inbound::Delivery {
        delivery_id: "local-fixture".into(),
        chat_id: GROUP.into(),
        bot_id: "42".into(),
        bot_username: Some("FixtureBot".into()),
        linked: false,
        update: json!({ "message": {
            "message_id": 123, "chat": { "id": -100123, "type": "supergroup" },
            "from": { "id": 123, "is_bot": false },
            "text": "@FixtureBot hello",
            "entities": [{ "type": "mention", "offset": 0, "length": 11 }],
        }}),
    };
    assert_eq!(
        super::super::inbound::enqueue(&store, &input).unwrap(),
        None
    );
}
