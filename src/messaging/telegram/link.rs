use super::{CHAT_LIMIT, INVALID, database_error};
use crate::store::{Store, now_ms};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io::Read, num::NonZeroU16, time::Duration};

const PORT_ENV: &str = "OPENRUST_TELEGRAM_LINK_PORT";
const UNSUPPORTED: &str = "This computer cannot connect to Telegram.";
const UNAVAILABLE: &str = "The local Telegram connector is unavailable.";
const REFUSED: &str = "The local Telegram connector did not approve the chat.";
const INVALID_CHAT: &str = "The local Telegram connector returned an invalid chat.";
const LIMIT_REACHED: &str = "The limit of linked Telegram chats has been reached.";
const BODY_LIMIT: u64 = 4096;

#[derive(Clone, Copy)]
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

pub(super) fn request(place: Place) -> Result<Chat, &'static str> {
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

fn request_at(port: NonZeroU16, place: Place) -> Result<Chat, &'static str> {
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
    request: impl FnOnce(Place) -> Result<Chat, &'static str>,
) -> Result<(), String> {
    let chat = request(place)?;
    let mut id_digits = chat.chat_id.as_str();
    if matches!(place, Place::Group) {
        id_digits = id_digits.strip_prefix('-').ok_or(INVALID_CHAT)?;
    }
    if !valid_id(id_digits)
        || !valid_id(&chat.bot_id)
        || crate::js::trim(&chat.chat_title).is_empty()
        || crate::js::len(&chat.chat_title) > 256
    {
        return Err(INVALID_CHAT.into());
    }
    let rows = store
        .db()
        .execute(
            "INSERT INTO messaging_telegram_chats (workspace_id, name, bot_user_id, created_at)
             SELECT ?1, ?2, ?3, ?4 WHERE
                EXISTS (SELECT 1 FROM messaging_telegram_chats WHERE workspace_id = ?1 AND disconnected = 0)
                OR (SELECT COUNT(*) FROM messaging_telegram_chats WHERE disconnected = 0) < ?5
             ON CONFLICT(workspace_id) DO UPDATE SET name = excluded.name, bot_user_id = excluded.bot_user_id,
                enabled = 1, disconnected = 0",
            params![chat.chat_id, chat.chat_title, chat.bot_id, now_ms(), CHAT_LIMIT as i64],
        )
        .map_err(database_error)?;
    if rows == 0 {
        return Err(LIMIT_REACHED.into());
    }
    Ok(())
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
        let result =
            super::super::handle_with_link(store, channel, &input, |place| request_at(port, place))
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
        super::super::overview(store).unwrap()["connections"]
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
                DIRECT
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
                GROUP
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
                &json!({ "workspaceId": "-100456" })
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
                    GROUP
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
                super::super::handle_with_link(&store, channel, &input, |_| panic!(
                    "connector called for an invalid request"
                )),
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
                    body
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
            connect(&store, Place::Direct, |_| {
                Ok(Chat {
                    chat_id: format!("{id}"),
                    chat_title: "Test chat".into(),
                    bot_id: "42".into(),
                })
            })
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
                &json!({ "workspaceId": "1" })
            ),
            Some(Ok(Value::Null))
        );
        link_chat(CHAT_LIMIT + 1).unwrap();
        assert_eq!(link_chat(1), Err(LIMIT_REACHED.into()));
    }
}
