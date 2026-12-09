use super::{CHAT_LIMIT, INVALID, database_error, inbound};
use crate::store::{Store, now_ms};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io::Read, num::NonZeroU16, sync::Mutex, time::Duration};
use url::Url;

const PORT_ENV: &str = "OPENRUST_TELEGRAM_LINK_PORT";
const UNSUPPORTED: &str = "Telegram needs a local connector. OpenRust does not have an authenticated Telegram relay connection.";
const UNAVAILABLE: &str = "The local Telegram connector is unavailable.";
const REFUSED: &str = "The local Telegram connector did not approve the chat.";
const INVALID_CHAT: &str = "The local Telegram connector returned an invalid chat.";
const LIMIT_REACHED: &str = "The limit of linked Telegram chats has been reached.";
const BODY_LIMIT: u64 = 4096;
const LINK_LIFETIME_MS: i64 = 15 * 60 * 1_000;
static CONNECTING: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Group,
    Direct,
}

impl Place {
    pub(super) fn parse(value: Option<&Value>, scoped: bool) -> Result<Self, &'static str> {
        if scoped && value == Some(&Value::Null) {
            return Ok(Self::Group);
        }
        match value.and_then(Value::as_str) {
            Some("group") => Ok(Self::Group),
            Some("direct") => Ok(Self::Direct),
            _ => Err(INVALID),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Group => "group",
            Self::Direct => "direct",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Chat {
    chat_id: String,
    chat_title: String,
    bot_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Page {
    bot_username: String,
    code: String,
    expires_at: Option<i64>,
}

pub(super) struct Prepared {
    pub url: Url,
    pub code_hash: [u8; 32],
    pub bot_username: String,
    pub expires_at: i64,
}

pub(super) struct Confirmation<'a> {
    pub chat: Chat,
    pub place: Place,
    pub username: Option<&'a str>,
    pub code_hash: [u8; 32],
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Response {
    Chat(Chat),
    Page(Page),
}

pub(super) fn request(place: Place) -> Result<Response, &'static str> {
    request_at(configured_port().ok_or(UNSUPPORTED)?, place)
}

pub(super) fn configured_port() -> Option<NonZeroU16> {
    std::env::var(PORT_ENV).ok()?.parse().ok()
}

pub(super) fn local_client() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .into()
}

fn request_at(port: NonZeroU16, place: Place) -> Result<Response, &'static str> {
    let mut response = local_client()
        .post(format!("http://127.0.0.1:{port}/telegram/link"))
        .header("content-type", "application/json")
        .send(json!({ "place": place.as_str() }).to_string())
        .map_err(|_| UNAVAILABLE)?;
    match response.status().as_u16() {
        403 | 409 => return Err(REFUSED),
        200..=299 => {}
        _ => return Err(UNAVAILABLE),
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .with_config()
        .limit(BODY_LIMIT)
        .reader()
        .read_to_end(&mut bytes)
        .map_err(|_| INVALID_CHAT)?;
    serde_json::from_slice(&bytes).map_err(|_| INVALID_CHAT)
}

pub(super) fn connect(
    store: &Store,
    place: Place,
    request: impl FnOnce(Place) -> Result<Response, &'static str>,
    open: impl FnOnce(&Url) -> Result<(), String>,
) -> Result<(), String> {
    let _guard = CONNECTING.lock().unwrap_or_else(|error| error.into_inner());
    match request(place)? {
        Response::Chat(chat) => {
            validate_chat(&chat, place)?;
            let mut db = store.db();
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(database_error)?;
            if !save_chat(&tx, &chat, None).map_err(database_error)? {
                return Err(LIMIT_REACHED.into());
            }
            tx.commit().map_err(database_error)
        }
        Response::Page(page) => open_page(store, place, page, open),
    }
}

fn open_page(
    store: &Store,
    place: Place,
    page: Page,
    open: impl FnOnce(&Url) -> Result<(), String>,
) -> Result<(), String> {
    let page = prepare_page(place, page, now_ms())?;
    let rows = store.db().execute(
        "INSERT INTO messaging_telegram_pending_link (singleton, code_hash, bot_username, place, expires_at)
         SELECT 1, ?1, ?2, ?3, ?4 WHERE
             (SELECT COUNT(*) FROM messaging_telegram_chats c
              LEFT JOIN messaging_telegram_relay_chats r ON r.chat_id = c.workspace_id
              WHERE c.disconnected = 0 AND r.host_id IS NULL) < ?5
         ON CONFLICT(singleton) DO UPDATE SET code_hash = excluded.code_hash,
             bot_username = excluded.bot_username, place = excluded.place, expires_at = excluded.expires_at",
        params![&page.code_hash[..], page.bot_username, place.as_str(), page.expires_at, CHAT_LIMIT as i64],
    ).map_err(database_error)?;
    if rows == 0 {
        return Err(LIMIT_REACHED.into());
    }
    if open(&page.url).is_err() {
        store.db().execute(
            "DELETE FROM messaging_telegram_pending_link WHERE singleton = 1 AND code_hash = ?1",
            [&page.code_hash[..]],
        ).map_err(database_error)?;
        return Err("The Telegram link could not be opened.".into());
    }
    Ok(())
}

pub(super) fn prepare_page(place: Place, page: Page, now: i64) -> Result<Prepared, &'static str> {
    let valid_username = (5..=32).contains(&page.bot_username.len())
        && page
            .bot_username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_username || !valid_code(&page.code) {
        return Err(INVALID_CHAT);
    }
    let deadline = now + LINK_LIFETIME_MS;
    let expires_at = page.expires_at.unwrap_or(deadline).min(deadline);
    if expires_at <= now {
        return Err("The Telegram link has expired.");
    }
    let mut url =
        Url::parse(&format!("https://t.me/{}", page.bot_username)).map_err(|_| INVALID_CHAT)?;
    let query = match place {
        Place::Group => "startgroup",
        Place::Direct => "start",
    };
    url.query_pairs_mut().append_pair(query, &page.code);
    Ok(Prepared {
        url,
        code_hash: Sha256::digest(page.code.as_bytes()).into(),
        bot_username: page.bot_username,
        expires_at,
    })
}

fn valid_code(code: &str) -> bool {
    (32..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

pub(super) fn parse_confirmation<'a>(
    id: &str,
    bot_id: &str,
    update: &'a Value,
) -> Option<Confirmation<'a>> {
    let message = &update["message"];
    let chat = &message["chat"];
    let place = match (chat["type"].as_str(), id.starts_with('-')) {
        (Some("group" | "supergroup"), true) => Place::Group,
        (Some("private"), false) => Place::Direct,
        _ => return None,
    };
    let from = &message["from"];
    if inbound::telegram_id(&chat["id"]).as_deref() != Some(id)
        || from["is_bot"].as_bool() != Some(false)
        || !inbound::telegram_id(&from["id"]).is_some_and(|author| {
            valid_id(&author)
                && author != bot_id
                && (!matches!(place, Place::Direct) || author == id)
        })
        || message.get("sender_chat").is_some()
    {
        return None;
    }
    let text = message["text"].as_str().unwrap_or_default();
    let mut words = text.split_whitespace();
    let (Some(command), Some(code), None) = (words.next(), words.next(), words.next()) else {
        return None;
    };
    if !valid_code(code) {
        return None;
    }
    let username = match command {
        "/start" => None,
        _ => match command.strip_prefix("/start@") {
            Some(username) if !username.is_empty() => Some(username),
            _ => return None,
        },
    };
    let title = chat["title"]
        .as_str()
        .map(crate::js::trim)
        .filter(|title| !title.is_empty());
    let name = ["first_name", "last_name"]
        .into_iter()
        .filter_map(|key| chat[key].as_str().map(crate::js::trim))
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let title = title
        .or_else(|| (matches!(place, Place::Direct) && !name.is_empty()).then_some(name.as_str()));
    let chat = Chat {
        chat_id: id.to_owned(),
        chat_title: title.unwrap_or(id).to_owned(),
        bot_id: bot_id.to_owned(),
    };
    validate_chat(&chat, place).ok()?;
    Some(Confirmation {
        chat,
        place,
        username,
        code_hash: Sha256::digest(code.as_bytes()).into(),
    })
}

pub(super) fn confirm(store: &Store, delivery: &inbound::Delivery) -> Result<(), String> {
    let Some(confirmation) =
        parse_confirmation(&delivery.chat_id, &delivery.bot_id, &delivery.update)
    else {
        return Ok(());
    };
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    let consumed = tx
        .execute(
            "DELETE FROM messaging_telegram_pending_link WHERE singleton = 1 AND code_hash = ?1
            AND place = ?2 AND expires_at > ?3 AND (?4 IS NULL OR bot_username = ?4 COLLATE NOCASE)
            AND (?5 IS NULL OR bot_username = ?5 COLLATE NOCASE)",
            params![
                &confirmation.code_hash[..],
                confirmation.place.as_str(),
                now_ms(),
                confirmation.username,
                delivery.bot_username
            ],
        )
        .map_err(database_error)?;
    if consumed != 0 && !save_chat(&tx, &confirmation.chat, None).map_err(database_error)? {
        return tx.rollback().map_err(database_error);
    }
    tx.commit().map_err(database_error)
}

fn validate_chat(chat: &Chat, place: Place) -> Result<(), &'static str> {
    let mut id_digits = chat.chat_id.as_str();
    if matches!(place, Place::Group) {
        id_digits = id_digits.strip_prefix('-').ok_or(INVALID_CHAT)?;
    }
    if !valid_id(id_digits)
        || !valid_id(&chat.bot_id)
        || crate::js::trim(&chat.chat_title).is_empty()
        || crate::js::len(&chat.chat_title) > 256
    {
        return Err(INVALID_CHAT);
    }
    Ok(())
}

pub(super) fn active_chat_count(
    db: &Connection,
    relay_host: Option<&str>,
) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT COUNT(*) FROM messaging_telegram_chats c
         LEFT JOIN messaging_telegram_relay_chats r ON r.chat_id = c.workspace_id
         WHERE c.disconnected = 0 AND r.host_id IS ?1",
        [relay_host],
        |row| row.get(0),
    )
}

pub(super) fn save_chat(
    db: &Transaction<'_>,
    chat: &Chat,
    relay_host: Option<&str>,
) -> rusqlite::Result<bool> {
    let has_room = active_chat_count(db, relay_host)? < CHAT_LIMIT as i64;
    let rows = db.execute(
            "INSERT INTO messaging_telegram_chats (workspace_id, name, bot_user_id, created_at)
             SELECT ?1, ?2, ?3, ?4 WHERE
                (EXISTS (SELECT 1 FROM messaging_telegram_chats WHERE workspace_id = ?1 AND disconnected = 0)
                OR ?5)
                AND NOT EXISTS (
                    SELECT 1 FROM messaging_telegram_chats c
                    LEFT JOIN messaging_telegram_relay_chats r ON r.chat_id = c.workspace_id
                    WHERE c.workspace_id = ?1 AND r.host_id IS NOT ?6
                )
             ON CONFLICT(workspace_id) DO UPDATE SET name = excluded.name, bot_user_id = excluded.bot_user_id,
                enabled = 1, disconnected = 0",
            params![chat.chat_id, chat.chat_title, chat.bot_id, now_ms(), has_room, relay_host],
        )?;
    if rows != 0
        && let Some(host) = relay_host
    {
        db.execute(
            "INSERT INTO messaging_telegram_relay_chats (chat_id, host_id) VALUES (?1, ?2)
             ON CONFLICT(chat_id) DO NOTHING",
            params![chat.chat_id, host],
        )?;
    }
    Ok(rows != 0)
}

pub(super) fn valid_id(digits: &str) -> bool {
    matches!(digits.as_bytes().first(), Some(b'1'..=b'9'))
        && digits.len() <= 20
        && digits.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ob::LOCAL_SERVER;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    const DIRECT: &str = r#"{"chatId":"123","chatTitle":"Test direct chat","botId":"42"}"#;
    const GROUP: &str = r#"{"chatId":"-100456","chatTitle":"Test group","botId":"42"}"#;

    fn through_connector(
        store: &Store,
        channel: &str,
        input: Value,
        expected_place: &'static str,
        status: &'static str,
        body: &'static str,
        open: impl FnOnce(&Url) -> Result<(), String>,
    ) -> Result<Value, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
        let observer = listener.try_clone().unwrap();
        let fixture = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), "POST /telegram/link HTTP/1.1");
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
            let mut request = vec![0; length.unwrap()];
            reader.read_exact(&mut request).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&request).unwrap(),
                json!({ "place": expected_place })
            );
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nLocation: /must-not-follow\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let result = super::super::handle_with_link(
            store,
            channel,
            &input,
            |place| request_at(port, place),
            open,
        )
        .unwrap();
        fixture.join().unwrap();
        observer.set_nonblocking(true).unwrap();
        assert_eq!(
            observer.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        result
    }

    fn overview(store: &Store) -> Vec<Value> {
        super::super::overview(store, None).unwrap()["connections"]
            .as_array()
            .unwrap()
            .clone()
    }

    #[test]
    fn links_direct_and_group_chats_and_restores_a_disconnected_chat() {
        let store = Store::memory();
        let local = json!({ "serverId": LOCAL_SERVER, "payload": { "platform": "telegram", "place": null } });
        let connect = "messaging:connect-telegram-chat";
        assert_eq!(
            through_connector(
                &store,
                connect,
                json!({ "place": "direct" }),
                "direct",
                "200 OK",
                DIRECT,
                unexpected_page,
            ),
            Ok(Value::Null)
        );
        assert_eq!(
            through_connector(
                &store,
                "messaging:host-connect",
                local.clone(),
                "group",
                "201 Created",
                GROUP,
                unexpected_page,
            ),
            Ok(Value::Null)
        );
        let chats = overview(&store);
        assert_eq!(chats.len(), 2);
        let group = chats
            .iter()
            .find(|chat| chat["workspaceId"] == "-100456")
            .unwrap();
        assert_eq!(group["workspaceName"], "Test group");
        assert_eq!(group["botUserId"], "42");
        assert_eq!(group["state"], "relay_unavailable");
        assert_eq!(group["credentials"], "missing");
        assert_eq!(
            super::super::handle(
                &store,
                "messaging:disconnect-telegram-chat",
                &json!({ "workspaceId": "-100456" }),
                unexpected_page,
                None,
            ),
            Some(Ok(Value::Null))
        );
        assert_eq!(overview(&store).len(), 1);
        for _ in 0..2 {
            assert_eq!(
                through_connector(
                    &store,
                    "messaging:host-connect",
                    local.clone(),
                    "group",
                    "200 OK",
                    GROUP,
                    unexpected_page,
                ),
                Ok(Value::Null)
            );
        }
        assert_eq!(overview(&store).len(), 2);
        assert!(
            overview(&store)
                .iter()
                .any(|chat| chat["workspaceId"] == "-100456" && chat["enabled"] == true)
        );
    }

    #[test]
    fn rejects_scope_transport_and_metadata_errors_without_adding_a_chat() {
        let store = Store::memory();
        for (channel, input, expected) in [
            (
                "messaging:host-connect",
                json!({ "serverId": "remote", "payload": { "platform": "telegram", "place": "direct" } }),
                super::super::CONNECTORS_UNSUPPORTED,
            ),
            (
                "messaging:host-connect",
                json!({ "serverId": LOCAL_SERVER, "payload": { "platform": "telegram" } }),
                INVALID,
            ),
            (
                "messaging:connect-telegram-chat",
                json!({ "place": null }),
                INVALID,
            ),
            (
                "messaging:connect-telegram-chat",
                json!({ "place": "channel" }),
                INVALID,
            ),
        ] {
            assert_eq!(
                super::super::handle_with_link(
                    &store,
                    channel,
                    &input,
                    |_| panic!("connector called for an invalid request"),
                    unexpected_page
                ),
                Some(Err(expected.into()))
            );
        }
        let connect = "messaging:connect-telegram-chat";
        for (status, body, expected) in [
            ("403 Forbidden", DIRECT, REFUSED),
            ("302 Found", DIRECT, UNAVAILABLE),
            ("200 OK", "not JSON", INVALID_CHAT),
            ("200 OK", GROUP, INVALID_CHAT),
        ] {
            assert_eq!(
                through_connector(
                    &store,
                    connect,
                    json!({ "place": "direct" }),
                    "direct",
                    status,
                    body,
                    unexpected_page,
                ),
                Err(expected.into())
            );
        }
        assert!(overview(&store).is_empty());
    }

    #[test]
    fn active_chat_limit_allows_refresh_but_rejects_new_links() {
        let store = Store::memory();
        let link_chat = |id| {
            connect(
                &store,
                Place::Direct,
                |_| {
                    Ok(Response::Chat(Chat {
                        chat_id: format!("{id}"),
                        chat_title: "Test chat".into(),
                        bot_id: "42".into(),
                    }))
                },
                unexpected_page,
            )
        };
        for chat_id in 1..=CHAT_LIMIT {
            link_chat(chat_id).unwrap();
        }
        link_chat(1).unwrap();
        assert_eq!(link_chat(CHAT_LIMIT + 1), Err(LIMIT_REACHED.into()));
        assert_eq!(overview(&store).len(), CHAT_LIMIT);
        assert_eq!(
            super::super::handle(
                &store,
                "messaging:disconnect-telegram-chat",
                &json!({ "workspaceId": "1" }),
                unexpected_page,
                None,
            ),
            Some(Ok(Value::Null))
        );
        link_chat(CHAT_LIMIT + 1).unwrap();
        assert_eq!(link_chat(1), Err(LIMIT_REACHED.into()));
    }

    fn unexpected_page(_: &Url) -> Result<(), String> {
        panic!("unexpected link page");
    }

    #[test]
    fn local_ipc_opens_only_a_validated_telegram_page_without_creating_a_chat() {
        const CODE: &str = "A_2345678901234567890123456789-Z01";
        const PAGE: &str =
            r#"{"botUsername":"FixtureBot","code":"A_2345678901234567890123456789-Z01"}"#;
        let store = Store::memory();
        for (channel, input, place, query) in [
            (
                "messaging:connect-telegram-chat",
                json!({"place":"direct"}),
                "direct",
                "start",
            ),
            (
                "messaging:host-connect",
                json!({"serverId":LOCAL_SERVER,"payload":{"platform":"telegram","place":null}}),
                "group",
                "startgroup",
            ),
        ] {
            let result = through_connector(&store, channel, input, place, "200 OK", PAGE, |url| {
                assert_eq!(
                    url.as_str(),
                    format!("https://t.me/FixtureBot?{query}={CODE}")
                );
                Ok(())
            });
            assert_eq!(result, Ok(Value::Null));
        }
        assert!(overview(&store).is_empty());
        for invalid in [
            r#"{"botUsername":"FixtureBot@bad.test","code":"A_2345678901234567890123456789-Z01"}"#,
            r#"{"botUsername":"FixtureBot","code":"x&start=bad"}"#,
        ] {
            assert_eq!(
                through_connector(
                    &store,
                    "messaging:connect-telegram-chat",
                    json!({"place":"direct"}),
                    "direct",
                    "200 OK",
                    invalid,
                    unexpected_page
                ),
                Err(INVALID_CHAT.into())
            );
        }
        assert_eq!(
            through_connector(
                &store,
                "messaging:connect-telegram-chat",
                json!({"place":"direct"}),
                "direct",
                "200 OK",
                r#"{"botUsername":"FixtureBot","code":"A_2345678901234567890123456789-Z01","expiresAt":0}"#,
                unexpected_page,
            ),
            Err("The Telegram link has expired.".into())
        );
        assert!(
            through_connector(
                &store,
                "messaging:connect-telegram-chat",
                json!({"place":"direct"}),
                "direct",
                "200 OK",
                PAGE,
                |_| Err("fixture launcher failure".into())
            )
            .is_err()
        );
        let pending: i64 = store
            .db()
            .query_row(
                "SELECT COUNT(*) FROM messaging_telegram_pending_link",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(pending, 0);
    }
}
