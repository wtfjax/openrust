use super::skills;
use crate::js;
use crate::store::{Store, now_ms};
use regex::Regex;
use rusqlite::params;
use serde_json::{Value, json};
use serde_yaml_ng::Value as Yaml;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const MARKERS: [&str; 6] = [
    "config.yaml",
    ".env",
    "SOUL.md",
    "profile.yaml",
    "auth.json",
    "state.db",
];
pub(super) const MAX_PROFILES: usize = 64;
pub(super) const MAX_ITEMS: usize = 96;
const MAX_NAMES: usize = 64;
const MAX_NAME: usize = 128;
const MAX_PATH: usize = 1_024;
pub(super) const MAX_TEXT_BYTES: u64 = 256 * 1024;
const MAX_JOBS: usize = 200;
const MAX_DIRECTORY_ENTRIES: usize = 4096;
const LINK_FILE: &str = "openbot-hermes-imports-v1.json";

#[derive(Default)]
pub(super) struct Context {
    pub(super) home: Option<PathBuf>,
    pub(super) mcp_names: HashSet<String>,
    pub(super) links: Value,
    pub(super) agent_names: HashMap<String, String>,
    pub(super) timezone: String,
    pub(super) now: i64,
}

impl Context {
    pub(super) fn local(store: &Store) -> Result<Self, String> {
        let data = crate::paths::root().join(".openrust");
        let links = stored_links(store, &data)?;
        Ok(Self {
            home: dirs::home_dir(),
            mcp_names: crate::mcp_servers::configured_names(store)?,
            links,
            agent_names: store
                .agents()
                .into_iter()
                .map(|agent| (agent.id, js::slice(&agent.name, 80)))
                .collect(),
            timezone: crate::timezone::effective(store),
            now: now_ms(),
        })
    }
}

pub(super) fn stored_links(store: &Store, data: &Path) -> Result<Value, String> {
    let mut links = if is_dir(data)? {
        text(&data.join(LINK_FILE))?
            .and_then(|data| serde_json::from_str::<Value>(&data).ok())
            .filter(|links| links["version"] == 1 && links["links"].is_object())
            .and_then(|links| links["links"].as_object().cloned())
            .unwrap_or_default()
    } else {
        serde_json::Map::new()
    };
    let db = store.db();
    let mut query = db
        .prepare("SELECT profile_path, agent_id FROM hermes_import_links")
        .map_err(crate::agent_import::apply::error)?;
    let rows = query
        .query_map(params![], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(crate::agent_import::apply::error)?;
    for row in rows {
        let (path, agent) = row.map_err(crate::agent_import::apply::error)?;
        links.insert(path, json!(agent));
    }
    Ok(Value::Object(links))
}

pub(super) fn local_path(path: &Path) -> bool {
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        return matches!(
            prefix.kind(),
            std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
        );
    }
    !path.as_os_str().is_empty()
}

fn root_path(path: &Path) -> Result<Option<PathBuf>, String> {
    if !local_path(path) {
        return Err("Choose a local Hermes folder.".into());
    }
    if !is_dir(path)? {
        return Ok(None);
    }
    let real = fs::canonicalize(path).map_err(|err| err.to_string())?;
    if !local_path(&real) {
        return Err("Choose a local Hermes folder.".into());
    }
    let parent = real
        .parent()
        .filter(|parent| parent.file_name().is_some_and(|name| name == "profiles"));
    Ok(Some(
        parent
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or(real),
    ))
}

fn plain_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    #[cfg(windows)]
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    path.to_string()
}

fn display_path(path: &Path, home: Option<&Path>) -> String {
    let path = plain_path(path);
    let value = home
        .map(plain_path)
        .and_then(|home| {
            path.strip_prefix(&home)
                .filter(|suffix| suffix.is_empty() || suffix.starts_with(std::path::MAIN_SEPARATOR))
        })
        .map_or(path.clone(), |tail| format!("~{tail}"));
    js::slice(&value, MAX_PATH)
}

pub(super) struct Preview {
    home: String,
    pub(super) profiles: Vec<Profile>,
}

impl Preview {
    pub(super) fn response(&self, token: &str) -> Value {
        let profiles: Vec<_> = self.profiles.iter().map(|profile| &profile.view).collect();
        json!({ "token": token, "home": self.home, "profiles": profiles })
    }
}

pub(super) struct Profile {
    pub(super) key: String,
    pub(super) directory: PathBuf,
    pub(super) path_key: String,
    pub(super) name: String,
    pub(super) linked: Option<String>,
    pub(super) persona: Option<String>,
    pub(super) memories: Vec<String>,
    pub(super) oversized_memories: usize,
    pub(super) routines: Vec<Value>,
    pub(super) skills: skills::Inventory,
    pub(super) view: Value,
}

pub(super) fn preview(path: &Path, context: &Context) -> Result<Option<Preview>, String> {
    let Some(root) = root_path(path)? else {
        return Ok(None);
    };
    let mut profiles = Vec::new();
    if is_profile(&root)? {
        profiles.push(profile("default", &root, context)?);
    }
    let folder = root.join("profiles");
    if is_dir(&folder)? {
        let mut budget = MAX_DIRECTORY_ENTRIES;
        for key in sorted_names(&folder, &mut budget)? {
            if profiles.len() == MAX_PROFILES {
                break;
            }
            let Some(key) = key.to_str().filter(|key| {
                *key != "default" && valid_key(key) && crate::paths::portable_relative(key)
            }) else {
                continue;
            };
            let path = folder.join(key);
            if is_dir(&path)? && is_profile(&path)? {
                profiles.push(profile(key, &path, context)?);
            }
        }
    }
    if profiles.is_empty() {
        return Ok(None);
    }
    Ok(Some(Preview {
        home: display_path(&root, context.home.as_deref()),
        profiles,
    }))
}

pub(super) fn valid_key(value: &str) -> bool {
    let first = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    value.len() <= 64
        && value.bytes().next().is_some_and(first)
        && value
            .bytes()
            .all(|byte| first(byte) || matches!(byte, b'-' | b'_'))
}

fn profile_name(key: &str) -> String {
    if key == "default" {
        return "Hermes".into();
    }
    let mut name = key
        .split(['-', '_'])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    name[..1].make_ascii_uppercase();
    name
}

fn is_profile(path: &Path) -> Result<bool, String> {
    for file in MARKERS {
        if is_file(&path.join(file))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn profile(key: &str, root: &Path, context: &Context) -> Result<Profile, String> {
    let config = text(&root.join("config.yaml"))?
        .and_then(|text| serde_yaml_ng::from_str::<Yaml>(&text).ok())
        .unwrap_or(Yaml::Null);
    let mut items = Items::default();
    let mut instructions = None;
    if let Some(soul) = text(&root.join("SOUL.md"))? {
        static COMMENTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
        let stripped = COMMENTS.replace_all(&soul, "");
        let persona = js::trim(&stripped);
        if persona.is_empty() || (persona.starts_with('#') && !persona.contains('\n')) {
            items.add(
                "instructions",
                "instructions",
                "skipped",
                0,
                [],
                Some("defaultSoul"),
            );
        } else {
            items.add(
                "instructions",
                "instructions",
                "ready",
                js::len(persona),
                [],
                None,
            );
            instructions = Some(persona.to_owned());
        }
    }
    let (memories, oversized_memories) = memories(root)?;
    let memory_count = memories.len() + oversized_memories;
    if memory_count > 0 {
        items.add("memories", "memories", "ready", memory_count, [], None);
    }
    let skills = skills::read(&root.join("skills"))?;
    skills.append(&mut items);
    add_mcp(&config["mcp_servers"], context, &mut items);
    let (gateways, routines) = add_jobs(root, context, &mut items)?;
    if let Some(backend) = config["terminal"]["backend"]
        .as_str()
        .map(js::trim)
        .filter(|backend| !backend.is_empty() && *backend != "local")
    {
        items.add(
            "terminal",
            "terminal",
            "skipped",
            0,
            [backend],
            Some("terminalBackend"),
        );
    }
    if !gateways.is_empty() {
        items.add(
            "gateway",
            "gateway",
            "skipped",
            0,
            gateways.iter().map(String::as_str),
            Some("gateway"),
        );
    }
    let mut secrets = secret_names(&root.join(".env"))?;
    if is_file(&root.join("auth.json"))? {
        secrets.push("auth.json".into());
    }
    if !secrets.is_empty() {
        items.add(
            "secrets",
            "secrets",
            "skipped",
            secrets.len(),
            secrets.iter().map(String::as_str),
            Some("secrets"),
        );
    }
    if is_file(&root.join("state.db"))? {
        items.add("history", "history", "skipped", 0, [], Some("history"));
    }
    let directory = plain_path(root);
    let linked = context
        .links
        .get(directory.as_str())
        .or_else(|| context.links.get(root.to_string_lossy().as_ref()))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && js::len(id) <= 128)
        .filter(|id| context.agent_names.contains_key(*id));
    let agent = linked.map(|id| json!({ "id": id, "name": context.agent_names[id] }));
    let name = profile_name(key);
    let view = json!({
        "key": key, "name": name, "path": display_path(root, context.home.as_deref()),
        "model": model(&config["model"]), "agent": agent, "items": items.0,
    });
    Ok(Profile {
        key: key.to_owned(),
        directory: root.to_owned(),
        path_key: directory,
        name,
        linked: linked.map(str::to_owned),
        persona: instructions,
        memories,
        oversized_memories,
        routines,
        skills,
        view,
    })
}

#[derive(Default)]
pub(super) struct Items(Vec<Value>);

impl Items {
    pub(super) fn add<'a>(
        &mut self,
        id: &str,
        kind: &str,
        status: &str,
        count: usize,
        names: impl IntoIterator<Item = &'a str>,
        reason: Option<&str>,
    ) {
        if self.0.len() < MAX_ITEMS {
            self.0.push(json!({
                "id": js::slice(id, MAX_NAME + 16), "kind": kind, "status": status, "count": count,
                "names": names.into_iter().take(MAX_NAMES).map(|name| js::slice(name, MAX_NAME)).collect::<Vec<_>>(),
                "reason": reason,
            }));
        }
    }
}

fn model(value: &Yaml) -> Option<String> {
    let label = if let Some(text) = value.as_str() {
        js::trim(text).to_owned()
    } else {
        let provider = value["provider"].as_str().filter(|name| *name != "auto");
        let model = value["default"]
            .as_str()
            .or_else(|| value["model"].as_str());
        [provider, model]
            .into_iter()
            .flatten()
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    };
    (!label.is_empty()).then(|| js::slice(&label, 200))
}

fn memories(root: &Path) -> Result<(Vec<String>, usize), String> {
    let folder = root.join("memories");
    if !is_dir(&folder)? {
        return Ok((Vec::new(), 0));
    }
    let main = text(&folder.join("MEMORY.md"))?
        .unwrap_or_default()
        .replace("\r\n", "\n");
    let user = text(&folder.join("USER.md"))?
        .unwrap_or_default()
        .replace("\r\n", "\n");
    let mut seen = HashSet::new();
    let memories = [main.as_str(), user.as_str()]
        .into_iter()
        .flat_map(|text| text.split("\n§\n"))
        .map(js::trim)
        .filter(|entry| !entry.is_empty())
        .filter(|entry| seen.insert(*entry));
    let mut fitting = Vec::new();
    let mut oversized = 0;
    for memory in memories {
        if js::len(memory) <= crate::agent_import::MAX_MEMORY_TEXT {
            fitting.push(memory.to_owned());
        } else {
            oversized += 1;
        }
    }
    Ok((fitting, oversized))
}

fn secret_names(path: &Path) -> Result<Vec<String>, String> {
    static ENV_NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=").unwrap());
    let source = text(path)?.unwrap_or_default();
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    let mut quote = None;
    for line in source.lines() {
        if let Some(delimiter) = quote {
            if closes_quote(line, delimiter) {
                quote = None;
            }
            continue;
        }
        let Some(fields) = ENV_NAME.captures(line) else {
            continue;
        };
        let name = fields[1].to_owned();
        if seen.insert(name.clone()) {
            names.push(name);
            if names.len() == MAX_NAMES {
                break;
            }
        }
        let value = js::trim(&line[fields.get(0).unwrap().end()..]);
        if let Some(delimiter @ ('\'' | '"')) = value.chars().next()
            && !closes_quote(&value[1..], delimiter)
        {
            quote = Some(delimiter);
        }
    }
    Ok(names)
}

fn closes_quote(text: &str, delimiter: char) -> bool {
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            escaped = false;
        } else if ch == delimiter {
            return true;
        } else if ch == '\\' && delimiter == '"' {
            escaped = true;
        }
    }
    false
}

fn add_mcp(config: &Yaml, context: &Context, items: &mut Items) {
    let Some(servers) = config.as_mapping() else {
        return;
    };
    for name in servers
        .iter()
        .filter_map(|(key, config)| {
            let name = key.as_str()?;
            (config["command"].is_string() || config["url"].is_string())
                .then(|| js::slice(js::trim(name), 80))
        })
        .take(MAX_NAMES)
    {
        let taken = name.is_empty() || context.mcp_names.contains(&name.to_lowercase());
        let (status, reason) = if taken {
            ("skipped", "mcpNameTaken")
        } else {
            ("approve", "mcpOff")
        };
        items.add(
            &format!("mcp:{name}"),
            "mcpServer",
            status,
            1,
            [name.as_str()],
            Some(reason),
        );
    }
}

fn add_jobs(
    root: &Path,
    context: &Context,
    items: &mut Items,
) -> Result<(Vec<String>, Vec<Value>), String> {
    let folder = root.join("cron");
    if !is_dir(&folder)? {
        return Ok((Vec::new(), Vec::new()));
    }
    let data = text(&folder.join("jobs.json"))?
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    let jobs = data.as_array().or_else(|| data["jobs"].as_array());
    let mut ready = Vec::new();
    let mut skipped = Vec::new();
    let mut gateways = Vec::<String>::new();
    for job in jobs.into_iter().flatten().take(MAX_JOBS) {
        let prompt = job["prompt"].as_str().map(js::trim).unwrap_or_default();
        let name = job["name"]
            .as_str()
            .map(js::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| prompt.split('\n').next().unwrap_or_default());
        if name.is_empty() {
            continue;
        }
        let name = js::slice(name, 80);
        for target in job["deliver"].as_str().unwrap_or_default().split(',') {
            let platform = js::trim(target.split(':').next().unwrap_or_default()).to_lowercase();
            if gateways.len() < MAX_NAMES
                && valid_key(&platform)
                && !matches!(platform.as_str(), "local" | "origin")
                && !gateways.contains(&platform)
            {
                gateways.push(platform);
            }
        }
        if truthy(&job["script"]) || job["no_agent"] == true {
            skipped.push((name, "routineScript"));
        } else {
            match routine_schedule(&job["schedule"], context).filter(|_| !prompt.is_empty()) {
                Some(schedule) => ready.push(json!({
                    "name": name, "instruction": js::slice(prompt, 100_000), "active": false,
                    "timezone": context.timezone, "schedule": schedule,
                })),
                None => skipped.push((name, "routineSchedule")),
            }
        }
    }
    if !ready.is_empty() {
        items.add(
            "routines",
            "routines",
            "ready",
            ready.len(),
            ready.iter().filter_map(|routine| routine["name"].as_str()),
            None,
        );
    }
    for (index, (name, reason)) in skipped.into_iter().enumerate() {
        items.add(
            &format!("routine:{index}"),
            "routine",
            "skipped",
            1,
            [name.as_str()],
            Some(reason),
        );
    }
    Ok((gateways, ready))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

fn routine_schedule(source: &Value, context: &Context) -> Option<Value> {
    let schedule = match source["kind"].as_str() {
        Some("cron") => {
            let Some(expr) = source["expr"].as_str().map(js::trim) else {
                return None;
            };
            if expr.split_whitespace().count() != 5 {
                return None;
            }
            json!({ "kind": "custom", "expression": expr })
        }
        Some("interval") => {
            let Some(minutes) = source["minutes"].as_f64().filter(|value| {
                (3.0..=9_007_199_254_740_991.0).contains(value) && value.fract() == 0.0
            }) else {
                return None;
            };
            let minutes = minutes as u64;
            let (amount, unit) = if minutes % 1440 == 0 {
                (minutes / 1440, "days")
            } else if minutes % 60 == 0 {
                (minutes / 60, "hours")
            } else {
                (minutes, "minutes")
            };
            json!({ "kind": "interval", "amount": amount, "unit": unit, "anchorAt": crate::schedule::iso(context.now) })
        }
        Some("once") => {
            let Some(at) = source["run_at"]
                .as_str()
                .and_then(crate::schedule::parse_instant)
                .filter(|at| *at > context.now)
                .and_then(chrono::DateTime::from_timestamp_millis)
            else {
                return None;
            };
            let Ok(timezone) = crate::schedule::timezone(&context.timezone) else {
                return None;
            };
            let time = at.with_timezone(&timezone);
            json!({ "kind": "once", "date": time.format("%Y-%m-%d").to_string(), "time": time.format("%H:%M").to_string() })
        }
        _ => return None,
    };
    crate::schedule::validate(&schedule, &context.timezone)
        .ok()
        .map(|_| schedule)
}

pub(super) fn text(path: &Path) -> Result<Option<String>, String> {
    Ok(bytes(path)?.map(|bytes| {
        String::from_utf8_lossy(&bytes)
            .trim_start_matches('\u{feff}')
            .to_owned()
    }))
}

pub(super) fn bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let Some(file) = open_regular(path)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(MAX_TEXT_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;
    Ok(Some(bytes))
}

pub(super) fn open_regular(path: &Path) -> Result<Option<File>, String> {
    if !is_file(path)? {
        return Ok(None);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file: File = options.open(path).map_err(|err| err.to_string())?;
    let meta = file.metadata().map_err(|err| err.to_string())?;
    if !meta.is_file() || crate::skills::is_package_symlink(&meta) {
        return Ok(None);
    }
    Ok(Some(file))
}

pub(super) fn metadata(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

pub(super) fn is_dir(path: &Path) -> Result<bool, String> {
    Ok(metadata(path)?
        .is_some_and(|meta| meta.is_dir() && !crate::skills::is_package_symlink(&meta)))
}

fn is_file(path: &Path) -> Result<bool, String> {
    Ok(metadata(path)?
        .is_some_and(|meta| meta.is_file() && !crate::skills::is_package_symlink(&meta)))
}

pub(super) fn sorted_names(path: &Path, budget: &mut usize) -> Result<Vec<OsString>, String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(path).map_err(|err| err.to_string())? {
        *budget = budget
            .checked_sub(1)
            .ok_or("The Hermes folder has too many entries to preview.")?;
        names.push(entry.map_err(|err| err.to_string())?.file_name());
    }
    names.sort_unstable();
    Ok(names)
}
