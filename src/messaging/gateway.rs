use super::{Mention, inbound};
use crate::store::Store;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error, Message, WebSocket, client_tls_with_config};
use url::Url;

const GATEWAY: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
type Socket = WebSocket<MaybeTlsStream<TcpStream>>;
type Sink = Arc<dyn Fn(Mention) + Send + Sync>;

#[derive(Default)]
struct Status {
    phase: &'static str,
    guilds: HashSet<String>,
}

type SharedStatus = Arc<Mutex<Status>>;
static STATUSES: OnceLock<Mutex<HashMap<String, SharedStatus>>> = OnceLock::new();

pub(super) fn status(bot: &str, guild: &str) -> &'static str {
    let Some(states) = STATUSES.get() else {
        return "relay_unavailable";
    };
    let states = states.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = states.get(bot) else {
        return "connecting";
    };
    let state = state.lock().unwrap_or_else(|e| e.into_inner());
    if state.phase == "connected" && !state.guilds.contains(guild) {
        "removed"
    } else {
        state.phase
    }
}

#[derive(PartialEq, Eq)]
struct Config {
    credential: String,
    generation: i64,
}

struct Worker {
    config: Config,
    stop: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

fn configurations(store: &Store) -> rusqlite::Result<HashMap<String, Config>> {
    let db = store.db();
    let mut query = db.prepare(
        "SELECT w.bot_user_id, w.credential, COALESCE((
             SELECT SUM(c.generation) FROM messaging_discord_controls c
             JOIN messaging_discord_workspaces g USING(workspace_id)
             WHERE g.bot_user_id = w.bot_user_id
         ), 0) FROM messaging_discord_workspaces w
         LEFT JOIN messaging_discord_controls c USING(workspace_id)
         WHERE w.credential IS NOT NULL AND COALESCE(c.enabled, 1) = 1
         ORDER BY w.created_at, w.workspace_id",
    )?;
    let mut configs = HashMap::new();
    for row in query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))? {
        let (bot, credential, generation) = row?;
        configs.entry(bot).or_insert(Config {
            credential,
            generation,
        });
    }
    Ok(configs)
}

pub(super) fn start(store: Arc<Store>, receive: impl Fn(Mention) + Send + Sync + 'static) {
    let Ok(()) = STATUSES.set(Mutex::new(HashMap::new())) else {
        return;
    };
    let states = STATUSES.get().unwrap();
    let receive: Sink = Arc::new(receive);
    thread::spawn(move || {
        let mut workers = HashMap::<String, Worker>::new();
        loop {
            if let Ok(configs) = configurations(&store) {
                workers.retain(|bot, worker| {
                    let current = configs.get(bot) == Some(&worker.config);
                    if !current {
                        worker.stop.store(true, Ordering::Relaxed);
                    }
                    if !worker.task.is_finished() {
                        return true;
                    }
                    states.lock().unwrap_or_else(|e| e.into_inner()).remove(bot);
                    false
                });
                for (bot, config) in configs {
                    if workers.contains_key(&bot) {
                        continue;
                    }
                    let state = Arc::new(Mutex::new(Status {
                        phase: "connecting",
                        ..Status::default()
                    }));
                    states
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(bot.clone(), state.clone());
                    let store = store.clone();
                    let receive = receive.clone();
                    let stop = Arc::new(AtomicBool::new(false));
                    let done = stop.clone();
                    let credential = config.credential.clone();
                    let id = bot.clone();
                    let task = thread::spawn(move || {
                        if let Some(token) = crate::secret::unprotect(&credential) {
                            listen(&id, &token, &done, &state, |data| {
                                if let Some(mention) = inbound::authorize(&store, &id, data) {
                                    receive(mention);
                                }
                            });
                        }
                    });
                    workers.insert(bot, Worker { config, stop, task });
                }
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

#[derive(Default)]
struct Session {
    seq: Option<u64>,
    resume: Option<(String, String)>,
}

enum End {
    Reconnect,
    Reset,
    Terminal(&'static str),
    Stopped,
}

fn listen(
    bot: &str,
    token: &str,
    stop: &AtomicBool,
    state: &Mutex<Status>,
    mut receive: impl FnMut(&Value),
) {
    let mut session = Session::default();
    let mut delay = Duration::from_secs(5);
    while !stop.load(Ordering::Relaxed) {
        let address = session
            .resume
            .as_ref()
            .map_or(GATEWAY, |(_, url)| url.as_str());
        let started = Instant::now();
        let end = connect(address).map_or(End::Reconnect, |socket| {
            run(socket, bot, token, stop, state, &mut session, &mut receive)
        });
        let phase = match end {
            End::Stopped => return,
            End::Terminal(phase) => phase,
            End::Reset => {
                session = Session::default();
                "reconnecting"
            }
            End::Reconnect => "reconnecting",
        };
        state.lock().unwrap_or_else(|e| e.into_inner()).phase = phase;
        if started.elapsed() > Duration::from_secs(300) {
            delay = Duration::from_secs(5);
        }
        let deadline = Instant::now() + delay;
        let terminal = matches!(end, End::Terminal(_));
        while !stop.load(Ordering::Relaxed) && (terminal || Instant::now() < deadline) {
            thread::sleep(Duration::from_millis(250));
        }
        delay = (delay * 2).min(Duration::from_secs(300));
    }
}

fn connect(address: &str) -> Option<Socket> {
    let url = Url::parse(address).ok()?;
    let endpoints = (url.host_str()?, url.port_or_known_default()?)
        .to_socket_addrs()
        .ok()?;
    let tcp = endpoints
        .take(4)
        .find_map(|endpoint| TcpStream::connect_timeout(&endpoint, Duration::from_secs(3)).ok())?;
    tcp.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    tcp.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(2 * 1024 * 1024))
        .max_frame_size(Some(2 * 1024 * 1024));
    let (socket, _) = client_tls_with_config(address, tcp, Some(config), None).ok()?;
    let tcp = match socket.get_ref() {
        MaybeTlsStream::Plain(tcp) => tcp,
        MaybeTlsStream::NativeTls(tls) => tls.get_ref(),
        _ => return None,
    };
    tcp.set_read_timeout(Some(Duration::from_millis(250)))
        .ok()?;
    Some(socket)
}

fn resume_address(address: &str) -> Option<String> {
    let mut url = Url::parse(address).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "wss"
        || !(host == "gateway.discord.gg" || host.ends_with(".discord.gg"))
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_query(Some("v=10&encoding=json"));
    url.set_fragment(None);
    Some(url.to_string())
}

fn send(socket: &mut Socket, data: Value) -> Result<(), Error> {
    socket.send(Message::Text(data.to_string().into()))
}

fn close_reason(code: u16) -> End {
    match code {
        4004 => End::Terminal("invalid_token"),
        4013 | 4014 => End::Terminal("missing_scope"),
        4010..=4012 => End::Terminal("error"),
        4007 | 4009 => End::Reset,
        _ => End::Reconnect,
    }
}

fn run(
    mut socket: Socket,
    bot: &str,
    token: &str,
    stop: &AtomicBool,
    state: &Mutex<Status>,
    session: &mut Session,
    mut receive: impl FnMut(&Value),
) -> End {
    let mut deadline = Instant::now() + Duration::from_secs(10);
    let auth_deadline = Instant::now() + Duration::from_secs(30);
    let mut interval = None;
    let mut acked = true;
    let mut authenticated = false;
    while !stop.load(Ordering::Relaxed) {
        if !authenticated && Instant::now() >= auth_deadline {
            return End::Reconnect;
        }
        if Instant::now() >= deadline {
            let Some(period) = interval else {
                return End::Reconnect;
            };
            if !acked || send(&mut socket, json!({"op": 1, "d": session.seq})).is_err() {
                return End::Reconnect;
            }
            acked = false;
            deadline = Instant::now() + period;
        }
        let event = match socket.read() {
            Ok(Message::Text(raw)) => match serde_json::from_str::<Value>(&raw) {
                Ok(event) => event,
                Err(_) => continue,
            },
            Ok(Message::Close(close)) => {
                return close_reason(close.map_or(1006, |frame| frame.code.into()));
            }
            Ok(_) => continue,
            Err(Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => return End::Reconnect,
        };
        let data = &event["d"];
        match event["op"].as_u64() {
            Some(10) if interval.is_none() => {
                let Some(ms) = data["heartbeat_interval"]
                    .as_u64()
                    .filter(|ms| (1..=300_000).contains(ms))
                else {
                    return End::Reconnect;
                };
                interval = Some(Duration::from_millis(ms));
                let random = uuid::Uuid::new_v4().as_u128() as u64;
                deadline = Instant::now() + Duration::from_millis(random % ms);
                let auth = if let (Some((session_id, _)), Some(seq)) =
                    (&session.resume, session.seq)
                {
                    json!({"op": 6, "d": {"token": token, "session_id": session_id, "seq": seq}})
                } else {
                    // Discord includes content on messages mentioning this bot without MESSAGE_CONTENT.
                    json!({"op": 2, "d": {"token": token, "intents": (1 << 0) | (1 << 9),
                        "properties": {"os": std::env::consts::OS, "browser": "openrust", "device": "openrust"}}})
                };
                if send(&mut socket, auth).is_err() {
                    return End::Reconnect;
                }
            }
            Some(1) => {
                if send(&mut socket, json!({"op": 1, "d": session.seq})).is_err() {
                    return End::Reconnect;
                }
                acked = false;
            }
            Some(11) => acked = true,
            Some(7) => return End::Reconnect,
            Some(9) if data.as_bool() == Some(true) => return End::Reconnect,
            Some(9) => return End::Reset,
            Some(0) if interval.is_some() => {
                let Some(seq) = event["s"].as_u64() else {
                    continue;
                };
                match event["t"].as_str() {
                    Some("READY") if data["user"]["id"].as_str() == Some(bot) => {
                        let (Some(session_id), Some(address)) = (
                            data["session_id"].as_str(),
                            data["resume_gateway_url"].as_str().and_then(resume_address),
                        ) else {
                            return End::Reset;
                        };
                        session.resume = Some((session_id.into(), address));
                        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                        state.guilds = data["guilds"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|guild| guild["id"].as_str().map(str::to_owned))
                            .collect();
                        state.phase = "connected";
                        authenticated = true;
                    }
                    Some("READY") => return End::Terminal("invalid_token"),
                    Some("RESUMED") if session.resume.is_some() => {
                        state.lock().unwrap_or_else(|e| e.into_inner()).phase = "connected";
                        authenticated = true;
                    }
                    Some("MESSAGE_CREATE") if session.resume.is_some() => receive(data),
                    Some("GUILD_CREATE" | "GUILD_DELETE") if session.resume.is_some() => {
                        if let Some(id) = data["id"].as_str() {
                            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                            if event["t"] == "GUILD_CREATE" {
                                state.guilds.insert(id.into());
                            } else if data["unavailable"] != true {
                                state.guilds.remove(id);
                            }
                        }
                    }
                    _ => (),
                }
                if authenticated || session.resume.is_some() {
                    session.seq = Some(seq);
                }
            }
            _ => (),
        }
    }
    let _ = socket.close(None);
    End::Stopped
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn local_gateway_identifies_filters_heartbeats_and_resumes() {
        let fixture = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("ws://{}/?v=10&encoding=json", fixture.local_addr().unwrap());
        let peer = thread::spawn(move || {
            for op in [2, 6] {
                let (tcp, _) = fixture.accept().unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut socket = tungstenite::accept(tcp).unwrap();
                let send = |socket: &mut WebSocket<TcpStream>, value: Value| {
                    socket
                        .send(Message::Text(value.to_string().into()))
                        .unwrap();
                };
                let read = |socket: &mut WebSocket<TcpStream>| -> Value {
                    serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap()
                };
                send(
                    &mut socket,
                    json!({"op": 10, "d": {"heartbeat_interval": 1000}}),
                );
                let auth = read(&mut socket);
                assert_eq!(auth["op"], op);
                assert_eq!(auth["d"]["token"], "synthetic-discord-token");
                if op == 2 {
                    assert_eq!(auth["d"]["intents"], 513);
                    send(
                        &mut socket,
                        json!({"op": 0, "t": "READY", "s": 1, "d": {
                            "user": {"id": "31"}, "session_id": "synthetic-session",
                            "resume_gateway_url": "wss://gateway.discord.gg",
                            "guilds": [{"id": "42"}]
                        }}),
                    );
                    let mut denied = inbound::tests::event();
                    denied["member"]["roles"] = json!(["99"]);
                    send(
                        &mut socket,
                        json!({"op": 0, "t": "MESSAGE_CREATE", "s": 2, "d": denied}),
                    );
                    send(
                        &mut socket,
                        json!({"op": 0, "t": "MESSAGE_CREATE", "s": 3, "d": inbound::tests::event()}),
                    );
                } else {
                    assert_eq!(auth["d"]["session_id"], "synthetic-session");
                    assert_eq!(auth["d"]["seq"], 3);
                    send(
                        &mut socket,
                        json!({"op": 0, "t": "RESUMED", "s": 4, "d": {}}),
                    );
                }
                let heartbeat = read(&mut socket);
                assert_eq!(heartbeat["op"], 1);
                assert!(heartbeat["d"].is_null() || heartbeat["d"].as_u64().is_some());
                send(&mut socket, json!({"op": 11, "d": null}));
                send(&mut socket, json!({"op": 7, "d": null}));
            }
        });
        let store = Store::memory();
        store.db().execute_batch(
            "INSERT INTO messaging_discord_workspaces VALUES ('42', 'Fixture', '31', 'fixture', 0);
             INSERT INTO messaging_discord_allowed_roles VALUES ('42', '71', 'Allowed', 0);",
        ).unwrap();
        let state = Mutex::new(Status::default());
        let mut session = Session::default();
        let mut delivered = Vec::new();
        for seq in [3, 4] {
            let result = run(
                connect(&address).unwrap(),
                "31",
                "synthetic-discord-token",
                &AtomicBool::new(false),
                &state,
                &mut session,
                |data| {
                    if let Some(mention) = inbound::authorize(&store, "31", data) {
                        delivered.push(mention.message);
                    }
                },
            );
            assert!(matches!(result, End::Reconnect));
            assert_eq!(session.seq, Some(seq));
            assert_eq!(state.lock().unwrap().phase, "connected");
        }
        peer.join().unwrap();
        assert_eq!(delivered, ["61"]);
    }

    #[test]
    fn resume_cannot_send_credentials_to_an_untrusted_address() {
        assert_eq!(
            resume_address("wss://gateway-us-east1-b.discord.gg"),
            Some("wss://gateway-us-east1-b.discord.gg/?v=10&encoding=json".into())
        );
        for address in [
            "ws://gateway.discord.gg",
            "wss://gateway.discord.gg.example.org",
            "wss://user@gateway.discord.gg",
            "wss://gateway.discord.gg:8443",
        ] {
            assert!(resume_address(address).is_none());
        }
        assert!(matches!(close_reason(4004), End::Terminal("invalid_token")));
        assert!(matches!(close_reason(4007), End::Reset));
    }
}
