//! Browser profiles and proxies (browser-profile-service.ts, browser-profile-store.ts,
//! browser-proxy-store.ts, contracts/ipc-browser-profiles.ts and ipc-browser-proxies.ts):
//! the `agent:admin:*-browser-*` channels. Profiles keep their own sign-ins and can go
//! through a proxy; each agent uses the shared browser, its own session, or a profile.
//! WebView2 uses a separate data directory for each browser session on Windows.

use crate::ob::{Ob, iso};
use crate::store::{Agent, now_ms};
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::sync::{LazyLock, Mutex};

const NAME_MAX: usize = 60;
const PROFILE_LIMIT: usize = 100;
const PROXY_LIMIT: usize = 50;
const ADDRESS_MAX: usize = 2048;
const IDENTIFIER_MAX: usize = 128;
const SOCKS_SIGN_IN_MAX_BYTES: usize = 255;
const PROFILE_HUES: [i64; 8] = [215, 30, 150, 320, 55, 185, 245, 0];
const AVATAR_HUES: [i64; 10] = [0, 30, 55, 100, 150, 185, 215, 245, 280, 320];
const SCHEMES: [&str; 3] = ["socks5", "http", "https"];

const AGENT_NOT_FOUND: &str = "Agent not found.";
const PROFILE_NOT_FOUND: &str = "This browser profile no longer exists.";
const NAME_TAKEN: &str = "A browser profile with this name already exists.";
const PROXY_NOT_FOUND: &str = "This proxy no longer exists.";
const ADDRESS_INVALID: &str =
    "Type a proxy address such as socks5://host:1080 or http://user:password@host:3128.";
const PROXY_TAKEN: &str = "A proxy with this address already exists.";
const PROXY_CHANGED: &str =
    "This proxy changed after you opened it. Look at it again, then try again.";
const SECRET_STORAGE: &str = "System secret storage is unavailable.";
const INVALID_PROFILE: &str = "Invalid browser profile.";
const INVALID_PROXY: &str = "Invalid browser proxy.";

static PROXY_HOST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*|\[[0-9A-Fa-f:.]+\])$")
        .unwrap_or_else(|e| panic!("{e}"))
});
static CHANGES: Mutex<()> = Mutex::new(());

pub fn migrate(conn: &rusqlite::Connection) {
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS browser_profiles (
            profile_id TEXT PRIMARY KEY, name TEXT NOT NULL, hue INTEGER NOT NULL,
            created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS browser_proxies (
            proxy_id TEXT PRIMARY KEY, kind TEXT NOT NULL DEFAULT 'address', scheme TEXT, host TEXT, port INTEGER,
            username TEXT, password TEXT, member_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS browser_profile_proxies (
            profile_id TEXT PRIMARY KEY REFERENCES browser_profiles(profile_id) ON DELETE CASCADE,
            proxy_id TEXT NOT NULL REFERENCES browser_proxies(proxy_id) ON DELETE CASCADE);",
    );
}

// ---- values ------------------------------------------------------------------------------

fn is_hex_id(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn is_identifier(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && crate::js::len(s) <= IDENTIFIER_MAX)
}

fn is_hue(v: &Value) -> bool {
    v.as_i64().is_some_and(|h| AVATAR_HUES.contains(&h))
        && v.as_f64().is_some_and(|f| f.fract() == 0.0)
}

/// browserProfileName: trimmed, 1 to 60 characters.
fn profile_name(v: &Value) -> Option<String> {
    let name = crate::js::trim(v.as_str()?);
    (!name.is_empty() && crate::js::len(name) <= NAME_MAX).then(|| name.to_string())
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// nextBrowserProfileHue: the profile color used least, first in OpenBot's order.
fn next_hue(used: &[i64]) -> i64 {
    let count = |hue: i64| used.iter().filter(|h| **h == hue).count();
    PROFILE_HUES
        .iter()
        .copied()
        .fold(PROFILE_HUES[0], |best, hue| {
            if count(hue) < count(best) { hue } else { best }
        })
}

// ---- proxy addresses -------------------------------------------------------------------------

/// decodeURIComponent, keeping the text as it is when it is not valid.
fn sign_in_part(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    let mut bytes = Vec::with_capacity(value.len());
    let raw = value.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            let hex = value
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            match hex {
                Some(b) => {
                    bytes.push(b);
                    i += 3;
                }
                None => return Some(value.to_string()),
            }
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    Some(String::from_utf8(bytes).unwrap_or_else(|_| value.to_string()))
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn is_port(s: &str) -> bool {
    (1..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// hostAndPort.
fn host_and_port(value: &str, port_required: bool) -> Option<(String, Option<String>)> {
    let text = value.strip_suffix('/').unwrap_or(value);
    let bracket = if text.starts_with('[') {
        text.find(']')
    } else {
        None
    };
    let colon = match bracket {
        None => text.rfind(':'),
        Some(b) => text[b..].find(':').map(|c| c + b),
    };
    if bracket.is_none() && text.find(':') != colon {
        return None;
    }
    let Some(colon) = colon else {
        return (!port_required).then(|| (text.to_string(), None));
    };
    let port = &text[colon + 1..];
    is_port(port).then(|| (text[..colon].to_string(), Some(port.to_string())))
}

struct Parts {
    host: String,
    port: Option<String>,
    username: String,
    password: String,
}

/// addressParts: `host:port:user:password`, or `user:password@host:port`.
fn address_parts(rest: &str, port_required: bool) -> Option<Parts> {
    if !rest.starts_with('[') {
        let fields: Vec<&str> = rest.split(':').collect();
        if fields.len() > 3 {
            let (host, port, username) = (fields[0], fields[1], fields[2]);
            if PROXY_HOST.is_match(host) && is_port(port) && !username.contains('@') {
                return Some(Parts {
                    host: host.into(),
                    port: Some(port.into()),
                    username: username.into(),
                    password: fields[3..].join(":"),
                });
            }
        }
    }
    let at = rest.rfind('@');
    let (host, port) = host_and_port(&rest[at.map_or(0, |a| a + 1)..], port_required)?;
    let sign_in = at.map_or("", |a| &rest[..a]);
    Some(match sign_in.find(':') {
        None => Parts {
            host,
            port,
            username: sign_in.into(),
            password: String::new(),
        },
        Some(c) => Parts {
            host,
            port,
            username: sign_in[..c].into(),
            password: sign_in[c + 1..].into(),
        },
    })
}

#[derive(Debug, PartialEq)]
struct Address {
    scheme: String,
    host: String,
    port: i64,
    username: Option<String>,
    password: Option<String>,
}

/// parseBrowserProxyAddress.
fn parse_address(text: &str) -> Option<Address> {
    let value = crate::js::trim(text);
    if value.is_empty()
        || crate::js::len(value) > ADDRESS_MAX
        || value.chars().any(|c| c.is_whitespace() || c == '\u{feff}')
    {
        return None;
    }
    let prefix = value.find("://").filter(|&i| {
        let s = &value[..i];
        s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    });
    let scheme = prefix.map_or("http".to_string(), |i| value[..i].to_ascii_lowercase());
    if !SCHEMES.contains(&scheme.as_str()) {
        return None;
    }
    let parts = address_parts(&value[prefix.map_or(0, |i| i + 3)..], prefix.is_none())?;
    let host = parts.host.to_lowercase();
    if !PROXY_HOST.is_match(&host) {
        return None;
    }
    let port = match &parts.port {
        None => match scheme.as_str() {
            "socks5" => 1080,
            "http" => 80,
            _ => 443,
        },
        Some(p) => p.parse::<i64>().ok()?,
    };
    if !(1..=65_535).contains(&port) {
        return None;
    }
    let username = sign_in_part(&parts.username);
    let password = sign_in_part(&parts.password);
    if username.is_none() && password.is_some() {
        return None;
    }
    let bytes = |v: &Option<String>| v.as_ref().map_or(0, String::len);
    if scheme == "socks5"
        && (bytes(&username) > SOCKS_SIGN_IN_MAX_BYTES
            || bytes(&password) > SOCKS_SIGN_IN_MAX_BYTES)
    {
        return None;
    }
    Some(Address {
        scheme,
        host,
        port,
        username,
        password,
    })
}

/// browserProxyAddressText.
fn address_text(scheme: &str, host: &str, port: i64, username: Option<&str>) -> String {
    let user = username.map_or(String::new(), |u| format!("{}@", encode_uri_component(u)));
    format!("{scheme}://{user}{host}:{port}")
}

// ---- stores ------------------------------------------------------------------------------

struct Profile {
    id: String,
    name: String,
    hue: i64,
}

fn profiles(ob: &Ob) -> Vec<Profile> {
    let db = ob.store.db();
    let Ok(mut st) = db.prepare("SELECT profile_id, name, hue FROM browser_profiles ORDER BY name COLLATE NOCASE, created_at, profile_id") else {
        return vec![];
    };
    st.query_map([], |r| {
        Ok(Profile {
            id: r.get(0)?,
            name: r.get(1)?,
            hue: r.get(2)?,
        })
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

fn profile(ob: &Ob, id: &str) -> Option<Profile> {
    ob.store
        .db()
        .query_row(
            "SELECT profile_id, name, hue FROM browser_profiles WHERE profile_id = ?1",
            [id],
            |r| {
                Ok(Profile {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    hue: r.get(2)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
}

fn require_profile(ob: &Ob, id: &str) -> Result<Profile, String> {
    profile(ob, id).ok_or_else(|| PROFILE_NOT_FOUND.to_string())
}

struct Proxy {
    id: String,
    kind: String,
    scheme: String,
    host: String,
    port: i64,
    username: Option<String>,
    has_password: bool,
    member_id: Option<String>,
}

const PROXY_COLUMNS: &str = "proxy_id, kind, COALESCE(scheme, ''), COALESCE(host, ''), COALESCE(port, 0), username, password IS NOT NULL, member_id";

fn proxy_row(r: &rusqlite::Row) -> rusqlite::Result<Proxy> {
    Ok(Proxy {
        id: r.get(0)?,
        kind: r.get(1)?,
        scheme: r.get(2)?,
        host: r.get(3)?,
        port: r.get(4)?,
        username: r.get(5)?,
        has_password: r.get(6)?,
        member_id: r.get(7)?,
    })
}

fn proxies(ob: &Ob) -> Vec<Proxy> {
    let db = ob.store.db();
    let sql = format!(
        "SELECT {PROXY_COLUMNS} FROM browser_proxies ORDER BY kind, host COLLATE NOCASE, port, created_at, proxy_id"
    );
    let Ok(mut st) = db.prepare(&sql) else {
        return vec![];
    };
    st.query_map([], proxy_row)
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

fn proxy(ob: &Ob, id: &str) -> Option<Proxy> {
    let sql = format!("SELECT {PROXY_COLUMNS} FROM browser_proxies WHERE proxy_id = ?1");
    ob.store
        .db()
        .query_row(&sql, [id], proxy_row)
        .optional()
        .ok()
        .flatten()
}

fn require_address(ob: &Ob, id: &str) -> Result<Proxy, String> {
    proxy(ob, id)
        .filter(|p| p.kind == "address")
        .ok_or_else(|| PROXY_NOT_FOUND.to_string())
}

/// `(profileId, proxyId)` pairs.
fn assignments(ob: &Ob) -> Vec<(String, String)> {
    let db = ob.store.db();
    let Ok(mut st) = db.prepare("SELECT profile_id, proxy_id FROM browser_profile_proxies") else {
        return vec![];
    };
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

fn profiles_of(proxy_id: &str, assigned: &[(String, String)]) -> Vec<String> {
    assigned
        .iter()
        .filter(|(_, p)| p == proxy_id)
        .map(|(profile, _)| profile.clone())
        .collect()
}

// ---- agents ------------------------------------------------------------------------------

fn meta(agent: &Agent) -> Map<String, Value> {
    serde_json::from_str::<Value>(&agent.meta)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn agent_profile_id(agent: &Agent) -> Option<String> {
    meta(agent)
        .get("browserProfileId")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// agentBrowserProfile.
fn agent_profile(agent: &Agent) -> Value {
    let m = meta(agent);
    match m.get("browserProfileId").and_then(Value::as_str) {
        Some(id) => json!({"kind": "profile", "profileId": id}),
        None if m.get("ownBrowserSession") == Some(&json!(true)) => json!({"kind": "agent"}),
        None => json!({"kind": "shared"}),
    }
}

#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BrowserSession {
    Shared,
    Agent(String),
    Profile(String),
}

#[cfg(windows)]
impl BrowserSession {
    pub(crate) fn agent(id: &str) -> Self {
        Self::Agent(session_key(id))
    }

    pub(crate) fn directory(&self) -> std::path::PathBuf {
        let directories = crate::paths::root()
            .join(".openrust")
            .join("browser-sessions");
        match self {
            Self::Shared => directories.join("shared"),
            Self::Agent(key) => directories.join("agents").join(key),
            Self::Profile(id) => directories.join("profiles").join(id),
        }
    }
}

#[cfg(windows)]
pub(crate) fn session_key(id: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(id))[..32].to_owned()
}

#[cfg(windows)]
static ACTIVE_SESSIONS: LazyLock<Mutex<std::collections::HashMap<BrowserSession, usize>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

#[cfg(windows)]
static CLEARING_SESSIONS: LazyLock<Mutex<std::collections::HashSet<BrowserSession>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));

#[cfg(windows)]
pub(crate) struct BrowserSessionLease(pub(crate) BrowserSession);

#[cfg(windows)]
impl Drop for BrowserSessionLease {
    fn drop(&mut self) {
        let mut active = ACTIVE_SESSIONS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(count) = active.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.0);
            }
        }
    }
}

#[cfg(windows)]
fn session_tab_count(session: &BrowserSession) -> usize {
    ACTIVE_SESSIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(session)
        .copied()
        .unwrap_or(0)
}

#[cfg(windows)]
pub(crate) fn browser_session(
    ob: &Ob,
    agent_id: Option<&str>,
) -> Result<BrowserSessionLease, String> {
    let _change = CHANGES.lock().unwrap_or_else(|error| error.into_inner());
    let session = resolve_browser_session(ob, agent_id)?;
    lease_session(session)
}

#[cfg(windows)]
pub(crate) fn restore_session(
    ob: &Ob,
    profile_id: Option<&str>,
    agent_key: Option<&str>,
) -> Result<BrowserSessionLease, String> {
    let _change = CHANGES.lock().unwrap_or_else(|error| error.into_inner());
    let session = if let Some(id) = profile_id {
        if !is_hex_id(&json!(id)) {
            return Err(INVALID_PROFILE.into());
        }
        require_profile(ob, id)?;
        BrowserSession::Profile(id.to_owned())
    } else if let Some(key) = agent_key {
        if !is_hex_id(&json!(key)) {
            return Err(INVALID_PROFILE.into());
        }
        BrowserSession::Agent(key.to_owned())
    } else {
        BrowserSession::Shared
    };
    lease_session(session)
}

#[cfg(windows)]
fn lease_session(session: BrowserSession) -> Result<BrowserSessionLease, String> {
    if session_is_clearing(&session) {
        return Err("Browser data is being cleared. Try again.".into());
    }
    *ACTIVE_SESSIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(session.clone())
        .or_default() += 1;
    Ok(BrowserSessionLease(session))
}

#[cfg(windows)]
fn session_is_clearing(session: &BrowserSession) -> bool {
    CLEARING_SESSIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(session)
}

#[cfg(windows)]
pub(crate) fn check_session_proxy(ob: &Ob, session: &BrowserSession) -> Result<(), String> {
    if let BrowserSession::Profile(id) = session
        && assignments(ob)
            .iter()
            .any(|(profile_id, _)| profile_id == id)
    {
        return Err("Browser profile proxies are unavailable in the local browser.".into());
    }
    Ok(())
}

#[cfg(windows)]
fn resolve_browser_session(ob: &Ob, agent_id: Option<&str>) -> Result<BrowserSession, String> {
    let Some(agent) = agent_id.and_then(|id| ob.store.agent(id)) else {
        return Ok(BrowserSession::Shared);
    };
    let preference = agent_profile(&agent);
    if let Some(id) = preference["profileId"].as_str() {
        if !is_hex_id(&preference["profileId"]) || profile(ob, id).is_none() {
            return Err("The browser profile of this agent no longer exists. Choose another profile in the agent settings.".into());
        }
        let session = BrowserSession::Profile(id.to_owned());
        check_session_proxy(ob, &session)?;
        return Ok(session);
    }
    if preference["kind"] == "agent" {
        return Ok(BrowserSession::agent(&agent.id));
    }
    Ok(BrowserSession::Shared)
}

#[cfg(windows)]
pub(crate) fn tab_profile(ob: &Ob, tab_id: &str, session: &BrowserSession) -> Option<Value> {
    match session {
        BrowserSession::Shared => None,
        BrowserSession::Agent(_) => Some(json!({"tabId": tab_id, "name": null, "hue": null})),
        BrowserSession::Profile(id) => profile(ob, id)
            .map(|profile| json!({"tabId": tab_id, "name": profile.name, "hue": profile.hue})),
    }
}

/// AgentStore.update for `ownBrowserSession` / `browserProfileId`.
fn set_agent_profile(ob: &Ob, mut agent: Agent, profile: &Value) -> Result<Agent, String> {
    let mut m = meta(&agent);
    match profile["kind"].as_str() {
        Some("profile") => {
            m.insert("browserProfileId".into(), profile["profileId"].clone());
            m.insert("ownBrowserSession".into(), json!(true));
        }
        kind => {
            m.insert("ownBrowserSession".into(), json!(kind == Some("agent")));
            m.remove("browserProfileId");
        }
    }
    agent.meta = Value::Object(m).to_string();
    ob.store.update_agent(&agent).map_err(|e| e.to_string())?;
    ob.event(json!({"type": "agents-changed", "agents": ob.agents()}));
    Ok(agent)
}

fn require_agent(ob: &Ob, id: &str) -> Result<Agent, String> {
    ob.store
        .agent(id)
        .ok_or_else(|| AGENT_NOT_FOUND.to_string())
}

// ---- summaries ---------------------------------------------------------------------------

fn summary(p: &Profile, agents: &[Agent]) -> Value {
    let agent_ids: Vec<&str> = agents
        .iter()
        .filter(|a| agent_profile_id(a).as_deref() == Some(p.id.as_str()))
        .map(|a| a.id.as_str())
        .collect();
    #[cfg(windows)]
    let tab_count = session_tab_count(&BrowserSession::Profile(p.id.clone()));
    #[cfg(not(windows))]
    let tab_count = 0;
    json!({"id": p.id, "name": p.name, "hue": p.hue, "agentIds": agent_ids, "tabCount": tab_count})
}

fn proxy_summary(p: &Proxy, assigned: &[(String, String)]) -> Value {
    json!({"id": p.id, "scheme": p.scheme, "host": p.host, "port": p.port, "username": p.username,
        "hasPassword": p.has_password, "profileIds": profiles_of(&p.id, assigned), "failure": null})
}

fn list(ob: &Ob) -> Value {
    let agents = ob.store.agents();
    json!({
        "profiles": profiles(ob).iter().map(|p| summary(p, &agents)).collect::<Vec<_>>(),
        "sharedAgentIds": agents.iter().filter(|a| agent_profile(a)["kind"] == "shared").map(|a| a.id.as_str()).collect::<Vec<_>>(),
    })
}

fn list_proxies(ob: &Ob) -> Value {
    let assigned = assignments(ob);
    let all = proxies(ob);
    json!({
        "proxies": all.iter().filter(|p| p.kind == "address").map(|p| proxy_summary(p, &assigned)).collect::<Vec<_>>(),
        // Computers of team members: OpenRust has one person and no team.
        "computers": all.iter().filter(|p| p.kind == "computer").map(|p| json!({
            "id": p.id, "memberId": p.member_id, "name": null, "online": false, "mine": false,
            "profileIds": profiles_of(&p.id, &assigned), "failure": null,
        })).collect::<Vec<_>>(),
    })
}

fn changed(ob: &Ob) {
    ob.event(json!({"type": "browser-profiles-changed"}));
}

// ---- changes -----------------------------------------------------------------------------

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn require_free_name(ob: &Ob, name: &str, except: Option<&str>) -> Result<(), String> {
    let taken = profiles(ob)
        .iter()
        .any(|p| Some(p.id.as_str()) != except && same_name(&p.name, name));
    if taken {
        Err(NAME_TAKEN.into())
    } else {
        Ok(())
    }
}

fn create(ob: &Ob, p: &Value) -> Result<Value, String> {
    let name = profile_name(p).ok_or("Invalid browser profile name.")?;
    let _c = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let all = profiles(ob);
    if all.len() >= PROFILE_LIMIT {
        return Err(format!(
            "You can have up to {PROFILE_LIMIT} browser profiles."
        ));
    }
    require_free_name(ob, &name, None)?;
    let hue = next_hue(&all.iter().map(|p| p.hue).collect::<Vec<_>>());
    let id = new_id();
    let now = iso(now_ms());
    ob.store
        .db()
        .execute(
            "INSERT INTO browser_profiles (profile_id, name, hue, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![id, name, hue, now],
        )
        .map_err(|e| e.to_string())?;
    let created = summary(&Profile { id, name, hue }, &ob.store.agents());
    changed(ob);
    Ok(created)
}

fn update(ob: &Ob, p: &Value) -> Result<Value, String> {
    let o = p.as_object().ok_or(INVALID_PROFILE)?;
    let id = o
        .get("profileId")
        .filter(|v| is_hex_id(v))
        .and_then(Value::as_str)
        .ok_or(INVALID_PROFILE)?;
    let hue = o.get("hue");
    if hue.is_some_and(|h| !is_hue(h)) {
        return Err("Invalid browser profile color.".into());
    }
    let name = match o.get("name") {
        None if hue.is_none() => return Err(INVALID_PROFILE.into()),
        None => None,
        Some(n) => Some(profile_name(n).ok_or("Invalid browser profile name.")?),
    };
    let _c = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let mut current = require_profile(ob, id)?;
    let now = iso(now_ms());
    if let Some(name) = name {
        require_free_name(ob, &name, Some(id))?;
        let _ = ob.store.db().execute(
            "UPDATE browser_profiles SET name = ?1, updated_at = ?2 WHERE profile_id = ?3",
            params![name, now, id],
        );
        current.name = name;
    }
    if let Some(hue) = hue.and_then(Value::as_i64) {
        let _ = ob.store.db().execute(
            "UPDATE browser_profiles SET hue = ?1, updated_at = ?2 WHERE profile_id = ?3",
            params![hue, now, id],
        );
        current.hue = hue;
    }
    let updated = summary(&current, &ob.store.agents());
    changed(ob);
    Ok(updated)
}

fn clear_target<'a>(ob: &Ob, p: &'a Value) -> Result<(&'a str, bool), String> {
    let o = p
        .as_object()
        .filter(|o| o.len() == 1)
        .ok_or("Invalid browser data target.")?;
    if let Some(id) = o
        .get("profileId")
        .filter(|v| is_hex_id(v))
        .and_then(Value::as_str)
    {
        require_profile(ob, id)?;
        Ok((id, true))
    } else if let Some(id) = o
        .get("agentId")
        .filter(|v| is_identifier(v))
        .and_then(Value::as_str)
    {
        require_agent(ob, id)?;
        Ok((id, false))
    } else {
        Err("Invalid browser data target.".into())
    }
}

#[cfg(not(windows))]
fn clear(ob: &Ob, p: &Value) -> Result<Value, String> {
    let _change = CHANGES.lock().unwrap_or_else(|error| error.into_inner());
    clear_target(ob, p)?;
    changed(ob);
    Ok(Value::Null)
}

#[cfg(not(windows))]
fn delete(ob: &Ob, p: &Value) -> Result<Value, String> {
    let id = p.as_str().filter(|_| is_hex_id(p)).ok_or(INVALID_PROFILE)?;
    let _c = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    require_profile(ob, id)?;
    delete_profile_record(ob, id)?;
    changed(ob);
    Ok(Value::Null)
}

fn delete_profile_record(ob: &Ob, id: &str) -> Result<(), String> {
    let transaction = || -> rusqlite::Result<usize> {
        let mut db = ob.store.db();
        let tx = db.transaction()?;
        let agents = tx.execute(
            "UPDATE agents
             SET meta = json_set(json_remove(meta, '$.browserProfileId'), '$.ownBrowserSession', json('false'))
             WHERE CASE WHEN json_valid(meta) THEN json_extract(meta, '$.browserProfileId') END = ?1",
            [id],
        )?;
        tx.execute(
            "DELETE FROM browser_profile_proxies WHERE profile_id = ?1",
            [id],
        )?;
        tx.execute("DELETE FROM browser_profiles WHERE profile_id = ?1", [id])?;
        tx.commit()?;
        Ok(agents)
    };
    if transaction().map_err(|error| error.to_string())? != 0 {
        ob.event(json!({"type": "agents-changed", "agents": ob.agents()}));
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) struct BrowserDataChange {
    pub(crate) session: BrowserSession,
    delete: bool,
}

#[cfg(windows)]
impl BrowserDataChange {
    pub(crate) fn start(ob: &Ob, payload: &Value, delete: bool) -> Result<Self, String> {
        let _change = CHANGES.lock().unwrap_or_else(|error| error.into_inner());
        let session = if delete {
            let id = payload
                .as_str()
                .filter(|_| is_hex_id(payload))
                .ok_or(INVALID_PROFILE)?;
            require_profile(ob, id)?;
            BrowserSession::Profile(id.to_owned())
        } else {
            let (id, is_profile) = clear_target(ob, payload)?;
            if is_profile {
                BrowserSession::Profile(id.to_owned())
            } else {
                BrowserSession::agent(id)
            }
        };
        if !CLEARING_SESSIONS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(session.clone())
        {
            return Err("Browser data is being cleared. Try again.".into());
        }
        Ok(Self { session, delete })
    }

    pub(crate) fn ensure_idle(&self) -> Result<(), String> {
        if session_tab_count(&self.session) != 0 {
            return Err("A tab still uses this browser session. Try again.".into());
        }
        Ok(())
    }

    pub(crate) fn finish(self, ob: &Ob) -> Result<Value, String> {
        let _change = CHANGES.lock().unwrap_or_else(|error| error.into_inner());
        if self.delete
            && let BrowserSession::Profile(id) = &self.session
        {
            delete_profile_record(ob, id)?;
        }
        changed(ob);
        Ok(Value::Null)
    }
}

#[cfg(windows)]
impl Drop for BrowserDataChange {
    fn drop(&mut self) {
        CLEARING_SESSIONS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.session);
    }
}

/// requireString(value, "agentId").
fn agent_id(p: &Value) -> Result<&str, String> {
    let s = p
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or("agentId is required.")?;
    if crate::js::len(s) > IDENTIFIER_MAX {
        return Err("agentId is too long.".into());
    }
    Ok(s)
}

fn decode_agent_profile(v: &Value) -> Option<Value> {
    let o = v.as_object()?;
    match o.get("kind")?.as_str()? {
        kind @ ("shared" | "agent") if o.len() == 1 => Some(json!({"kind": kind})),
        "profile" if o.len() == 2 && o.get("profileId").is_some_and(is_hex_id) => {
            Some(json!({"kind": "profile", "profileId": o["profileId"]}))
        }
        _ => None,
    }
}

fn update_agent(ob: &Ob, p: &Value) -> Result<Value, String> {
    let id = p["agentId"]
        .as_str()
        .filter(|_| is_identifier(&p["agentId"]))
        .ok_or(INVALID_PROFILE)?;
    let wanted = decode_agent_profile(&p["profile"]).ok_or(INVALID_PROFILE)?;
    let _c = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let agent = require_agent(ob, id)?;
    if let Some(profile_id) = wanted["profileId"].as_str() {
        require_profile(ob, profile_id)?;
    }
    let agent = set_agent_profile(ob, agent, &wanted)?;
    changed(ob);
    Ok(agent_profile(&agent))
}

fn save_proxy(ob: &Ob, p: &Value) -> Result<Value, String> {
    let o = p.as_object().ok_or(INVALID_PROXY)?;
    let address = o
        .get("address")
        .and_then(Value::as_str)
        .filter(|a| crate::js::len(a) <= ADDRESS_MAX)
        .ok_or(INVALID_PROXY)?;
    let edit = match o.get("proxyId") {
        None => None,
        Some(id) => {
            let previous = o
                .get("previousAddress")
                .and_then(Value::as_str)
                .filter(|a| crate::js::len(a) <= ADDRESS_MAX)
                .ok_or(INVALID_PROXY)?;
            let keep = match o.get("keepPassword") {
                None => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(INVALID_PROXY.into()),
            };
            let id = id.as_str().filter(|_| is_hex_id(id)).ok_or(INVALID_PROXY)?;
            Some((id.to_string(), previous.to_string(), keep))
        }
    };
    let _c = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let parsed = parse_address(address).ok_or(ADDRESS_INVALID)?;
    let existing = match &edit {
        Some((id, previous, _)) => {
            let e = require_address(ob, id)?;
            if address_text(&e.scheme, &e.host, e.port, e.username.as_deref()) != *previous {
                return Err(PROXY_CHANGED.into());
            }
            Some(e)
        }
        None => None,
    };
    let all: Vec<Proxy> = proxies(ob)
        .into_iter()
        .filter(|p| p.kind == "address")
        .collect();
    if existing.is_none() && all.len() >= PROXY_LIMIT {
        return Err(format!("You can have up to {PROXY_LIMIT} proxies."));
    }
    let editing = edit.as_ref().map(|(id, _, _)| id.as_str());
    let taken = all.iter().any(|x| {
        Some(x.id.as_str()) != editing
            && x.scheme == parsed.scheme
            && x.host == parsed.host
            && x.port == parsed.port
            && x.username == parsed.username
    });
    if taken {
        return Err(PROXY_TAKEN.into());
    }
    let password = match &parsed.password {
        Some(secret) => Some(crate::secret::protect(secret).ok_or(SECRET_STORAGE)?),
        None => match (&existing, &edit) {
            (Some(e), Some((_, _, true))) if parsed.username.is_some() => ob
                .store
                .db()
                .query_row(
                    "SELECT password FROM browser_proxies WHERE proxy_id = ?1",
                    [&e.id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .ok()
                .flatten(),
            _ => None,
        },
    };
    let now = iso(now_ms());
    let id = match &existing {
        None => {
            let id = new_id();
            ob.store
                .db()
                .execute(
                    "INSERT INTO browser_proxies (proxy_id, scheme, host, port, username, password, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                    params![id, parsed.scheme, parsed.host, parsed.port, parsed.username, password, now],
                )
                .map_err(|e| e.to_string())?;
            id
        }
        Some(e) => {
            ob.store
                .db()
                .execute(
                    "UPDATE browser_proxies SET scheme = ?1, host = ?2, port = ?3, username = ?4, password = ?5, updated_at = ?6
                     WHERE proxy_id = ?7",
                    params![parsed.scheme, parsed.host, parsed.port, parsed.username, password, now, e.id],
                )
                .map_err(|e| e.to_string())?;
            e.id.clone()
        }
    };
    let saved = proxy_summary(&require_address(ob, &id)?, &assignments(ob));
    changed(ob);
    Ok(saved)
}

fn delete_proxy(ob: &Ob, p: &Value) -> Result<Value, String> {
    let seen = p["profileIds"]
        .as_array()
        .filter(|l| l.len() <= PROFILE_LIMIT && l.iter().all(is_hex_id))
        .ok_or(INVALID_PROXY)?;
    let id = p["proxyId"]
        .as_str()
        .filter(|_| is_hex_id(&p["proxyId"]))
        .ok_or(INVALID_PROXY)?;
    let _c = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    proxy(ob, id).ok_or(PROXY_NOT_FOUND)?;
    let users = profiles_of(id, &assignments(ob));
    if users.len() != seen.len() || users.iter().any(|u| !seen.iter().any(|s| s == u)) {
        return Err(PROXY_CHANGED.into());
    }
    let db = ob.store.db();
    let _ = db.execute(
        "DELETE FROM browser_profile_proxies WHERE proxy_id = ?1",
        [id],
    );
    let _ = db.execute("DELETE FROM browser_proxies WHERE proxy_id = ?1", [id]);
    drop(db);
    changed(ob);
    Ok(Value::Null)
}

fn set_profile_proxy(ob: &Ob, p: &Value) -> Result<Value, String> {
    let profile_id = p["profileId"]
        .as_str()
        .filter(|_| is_hex_id(&p["profileId"]))
        .ok_or(INVALID_PROFILE)?;
    let proxy_id = match &p["proxyId"] {
        Value::Null => None,
        v => Some(v.as_str().filter(|_| is_hex_id(v)).ok_or(INVALID_PROXY)?),
    };
    let _c = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    require_profile(ob, profile_id)?;
    if let Some(id) = proxy_id {
        proxy(ob, id).ok_or(PROXY_NOT_FOUND)?;
    }
    let current = assignments(ob)
        .into_iter()
        .find(|(profile, _)| profile == profile_id)
        .map(|(_, proxy)| proxy);
    if current.as_deref() != proxy_id {
        #[cfg(windows)]
        {
            let session = BrowserSession::Profile(profile_id.to_owned());
            if session_tab_count(&session) != 0 || session_is_clearing(&session) {
                return Err("A tab still uses this browser session. Try again.".into());
            }
        }
        let db = ob.store.db();
        match proxy_id {
            None => {
                let _ = db.execute(
                    "DELETE FROM browser_profile_proxies WHERE profile_id = ?1",
                    [profile_id],
                );
            }
            Some(id) => {
                let _ = db.execute(
                    "INSERT INTO browser_profile_proxies (profile_id, proxy_id) VALUES (?1, ?2)
                     ON CONFLICT(profile_id) DO UPDATE SET proxy_id = excluded.proxy_id",
                    params![profile_id, id],
                );
            }
        }
    }
    changed(ob);
    Ok(Value::Null)
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    // coverage-partial: agent:admin:set-browser-profile-proxy — persiste a configuração; sai com erro se houver abas no perfil
    Some(match channel {
        "agent:admin:list-browser-profiles" => Ok(list(ob)),
        "agent:admin:create-browser-profile" => create(ob, p),
        "agent:admin:edit-browser-profile" => update(ob, p),
        #[cfg(not(windows))]
        "agent:admin:clear-browser-data" => clear(ob, p),
        #[cfg(not(windows))]
        "agent:admin:delete-browser-profile" => delete(ob, p),
        "agent:admin:get-browser-profile" => agent_id(p)
            .and_then(|id| require_agent(ob, id))
            .map(|a| agent_profile(&a)),
        "agent:admin:update-browser-profile" => update_agent(ob, p),
        "agent:admin:list-browser-proxies" => Ok(list_proxies(ob)),
        "agent:admin:save-browser-proxy" => save_proxy(ob, p),
        "agent:admin:delete-browser-proxy" => delete_proxy(ob, p),
        "agent:admin:set-browser-profile-proxy" => set_profile_proxy(ob, p),
        // Sharing this computer's connection is for team servers only.
        "agent:admin:get-browser-computer-sharing" => Ok(Value::Null),
        "agent:admin:set-browser-computer-sharing" => {
            Err("Agent settings are not supported by this connection.".into())
        }
        #[cfg(not(windows))]
        "agent:admin:list-browser-tab-profiles" => Ok(json!([])),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(text: &str) -> Option<(String, String, i64, Option<String>, Option<String>)> {
        parse_address(text).map(|a| (a.scheme, a.host, a.port, a.username, a.password))
    }

    #[test]
    fn proxy_addresses() {
        assert_eq!(
            addr("socks5://Host.Example:1080"),
            Some(("socks5".into(), "host.example".into(), 1080, None, None))
        );
        assert_eq!(
            addr("http://user:p%40ss@proxy:3128/"),
            Some((
                "http".into(),
                "proxy".into(),
                3128,
                Some("user".into()),
                Some("p@ss".into())
            ))
        );
        assert_eq!(
            addr("proxy.example:8080"),
            Some(("http".into(), "proxy.example".into(), 8080, None, None))
        );
        assert_eq!(addr("proxy.example"), None);
        assert_eq!(
            addr("https://proxy.example"),
            Some(("https".into(), "proxy.example".into(), 443, None, None))
        );
        assert_eq!(
            addr("1.2.3.4:8000:bob:se:cret"),
            Some((
                "http".into(),
                "1.2.3.4".into(),
                8000,
                Some("bob".into()),
                Some("se:cret".into())
            ))
        );
        assert_eq!(
            addr("http://[::1]:9000"),
            Some(("http".into(), "[::1]".into(), 9000, None, None))
        );
        assert_eq!(addr("ftp://host:21"), None);
        assert_eq!(addr("http://host:0"), None);
        assert_eq!(addr("http://:pw@host:80"), None);
        assert_eq!(addr("http://a b:80"), None);
        assert_eq!(
            addr("http://bad%zz@host:80").and_then(|a| a.3),
            Some("bad%zz".into())
        );
        assert_eq!(
            address_text("http", "h", 80, Some("a b@c")),
            "http://a%20b%40c@h:80"
        );
    }

    #[test]
    fn hues_and_names() {
        assert_eq!(next_hue(&[]), 215);
        assert_eq!(next_hue(&[215]), 30);
        assert_eq!(next_hue(&[215, 30, 150, 320, 55, 185, 245, 0]), 215);
        assert_eq!(profile_name(&json!("  Trabalho ")), Some("Trabalho".into()));
        assert_eq!(profile_name(&json!(" ")), None);
        assert!(same_name("Trabalho", "TRABALHO"));
        assert!(is_hex_id(&json!("0123456789abcdef0123456789abcdef")));
        assert!(!is_hex_id(&json!("0123456789ABCDEF0123456789abcdef")));
        assert_eq!(
            decode_agent_profile(&json!({"kind": "agent"})),
            Some(json!({"kind": "agent"}))
        );
        assert_eq!(
            decode_agent_profile(&json!({"kind": "agent", "x": 1})),
            None
        );
    }
}
