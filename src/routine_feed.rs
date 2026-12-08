//! The routine calendar feed, ported from OpenBot's src/main/routine-feed-server.ts
//! and routine-feed-ics.ts: an .ics address on 127.0.0.1 that a calendar app
//! subscribes to, listing the next 30 days of active routines. The address
//! carries a random token, kept encrypted in routine-feed.json.

use crate::ob::Ob;
use crate::schedule::{iso, parse_instant};
use base64::Engine;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const FEED_DAYS: i64 = 30;
const MAX_LINE_OCTETS: usize = 75;

struct Feed {
    port: u16,
    token: String,
    stop: Arc<AtomicBool>,
}

static FEED: Mutex<Option<Feed>> = Mutex::new(None);

fn file() -> std::path::PathBuf {
    crate::paths::root()
        .join(".openrust")
        .join("routine-feed.json")
}

fn read() -> Option<(String, u16)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(file()).ok()?).ok()?;
    if v["version"] != 1 {
        return None;
    }
    let token = crate::secret::unprotect(v["token"].as_str()?)?;
    let port = v["port"].as_u64().filter(|p| (1..=65_535).contains(p))? as u16;
    Some((token, port))
}

fn write(token: &str, port: u16) -> Result<(), String> {
    let stored = crate::secret::protect(token).ok_or("The routine feed could not be saved.")?;
    let path = file();
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        json!({ "version": 1, "token": stored, "port": port }).to_string(),
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

fn status() -> Value {
    match FEED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(f) if !f.token.is_empty() => {
            json!({ "url": format!("http://127.0.0.1:{}/routines/{}.ics", f.port, f.token) })
        }
        _ => json!({ "url": Value::Null }),
    }
}

/// Opens the server on `port` (0, or a taken port, picks a free one).
fn open(ob: &Arc<Ob>, token: &str, port: u16) -> Result<(), String> {
    let mut feed = FEED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = feed.as_mut() {
        f.token = token.to_string();
        return Ok(());
    }
    let listener = TcpListener::bind(("127.0.0.1", port))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .map_err(|e| e.to_string())?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?.port();
    let stop = Arc::new(AtomicBool::new(false));
    let (ob, flag) = (ob.clone(), stop.clone());
    std::thread::Builder::new()
        .name("routine-feed".into())
        .spawn(move || {
            for stream in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(s) = stream {
                    let ob = ob.clone();
                    std::thread::spawn(move || serve(&ob, s, bound));
                }
            }
        })
        .map_err(|e| e.to_string())?;
    *feed = Some(Feed {
        port: bound,
        token: token.to_string(),
        stop,
    });
    Ok(())
}

fn close() {
    if let Some(f) = FEED.lock().unwrap_or_else(|e| e.into_inner()).take() {
        f.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = TcpStream::connect(("127.0.0.1", f.port));
    }
}

/// At startup: a feed that was on comes back on its saved port.
pub fn start(ob: Arc<Ob>) {
    if let Some((token, port)) = read() {
        if open(&ob, &token, port).is_ok() {
            let bound = FEED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|f| f.port);
            if bound.is_some_and(|b| b != port) {
                let _ = write(&token, bound.unwrap_or(port));
            }
        }
    }
}

fn new_token() -> String {
    let bytes: Vec<u8> = (0..2)
        .flat_map(|_| *uuid::Uuid::new_v4().as_bytes())
        .collect();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn handle(ob: &Arc<Ob>, channel: &str) -> Option<Result<Value, String>> {
    Some(match channel {
        "routine-feed:get" => Ok(status()),
        "routine-feed:create" => (|| {
            let token = new_token();
            let port = FEED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|f| f.port)
                .or(read().map(|r| r.1))
                .unwrap_or(0);
            let previous = FEED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|f| f.token.clone());
            open(ob, &token, port)?;
            let bound = FEED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|f| f.port)
                .unwrap_or(port);
            if let Err(e) = write(&token, bound) {
                match previous {
                    Some(t) => {
                        if let Some(f) = FEED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                            f.token = t;
                        }
                    }
                    None => close(),
                }
                return Err(e);
            }
            Ok(status())
        })(),
        "routine-feed:remove" => {
            let _ = std::fs::remove_file(file());
            close();
            Ok(status())
        }
        _ => return None,
    })
}

fn respond(mut s: TcpStream, code: u16, reason: &str, kind: &str, body: &[u8], head: bool) {
    let extra = if kind.starts_with("text/calendar") {
        "cache-control: no-store\r\n"
    } else {
        ""
    };
    let _ = write!(
        s,
        "HTTP/1.1 {code} {reason}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n",
        body.len()
    );
    if !head {
        let _ = s.write_all(body);
    }
}

fn serve(ob: &Ob, s: TcpStream, port: u16) {
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let mut reader = BufReader::new(match s.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    });
    let mut first = String::new();
    if reader.read_line(&mut first).is_err() {
        return;
    }
    let (mut host, mut origin) = (None, false);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "host" => host = Some(v.trim().to_string()),
                "origin" => origin = true,
                _ => {}
            }
        }
    }
    let text = "text/plain; charset=utf-8";
    let allowed = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !host.as_ref().is_some_and(|h| allowed.contains(h)) || origin {
        return respond(s, 403, "Forbidden", text, b"Forbidden", false);
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    if method != "GET" && method != "HEAD" {
        return respond(
            s,
            405,
            "Method Not Allowed",
            text,
            b"Method not allowed",
            false,
        );
    }
    let head = method == "HEAD";
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let token = path
        .strip_prefix("/routines/")
        .and_then(|t| t.strip_suffix(".ics"))
        .filter(|t| {
            !t.is_empty()
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        });
    let current = FEED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|f| f.token.clone())
        .unwrap_or_default();
    let authorized =
        token.is_some_and(|t| !current.is_empty() && constant_eq(t.as_bytes(), current.as_bytes()));
    if !authorized {
        return respond(s, 404, "Not Found", text, b"Not found", head);
    }
    let agent = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("agent="))
        .map(percent_decode);
    match document(ob, agent.as_deref()) {
        Some(body) => respond(
            s,
            200,
            "OK",
            "text/calendar; charset=utf-8",
            body.as_bytes(),
            head,
        ),
        None => respond(s, 404, "Not Found", text, b"Not found", head),
    }
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(
                    std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""),
                    16,
                ) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `localRoutineFeedDocument`: the next 30 days of active routines.
fn document(ob: &Ob, agent: Option<&str>) -> Option<String> {
    let agents = ob.store.agents();
    if let Some(id) = agent {
        if !agents.iter().any(|a| a.id == id) {
            return None;
        }
    }
    let pt = crate::tray::portuguese_in(&ob.store);
    let now = crate::store::now_ms();
    let to = now + FEED_DAYS * 86_400_000;
    let calendar = crate::routines::calendar_for(ob, now, to, now, agent, true);
    let names: std::collections::HashMap<String, String> = agents
        .iter()
        .map(|a| (a.id.clone(), a.name.clone()))
        .collect();
    let mut describe = std::collections::HashMap::new();
    let mut routine_names = std::collections::HashMap::new();
    for r in calendar["routines"].as_array().into_iter().flatten() {
        let id = r["id"].as_str().unwrap_or("").to_string();
        let owner = names
            .get(r["owner"]["agentId"].as_str().unwrap_or(""))
            .cloned()
            .unwrap_or_default();
        let tz = r["timezone"].as_str().unwrap_or("");
        let text = if pt {
            format!("Agente: {owner}\nFuso horário: {tz}")
        } else {
            format!("Agent: {owner}\nTime zone: {tz}")
        };
        describe.insert(id.clone(), text);
        routine_names.insert(id, r["name"].as_str().unwrap_or("").to_string());
    }
    let title = if pt {
        "Rotinas do OpenRust"
    } else {
        "OpenRust routines"
    };
    Some(ics(title, &calendar, &routine_names, &describe, now))
}

/// `routineFeedIcs`.
fn ics(
    title: &str,
    calendar: &Value,
    names: &std::collections::HashMap<String, String>,
    describe: &std::collections::HashMap<String, String>,
    now: i64,
) -> String {
    let stamp = ics_utc(now);
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".into(),
        "PRODID:-//OpenRust//Routines//EN".into(),
        "CALSCALE:GREGORIAN".into(),
        "METHOD:PUBLISH".into(),
        format!("NAME:{}", ics_text(title)),
        format!("X-WR-CALNAME:{}", ics_text(title)),
        "REFRESH-INTERVAL;VALUE=DURATION:PT15M".into(),
        "X-PUBLISHED-TTL:PT15M".into(),
    ];
    let mut runs: Vec<&Value> = calendar["runs"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    runs.sort_by_key(|r| r["at"].as_str().and_then(parse_instant).unwrap_or(0));
    for run in runs {
        let routine = run["routineId"].as_str().unwrap_or("");
        let Some(name) = names.get(routine) else {
            continue;
        };
        let start = ics_utc(run["at"].as_str().and_then(parse_instant).unwrap_or(0));
        lines.extend([
            "BEGIN:VEVENT".to_string(),
            format!(
                "UID:{}",
                ics_text(&format!("{routine}-{start}@routines.openrust.local"))
            ),
            format!("DTSTAMP:{stamp}"),
            format!("DTSTART:{start}"),
            "DURATION:PT15M".into(),
            format!("SUMMARY:{}", ics_text(name)),
            format!(
                "DESCRIPTION:{}",
                ics_text(describe.get(routine).map(String::as_str).unwrap_or(""))
            ),
            "TRANSP:TRANSPARENT".into(),
            "END:VEVENT".into(),
        ]);
    }
    lines.push("END:VCALENDAR".into());
    let mut out = lines
        .iter()
        .map(|l| fold(l))
        .collect::<Vec<_>>()
        .join("\r\n");
    out.push_str("\r\n");
    out
}

fn ics_utc(ms: i64) -> String {
    let s = iso(ms);
    let s = s.split('.').next().unwrap_or(&s).to_string() + "Z";
    s.replace(['-', ':'], "")
}

fn ics_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' | ';' | ',' => {
                out.push('\\');
                out.push(c);
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

fn fold(line: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut octets = 0;
    for c in line.chars() {
        let size = c.len_utf8();
        let limit = if parts.is_empty() {
            MAX_LINE_OCTETS
        } else {
            MAX_LINE_OCTETS - 1
        };
        if octets + size > limit {
            parts.push(std::mem::take(&mut current));
            octets = 0;
        }
        current.push(c);
        octets += size;
    }
    parts.push(current);
    parts.join("\r\n ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ics_escapes_and_folds() {
        assert_eq!(ics_text("a,b;c\\d\ne"), "a\\,b\\;c\\\\d\\ne");
        let long = "X".repeat(160);
        let folded = fold(&long);
        assert!(folded.split("\r\n").all(|l| l.len() <= 75));
        assert_eq!(
            ics_utc(parse_instant("2026-03-10T12:00:00.000Z").unwrap()),
            "20260310T120000Z"
        );
        assert_eq!(percent_decode("a%20b"), "a b");
    }
}
