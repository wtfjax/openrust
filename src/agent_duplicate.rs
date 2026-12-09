//! Duplicating an agent (`agent:duplicate`) and its picture (`agent:set-avatar`): ports of OpenBot's
//! duplication-gate.ts (`DuplicationGate`, `duplicateAgentIntoLayout`), AgentStore
//! `duplicateAgent` / `setAvatar` / `resolveAvatar`, avatar-images.ts, the `openbot-avatar:`
//! protocol of session-configuration.ts, MemoryStore `duplicate` and RoutineStore `duplicate`.
//!
//! A copy gets the source's profile, model, settings, picture, a copy of its workspace folder, its
//! memories and its routines, but not its chat. It stays out of the agent list until it is placed
//! in the sidebar right after its source.

use crate::ob::Ob;
use crate::store::{Agent, Store, new_id, now_ms};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// INPUT_LIMITS.agentName, AVATAR_IMAGE_LIMITS.storedBytes.
const NAME_LIMIT: usize = 80;
pub(crate) const AVATAR_BYTES: usize = 512 * 1024;

const WAIT: &str = "Wait for the agent to finish and clear its queue before duplicating it.";
const BUSY: &str = "This agent is already being duplicated.";
const CHANGED: &str = "The agent changed while it was being duplicated. Try again.";
const COPY_NAME_FAILED: &str = "OpenRust could not create a unique agent copy name.";
const CLEANUP_FAILED: &str =
    "Agent duplication failed and the incomplete copy could not be removed.";
const IMAGE_INVALID: &str = "Choose a valid PNG, JPEG, or WebP image up to 512 KB.";

/// The gate's sets: sources being copied, and copies not yet in the sidebar.
struct Gate {
    duplicating: BTreeSet<String>,
    pending: BTreeSet<String>,
}

static GATE: Mutex<Gate> = Mutex::new(Gate {
    duplicating: BTreeSet::new(),
    pending: BTreeSet::new(),
});
/// `#acquireCommitLock`: one duplication at a time.
static COMMIT: Mutex<()> = Mutex::new(());
/// AgentStore `#avatarUpdateQueue`.
static AVATARS: Mutex<()> = Mutex::new(());

fn gate() -> std::sync::MutexGuard<'static, Gate> {
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// DuplicationGate.mayDrain: neither a source being copied nor an unfinished copy starts a turn.
pub fn may_drain(agent: &str) -> bool {
    let g = gate();
    !g.pending.contains(agent) && !g.duplicating.contains(agent)
}

/// DuplicationGate.isPending: an unfinished copy is not listed.
pub fn is_pending(agent: &str) -> bool {
    gate().pending.contains(agent)
}

/// `#requireRoomForAgent`.
pub fn require_room(store: &Store) -> Result<(), String> {
    let limit = crate::host_settings::agent_limit(store);
    if store.agents().len() as i64 >= limit {
        return Err(format!("A host can have up to {limit} agents."));
    }
    Ok(())
}

// ---- pictures ------------------------------------------------------------------------

pub(crate) fn avatars_root() -> PathBuf {
    crate::paths::root().join("avatars")
}

/// avatarFileExtension.
pub(crate) fn extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// isValidAvatarImage: a PNG, JPEG or WebP signature, at most 512 KB.
pub fn valid_image(mime: &str, bytes: &[u8]) -> bool {
    if bytes.len() > AVATAR_BYTES || bytes.is_empty() {
        return false;
    }
    match mime {
        "image/png" => bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}

fn is_uuid_v4(s: &str) -> bool {
    s.len() == 36 && uuid::Uuid::parse_str(s).is_ok_and(|u| u.get_version_num() == 4)
}

/// The stored picture of an agent: `{ "version": uuid, "type": mime }` in its profile.
pub(crate) fn avatar_of(meta: &Map<String, Value>) -> Option<(String, String)> {
    let a = meta.get("avatar")?;
    let version = a.get("version")?.as_str().filter(|v| is_uuid_v4(v))?;
    let mime = a.get("type")?.as_str().filter(|t| extension(t).is_some())?;
    Some((version.to_string(), mime.to_string()))
}

fn avatar_path(agent: &str, version: &str, mime: &str) -> PathBuf {
    avatars_root()
        .join(agent)
        .join(format!("{version}.{}", extension(mime).unwrap_or("png")))
}

/// Stages an avatar for an agent that has not been inserted in the database yet.
pub(crate) fn stage_avatar(
    root: &Path,
    agent: &mut Agent,
    mime: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    use std::io::Write;

    let ext = extension(mime)
        .filter(|_| valid_image(mime, bytes))
        .ok_or(IMAGE_INVALID)?;
    let version = uuid::Uuid::new_v4().to_string();
    let folder = root.join(&agent.id);
    crate::skills::check_package_paths(root, &folder)?;
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
    let target = folder.join(format!("{version}.{ext}"));
    let mut file = std::fs::File::create_new(&target).map_err(|error| {
        let _ = std::fs::remove_dir(&folder);
        error.to_string()
    })?;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = result {
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::remove_dir(&folder);
        return Err(error.to_string());
    }
    let mut meta = crate::ob::meta(agent);
    meta.insert("avatar".into(), json!({"version":version, "type":mime}));
    agent.meta = Value::Object(meta).to_string();
    Ok(target)
}

/// resolveAvatar.
pub(crate) fn resolve(agent: &Agent) -> Option<(PathBuf, String, String)> {
    let (version, mime) = avatar_of(&crate::ob::meta(agent))?;
    Some((avatar_path(&agent.id, &version, &mime), mime, version))
}

/// agentAvatarUrl, as the webview reaches the `openbot-avatar` protocol.
pub fn avatar_url(agent: &str, meta: &Map<String, Value>) -> Value {
    let Some((version, mime)) = avatar_of(meta) else {
        return Value::Null;
    };
    let id: String = url::form_urlencoded::byte_serialize(agent.as_bytes()).collect();
    let mime: String = url::form_urlencoded::byte_serialize(mime.as_bytes()).collect();
    let base = if cfg!(windows) {
        "http://openbot-avatar.localhost"
    } else {
        "openbot-avatar://localhost"
    };
    json!(format!("{base}/agent/{id}?v={version}&type={mime}"))
}

/// The `openbot-avatar` protocol: an agent's current picture, else 404.
pub fn serve(store: &Store, uri: &str) -> (u16, Option<String>, Vec<u8>) {
    let not_found = (404, None, b"Not found".to_vec());
    let Ok(url) = url::Url::parse(uri) else {
        return not_found;
    };
    let mut segments = url
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty());
    if segments.next() != Some("agent") {
        return not_found;
    }
    let id = segments.next().map(|s| {
        url::form_urlencoded::parse(format!("x={s}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
    });
    let Some(Some(id)) = id else { return not_found };
    let version = url
        .query_pairs()
        .find(|(k, _)| k == "v")
        .map(|(_, v)| v.into_owned());
    let Some(agent) = store.agent(&id) else {
        return not_found;
    };
    let Some((path, mime, current)) = resolve(&agent) else {
        return not_found;
    };
    if version.as_deref() != Some(current.as_str()) {
        return not_found;
    }
    match std::fs::read(path) {
        Ok(bytes) => (200, Some(mime), bytes),
        Err(_) => not_found,
    }
}

fn write_atomically(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = target.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, target).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// AgentStore.setAvatar: stores the new picture (or none) and removes the previous file.
fn set_avatar(ob: &Ob, agent_id: &str, image: Option<(String, Vec<u8>)>) -> Result<Value, String> {
    let _queue = AVATARS.lock().unwrap_or_else(|e| e.into_inner());
    let mut agent = ob
        .store
        .agent(agent_id)
        .ok_or_else(|| format!("Unknown agent: {agent_id}"))?;
    let previous = resolve(&agent);
    let mut meta = crate::ob::meta(&agent);
    let mut written = None;
    match image {
        None => {
            meta.remove("avatar");
        }
        Some((mime, bytes)) => {
            if !valid_image(&mime, &bytes) {
                return Err(IMAGE_INVALID.into());
            }
            let version = uuid::Uuid::new_v4().to_string();
            let target = avatar_path(&agent.id, &version, &mime);
            if let Some(dir) = target.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            write_atomically(&target, &bytes).map_err(|e| e.to_string())?;
            meta.insert("avatar".into(), json!({ "version": version, "type": mime }));
            written = Some(target);
        }
    }
    agent.meta = Value::Object(meta).to_string();
    if let Err(e) = ob.store.update_agent(&agent) {
        if let Some(target) = written {
            let _ = std::fs::remove_file(target);
        }
        return Err(e.to_string());
    }
    if let Some((path, _, _)) = previous {
        let _ = std::fs::remove_file(path);
    }
    ob.event(json!({ "type": "agents-changed", "agents": ob.agents() }));
    Ok(ob.summary(&agent))
}

/// parseSetAgentAvatar.
fn parse_set_avatar(p: &Value) -> Result<(String, Option<(String, Vec<u8>)>), String> {
    if !p.is_object() {
        return Err("Invalid agent avatar request.".into());
    }
    let id = p["agentId"]
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or("agentId is required.")?;
    if crate::js::len(id) > 128 {
        return Err("agentId is too long.".into());
    }
    let image = match &p["image"] {
        Value::Null => None,
        img => {
            let mime = img["mimeType"]
                .as_str()
                .filter(|m| extension(m).is_some())
                .ok_or(IMAGE_INVALID)?;
            let bytes = crate::js::bytes(&img["bytes"]).ok_or(IMAGE_INVALID)?;
            if !valid_image(mime, &bytes) {
                return Err(IMAGE_INVALID.into());
            }
            Some((mime.to_string(), bytes))
        }
    };
    Ok((id.to_string(), image))
}

/// Removes an agent's pictures when it is deleted.
pub fn forget(agent: &str) {
    if !agent.is_empty() && !agent.contains(['/', '\\', '.']) {
        let _ = std::fs::remove_dir_all(avatars_root().join(agent));
    }
}

// ---- duplication ---------------------------------------------------------------------

/// duplicateAgentName: "Ana copy", then "Ana copy 2", unique without regard to case.
pub fn copy_name(source: &str, taken: &[String]) -> Result<String, String> {
    let pattern =
        regex::Regex::new(r"(?i)^(.*?)(?: copy(?: ([0-9]+))?)$").map_err(|e| e.to_string())?;
    let matched = pattern
        .captures(source)
        .and_then(|c| c.get(1))
        .map(|m| crate::js::trim(m.as_str()));
    let base = matched
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| crate::js::trim(source));
    let existing: std::collections::HashSet<String> =
        taken.iter().map(|n| n.to_lowercase()).collect();
    for index in 1..=crate::host_settings::AGENT_LIMIT_MAX + 1 {
        let suffix = if index == 1 {
            " copy".to_string()
        } else {
            format!(" copy {index}")
        };
        let room = NAME_LIMIT.saturating_sub(crate::js::len(&suffix)).max(1);
        let mut cut = String::new();
        for c in base.chars() {
            if crate::js::len(&cut) + c.len_utf16() > room {
                break;
            }
            cut.push(c);
        }
        let candidate = format!("{}{suffix}", cut.trim_end_matches(crate::js::is_space));
        if !existing.contains(&candidate.to_lowercase()) {
            return Ok(candidate);
        }
    }
    Err(COPY_NAME_FAILED.into())
}

/// assertAgentIdle: nothing queued, running or open on the source.
fn assert_idle(ob: &Ob, agent: &str) -> Result<(), String> {
    let busy: bool = ob
        .store
        .db()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM queue WHERE agent_id = ?1 AND state IN ('pending', 'running'))",
            [agent],
            |r| r.get(0),
        )
        .unwrap_or(true);
    if busy || ob.rt.live(agent).is_some() {
        return Err(WAIT.into());
    }
    Ok(())
}

/// workspaceMetadataFingerprint: every entry's path, kind, size and change time.
fn fingerprint(root: &Path) -> String {
    let mut lines = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            let kind = if meta.file_type().is_symlink() {
                "l"
            } else if meta.is_dir() {
                "d"
            } else {
                "f"
            };
            lines.push(format!(
                "{kind} {} {} {:?}",
                path.display(),
                meta.len(),
                modified
            ));
            if meta.is_dir() && !meta.file_type().is_symlink() {
                stack.push(path);
            }
        }
    }
    lines.sort();
    lines.join("\n")
}

fn link(target: &Path, at: &Path, dir: bool) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let made = if dir {
            std::os::windows::fs::symlink_dir(target, at)
        } else {
            std::os::windows::fs::symlink_file(target, at)
        };
        if made.is_err() && dir {
            // Without the symlink right, a folder link is a junction (copyFolderLinks).
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(at)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()?;
            return if status.success() { Ok(()) } else { made };
        }
        made
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        std::os::unix::fs::symlink(target, at)
    }
}

/// cp(..., { recursive, verbatimSymlinks }) with rewriteInternalWorkspaceSymlinks: a link that
/// points inside the source workspace points inside the copy instead.
fn copy_tree(from: &Path, to: &Path, source_root: &Path, copy_root: &Path) -> std::io::Result<()> {
    std::fs::create_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let dest = to.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&path)?;
            let absolute = if target.is_absolute() {
                target.clone()
            } else {
                from.join(&target)
            };
            let rewritten = match absolute.strip_prefix(source_root) {
                Ok(rest) if target.is_absolute() => copy_root.join(rest),
                _ => target,
            };
            link(
                &rewritten,
                &dest,
                std::fs::metadata(&path).is_ok_and(|m| m.is_dir()),
            )?;
        } else if meta.is_dir() {
            copy_tree(&path, &dest, source_root, copy_root)?;
        } else {
            std::fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

/// duplicationProfileSignature, with the memories and routines of `#sourceSignature`.
fn signature(ob: &Ob, agent: &str) -> Option<String> {
    let a = ob.store.agent(agent)?;
    let mut summary = ob.summary(&a);
    if let Some(o) = summary.as_object_mut() {
        for key in ["preview", "updatedAt", "threadId"] {
            o.remove(key);
        }
    }
    let memories: Vec<Value> = crate::memories::list(&ob.store.db(), agent)
        .unwrap_or_default()
        .iter()
        .map(|m| m.json(agent))
        .collect();
    let routines: Vec<Value> = crate::routines::list(&ob.store, agent)
        .iter()
        .map(|r| r.to_json())
        .collect();
    Some(json!({ "agent": summary, "memories": memories, "routines": routines }).to_string())
}

fn assert_unchanged(ob: &Ob, agent: &str, before: &str) -> Result<(), String> {
    assert_idle(ob, agent)?;
    if signature(ob, agent).as_deref() != Some(before) {
        return Err(CHANGED.into());
    }
    Ok(())
}

/// The profile fields a copy takes (AgentStore `#duplicateAgent`).
const COPIED: [&str; 16] = [
    "title",
    "description",
    "notifications",
    "reasoningEffort",
    "sessionSettingOverrides",
    "access",
    "additionalFolders",
    "computerUse",
    "busyMessageMode",
    "taskLimit",
    "backupModels",
    "avatarSeed",
    "avatarHue",
    "avatarColor",
    "chatColor",
    "liveVoice",
];

fn copied_meta(source: &Agent, copy_workspace: &str) -> Map<String, Value> {
    let from = crate::ob::meta(source);
    let mut m = Map::new();
    for key in COPIED.iter().chain(&["spokenVoice"]) {
        if let Some(v) = from.get(*key).filter(|v| !v.is_null()) {
            m.insert((*key).into(), v.clone());
        }
    }
    // The seed the source shows (a missing or invalid one is its id).
    let seed = from
        .get("avatarSeed")
        .and_then(Value::as_str)
        .filter(|s| crate::ob::valid_seed(s))
        .unwrap_or(&source.id);
    m.insert("avatarSeed".into(), json!(seed));
    if from.get("memory") == Some(&Value::Bool(false)) {
        m.insert("memory".into(), json!(false));
    }
    if let Some(profile) = from.get("browserProfileId").filter(|v| !v.is_null()) {
        m.insert("browserProfileId".into(), profile.clone());
        m.insert("ownBrowserSession".into(), json!(true));
    }
    if let Some(list) = from.get("excludedFolders").and_then(Value::as_array) {
        let source_root = Path::new(&source.workspace);
        let remapped: Vec<Value> = list
            .iter()
            .map(|f| {
                match f
                    .as_str()
                    .map(Path::new)
                    .and_then(|p| p.strip_prefix(source_root).ok())
                {
                    Some(rest) => json!(Path::new(copy_workspace).join(rest).to_string_lossy()),
                    None => f.clone(),
                }
            })
            .collect();
        m.insert("excludedFolders".into(), Value::Array(remapped));
    }
    m
}

/// The copy, staged: workspace and picture in `.openbot-stage` folders until both are complete.
fn copy_agent(ob: &Ob, source: &Agent, before: &str) -> Result<Agent, String> {
    require_room(&ob.store)?;
    let id = new_id();
    let workspace = crate::paths::agent_workspace(&id);
    let staged = PathBuf::from(format!("{}.openbot-stage", workspace.display()));
    let avatar_dir = avatars_root().join(&id);
    let staged_avatars = PathBuf::from(format!("{}.openbot-stage", avatar_dir.display()));
    let source_root = PathBuf::from(&source.workspace);
    let manifest = fingerprint(&source_root);
    let source_avatar = resolve(source);
    let mut meta = copied_meta(source, &workspace.to_string_lossy());
    let attempt = (|| -> Result<Agent, String> {
        if source_root.is_dir() {
            copy_tree(&source_root, &staged, &source_root, &workspace)
                .map_err(|e| e.to_string())?;
        } else {
            std::fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
        }
        if let Some((path, mime, version)) = &source_avatar {
            std::fs::create_dir_all(&staged_avatars).map_err(|e| e.to_string())?;
            let copy = staged_avatars.join(path.file_name().unwrap_or_default());
            std::fs::copy(path, &copy).map_err(|e| e.to_string())?;
            if std::fs::read(path).ok() != std::fs::read(&copy).ok() {
                return Err(CHANGED.into());
            }
            meta.insert("avatar".into(), json!({ "version": version, "type": mime }));
        }
        if fingerprint(&source_root) != manifest {
            return Err(CHANGED.into());
        }
        assert_unchanged(ob, &source.id, before)?;
        require_room(&ob.store)?;
        let taken: Vec<String> = ob.store.agents().into_iter().map(|a| a.name).collect();
        let name = copy_name(&source.name, &taken)?;
        std::fs::rename(&staged, &workspace).map_err(|e| e.to_string())?;
        if source_avatar.is_some() {
            std::fs::rename(&staged_avatars, &avatar_dir).map_err(|e| e.to_string())?;
        }
        let agent = Agent {
            id: id.clone(),
            name,
            provider: source.provider.clone(),
            model: source.model.clone(),
            instructions: source.instructions.clone(),
            workspace: workspace.to_string_lossy().into_owned(),
            endpoint: source.endpoint.clone(),
            api_key: source.api_key.clone(),
            command: source.command.clone(),
            created_at: now_ms(),
            meta: Value::Object(meta.clone()).to_string(),
            ..Default::default()
        };
        // Hidden until the sidebar has it (`#pendingAgents`).
        gate().pending.insert(id.clone());
        ob.store.insert_agent(&agent).map_err(|e| e.to_string())?;
        Ok(agent)
    })();
    if attempt.is_err() {
        gate().pending.remove(&id);
        for dir in [&staged, &workspace, &staged_avatars, &avatar_dir] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    attempt
}

/// Removes an abandoned copy (`deleteAgentData`, `sidebar.removeAgent`).
fn roll_back(ob: &Ob, copy: &Agent) -> Result<(), String> {
    ob.store.delete_agent(&copy.id);
    crate::sidebar_layout::remove_agent(ob, &copy.id);
    forget(&copy.id);
    let _ = std::fs::remove_dir_all(&copy.workspace);
    gate().pending.remove(&copy.id);
    if ob.store.agent(&copy.id).is_some() {
        return Err(CLEANUP_FAILED.into());
    }
    Ok(())
}

/// Memories, routines and the marketplace source of the copy (DuplicationGate.duplicate).
fn copy_contents(ob: &Ob, source: &Agent, copy: &Agent, before: &str) -> Result<(), String> {
    assert_unchanged(ob, &source.id, before)?;
    crate::memories::duplicate(&ob.store.db(), &source.id, &copy.id).map_err(|e| e.message())?;
    let mut routine_ids = Vec::new();
    for routine in crate::routines::list(&ob.store, &source.id) {
        let r = routine.to_json();
        let mut input = json!({
            "agentId": copy.id, "name": r["name"], "instruction": r["instruction"], "active": r["active"],
            "timezone": r["timezone"], "schedule": r["trigger"]["schedule"],
        });
        for key in ["limitPolicy", "missedPolicy", "runIn", "checkScript"] {
            if r.get(key).is_some_and(|v| !v.is_null() && v != "") {
                input[key] = r[key].clone();
            }
        }
        let created = crate::routines::create_quiet(ob, &input)?;
        routine_ids.push((routine.id.clone(), created.id.clone()));
    }
    assert_unchanged(ob, &source.id, before)?;
    let source_meta = crate::ob::meta(source);
    if let Some(market) = source_meta
        .get("marketplaceSource")
        .filter(|v| v.is_object())
    {
        let mut market = market.clone();
        let mapped: Vec<Value> = market["routineIds"]
            .as_array()
            .map(|ids| {
                ids.iter()
                    .filter_map(|old| {
                        routine_ids
                            .iter()
                            .find(|(o, _)| Some(o.as_str()) == old.as_str())
                    })
                    .map(|(_, new)| json!(new))
                    .collect()
            })
            .unwrap_or_default();
        market["routineIds"] = Value::Array(mapped);
        let mut stored = ob.store.agent(&copy.id).ok_or(CHANGED)?;
        let mut meta = crate::ob::meta(&stored);
        meta.insert("marketplaceSource".into(), market);
        stored.meta = Value::Object(meta).to_string();
        ob.store.update_agent(&stored).map_err(|e| e.to_string())?;
    }
    assert_unchanged(ob, &source.id, before)
}

/// duplicateAgentIntoLayout: copy, place after the source, commit.
fn duplicate(ob: &Ob, source_id: &str) -> Result<Value, String> {
    let _one = COMMIT.lock().unwrap_or_else(|e| e.into_inner());
    let source = ob
        .store
        .agent(source_id)
        .ok_or_else(|| format!("Unknown agent: {source_id}"))?;
    if gate().duplicating.contains(source_id) {
        return Err(BUSY.into());
    }
    assert_idle(ob, source_id)?;
    let before = signature(ob, source_id).ok_or_else(|| format!("Unknown agent: {source_id}"))?;
    gate().duplicating.insert(source_id.to_string());
    let result = (|| {
        let copy = copy_agent(ob, &source, &before)?;
        let placed = copy_contents(ob, &source, &copy, &before)
            .and_then(|_| crate::sidebar_layout::place_duplicate_after(ob, source_id, &copy.id));
        let layout = match placed {
            Ok(layout) => layout,
            Err(e) => {
                return Err(match roll_back(ob, &copy) {
                    Ok(()) => e,
                    Err(_) => CLEANUP_FAILED.to_string(),
                });
            }
        };
        // DuplicationGate.commit.
        gate().pending.remove(&copy.id);
        ob.event(json!({ "type": "agents-changed", "agents": ob.agents() }));
        if crate::memories::count(&ob.store.db(), &copy.id).unwrap_or(0) > 0 {
            crate::memories::changed(ob, &copy.id);
        }
        if !crate::routines::list(&ob.store, &copy.id).is_empty() {
            ob.event(json!({ "type": "routines-changed", "agentId": copy.id }));
        }
        crate::routines::arm();
        let stored = ob.store.agent(&copy.id).ok_or(CHANGED)?;
        Ok(json!({ "agent": ob.summary(&stored), "layout": layout }))
    })();
    gate().duplicating.remove(source_id);
    ob.rt.notify();
    result
}

fn agent_id(p: &Value) -> Result<String, String> {
    let s = p
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or("agentId is required.")?;
    if crate::js::len(s) > 128 {
        return Err("agentId is too long.".into());
    }
    Ok(s.to_string())
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:duplicate" => agent_id(p).and_then(|id| duplicate(ob, &id)),
        "agent:set-avatar" => {
            parse_set_avatar(p).and_then(|(id, image)| set_avatar(ob, &id, image))
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_names() {
        let taken = vec!["Ana".to_string(), "ana COPY".to_string()];
        assert_eq!(copy_name("Ana", &taken).unwrap(), "Ana copy 2");
        assert_eq!(copy_name("Ana copy 2", &taken).unwrap(), "Ana copy 2");
        assert_eq!(copy_name("Beto Copy 7", &[]).unwrap(), "Beto copy");
        assert_eq!(copy_name(" copy", &[]).unwrap(), "copy copy");
        let long = "x".repeat(90);
        assert_eq!(
            copy_name(&long, &[]).unwrap(),
            format!("{} copy", "x".repeat(75))
        );
    }

    #[test]
    fn images() {
        assert!(valid_image(
            "image/png",
            &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0]
        ));
        assert!(!valid_image("image/png", &[0xff, 0xd8, 0xff]));
        assert!(valid_image("image/jpeg", &[0xff, 0xd8, 0xff, 0xe0]));
        assert!(valid_image("image/webp", b"RIFF\0\0\0\0WEBPVP8 "));
        assert!(!valid_image("image/gif", b"GIF89a"));
        assert!(!valid_image("image/jpeg", &vec![0xff; AVATAR_BYTES + 1]));
        let mut meta = Map::new();
        meta.insert(
            "avatar".into(),
            json!({ "version": "8f14e45f-ceea-467f-a8f5-6a3f1d2c9b0e", "type": "image/png" }),
        );
        let url = avatar_url("ab12", &meta);
        assert!(
            url.as_str()
                .unwrap()
                .ends_with("/agent/ab12?v=8f14e45f-ceea-467f-a8f5-6a3f1d2c9b0e&type=image%2Fpng")
        );
        assert_eq!(
            parse_set_avatar(
                &json!({ "agentId": "a", "image": { "mimeType": "image/png", "bytes": [1] } })
            )
            .unwrap_err(),
            IMAGE_INVALID
        );
        assert_eq!(
            parse_set_avatar(&json!({ "agentId": "a", "image": null })).unwrap(),
            ("a".to_string(), None)
        );
    }
}
