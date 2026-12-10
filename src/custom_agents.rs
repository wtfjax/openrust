use crate::ipc::Backend;
use crate::store::{Agent, Store};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const KEY: &str = "custom-acp-agents";
const MAX_AGENTS: usize = 16;
const CHECK: &str = "custom-agents:check";
// coverage-partial: custom-agents:save — perfis ACP locais em SQLite. Pendente administração remota.
const SAVE: &str = "custom-agents:save";
// coverage-partial: custom-agents:delete — perfis locais sem referências. Pendem administração remota e migração automática de modelos.
const DELETE: &str = "custom-agents:delete";
// coverage-partial: custom-agents:list — lista persistente local. Pendente consulta a servidores remotos.
const LIST: &str = "custom-agents:list";
const USAGE: &str = "custom-agents:usage";
const INVALID_ID: &str = "Enter a valid custom agent ID.";
const INVALID_COMMAND: &str = "Enter a command name or an absolute executable path.";
const INVALID_ARGS: &str = "Enter valid command arguments.";
const INVALID_ENV: &str = "Enter valid environment variables with unique names.";
const NOT_FOUND: &str = "This custom agent is not saved. Refresh the list and try again.";
const IN_USE: &str = "An agent or model preference still uses this ACP profile.";
const READ_ONLY: &str = "The saved ACP profiles could not be read.";
const SECURE_STORAGE: &str = "Secure storage is unavailable for custom agent environment values.";
const USAGE_TTL: Duration = Duration::from_secs(60);
const MAX_DRAFTS: usize = 16;
static CHECK_LOCK: Mutex<()> = Mutex::new(());
static MUTATIONS: Mutex<()> = Mutex::new(());

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) command: String,
    args: Vec<String>,
    pub(crate) env_names: Vec<String>,
    pub(crate) usage_prompt: Option<String>,
    secret: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    models: Vec<CatalogModel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    retained_models: Vec<CatalogModel>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CatalogModel {
    id: String,
    wire_id: String,
    name: String,
}

#[derive(Clone)]
pub(crate) struct DiscoveredModel {
    pub wire_id: String,
    pub name: String,
}

type LaunchKey = [u8; 32];

fn launch_key(command: &str, args: &[String], env: &BTreeMap<String, String>) -> LaunchKey {
    let encoded = json!([command, args, env]).to_string();
    Sha256::digest(encoded.as_bytes()).into()
}

#[derive(Default)]
pub(crate) struct DiscoveryDrafts {
    entries: Vec<DraftDiscovery>,
}

struct DraftDiscovery {
    owner: Option<String>,
    key: LaunchKey,
    models: Vec<DiscoveredModel>,
}

impl DiscoveryDrafts {
    fn remember(&mut self, owner: Option<&str>, key: LaunchKey, models: Vec<DiscoveredModel>) {
        self.entries
            .retain(|entry| entry.owner.as_deref() != owner || entry.key != key);
        if self.entries.len() == MAX_DRAFTS {
            self.entries.remove(0);
        }
        self.entries.push(DraftDiscovery {
            owner: owner.map(str::to_owned),
            key,
            models,
        });
    }

    fn matching(&self, owner: &str, key: LaunchKey, creating: bool) -> Option<usize> {
        self.entries.iter().rposition(|entry| {
            entry.key == key
                && (entry.owner.as_deref() == Some(owner) || (creating && entry.owner.is_none()))
        })
    }

    fn discard(&mut self, owner: &str) {
        self.entries
            .retain(|entry| entry.owner.as_deref() != Some(owner));
    }
}

#[derive(Serialize, Deserialize)]
struct Registry {
    version: u8,
    agents: Vec<Profile>,
}

type Env = Vec<(String, Option<String>)>;

pub(crate) struct Launch {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl Launch {
    pub(crate) fn redact(&self, mut text: String) -> String {
        for value in self.env.values().filter(|value| !value.is_empty()) {
            text = text.replace(value.as_str(), "[redacted]");
        }
        text
    }
}

pub(crate) fn load(db: &Connection) -> Result<Vec<Profile>, String> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key=?1", [KEY], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|_| READ_ONLY)?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let profiles: Registry = serde_json::from_str(&raw).map_err(|_| READ_ONLY)?;
    if profiles.version != 1 || profiles.agents.len() > MAX_AGENTS {
        return Err(READ_ONLY.into());
    }
    Ok(profiles.agents)
}

pub(crate) fn profile_commands(db: &Connection) -> Result<BTreeMap<String, String>, String> {
    Ok(load(db)?
        .into_iter()
        .map(|profile| (profile.id, profile.command))
        .collect())
}

pub(crate) fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    id.len() <= 40
        && ![
            "codex",
            "claude",
            "grok",
            "opencode",
            "antigravity",
            "acp",
            "custom",
        ]
        .contains(&id)
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn id(value: &Value) -> Result<&str, String> {
    value
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or_else(|| INVALID_ID.into())
}

pub(crate) fn new_id_allowed(id: &str) -> bool {
    !crate::providers::PROVIDERS
        .iter()
        .any(|provider| provider.id == id)
        && !["pi", "deepseek", "inception", "openrouter", "muse"].contains(&id)
}

fn clean(text: &str, limit: usize) -> bool {
    crate::js::len(text) <= limit && !text.contains(['\0', '\r', '\n'])
}

fn path_name(command: &str) -> bool {
    Path::new(command).is_absolute() || command.starts_with("~/")
}

fn valid_command(command: &str) -> bool {
    if command.is_empty() || !clean(command, 1_024) || command != crate::js::trim(command) {
        return false;
    }
    if path_name(command) {
        return true;
    }
    command.len() <= 128
        && command.as_bytes()[0].is_ascii_alphanumeric()
        && command
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
}

fn resolve(command: &str) -> Option<PathBuf> {
    if !valid_command(command) {
        return None;
    }
    let path = if let Some(home_path) = command.strip_prefix("~/") {
        dirs::home_dir()?.join(home_path)
    } else if Path::new(command).is_absolute() {
        PathBuf::from(command)
    } else {
        crate::proc::resolve(command)?
    };
    let metadata = path.metadata().ok()?;
    if !metadata.is_file() || !path.is_absolute() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    Some(path)
}

fn windows_script_args(executable: &Path, args: &[String]) -> Result<(), String> {
    let is_script = executable
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    if cfg!(windows)
        && is_script
        && (executable
            .to_string_lossy()
            .contains(['"', '%', '!', '\r', '\n'])
            || args.iter().any(|arg| {
                arg.is_empty()
                    || !arg
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.,:=@+/\\-".contains(&byte))
            }))
    {
        return Err(
            "Use an executable to check a command with complex Windows script arguments.".into(),
        );
    }
    Ok(())
}

fn optional(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !crate::js::is_undefined(value))
}

fn command_input(input: &Value) -> Result<(String, Vec<String>, Env), String> {
    let command = input["command"]
        .as_str()
        .filter(|value| valid_command(value))
        .ok_or(INVALID_COMMAND)?;
    let args = match optional(input.get("args")) {
        None => Vec::new(),
        Some(args) => args
            .as_array()
            .filter(|args| args.len() <= 32)
            .ok_or(INVALID_ARGS)?
            .iter()
            .map(|arg| {
                arg.as_str()
                    .filter(|arg| clean(arg, 1_024))
                    .map(str::to_owned)
                    .ok_or(INVALID_ARGS)
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    let mut names = HashSet::new();
    let mut env = Vec::new();
    if let Some(values) = optional(input.get("env")) {
        for field in values
            .as_array()
            .filter(|items| items.len() <= 16)
            .ok_or(INVALID_ENV)?
        {
            let name = field["name"]
                .as_str()
                .filter(|name| {
                    let mut bytes = name.bytes();
                    name.len() <= 128
                        && bytes
                            .next()
                            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                })
                .ok_or(INVALID_ENV)?;
            let key = if cfg!(windows) {
                name.to_ascii_uppercase()
            } else {
                name.to_string()
            };
            if !names.insert(key) {
                return Err(INVALID_ENV.into());
            }
            let value = match field.get("value") {
                Some(Value::Null) => None,
                Some(Value::String(value))
                    if crate::js::len(value) <= 4_096 && !value.contains('\0') =>
                {
                    Some(value.clone())
                }
                _ => return Err(INVALID_ENV.into()),
            };
            env.push((name.into(), value));
        }
    }
    Ok((command.into(), args, env))
}

fn stored_env(profile: Option<&Profile>) -> Result<BTreeMap<String, String>, String> {
    let Some(secret) = profile.and_then(|p| p.secret.as_deref()) else {
        return Ok(BTreeMap::new());
    };
    if !cfg!(windows) {
        return Err(SECURE_STORAGE.into());
    }
    let plaintext = crate::secret::unprotect(secret).ok_or(SECURE_STORAGE)?;
    serde_json::from_str(&plaintext).map_err(|_| SECURE_STORAGE.into())
}

fn merge_env(input: &Env, previous: Option<&Profile>) -> Result<BTreeMap<String, String>, String> {
    let stored = if input.iter().any(|(_, value)| value.is_none()) {
        stored_env(previous)?
    } else {
        BTreeMap::new()
    };
    input
        .iter()
        .map(|(name, value)| {
            let value = value
                .as_ref()
                .or_else(|| stored.get(name))
                .ok_or_else(|| format!("Enter a value for {name}."))?;
            Ok((name.clone(), value.clone()))
        })
        .collect()
}

fn usage_prompt(value: Option<&Value>) -> Result<Option<String>, String> {
    match optional(value) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(Value::String(text)) if clean(text, 256) && !crate::js::trim(text).is_empty() => {
            Ok(Some(crate::js::trim(text).into()))
        }
        _ => Err("Enter a valid usage prompt.".into()),
    }
}

fn save(
    store: &Store,
    input: &Value,
    drafts: &mut DiscoveryDrafts,
) -> Result<Vec<Profile>, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let (profiles, checked) = save_in(&tx, input, drafts)?;
    tx.commit().map_err(|e| e.to_string())?;
    if let Some(index) = checked {
        drafts.entries.remove(index);
    }
    drafts.discard(id(&input["id"])?);
    Ok(profiles)
}

fn save_in(
    db: &Connection,
    input: &Value,
    drafts: &DiscoveryDrafts,
) -> Result<(Vec<Profile>, Option<usize>), String> {
    let id = id(&input["id"])?;
    let name = input["name"]
        .as_str()
        .filter(|name| crate::js::len(name) <= 80)
        .map(crate::js::trim)
        .filter(|name| !name.is_empty())
        .ok_or("Enter a display name.")?;
    let (command, args, env) = command_input(input)?;
    let prompt = usage_prompt(input.get("usagePrompt"))?;
    let mut profiles = load(db)?;
    let index = profiles.iter().position(|profile| profile.id == id);
    if index.is_none() && !new_id_allowed(id) {
        return Err(INVALID_ID.into());
    }
    if index.is_none() && profiles.len() >= MAX_AGENTS {
        return Err("A server can have up to 16 custom ACP profiles.".into());
    }
    let current = index.map(|index| &profiles[index]);
    let env_names = env.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
    let keeps_values = current.is_some_and(|profile| {
        profile.env_names == env_names && env.iter().all(|(_, value)| value.is_none())
    });
    let effective_env = if keeps_values {
        stored_env(current).ok()
    } else {
        Some(merge_env(&env, current)?)
    };
    let same_env = keeps_values
        || current.is_some_and(|profile| {
            effective_env
                .as_ref()
                .zip(stored_env(Some(profile)).ok().as_ref())
                .is_some_and(|(new, old)| new == old)
        });
    let secret = if same_env {
        current.and_then(|profile| profile.secret.clone())
    } else {
        let values = effective_env.as_ref().ok_or(SECURE_STORAGE)?;
        if values.is_empty() {
            None
        } else {
            if !cfg!(windows) {
                return Err(SECURE_STORAGE.into());
            }
            let plaintext = serde_json::to_string(values).map_err(|_| SECURE_STORAGE)?;
            Some(crate::secret::protect(&plaintext).ok_or(SECURE_STORAGE)?)
        }
    };
    let same_launch = same_env
        && current.is_some_and(|profile| profile.command == command && profile.args == args);
    let checked = effective_env.as_ref().and_then(|values| {
        drafts.matching(id, launch_key(&command, &args, values), current.is_none())
    });
    let mut row = Profile {
        id: id.into(),
        name: name.into(),
        command,
        args,
        env_names,
        usage_prompt: prompt,
        secret,
        models: current
            .map(|profile| profile.models.clone())
            .unwrap_or_default(),
        retained_models: current
            .map(|profile| profile.retained_models.clone())
            .unwrap_or_default(),
    };
    if checked.is_some() || !same_launch {
        let found = checked
            .map(|index| drafts.entries[index].models.as_slice())
            .unwrap_or_default();
        let references = used_models(db).map_err(|error| error.to_string())?;
        replace_catalog(&mut row, found, &references);
    }
    match index {
        Some(index) => profiles[index] = row,
        None => profiles.push(row),
    }
    persist(db, &profiles)?;
    Ok((profiles, checked))
}

pub(crate) fn save_registry_profile(
    db: &Connection,
    input: &Value,
    expected: Option<&Profile>,
) -> Result<Vec<Profile>, String> {
    let id = id(&input["id"])?;
    if load(db)?.iter().find(|profile| profile.id == id) != expected {
        return Err("The ACP profile changed during installation. Refresh and try again.".into());
    }
    save_in(db, input, &DiscoveryDrafts::default()).map(|(profiles, _)| profiles)
}

fn persist(db: &Connection, profiles: &[Profile]) -> Result<(), String> {
    let data = json!({ "version": 1, "agents": profiles }).to_string();
    Store::set_setting_in(db, KEY, &data).map_err(|e| e.to_string())
}

fn model_profile(model: &str) -> Option<(&str, &str)> {
    model
        .split_once('/')
        .filter(|(id, model)| valid_id(id) && !model.is_empty())
}

fn replace_catalog(
    profile: &mut Profile,
    discovered: &[DiscoveredModel],
    references: &BTreeSet<String>,
) {
    let mut retained = std::mem::take(&mut profile.retained_models);
    retained.append(&mut profile.models);
    retained.retain(|model| references.contains(&format!("{}/{}", profile.id, model.id)));
    for found in discovered {
        let plain = format!("{}/{}", profile.id, found.wire_id);
        let id = if found.wire_id.starts_with("b64:")
            || !crate::model_visibility::is_model_id(&json!(plain))
        {
            format!("b64:{}", URL_SAFE_NO_PAD.encode(&found.wire_id))
        } else {
            found.wire_id.clone()
        };
        let qualified = format!("{}/{}", profile.id, id);
        if id == "default"
            || !crate::model_visibility::is_model_id(&json!(qualified))
            || profile.models.iter().any(|model| model.id == id)
        {
            continue;
        }
        if id != found.wire_id
            && references.contains(&qualified)
            && !retained
                .iter()
                .any(|model| model.id == id && model.wire_id == found.wire_id)
        {
            continue;
        }
        retained.retain(|model| model.id != id);
        profile.models.push(CatalogModel {
            id,
            wire_id: found.wire_id.clone(),
            name: found.name.clone(),
        });
    }
    profile.retained_models = retained;
}

fn used_models(db: &Connection) -> Result<BTreeSet<String>, rusqlite::Error> {
    let mut result = BTreeSet::new();
    let mut query = db.prepare("SELECT provider, model, meta FROM agents")?;
    let rows = query.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (provider, model, meta) = row?;
        if provider == "acp" && model_profile(&model).is_some() {
            result.insert(model);
        }
        let meta: Value = serde_json::from_str(&meta).unwrap_or(Value::Null);
        for choice in [&meta["usageLimitReturn"], &meta["pendingRuntime"]]
            .into_iter()
            .chain(
                meta["backupModels"]["order"]
                    .as_array()
                    .into_iter()
                    .flatten(),
            )
        {
            if choice["provider"] == "acp"
                && let Some(model) = choice["model"]
                    .as_str()
                    .filter(|model| model_profile(model).is_some())
            {
                result.insert(model.into());
            }
        }
    }
    let setup = crate::prefs::persisted_setup(db)?;
    if setup["preferredProvider"] == "acp"
        && let Some(model) = setup["preferredModel"]
            .as_str()
            .filter(|model| model_profile(model).is_some())
    {
        result.insert(model.into());
    }
    Ok(result)
}

fn remove(store: &Store, id: &str) -> Result<Vec<Profile>, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut profiles = load(&tx)?;
    let index = profiles
        .iter()
        .position(|profile| profile.id == id)
        .ok_or(NOT_FOUND)?;
    if used_models(&tx)
        .map_err(|e| e.to_string())?
        .iter()
        .any(|model| model_profile(model).is_some_and(|(profile, _)| profile == id))
    {
        return Err(IN_USE.into());
    }
    profiles.remove(index);
    persist(&tx, &profiles)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(profiles)
}

fn summary(profile: &Profile) -> Value {
    let command = resolve(&profile.command)
        .map(|path| path.to_string_lossy().into_owned())
        .filter(|path| crate::js::len(path) <= 1_024);
    json!({ "id": profile.id, "name": profile.name, "command": profile.command, "args": profile.args,
        "envNames": profile.env_names, "usagePrompt": profile.usage_prompt, "resolvedCommand": command })
}

fn summaries(profiles: &[Profile]) -> Value {
    Value::Array(profiles.iter().map(summary).collect())
}

pub(crate) fn available(store: &Store) -> bool {
    let profiles = load(&store.db()).unwrap_or_default();
    profiles
        .iter()
        .any(|profile| resolve(&profile.command).is_some())
}

pub(crate) fn model_choices(store: &Store) -> Vec<Value> {
    let db = store.db();
    let profiles = load(&db).unwrap_or_default();
    let references = used_models(&db).unwrap_or_default();
    profiles
        .iter()
        .flat_map(|profile| {
            let default = format!("{}/default", profile.id);
            let model = |id: &str, name: &str| {
                json!({ "id": id, "provider": "acp", "name": bounded_text(name, 160),
            "description": profile.name, "defaultReasoningEffort": "medium",
            "supportedReasoningEfforts": ["medium"], "reasoningEffortConfigurable": false })
            };
            let mut choices = vec![model(&default, &profile.name)];
            choices.extend(profile.models.iter().map(|found| {
                let id = format!("{}/{}", profile.id, found.id);
                let name = format!("{}/{}", profile.name, found.name);
                model(&id, &name)
            }));
            choices.extend(references.iter().filter_map(|id| {
                let (owner, name) = model_profile(id)?;
                if owner != profile.id
                    || id == &default
                    || profile.models.iter().any(|active| active.id == name)
                {
                    return None;
                }
                let name = profile
                    .retained_models
                    .iter()
                    .find(|retained| retained.id == name)
                    .map(|retained| retained.name.as_str())
                    .unwrap_or(name);
                Some(model(id, name))
            }));
            choices
        })
        .collect()
}

fn launch(
    command: &str,
    args: Vec<String>,
    env: BTreeMap<String, String>,
) -> Result<Launch, String> {
    let executable = resolve(command).ok_or("The custom ACP executable was not found.")?;
    windows_script_args(&executable, &args)?;
    Ok(Launch {
        executable,
        args,
        env,
    })
}

fn launch_saved(profile: &Profile) -> Result<Launch, String> {
    launch(
        &profile.command,
        profile.args.clone(),
        stored_env(Some(profile))?,
    )
}

pub(crate) fn for_agent(store: &Store, agent: &Agent) -> Result<Option<(Launch, String)>, String> {
    if agent.provider != "acp" {
        return Ok(None);
    }
    let Some((id, model)) = model_profile(&agent.model) else {
        return Ok(None);
    };
    let registered = load(&store.db())?
        .into_iter()
        .find(|profile| profile.id == id);
    match registered {
        Some(profile) => Ok(Some((
            launch_saved(&profile)?,
            wire_model(&profile, model).to_owned(),
        ))),
        None if !agent.command.trim().is_empty() => Ok(None),
        None => Err(NOT_FOUND.into()),
    }
}

fn wire_model<'a>(profile: &'a Profile, id: &'a str) -> &'a str {
    profile
        .models
        .iter()
        .chain(&profile.retained_models)
        .find(|model| model.id == id)
        .map(|model| model.wire_id.as_str())
        .unwrap_or(id)
}

#[derive(Default)]
pub(crate) struct UsageCache(Mutex<HashMap<String, UsageEntry>>);

struct UsageEntry {
    profile: Profile,
    value: Option<String>,
    read_at: Instant,
}

fn same_usage_config(profile: &Profile, cached: &Profile) -> bool {
    profile.command == cached.command
        && profile.args == cached.args
        && profile.secret == cached.secret
        && profile.usage_prompt == cached.usage_prompt
}

impl UsageCache {
    fn read(
        &self,
        store: &Store,
        mut sample: impl FnMut(&Profile, &str, Duration) -> Option<String>,
    ) -> Result<Value, String> {
        let profiles = load(&store.db())?;
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|id, entry| {
            profiles
                .iter()
                .any(|profile| profile.id == *id && same_usage_config(profile, &entry.profile))
        });
        let deadline = Instant::now() + Duration::from_secs(25);
        for profile in profiles
            .into_iter()
            .filter(|profile| profile.usage_prompt.is_some())
        {
            if cache
                .get(&profile.id)
                .is_some_and(|entry| entry.read_at.elapsed() < USAGE_TTL)
            {
                continue;
            }
            let timeout = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(10));
            if timeout.is_zero() {
                break;
            }
            let sampled = sample(
                &profile,
                profile.usage_prompt.as_deref().unwrap_or_default(),
                timeout,
            )
            .map(|text| bounded_text(crate::js::trim(&text), 4_000).to_owned())
            .filter(|text| !text.is_empty());
            let value =
                sampled.or_else(|| cache.get(&profile.id).and_then(|entry| entry.value.clone()));
            cache.insert(
                profile.id.clone(),
                UsageEntry {
                    profile,
                    value,
                    read_at: Instant::now(),
                },
            );
        }
        let current = load(&store.db())?;
        Ok(Value::Array(
            current
                .iter()
                .filter_map(|profile| {
                    let entry = cache
                        .get(&profile.id)
                        .filter(|entry| same_usage_config(profile, &entry.profile))?;
                    entry
                        .value
                        .as_ref()
                        .map(|text| json!({ "id": profile.id, "text": text }))
                })
                .collect(),
        ))
    }
}

pub(crate) fn bounded_text(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > max {
            return &text[..index];
        }
    }
    text
}

fn record_check(
    store: &Store,
    drafts: &mut DiscoveryDrafts,
    owner: Option<&str>,
    initial: Option<LaunchKey>,
    key: LaunchKey,
    models: Vec<DiscoveredModel>,
) -> Result<bool, String> {
    let Some(owner) = owner else {
        drafts.remember(None, key, models);
        return Ok(false);
    };
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let mut profiles = load(&tx)?;
    let Some(profile) = profiles.iter_mut().find(|profile| profile.id == owner) else {
        return Ok(false);
    };
    let current_key = profile_key(profile);
    if current_key != Some(key) {
        if initial == current_key {
            drafts.remember(Some(owner), key, models);
        }
        return Ok(false);
    }
    let old = profile.clone();
    let references = used_models(&tx).map_err(|error| error.to_string())?;
    replace_catalog(profile, &models, &references);
    let changed = *profile != old;
    if changed {
        persist(&tx, &profiles)?;
        tx.commit().map_err(|error| error.to_string())?;
    }
    drafts
        .entries
        .retain(|entry| entry.owner.as_deref() != Some(owner) || entry.key != key);
    Ok(changed)
}

fn profile_key(profile: &Profile) -> Option<LaunchKey> {
    let env = stored_env(Some(profile)).ok()?;
    Some(launch_key(&profile.command, &profile.args, &env))
}

fn saved_during_check(
    store: &Store,
    before: &[Profile],
    key: LaunchKey,
) -> Result<Option<String>, String> {
    let current = load(&store.db())?;
    let mut matches = current.into_iter().filter(|profile| {
        !before.iter().any(|previous| previous.id == profile.id)
            && profile_key(profile) == Some(key)
    });
    let Some(profile) = matches.next() else {
        return Ok(None);
    };
    Ok(matches.next().is_none().then_some(profile.id))
}

fn check(b: &Backend, input: &Value) -> Result<Value, String> {
    let (command, args, env) = command_input(input)?;
    let profiles = load(&b.store.db())?;
    let owner = optional(input.get("savedAgentId")).map(id).transpose()?;
    let previous = owner.and_then(|id| profiles.iter().find(|profile| profile.id == id));
    let initial = previous.and_then(profile_key);
    let env = merge_env(&env, previous)?;
    let key = launch_key(&command, &args, &env);
    let target = launch(&command, args, env)?;
    let _permit = CHECK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let checked = crate::providers::acp::check(&target)?;
    if let Some(models) = checked.models {
        let _guard = MUTATIONS.lock().unwrap_or_else(|e| e.into_inner());
        let new_profile = if owner.is_none() {
            saved_during_check(&b.store, &profiles, key)?
        } else {
            None
        };
        let initial = initial.or_else(|| new_profile.as_ref().map(|_| key));
        let owner = owner.or(new_profile.as_deref());
        let mut drafts = b
            .custom_agent_models
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if record_check(&b.store, &mut drafts, owner, initial, key, models)? {
            emit_status(b);
        }
    }
    Ok(checked.summary)
}

fn emit_status(b: &Backend) {
    b.ob.event(
        json!({ "type": "status", "status": crate::provider_admin::status(&b.store, &b.detected) }),
    );
}

pub(crate) fn changed(b: &Backend, profiles: &[Profile], edited: &str) -> Value {
    let busy = b.ob.rt.running().iter().any(|lane| {
        crate::tasks::lane_agent(&b.store, lane).is_some_and(|(agent, _)| {
            agent.provider == "acp"
                && model_profile(&agent.model).is_some_and(|(profile, _)| profile == edited)
        })
    });
    emit_status(b);
    json!({ "agents": summaries(profiles), "restart": if busy { "skipped-busy" } else { "not-running" } })
}

fn mutate(b: &Backend, channel: &str, input: &Value) -> Result<Value, String> {
    let _permit = MUTATIONS.lock().unwrap_or_else(|e| e.into_inner());
    let agent_id = id(&input["id"])?;
    let mut drafts = b
        .custom_agent_models
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let profiles = if channel == SAVE {
        save(&b.store, input, &mut drafts)?
    } else {
        let rows = remove(&b.store, agent_id)?;
        drafts.discard(agent_id);
        rows
    };
    Ok(changed(b, &profiles, agent_id))
}

pub(crate) fn handles(channel: &str) -> bool {
    matches!(channel, LIST | SAVE | DELETE | CHECK | USAGE)
}

pub(crate) fn handle(
    b: &Backend,
    channel: &str,
    input: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    if !handles(channel) {
        return None;
    }
    if server.is_some_and(|server| {
        !crate::js::is_undefined(server) && server.as_str() != Some(crate::ob::LOCAL_SERVER)
    }) {
        return Some(Err(
            "Custom ACP profiles are available on the local server.".into(),
        ));
    }
    Some(match channel {
        LIST => load(&b.store.db()).map(|profiles| summaries(&profiles)),
        SAVE | DELETE => mutate(b, channel, input),
        CHECK => crate::provider_use::acquire(&b.store, "acp").and_then(|_active| check(b, input)),
        USAGE => b
            .custom_agent_usage
            .read(&b.store, |profile, prompt, timeout| {
                let _active = crate::provider_use::acquire(&b.store, "acp").ok()?;
                let target = launch_saved(profile).ok()?;
                crate::providers::acp::usage(&target, prompt, timeout).ok()
            }),
        _ => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(store: &Store, input: &Value) -> Result<Vec<Profile>, String> {
        super::save(store, input, &mut DiscoveryDrafts::default())
    }

    fn example_model(id: &str, name: &str) -> DiscoveredModel {
        DiscoveredModel {
            wire_id: id.into(),
            name: name.into(),
        }
    }

    fn example_key(input: &Value) -> LaunchKey {
        let (command, args, env) = command_input(input).unwrap();
        launch_key(&command, &args, &merge_env(&env, None).unwrap())
    }

    fn example_profile() -> Value {
        json!({ "id": "example-acp", "name": " Example ACP ", "command": "not-an-installed-example",
            "args": ["--example"], "env": [], "usagePrompt": " /usage " })
    }

    #[test]
    fn updates_and_deletes_only_unreferenced_custom_acp_profiles() {
        let store = Store::memory();
        let mut input = example_profile();
        let profiles = save(&store, &input).unwrap();
        assert_eq!(summaries(&profiles)[0]["usagePrompt"], "/usage");
        let mut agent = Agent {
            id: "example-agent".into(),
            name: "Example agent".into(),
            provider: "acp".into(),
            model: "example-acp/vendor/model".into(),
            session_id: Some("example-session".into()),
            ..Default::default()
        };
        store.insert_agent(&agent).unwrap();
        input["name"] = json!("Example ACP renamed");
        assert_eq!(save(&store, &input).unwrap()[0].name, "Example ACP renamed");
        assert!(
            model_choices(&store)
                .iter()
                .any(|model| model["id"] == "example-acp/vendor/model")
        );
        assert_eq!(remove(&store, "example-acp").err().as_deref(), Some(IN_USE));
        let unchanged = store.agent(&agent.id).unwrap();
        assert_eq!(unchanged.model, agent.model);
        assert_eq!(unchanged.session_id, agent.session_id);

        agent.provider = "codex".into();
        agent.model = "example-default".into();
        agent.meta = json!({ "backupModels": { "order": [
            { "provider": "acp", "model": "example-acp/default" }
        ] } })
        .to_string();
        store.update_agent(&agent).unwrap();
        assert_eq!(remove(&store, "example-acp").err().as_deref(), Some(IN_USE));
        agent.meta = "{}".into();
        store.update_agent(&agent).unwrap();
        crate::prefs::save_in(
            &store,
            "app:get-setup-state",
            &json!({
                "preferredProvider": "acp", "preferredModel": "example-acp/default",
            }),
        );
        assert_eq!(remove(&store, "example-acp").err().as_deref(), Some(IN_USE));
        crate::prefs::save_in(&store, "app:get-setup-state", &Value::Null);
        assert!(remove(&store, "example-acp").unwrap().is_empty());
        assert!(store.agent(&agent.id).is_some());
    }

    #[test]
    fn checked_new_draft_persists_only_exact_matches_and_survives_reopen() {
        let dir = crate::agent_side_requests::TempDir::new().unwrap();
        let path = dir.0.join("example-catalog.sqlite");
        let store = Store::open(&path).unwrap();
        let mut drafts = DiscoveryDrafts::default();
        let input = example_profile();
        let key = example_key(&input);
        let found = vec![
            example_model("example/wire-a", "Example model A"),
            example_model("example/wire-b", "Example model B"),
        ];
        assert!(!record_check(&store, &mut drafts, None, None, key, found).unwrap());
        assert!(model_choices(&store).is_empty());
        let mut different = input.clone();
        different["id"] = json!("other-acp");
        different["args"] = json!(["--other"]);
        assert!(
            super::save(&store, &different, &mut drafts).unwrap()[0]
                .models
                .is_empty()
        );
        super::save(&store, &input, &mut drafts).unwrap();
        assert!(drafts.entries.is_empty());
        drop(store);

        let reopened = Store::open(&path).unwrap();
        let models = model_choices(&reopened);
        let item = models
            .iter()
            .find(|model| model["id"] == "example-acp/example/wire-a")
            .unwrap();
        assert_eq!(item["name"], "Example ACP/Example model A");
        assert!(
            models
                .iter()
                .any(|model| model["id"] == "example-acp/example/wire-b")
        );
        assert!(
            !models
                .iter()
                .any(|model| model["id"] == "other-acp/example/wire-a")
        );
    }

    #[test]
    fn launch_edits_invalidate_discovery_but_keep_referenced_encoded_models() {
        let store = Store::memory();
        let mut drafts = DiscoveryDrafts::default();
        let mut input = example_profile();
        save(&store, &input).unwrap();
        let first = example_key(&input);
        assert!(
            record_check(
                &store,
                &mut drafts,
                Some("example-acp"),
                Some(first),
                first,
                vec![
                    example_model("Example model with spaces", "Example encoded"),
                    example_model("example-unused", "Example unused")
                ]
            )
            .unwrap()
        );
        let found = load(&store.db()).unwrap().remove(0).models.remove(0);
        assert!(found.id.starts_with("b64:"));
        let reference = format!("example-acp/{}", found.id);
        let agent = Agent {
            id: "example-agent".into(),
            provider: "acp".into(),
            model: reference.clone(),
            ..Default::default()
        };
        store.insert_agent(&agent).unwrap();
        input["name"] = json!("Example renamed");
        assert_eq!(
            super::save(&store, &input, &mut drafts).unwrap()[0]
                .models
                .len(),
            2
        );

        input["args"] = json!(["--different"]);
        let rows = super::save(&store, &input, &mut drafts).unwrap();
        assert!(rows[0].models.is_empty());
        assert_eq!(wire_model(&rows[0], &found.id), "Example model with spaces");
        let choices = model_choices(&store);
        assert!(choices.iter().any(|model| model["id"] == reference));
        assert!(
            !choices
                .iter()
                .any(|model| model["id"] == "example-acp/example-unused")
        );
        assert_eq!(wire_model(&rows[0], "legacy-model"), "legacy-model");
        assert_eq!(store.agent(&agent.id).unwrap().model, reference);
    }

    #[test]
    fn saved_draft_checks_do_not_publish_stale_or_cross_profile_results() {
        let store = Store::memory();
        let mut drafts = DiscoveryDrafts::default();
        let mut input = example_profile();
        let initial = example_key(&input);
        save(&store, &input).unwrap();
        input["command"] = json!("example-different-launch");
        let pending = example_key(&input);
        assert!(
            !record_check(
                &store,
                &mut drafts,
                Some("example-acp"),
                Some(initial),
                pending,
                vec![example_model("example-checked", "Example checked")]
            )
            .unwrap()
        );
        assert_eq!(model_choices(&store).len(), 1);
        let mut second = input.clone();
        second["id"] = json!("other-acp");
        assert!(
            super::save(&store, &second, &mut drafts)
                .unwrap()
                .iter()
                .all(|row| row.models.is_empty())
        );
        super::save(&store, &input, &mut drafts).unwrap();
        assert!(
            model_choices(&store)
                .iter()
                .any(|model| model["id"] == "example-acp/example-checked")
        );
        assert!(
            !record_check(
                &store,
                &mut drafts,
                Some("example-acp"),
                Some(initial),
                initial,
                vec![example_model("example-stale", "Example stale")]
            )
            .unwrap()
        );
        assert!(drafts.entries.is_empty());
        assert!(
            !model_choices(&store)
                .iter()
                .any(|model| model["id"] == "example-acp/example-stale")
        );
    }

    #[test]
    fn an_in_flight_new_check_can_join_a_unique_profile_saved_while_running() {
        let store = Store::memory();
        let mut input = example_profile();
        save(&store, &input).unwrap();
        let before = load(&store.db()).unwrap();
        let key = example_key(&input);
        input["id"] = json!("example-new-acp");
        save(&store, &input).unwrap();
        let saved = saved_during_check(&store, &before, key).unwrap();
        assert_eq!(saved.as_deref(), Some("example-new-acp"));
        assert!(
            record_check(
                &store,
                &mut DiscoveryDrafts::default(),
                saved.as_deref(),
                Some(key),
                key,
                vec![example_model("example-model", "Example model")]
            )
            .unwrap()
        );
        let options = model_choices(&store);
        assert!(
            options
                .iter()
                .any(|model| model["id"] == "example-new-acp/example-model")
        );
        assert!(
            !options
                .iter()
                .any(|model| model["id"] == "example-acp/example-model")
        );
        input["id"] = json!("example-second-acp");
        save(&store, &input).unwrap();
        assert!(saved_during_check(&store, &before, key).unwrap().is_none());
    }

    #[test]
    fn refuses_invalid_launch_input_and_preserves_a_corrupt_registry() {
        let store = Store::memory();
        let mut input = example_profile();
        input["command"] = json!("example && other");
        assert_eq!(save(&store, &input).err().as_deref(), Some(INVALID_COMMAND));
        input = example_profile();
        input["env"] =
            json!([{ "name": "EXAMPLE", "value": "one" }, { "name": "EXAMPLE", "value": "two" }]);
        assert_eq!(save(&store, &input).err().as_deref(), Some(INVALID_ENV));
        input = example_profile();
        input["id"] = json!("cursor");
        assert_eq!(save(&store, &input).err().as_deref(), Some(INVALID_ID));
        store.set_setting(KEY, "invalid example registry");
        assert_eq!(
            save(&store, &example_profile()).err().as_deref(),
            Some(READ_ONLY)
        );
        assert_eq!(
            store.setting(KEY).as_deref(),
            Some("invalid example registry")
        );
    }

    #[test]
    fn resolves_a_named_profile_without_starting_its_executable() {
        let store = Store::memory();
        let directory = crate::agent_side_requests::TempDir::new().unwrap();
        let executable = directory.0.join("example-acp.exe");
        std::fs::write(&executable, "Example fixture. Do not execute.").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut input = example_profile();
        input["command"] = json!(executable.to_string_lossy());
        save(&store, &input).unwrap();
        let agent = Agent {
            provider: "acp".into(),
            model: "example-acp/vendor/example-model".into(),
            ..Default::default()
        };
        let (launch, model) = for_agent(&store, &agent).unwrap().unwrap();
        assert_eq!(launch.executable, executable);
        assert_eq!(launch.args, ["--example"]);
        assert_eq!(model, "vendor/example-model");
        assert!(launch.env.is_empty());
    }

    #[test]
    fn usage_reads_only_configured_profiles_and_invalidates_edits() {
        let store = Store::memory();
        let mut input = example_profile();
        save(&store, &input).unwrap();
        let usage = UsageCache::default();
        let rows = usage
            .read(&store, |profile, prompt, _| {
                assert_eq!(profile.id, "example-acp");
                assert_eq!(prompt, "/usage");
                Some(" Example usage ".into())
            })
            .unwrap();
        assert_eq!(
            rows,
            json!([{ "id": "example-acp", "text": "Example usage" }])
        );
        assert_eq!(
            usage
                .read(&store, |_, _, _| panic!("called within cache lifetime"))
                .unwrap(),
            rows
        );
        input["usagePrompt"] = Value::Null;
        save(&store, &input).unwrap();
        assert_eq!(
            usage
                .read(&store, |_, _, _| panic!(
                    "called for a profile without a prompt"
                ))
                .unwrap(),
            json!([])
        );
    }

    #[cfg(windows)]
    #[test]
    fn an_effective_environment_change_invalidates_models() {
        let store = Store::memory();
        let mut drafts = DiscoveryDrafts::default();
        let mut input = example_profile();
        input["env"] = json!([{ "name": "EXAMPLE_MODE", "value": "first-example-value" }]);
        save(&store, &input).unwrap();
        let current = example_key(&input);
        assert!(
            record_check(
                &store,
                &mut drafts,
                Some("example-acp"),
                Some(current),
                current,
                vec![example_model("example-model", "Example model")]
            )
            .unwrap()
        );
        input["env"][0]["value"] = Value::Null;
        assert_eq!(
            super::save(&store, &input, &mut drafts).unwrap()[0]
                .models
                .len(),
            1
        );
        input["env"][0]["value"] = json!("second-example-value");
        assert!(
            super::save(&store, &input, &mut drafts).unwrap()[0]
                .models
                .is_empty()
        );
    }

    #[cfg(windows)]
    #[test]
    fn encrypts_saved_values_and_retains_blank_edits() {
        let store = Store::memory();
        let mut input = example_profile();
        input["env"] = json!([{ "name": "EXAMPLE_TOKEN", "value": "example-only-secret" }]);
        let before = save(&store, &input).unwrap();
        assert!(!store.setting(KEY).unwrap().contains("example-only-secret"));
        let listed = summaries(&before);
        assert_eq!(listed[0]["envNames"], json!(["EXAMPLE_TOKEN"]));
        assert!(listed[0].get("secret").is_none());
        input["env"][0]["value"] = Value::Null;
        let after = save(&store, &input).unwrap();
        assert!(before[0].secret == after[0].secret);
        assert_eq!(
            stored_env(Some(&after[0])).unwrap()["EXAMPLE_TOKEN"],
            "example-only-secret"
        );
    }
}
