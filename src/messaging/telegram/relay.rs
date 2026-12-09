//! Telegram link issuance and confirmation over an authenticated Signal ingress session.

use super::{CHAT_LIMIT, database_error, link};
use crate::store::{Store, now_ms};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, TransactionBehavior};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::ErrorKind,
    net::{TcpStream, ToSocketAddrs},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tungstenite::{
    Error, Message, WebSocket, client_tls_with_config, protocol::WebSocketConfig,
    stream::MaybeTlsStream,
};
use url::Url;

#[cfg(test)]
mod tests;

const VERSION: u64 = 1;
const UPDATE_LIMIT: usize = 64 * 1024;
const FRAME_LIMIT: usize = UPDATE_LIMIT.div_ceil(3) * 4 + 1024;
const HTTP_LIMIT: u64 = 32 * 1024;
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(10);
const UNAVAILABLE: &str = "The Telegram relay is unavailable.";
const REFUSED: &str = "The Telegram relay refused the link.";
const MISSING_CREDENTIAL: &str = "A registered host credential is required to link Telegram.";
const INVALID_RESPONSE: &str = "The Telegram relay returned an invalid response.";
const LIMIT_REACHED: &str = "The limit of linked Telegram chats has been reached.";

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

/// Read the signed-in host and its credential using the supplied database connection.
/// The provider must use that connection, including when it is inside a link transaction.
pub(crate) type CredentialSource = dyn Fn(&Connection) -> Option<Credentials> + Send + Sync;

/// Returned by the host registration owner while this machine is signed in.
#[derive(PartialEq, Eq)]
pub(crate) struct Credentials {
    pub auth_origin: Url,
    pub host_id: String,
    pub machine_token: String,
    pub auth_epoch: u64,
}

fn active(source: &CredentialSource, db: &Connection) -> Option<Credentials> {
    source(db).filter(|credentials| {
        credentials.auth_epoch != 0
            && !credentials.host_id.trim().is_empty()
            && !credentials.machine_token.trim().is_empty()
    })
}

pub(super) fn active_host(relay: Option<&Linker>, db: &Connection) -> Option<String> {
    let source = relay?.credentials.get()?;
    active(source.as_ref(), db).map(|credentials| credentials.host_id)
}

fn still_current(store: &Store, source: &CredentialSource, expected: &Credentials) -> bool {
    active(source, &store.db()).as_ref() == Some(expected)
}

pub(crate) struct Linker {
    store: Arc<Store>,
    /// Host registration supplies the active credential without exposing it to IPC.
    pub(crate) credentials: OnceLock<Arc<CredentialSource>>,
    pending: Mutex<Option<Worker>>,
}

struct Worker {
    stop: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

impl Drop for Linker {
    fn drop(&mut self) {
        let pending = self
            .pending
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(worker) = pending.take() {
            worker.stop.store(true, Ordering::Release);
        }
    }
}

impl Linker {
    pub(crate) fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            credentials: OnceLock::new(),
            pending: Mutex::new(None),
        }
    }

    pub(super) fn configured(&self) -> bool {
        self.credentials.get().is_some()
    }

    pub(super) fn connect(
        &self,
        place: link::Place,
        open: impl FnOnce(&Url) -> Result<(), String>,
    ) -> Result<(), String> {
        let source = self.credentials.get().ok_or(MISSING_CREDENTIAL)?.clone();
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(previous) = pending.take() {
            previous.stop.store(true, Ordering::Release);
            // Wait for the previous socket to release the ingress before opening its replacement.
            let _ = previous.task.join();
        }
        let credentials = {
            let db = self.store.db();
            let credentials = active(source.as_ref(), &db).ok_or(MISSING_CREDENTIAL)?;
            let linked =
                link::active_chat_count(&db, Some(&credentials.host_id)).map_err(database_error)?;
            if linked >= CHAT_LIMIT as i64 {
                return Err(LIMIT_REACHED.into());
            }
            credentials
        };
        let mut config = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::NativeTls)
                    .build(),
            )
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(READY_TIMEOUT));
        if credentials.auth_origin.scheme() == "http" {
            config = config.proxy(None);
        }
        let http = config.build().into();
        let request = json!({ "machineToken": credentials.machine_token });
        let mut ingress = request.clone();
        ingress["routes"] = json!(["telegram"]);
        ingress["ingressHome"] = json!("place");
        let tickets: Tickets = post(&http, &credentials, "ingress-tickets", &ingress)?;
        if !still_current(&self.store, source.as_ref(), &credentials) {
            return Err(MISSING_CREDENTIAL.into());
        }
        let mut socket = open_ingress(tickets)?;
        // Issue the code only after Signal is ready to deliver its confirmation.
        if !still_current(&self.store, source.as_ref(), &credentials) {
            return Err(MISSING_CREDENTIAL.into());
        }
        let page = post(&http, &credentials, "telegram-link", &request)?;
        let page = link::prepare_page(place, page, now_ms())?;
        if !still_current(&self.store, source.as_ref(), &credentials) {
            return Err(MISSING_CREDENTIAL.into());
        }
        open(&page.url).map_err(|_| "The Telegram link could not be opened.")?;

        let attempt = Attempt {
            place,
            code_hash: page.code_hash,
            username: page.bot_username,
            expires_at: page.expires_at,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let store = self.store.clone();
        let task = thread::Builder::new()
            .name("telegram-link".into())
            .spawn(move || {
                wait_for_link(
                    &mut socket,
                    &store,
                    source.as_ref(),
                    &credentials,
                    &attempt,
                    &cancelled,
                );
                let _ = socket.close(None);
            })
            .map_err(|_| UNAVAILABLE)?;
        *pending = Some(Worker { stop, task });
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tickets {
    ticket: String,
    expires_at: i64,
    signal_url: String,
    routes: Routes,
}

#[derive(Deserialize)]
struct Routes {
    telegram: Route,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Route {
    Refused {
        #[serde(rename = "error")]
        _error: String,
    },
    Granted {
        ticket: String,
    },
}

fn endpoint(origin: &Url, host_id: &str, operation: &str) -> Result<Url, &'static str> {
    if !valid_endpoint(origin, "https", "http")
        || host_id.is_empty()
        || !host_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(INVALID_RESPONSE);
    }
    origin
        .join(&format!("/v2/remote/hosts/{host_id}/{operation}"))
        .map_err(|_| INVALID_RESPONSE)
}

fn valid_endpoint(url: &Url, secure: &str, plain: &str) -> bool {
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
    (url.scheme() == secure || (url.scheme() == plain && loopback))
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

fn post<T: serde::de::DeserializeOwned>(
    http: &ureq::Agent,
    credentials: &Credentials,
    operation: &str,
    body: &Value,
) -> Result<T, &'static str> {
    if credentials.machine_token.trim().is_empty() {
        return Err(MISSING_CREDENTIAL);
    }
    let url = endpoint(&credentials.auth_origin, &credentials.host_id, operation)?;
    let mut response = http
        .post(url.as_str())
        .header("content-type", "application/json")
        .send(body.to_string())
        .map_err(|_| UNAVAILABLE)?;
    match response.status().as_u16() {
        200..=299 => {
            serde_json::from_reader(response.body_mut().with_config().limit(HTTP_LIMIT).reader())
                .map_err(|_| INVALID_RESPONSE)
        }
        401 | 403 | 409 | 429 => Err(REFUSED),
        _ => Err(UNAVAILABLE),
    }
}

fn open_ingress(tickets: Tickets) -> Result<Socket, &'static str> {
    let Route::Granted { ticket: route } = tickets.routes.telegram else {
        return Err(REFUSED);
    };
    if tickets.ticket.is_empty() || route.is_empty() || tickets.expires_at <= now_ms() {
        return Err(INVALID_RESPONSE);
    }
    let url = Url::parse(&tickets.signal_url).map_err(|_| INVALID_RESPONSE)?;
    if !valid_endpoint(&url, "wss", "ws") {
        return Err(INVALID_RESPONSE);
    }
    let host = url
        .host_str()
        .ok_or(INVALID_RESPONSE)?
        .trim_matches(['[', ']']);
    let endpoints = (host, url.port_or_known_default().ok_or(INVALID_RESPONSE)?)
        .to_socket_addrs()
        .map_err(|_| UNAVAILABLE)?;
    let tcp = endpoints
        .take(4)
        .find_map(|address| TcpStream::connect_timeout(&address, Duration::from_secs(2)).ok())
        .ok_or(UNAVAILABLE)?;
    tcp.set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|_| UNAVAILABLE)?;
    tcp.set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|_| UNAVAILABLE)?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(FRAME_LIMIT))
        .max_frame_size(Some(FRAME_LIMIT));
    let (mut socket, _) =
        client_tls_with_config(url.as_str(), tcp, Some(config), None).map_err(|_| UNAVAILABLE)?;
    let tcp = match socket.get_ref() {
        MaybeTlsStream::Plain(tcp) => tcp,
        MaybeTlsStream::NativeTls(tls) => tls.get_ref(),
        _ => return Err(UNAVAILABLE),
    };
    tcp.set_read_timeout(Some(Duration::from_millis(500)))
        .map_err(|_| UNAVAILABLE)?;
    socket
        .send(Message::text(
            json!({
                "type": "hello", "version": VERSION, "peer": "ingress",
                "token": tickets.ticket, "telegramRoute": route,
            })
            .to_string(),
        ))
        .map_err(|_| UNAVAILABLE)?;
    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if let Incoming::Frame(frame) = receive(&mut socket)? {
            match frame["type"].as_str() {
                Some("error") => return Err(REFUSED),
                Some("ready") => {
                    let telegram = frame["capabilities"]
                        .as_array()
                        .is_some_and(|values| values.iter().any(|value| value == "telegram"));
                    return if telegram { Ok(socket) } else { Err(REFUSED) };
                }
                _ => {}
            }
        }
    }
    Err(UNAVAILABLE)
}

enum Incoming {
    Frame(Value),
    Pong,
    Idle,
}

fn receive(socket: &mut Socket) -> Result<Incoming, &'static str> {
    let text = match socket.read() {
        Ok(Message::Text(text)) => text,
        Ok(Message::Close(_)) => return Err(UNAVAILABLE),
        Ok(Message::Ping(_)) => {
            socket.flush().map_err(|_| UNAVAILABLE)?;
            return Ok(Incoming::Idle);
        }
        Ok(Message::Pong(_)) => return Ok(Incoming::Pong),
        Err(Error::Io(error))
            if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
        {
            return Ok(Incoming::Idle);
        }
        Err(_) => return Err(UNAVAILABLE),
        _ => return Ok(Incoming::Idle),
    };
    let frame: Option<Value> = serde_json::from_str(&text).ok();
    Ok(frame
        .filter(|value| value["version"].as_u64() == Some(VERSION))
        .map_or(Incoming::Idle, Incoming::Frame))
}

struct Attempt {
    place: link::Place,
    code_hash: [u8; 32],
    username: String,
    expires_at: i64,
}

impl Attempt {
    fn confirmation(&self, frame: &Value, now: i64) -> Option<link::Chat> {
        if now >= self.expires_at || frame["type"] != "telegram-delivery" || frame["linked"] != true
        {
            return None;
        }
        let encoded = frame["bodyBase64"].as_str()?;
        if encoded.len() > UPDATE_LIMIT.div_ceil(3) * 4 {
            return None;
        }
        let body = STANDARD.decode(encoded).ok()?;
        if body.len() > UPDATE_LIMIT {
            return None;
        }
        let update = serde_json::from_slice(&body).ok()?;
        let confirmation =
            link::parse_confirmation(frame["chatId"].as_str()?, frame["botId"].as_str()?, &update)?;
        (confirmation.place == self.place
            && confirmation.code_hash == self.code_hash
            && confirmation
                .username
                .is_none_or(|username| username.eq_ignore_ascii_case(&self.username)))
        .then_some(confirmation.chat)
    }
}

fn wait_for_link(
    socket: &mut Socket,
    store: &Store,
    source: &CredentialSource,
    expected: &Credentials,
    attempt: &Attempt,
    stop: &AtomicBool,
) {
    let remaining = attempt.expires_at.saturating_sub(now_ms()).max(0) as u64;
    let deadline = Instant::now() + Duration::from_millis(remaining);
    let mut ping_at = Instant::now() + PING_INTERVAL;
    let mut pong_by = None;
    while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
        if !still_current(store, source, expected) {
            return;
        }
        let now = Instant::now();
        if pong_by.is_some_and(|timeout| now >= timeout) {
            return;
        }
        if now >= ping_at {
            if socket.send(Message::Ping(Default::default())).is_err() {
                return;
            }
            ping_at = now + PING_INTERVAL;
            pong_by = Some(now + PONG_TIMEOUT);
        }
        match receive(socket) {
            Ok(Incoming::Frame(frame)) if frame["type"] == "error" => return,
            Ok(Incoming::Frame(frame)) => {
                let Some(chat) = attempt.confirmation(&frame, now_ms()) else {
                    continue;
                };
                if stop.load(Ordering::Acquire) {
                    return;
                }
                // Consume a link only when its chat and provenance commit together.
                if !matches!(record(store, source, expected, attempt, &chat), Ok(false)) {
                    return;
                }
            }
            Ok(Incoming::Pong) => pong_by = None,
            Ok(Incoming::Idle) => {}
            Err(_) => return,
        }
    }
}

fn record(
    store: &Store,
    source: &CredentialSource,
    expected: &Credentials,
    attempt: &Attempt,
    chat: &link::Chat,
) -> Result<bool, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    // Serialize logout and rotation with the credential check and the SQLite commit.
    let active = active(source, &tx)
        .filter(|active| active == expected)
        .ok_or(MISSING_CREDENTIAL)?;
    if now_ms() >= attempt.expires_at {
        return Err("The Telegram link has expired.".into());
    }
    let saved = link::save_chat(&tx, chat, Some(&active.host_id)).map_err(database_error)?;
    tx.commit().map_err(database_error)?;
    Ok(saved)
}
