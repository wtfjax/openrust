//! Local MCP server settings and provider handoff.

use crate::store::Store;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

const KEY: &str = "mcp-servers";
const SERVER_LIMIT: usize = 100;
const GONE: &str = "This MCP server no longer exists.";
const INVALID: &str = "OpenRust cannot save this MCP server configuration.";
const ACCESS_INVALID: &str = "Invalid MCP access change.";
const ACCESS_STALE: &str = "Someone changed the access to this MCP server. Make your change again.";

#[derive(Clone)]
pub struct Config {
    pub id: String,
    pub name: String,
    pub stdio: bool,
    pub enabled: bool,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub passthrough: Vec<String>,
    pub cwd: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

impl Config {
    fn parse(value: &Value) -> Result<Self, String> {
        if !value.is_object() {
            return Err("An MCP server is required.".into());
        }
        let stdio = match value["transport"].as_str() {
            Some("stdio") => true,
            Some("http") => false,
            _ => return Err("Choose a stdio or HTTP transport.".into()),
        };
        let enabled = parse_enabled(value)?;
        let id = bounded(&value["id"], "MCP server", 128)?.to_owned();
        let name = required(&value["name"], "Name", 80)?.trim().to_owned();
        let command = bounded(&value["command"], "Command", 4096)?
            .trim()
            .to_owned();
        let args = string_list(&value["args"], "Arguments", 64, 4096)?;
        let env = pairs(&value["env"], "Environment", 64, 8192)?;
        let passthrough = string_list(&value["envPassthrough"], "Environment", 64, 255)?;
        let cwd = bounded(&value["workingDirectory"], "Working directory", 4096)?
            .trim()
            .to_owned();
        let url = bounded(&value["url"], "Address", 2048)?.trim().to_owned();
        let headers = pairs(&value["headers"], "Headers", 32, 8192)?;

        if matches!(
            name.to_ascii_lowercase().as_str(),
            "openbot" | "openbot_browser" | "openrust" | "computer_use"
        ) {
            return Err(format!("OpenRust already uses the name {name}."));
        }
        if stdio {
            if command.is_empty() {
                return Err("Enter the command that launches this server.".into());
            }
            if command.contains('\0') || cwd.contains('\0') || args.iter().any(|v| v.contains('\0'))
            {
                return Err(INVALID.into());
            }
            let passthrough: Vec<_> = passthrough
                .into_iter()
                .filter_map(|name| (!name.trim().is_empty()).then(|| name.trim().to_owned()))
                .collect();
            if env
                .iter()
                .any(|(key, value)| !env_name(key) || value.contains('\0'))
                || passthrough.iter().any(|key| !env_name(key))
            {
                return Err("Environment holds an invalid name or value.".into());
            }
            return Ok(Self {
                id,
                name,
                enabled,
                stdio,
                command,
                args,
                env,
                passthrough,
                cwd,
                url: String::new(),
                headers: Vec::new(),
            });
        }
        let parsed = url::Url::parse(&url).map_err(|_| "Enter an http or https address.")?;
        if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
            return Err("Enter an http or https address.".into());
        }
        if parsed.host_str().is_some_and(is_openbot_host) {
            return Err("OpenRust does not connect to OpenBot cloud services.".into());
        }
        if headers.iter().any(|(key, _)| !header_name(key)) {
            return Err("Header names cannot contain spaces or symbols such as : ( ) /. Use a name such as Authorization, and put the key or token in Value.".into());
        }
        if headers
            .iter()
            .any(|(_, value)| value.bytes().any(|b| b < 32 && b != b'\t' || b == 127))
        {
            return Err("Header values cannot contain control characters.".into());
        }
        Ok(Self {
            id,
            name,
            enabled,
            stdio,
            url,
            headers,
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            passthrough: Vec::new(),
            cwd: String::new(),
        })
    }

    fn as_json(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "transport": if self.stdio { "stdio" } else { "http" },
            "enabled": self.enabled, "command": self.command, "args": self.args,
            "env": pair_json(&self.env), "envPassthrough": self.passthrough,
            "workingDirectory": self.cwd, "url": self.url, "headers": pair_json(&self.headers),
        })
    }

    pub fn launch_env(&self) -> BTreeMap<String, String> {
        let mut vars: BTreeMap<String, String> = BTreeMap::new();
        for key in &self.passthrough {
            if let Ok(value) = std::env::var(key) {
                vars.insert(key.clone(), value);
            }
        }
        for (key, value) in &self.env {
            if cfg!(windows) {
                vars.retain(|name, _| !name.eq_ignore_ascii_case(key));
            }
            vars.insert(key.clone(), value.clone());
        }
        vars
    }

    pub fn launch(&self) -> Result<std::process::Command, String> {
        let env = self.launch_env();
        let program = self.program(&env)?;
        let mut command = crate::proc::command(&program);
        command.args(&self.args).env_clear();
        // Match the MCP stdio clients' default environment. Other variables
        // are inherited only if the server configuration explicitly asks for them.
        for key in [
            "APPDATA",
            "HOMEDRIVE",
            "HOMEPATH",
            "LOCALAPPDATA",
            "PATH",
            "PROCESSOR_ARCHITECTURE",
            "PROGRAMFILES",
            "SYSTEMDRIVE",
            "SYSTEMROOT",
            "TEMP",
            "USERNAME",
            "USERPROFILE",
            "HOME",
            "LOGNAME",
            "SHELL",
            "TERM",
            "USER",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command.envs(env);
        if let Some(path) = self.working_dir() {
            command.current_dir(path);
        }
        Ok(command)
    }

    pub fn working_dir(&self) -> Option<PathBuf> {
        (!self.cwd.is_empty()).then(|| {
            let path = expand_home(&self.cwd);
            std::path::absolute(&path).unwrap_or(path)
        })
    }

    pub fn program(&self, env: &BTreeMap<String, String>) -> Result<PathBuf, String> {
        let path = expand_home(&self.command);
        if path.is_absolute() {
            if path.is_file() {
                return Ok(path);
            }
        } else if self.command.starts_with('.') {
            let cwd = self
                .working_dir()
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_default();
            let candidate = cwd.join(&path);
            if candidate.is_file() {
                return Ok(candidate);
            }
        } else if path.components().count() == 1 {
            let configured_path = env.iter().find(|(key, _)| {
                if cfg!(windows) {
                    key.eq_ignore_ascii_case("PATH")
                } else {
                    key.as_str() == "PATH"
                }
            });
            let found = match configured_path {
                Some((_, path)) => which::which_in(&self.command, Some(path), Path::new("")),
                None => which::which_global(&self.command),
            };
            if let Ok(path) = found {
                return Ok(path);
            }
        }
        Err(format!("Command not found: {}", self.command))
    }
}

fn is_openbot_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    ["openbot.run", "openbot.site"].into_iter().any(|domain| {
        host == domain
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

fn expand_home(path: &str) -> PathBuf {
    let relative = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"));
    if let (Some(home), Some(tail)) = (dirs::home_dir(), relative.or((path == "~").then_some(""))) {
        return home.join(tail);
    }
    PathBuf::from(path)
}

fn env_name(name: &str) -> bool {
    !name.contains(['=', '\0'])
}

fn header_name(name: &str) -> bool {
    name.bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+.^_\x60|~-".contains(&c))
}

fn bounded<'a>(value: &'a Value, field: &str, max: usize) -> Result<&'a str, String> {
    let text = value
        .as_str()
        .ok_or_else(|| format!("{field} must be text."))?;
    if text.encode_utf16().count() > max {
        return Err(format!("{field} is too long."));
    }
    Ok(text)
}

fn required<'a>(value: &'a Value, field: &str, max: usize) -> Result<&'a str, String> {
    if !value.as_str().is_some_and(|s| !s.trim().is_empty()) {
        return Err(format!("{field} is required."));
    }
    bounded(value, field, max)
}

fn entries<'a>(value: &'a Value, field: &str, count: usize) -> Result<&'a [Value], String> {
    value
        .as_array()
        .filter(|items| items.len() <= count)
        .map(Vec::as_slice)
        .ok_or_else(|| format!("{field} holds too many entries."))
}

fn string_list(
    value: &Value,
    field: &str,
    count: usize,
    max: usize,
) -> Result<Vec<String>, String> {
    let result: Result<Vec<_>, _> = entries(value, field, count)?
        .iter()
        .map(|entry| bounded(entry, field, max).map(str::to_owned))
        .collect();
    Ok(result?
        .into_iter()
        .filter(|item| !item.trim().is_empty())
        .collect())
}

fn pairs(
    value: &Value,
    field: &str,
    count: usize,
    max: usize,
) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    for entry in entries(value, field, count)? {
        let key = bounded(&entry["key"], field, 255)
            .map_err(|_| format!("{field} holds an invalid name."))?
            .trim();
        let value = bounded(&entry["value"], field, max)?;
        if !key.is_empty() {
            pairs.push((key.to_owned(), value.to_owned()));
        }
    }
    Ok(pairs)
}

fn pair_json(pairs: &[(String, String)]) -> Vec<Value> {
    pairs
        .iter()
        .map(|(k, v)| json!({ "key": k, "value": v }))
        .collect()
}

fn parse_enabled(value: &Value) -> Result<bool, String> {
    value["enabled"]
        .as_bool()
        .ok_or("The enabled state must be a boolean.".into())
}

fn input_config(input: &Value) -> Result<Config, String> {
    Config::parse(&input["config"])
}

fn server_id(input: &Value) -> Result<&str, String> {
    if !input.is_object() {
        return Err("An MCP server is required.".into());
    }
    required(&input["mcpServerId"], "MCP server", 128)
}

#[derive(Default)]
struct Saved {
    revision: u64,
    rows: Vec<(Config, Value)>,
}

fn read(db: &Connection) -> Result<Saved, String> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key = ?1", [KEY], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|_| "OpenRust could not read MCP server settings.")?;
    let Some(raw) = raw else {
        return Ok(Saved::default());
    };
    let doc: Value =
        serde_json::from_str(&raw).map_err(|_| "OpenRust could not read MCP server settings.")?;
    let revision = doc["revision"]
        .as_u64()
        .filter(|revision| doc["version"] == 1 && *revision <= MAX_REVISION)
        .ok_or("OpenRust could not read MCP server settings.")?;
    let mut rows = Vec::new();
    for entry in doc["servers"]
        .as_array()
        .ok_or("OpenRust could not read MCP server settings.")?
    {
        let json = entry["config"]
            .as_str()
            .and_then(crate::secret::unprotect)
            .ok_or("OpenRust could not decrypt MCP server settings.")?;
        let config: Value = serde_json::from_str(&json)
            .map_err(|_| "OpenRust could not read MCP server settings.")?;
        rows.push((Config::parse(&config)?, parse_access(&entry["access"])?));
    }
    Ok(Saved { revision, rows })
}

fn write(db: &Connection, saved: &Saved) -> Result<(), String> {
    let mut rows = Vec::new();
    for (config, access) in &saved.rows {
        if !cfg!(windows) && (!config.env.is_empty() || !config.headers.is_empty()) {
            return Err("OpenRust cannot encrypt MCP server credentials on this platform.".into());
        }
        let encrypted = crate::secret::protect(&config.as_json().to_string())
            .ok_or("OpenRust could not encrypt MCP server settings.")?;
        rows.push(json!({ "config": encrypted, "access": access }));
    }
    let doc = json!({ "version": 1, "revision": saved.revision, "servers": rows });
    db.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [KEY, &doc.to_string()],
    )
    .map_err(|_| "OpenRust could not save MCP server settings.")?;
    Ok(())
}

fn change(
    store: &Store,
    f: impl FnOnce(&mut Saved) -> Result<Value, String>,
) -> Result<Value, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "OpenRust could not save MCP server settings.")?;
    let mut saved = read(&tx)?;
    let result = f(&mut saved)?;
    write(&tx, &saved)?;
    tx.commit()
        .map_err(|_| "OpenRust could not save MCP server settings.")?;
    Ok(result)
}

fn list(saved: &Saved) -> Value {
    Value::Array(saved.rows.iter().map(|(row, _)| row.as_json()).collect())
}

pub(crate) fn configured_names(store: &Store) -> Result<HashSet<String>, String> {
    Ok(read(&store.db())?
        .rows
        .into_iter()
        .map(|(config, _)| config.name.to_lowercase())
        .collect())
}

fn default_access() -> Value {
    json!({ "agents": null, "everyone": "use", "roles": {} })
}

const MAX_REVISION: u64 = (1 << 53) - 1;

fn parse_access(value: &Value) -> Result<Value, String> {
    let Some(access) = value.as_object().filter(|access| access.len() == 3) else {
        return Err(ACCESS_INVALID.into());
    };
    let level = |v: &Value| matches!(v.as_str(), Some("none" | "use" | "manage"));
    let identifier = |id: &str| !id.is_empty() && id.encode_utf16().count() <= 128;
    let roles = access
        .get("roles")
        .and_then(Value::as_object)
        .filter(|roles| {
            roles.len() <= 100 && roles.iter().all(|(id, lv)| identifier(id) && level(lv))
        })
        .ok_or(ACCESS_INVALID)?;
    if !level(&value["everyone"]) {
        return Err(ACCESS_INVALID.into());
    }
    let agents = match access.get("agents") {
        Some(Value::Null) => Value::Null,
        Some(Value::Array(agents)) if agents.len() <= 1000 => {
            let mut unique = Vec::new();
            for agent in agents {
                let id = agent
                    .as_str()
                    .filter(|id| identifier(id))
                    .ok_or(ACCESS_INVALID)?;
                if !unique.contains(&id) {
                    unique.push(id);
                }
            }
            json!(unique)
        }
        _ => return Err(ACCESS_INVALID.into()),
    };
    Ok(json!({ "agents": agents, "everyone": value["everyone"], "roles": roles }))
}

fn access_snapshot(saved: &Saved) -> Value {
    let mine: Map<_, _> = saved
        .rows
        .iter()
        .map(|(row, _)| (row.id.clone(), json!("manage")))
        .collect();
    let servers: Map<_, _> = saved
        .rows
        .iter()
        .map(|(row, access)| (row.id.clone(), access.clone()))
        .collect();
    json!({ "revision": saved.revision, "mine": mine, "servers": servers })
}

fn set_access(store: &Store, input: &Value) -> Result<Value, String> {
    let id = input["mcpServerId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.encode_utf16().count() <= 128)
        .ok_or(ACCESS_INVALID)?;
    let revision = input["revision"]
        .as_u64()
        .filter(|n| *n < MAX_REVISION)
        .ok_or(ACCESS_INVALID)?;
    if !input.as_object().is_some_and(|object| object.len() == 3) {
        return Err(ACCESS_INVALID.into());
    }
    let update = parse_access(&input["access"])?;
    change(store, |saved| {
        let (_, access) = saved
            .rows
            .iter_mut()
            .find(|(row, _)| row.id == id)
            .ok_or(ACCESS_INVALID)?;
        if saved.revision != revision {
            return Err(ACCESS_STALE.into());
        }
        *access = update;
        saved.revision += 1;
        Ok(access_snapshot(saved))
    })
}

pub fn handle(
    store: &Store,
    channel: &str,
    arg: &Value,
    payload: &Value,
) -> Option<Result<Value, String>> {
    let handler: fn(&Store, &Value) -> Result<Value, String> = match channel {
        "servers:mcp:list" => |store, _| read(&store.db()).map(|saved| list(&saved)),
        "servers:mcp:save" => save,
        "servers:mcp:remove" => remove,
        "servers:mcp:set-enabled" => set_enabled,
        "servers:mcp:get-access" => {
            |store, _| read(&store.db()).map(|saved| access_snapshot(&saved))
        }
        "servers:mcp:set-access" => set_access,
        "servers:mcp:test" => {
            |_, payload| input_config(payload).map(|config| crate::mcp_probe::test(&config))
        }
        _ => return None,
    };
    if arg
        .get("serverId")
        .is_some_and(|id| id != crate::ob::LOCAL_SERVER)
    {
        return Some(Err("MCP servers are not supported by this server.".into()));
    }
    Some(handler(store, payload))
}

fn save(store: &Store, payload: &Value) -> Result<Value, String> {
    let mut config = input_config(payload)?;
    change(store, |saved| {
        let existing = saved.rows.iter().position(|(row, _)| row.id == config.id);
        if !config.id.is_empty() && existing.is_none() {
            return Err(GONE.into());
        }
        if existing.is_none() && saved.rows.len() >= SERVER_LIMIT {
            return Err(format!("OpenRust keeps up to {SERVER_LIMIT} MCP servers."));
        }
        if saved
            .rows
            .iter()
            .any(|(row, _)| row.name == config.name && row.id != config.id)
        {
            return Err(format!(
                "An MCP server named {} already exists.",
                config.name
            ));
        }
        match existing {
            Some(idx) => saved.rows[idx].0 = config,
            None => {
                config.id = format!("mcp-{}", uuid::Uuid::new_v4());
                saved.rows.push((config, default_access()));
            }
        }
        Ok(list(saved))
    })
}

fn remove(store: &Store, payload: &Value) -> Result<Value, String> {
    let id = server_id(payload)?;
    change(store, |saved| {
        saved.rows.retain(|(row, _)| row.id != id);
        Ok(list(saved))
    })
}

fn set_enabled(store: &Store, payload: &Value) -> Result<Value, String> {
    if !payload.is_object() {
        return Err("An MCP server is required.".into());
    }
    let enabled = parse_enabled(payload)?;
    let id = server_id(payload)?;
    change(store, |saved| {
        let (row, _) = saved
            .rows
            .iter_mut()
            .find(|(row, _)| row.id == id)
            .ok_or(GONE)?;
        row.enabled = enabled;
        Ok(list(saved))
    })
}

fn configurations(store: &Store, agent: &crate::store::Agent) -> Result<Vec<Config>, String> {
    if crate::providers::workspace_only(agent) {
        // A provider can launch MCP commands outside its shell sandbox.
        return Ok(Vec::new());
    }
    let saved = read(&store.db())?;
    let rows = saved
        .rows
        .into_iter()
        .filter_map(|(row, access)| {
            let allows = access["agents"]
                .as_array()
                .is_none_or(|agents| agents.iter().any(|id| id == agent.id.as_str()));
            (allows && row.enabled).then_some(row)
        })
        .collect();
    Ok(rows)
}

fn for_agent(input: &crate::providers::TurnInput) -> Vec<Config> {
    if input.mcp_exe.is_none()
        || input
            .lane
            .as_deref()
            .is_some_and(crate::channels::turns::is_thread_id)
    {
        return Vec::new();
    }
    input
        .store
        .and_then(|store| configurations(store, input.agent).ok())
        .unwrap_or_default()
}

pub fn relay_stdio(args: &[String]) -> i32 {
    let run = || -> Result<i32, String> {
        let [id, agent_id] = args else {
            return Err("An MCP server and agent are required.".into());
        };
        let store = Store::open(&crate::paths::database())
            .map_err(|_| "OpenRust could not read MCP server settings.")?;
        let agent = store
            .agent(agent_id)
            .ok_or("This agent no longer exists.")?;
        let cfg = configurations(&store, &agent)?
            .into_iter()
            .find(|cfg| cfg.id == *id && cfg.stdio)
            .ok_or("This MCP server is disabled or does not allow this agent.")?;
        cfg.launch()?
            .status()
            .map(|status| status.code().unwrap_or(1))
            .map_err(|_| "The MCP server did not start.".into())
    };
    match run() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    }
}

fn bridge_args(row: &Config, input: &crate::providers::TurnInput) -> Value {
    json!(["mcp-configured-stdio", row.id, input.agent.id])
}

fn provider_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn builtin(input: &crate::providers::TurnInput) -> Map<String, Value> {
    let mut servers = Map::new();
    if let Some(exe) = &input.mcp_exe {
        servers.insert(
            "openrust".into(),
            json!({ "command": exe, "args": input.mcp_args() }),
        );
    }
    servers
}

pub fn for_codex(input: &crate::providers::TurnInput) -> Map<String, Value> {
    let mut servers = builtin(input);
    for row in for_agent(input) {
        let name = format!("openrust_{}", provider_name(&row.name));
        let def = if row.stdio {
            json!({ "command": input.mcp_exe, "args": bridge_args(&row, input), "enabled": true })
        } else {
            let headers: BTreeMap<_, _> = row.headers.into_iter().collect();
            json!({ "url": row.url, "http_headers": headers, "enabled": true })
        };
        servers.entry(name).or_insert(def);
    }
    servers
}

pub fn for_acp(input: &crate::providers::TurnInput, capabilities: &Value) -> Value {
    let mut servers = Vec::new();
    let mut names = HashSet::new();
    if let Some(exe) = &input.mcp_exe {
        names.insert("openrust".to_owned());
        servers.push(
            json!({ "name": "openrust", "command": exe, "args": input.mcp_args(), "env": [] }),
        );
    }
    let rows = for_agent(input);
    // Upstream gives an exact configured name precedence over a different
    // name that happens to normalize to it.
    let configured: HashSet<_> = rows.iter().map(|row| row.name.clone()).collect();
    for row in rows {
        let name = provider_name(&row.name);
        if name != row.name && configured.contains(&name) {
            continue;
        }
        let entry = if row.stdio {
            json!({ "name": name, "command": input.mcp_exe, "args": bridge_args(&row, input), "env": [] })
        } else {
            if capabilities["http"] != true {
                continue;
            }
            let headers: Vec<_> = row
                .headers
                .into_iter()
                .map(|(name, value)| json!({ "name": name, "value": value }))
                .collect();
            json!({ "type": "http", "name": name, "url": row.url, "headers": headers })
        };
        if names.insert(name) {
            servers.push(entry);
        }
    }
    json!(servers)
}

/// Claude accepts a config file but puts an inline config on its command line.
/// Stage a definition containing references only, with values in the child
/// environment.
pub fn for_claude(
    input: &crate::providers::TurnInput,
    command: &mut std::process::Command,
) -> Result<Option<ClaudeConfig>, String> {
    use std::io::Write;

    let rows = for_agent(input);
    let mut servers = builtin(input);
    if rows.is_empty() {
        if !servers.is_empty() {
            command
                .arg("--mcp-config")
                .arg(json!({ "mcpServers": servers }).to_string());
        }
        return Ok(None);
    }

    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut variable_id = 0;
    let mut reference = |value: String| {
        variable_id += 1;
        let name = format!("OPENRUST_MCP_{id}_{variable_id}");
        command.env(&name, value);
        format!("\u{24}{{{name}}}")
    };

    for row in rows {
        let def = if row.stdio {
            json!({ "type": "stdio", "command": input.mcp_exe, "args": bridge_args(&row, input) })
        } else {
            let address = reference(row.url);
            let headers: BTreeMap<_, _> = row
                .headers
                .into_iter()
                .map(|(key, value)| (key, reference(value)))
                .collect();
            json!({ "type": "http", "url": address, "headers": headers })
        };
        servers.insert(row.name, def);
    }

    let dir = crate::paths::root().join(".openrust");
    let failed = |_| "OpenRust could not prepare the Claude MCP configuration.".to_string();
    std::fs::create_dir_all(&dir).map_err(failed)?;
    let path = dir.join(format!("mcp-{id}.json"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(failed)?;
    let config = ClaudeConfig(path);
    file.write_all(json!({ "mcpServers": servers }).to_string().as_bytes())
        .map_err(failed)?;
    command.arg("--mcp-config").arg(&config.0);
    Ok(Some(config))
}

pub struct ClaudeConfig(PathBuf);

impl Drop for ClaudeConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str) -> Value {
        json!({ "config": {
            "id": "", "name": name, "transport": "http", "enabled": true,
            "command": "", "args": [], "env": [], "envPassthrough": [],
            "workingDirectory": "", "url": "http://127.0.0.1:9340/mcp", "headers": [],
        } })
    }

    fn turn<'a>(
        store: &'a Store,
        agent: &'a crate::store::Agent,
    ) -> crate::providers::TurnInput<'a> {
        crate::providers::TurnInput {
            agent,
            store: Some(store),
            prompt: String::new(),
            history: Vec::new(),
            mcp_exe: Some(PathBuf::from("openrust")),
            attachments: Vec::new(),
            lane: None,
            turn_id: String::new(),
            compact: false,
            text_only: false,
        }
    }

    #[test]
    fn settings_crud_gives_names_stable_ids_and_honors_local_scope() {
        let store = Store::memory();
        let mut data = input(" fixture ");
        let list = save(&store, &data).unwrap();
        let id = list[0]["id"].as_str().unwrap();
        assert!(id.starts_with("mcp-"));
        assert_eq!(list[0]["name"], "fixture");
        assert_eq!(
            save(&store, &data),
            Err("An MCP server named fixture already exists.".into())
        );
        data["config"]["id"] = json!(id);
        data["config"]["name"] = json!("renamed");
        assert_eq!(save(&store, &data).unwrap()[0]["id"], id);
        let toggle = json!({ "mcpServerId": id, "enabled": false });
        assert_eq!(set_enabled(&store, &toggle).unwrap()[0]["enabled"], false);
        let remote = json!({ "serverId": "remote", "payload": toggle });
        assert!(
            handle(&store, "servers:mcp:list", &remote, &Value::Null)
                .unwrap()
                .is_err()
        );
        assert_eq!(remove(&store, &toggle).unwrap(), json!([]));
        assert_eq!(set_enabled(&store, &toggle), Err(GONE.into()));
    }

    #[test]
    fn account_access_prevents_attachment_to_other_agent_and_rejects_stale_edits() {
        let store = Store::memory();
        let list = save(&store, &input("fixture")).unwrap();
        let id = list[0]["id"].as_str().unwrap();
        let input = json!({
            "mcpServerId": id, "revision": 0,
            "access": { "agents": ["granted", "granted"], "everyone": "use", "roles": {} }
        });
        let result = set_access(&store, &input).unwrap();
        assert_eq!(result["servers"][id]["agents"], json!(["granted"]));
        assert_eq!(result["mine"][id], "manage");
        assert_eq!(set_access(&store, &input), Err(ACCESS_STALE.into()));
        for (id, allowed) in [("granted", true), ("other", false)] {
            let agent = crate::store::Agent {
                id: id.into(),
                ..Default::default()
            };
            let turn = turn(&store, &agent);
            let config = for_codex(&turn);
            assert!(config.contains_key("openrust"));
            assert_eq!(config.contains_key("openrust_fixture"), allowed);
            let acp = for_acp(&turn, &json!({ "http": true }));
            assert_eq!(acp.as_array().unwrap().len(), if allowed { 2 } else { 1 });
        }
    }

    #[test]
    fn acp_exact_server_name_wins_over_an_earlier_normalized_name() {
        let store = Store::memory();
        save(&store, &input("fixture tools")).unwrap();
        let mut exact = input("fixture_tools");
        exact["config"]["url"] = json!("http://127.0.0.1:9341/mcp");
        save(&store, &exact).unwrap();

        let agent = crate::store::Agent::default();
        let servers = for_acp(&turn(&store, &agent), &json!({ "http": true }));
        let servers = servers.as_array().unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[1]["name"], "fixture_tools");
        assert_eq!(servers[1]["url"], "http://127.0.0.1:9341/mcp");
    }

    #[test]
    fn relative_stdio_working_directory_is_absolute_before_launch() {
        let mut data = input("fixture");
        data["config"]["transport"] = json!("stdio");
        data["config"]["command"] = json!("./fixture");
        data["config"]["workingDirectory"] = json!("relative-mcp-folder");
        let config = input_config(&data).unwrap();
        let expected = std::env::current_dir().unwrap().join("relative-mcp-folder");
        assert_eq!(config.working_dir().unwrap(), expected);
    }

    #[test]
    fn config_rejects_bad_headers_and_reserved_names() {
        let mut data = input("openrust");
        assert_eq!(
            input_config(&data).err().unwrap(),
            "OpenRust already uses the name openrust."
        );
        data["config"]["name"] = json!("fixture");
        data["config"]["headers"] = json!([{ "key": "Invalid Header", "value": "test" }]);
        assert!(
            input_config(&data)
                .err()
                .unwrap()
                .starts_with("Header names")
        );
        data["config"]["headers"] = json!([{ "key": " Authorization ", "value": " test " }]);
        let config = input_config(&data).unwrap();
        assert_eq!(
            config.headers,
            vec![("Authorization".to_owned(), " test ".to_owned())]
        );
    }

    #[cfg(windows)]
    #[test]
    fn mcp_settings_round_trip_without_storing_credentials_as_cleartext() {
        let store = Store::memory();
        let mut data = input("fixture");
        data["config"]["headers"] =
            json!([{ "key": "Authorization", "value": "Bearer synthetic-token" }]);
        let expected = save(&store, &data).unwrap();
        let stored = store.setting(KEY).unwrap();
        assert!(!stored.contains("synthetic-token"));
        use base64::Engine;
        let stored: Value = serde_json::from_str(&stored).unwrap();
        let cipher = stored["servers"][0]["config"].as_str().unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(cipher)
            .unwrap();
        assert!(serde_json::from_slice::<Value>(&bytes).is_err());
        assert_eq!(list(&read(&store.db()).unwrap()), expected);
        let persisted = expected[0].clone();
        assert_eq!(persisted["headers"][0]["value"], "Bearer synthetic-token");
    }
}
