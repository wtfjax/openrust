//! Skills installed in an agent's workspace, as OpenBot keeps them
//! (src/main/skill-marketplace-service.ts and skill-folder-discovery.ts):
//! each skill is copied to `.agents/skills/<slug>` and `.claude/skills/<slug>`,
//! `.openbot/skills-lock.json` records the installed files and their hashes, and
//! a disabled skill moves to `.openbot/skills-disabled/<slug>`.

mod local;
pub(crate) mod submission;
pub(crate) mod suggestion;
pub(crate) use local::{
    TemplateRevisions, check_paths as check_package_paths, reserved as managed_skill_slug,
    safe_file as safe_package_path, split_markdown as split_skill_markdown,
    symlink as is_package_symlink,
};

use crate::store::Agent;
use base64::Engine;
use local::{BundleFile, Files};
pub(crate) use local::{check_paths, safe_file, symlink};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::Manager;

pub(crate) const MANAGED_FOLDERS: [&str; 2] = [".agents/skills", ".claude/skills"];
/// OpenBot's INPUT_LIMITS.agentSkills.
const MAX_AGENT_SKILLS: usize = 100;
const MAX_SKILLS_PER_FOLDER: usize = 200;
const MAX_SKILL_FILE_BYTES: u64 = 256 * 1024;
const DESCRIPTION_MAX: usize = 1024;
static INSTALL_WRITES: Mutex<()> = Mutex::new(());

/// Folders each provider reads skills from (OpenBot's AGENT_PROVIDER_DESCRIPTORS).
fn provider_folders(provider: &str) -> &'static [&'static str] {
    match provider {
        "claude" => &[".claude/skills"],
        "opencode" => &[".opencode/skills", ".agents/skills", ".claude/skills"],
        "antigravity" | "gemini" => &[".gemini/skills", ".agents/skills"],
        "cursor" => &[".cursor/skills", ".claude/skills", ".agents/skills"],
        "cline" => &[".cline/skills", ".clinerules/skills", ".agents/skills"],
        "kimi" => &[
            ".kimi/skills",
            ".claude/skills",
            ".codex/skills",
            ".agents/skills",
        ],
        "devin" => &[".devin/skills", ".claude/skills", ".agents/skills"],
        "copilot" => &[".github/skills", ".agents/skills", ".claude/skills"],
        "mistral" => &[".vibe/skills", ".agents/skills"],
        _ => &[".agents/skills"],
    }
}

const ALL_WORKSPACE_FOLDERS: [&str; 12] = [
    ".agents/skills",
    ".claude/skills",
    ".opencode/skills",
    ".gemini/skills",
    ".cursor/skills",
    ".cline/skills",
    ".clinerules/skills",
    ".kimi/skills",
    ".codex/skills",
    ".devin/skills",
    ".github/skills",
    ".vibe/skills",
];

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn lock_path(ws: &Path) -> PathBuf {
    ws.join(".openbot").join("skills-lock.json")
}

fn disabled_dir(ws: &Path, slug: &str) -> PathBuf {
    ws.join(".openbot").join("skills-disabled").join(slug)
}

fn target_dirs(ws: &Path, slug: &str) -> [PathBuf; 2] {
    MANAGED_FOLDERS.map(|f| ws.join(f).join(slug))
}

fn read_lock(ws: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(lock_path(ws)) {
        Ok(text) => {
            let v: Value = serde_json::from_str(&text)
                .map_err(|_| "O arquivo de habilidades do agente é inválido.".to_string())?;
            if v["skills"].is_object() {
                Ok(v)
            } else {
                Err("O arquivo de habilidades do agente é inválido.".into())
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(json!({ "version": 1, "skills": {} }))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn write_lock(ws: &Path, lock: &Value) -> Result<(), String> {
    let path = lock_path(ws);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(
        &tmp,
        format!(
            "{}\n",
            serde_json::to_string_pretty(lock).unwrap_or_default()
        ),
    )
    .map_err(|e| e.to_string())?;
    let result = std::fs::rename(&tmp, &path);
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|e| e.to_string())
}

fn entry_folders(entry: &Value) -> Vec<String> {
    let mut out = vec![entry["slug"].as_str().unwrap_or("").to_string()];
    if let Some(list) = entry["folders"].as_array() {
        out.extend(list.iter().filter_map(|f| f.as_str().map(str::to_string)));
    }
    out
}

pub(crate) fn transfer_skill_packs(ws: &Path) -> Vec<(String, Vec<String>)> {
    let path = lock_path(ws);
    if local::check_paths(ws, &path).is_err()
        || !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !local::symlink(&m))
    {
        return Vec::new();
    }
    let Ok(lock) = read_lock(ws) else {
        return Vec::new();
    };
    lock["skills"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, entry)| {
            let folders = entry_folders(entry);
            let (parent, children) = folders.split_first()?;
            (!children.is_empty()).then(|| (parent.clone(), children.to_vec()))
        })
        .collect()
}

/// Files of one skill bundle split into its folders (a pack installs its
/// `skills/<slug>-<child>/` entries as folders of their own).
fn split_folders(slug: &str, files: &Files) -> (Vec<String>, BTreeMap<String, Files>) {
    let children: Vec<String> = files
        .keys()
        .filter_map(|p| {
            let rest = p.strip_prefix("skills/")?.strip_suffix("/SKILL.md")?;
            (!rest.contains('/')
                && rest.starts_with(&format!("{slug}-"))
                && rest.len() <= 64
                && rest
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'))
            .then(|| rest.to_string())
        })
        .collect();
    let mut folders = BTreeMap::<String, Files>::new();
    folders.insert(slug.to_string(), BTreeMap::new());
    for (path, bytes) in files {
        let parts: Vec<&str> = path.split('/').collect();
        let nested =
            parts.len() > 2 && parts[0] == "skills" && children.iter().any(|c| c == parts[1]);
        let (folder, name) = if nested {
            (parts[1].to_string(), parts[2..].join("/"))
        } else {
            (slug.to_string(), path.clone())
        };
        folders
            .entry(folder)
            .or_default()
            .insert(name, bytes.clone());
    }
    (children, folders)
}

fn folder_state(
    ws: &Path,
    folder: &str,
    files: &Map<String, Value>,
    enabled: bool,
) -> &'static str {
    let roots: Vec<PathBuf> = if enabled {
        target_dirs(ws, folder).to_vec()
    } else {
        vec![disabled_dir(ws, folder)]
    };
    let (mut complete, mut missing) = (0, false);
    for root in &roots {
        if !root.exists() {
            continue;
        }
        complete += 1;
        if has_unexpected_files(root, files) {
            return "modified";
        }
        for (name, hash) in files {
            match std::fs::read(root.join(name)) {
                Ok(bytes) if Some(sha256_hex(&bytes).as_str()) == hash.as_str() => {}
                Ok(_) => return "modified",
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing = true,
                Err(_) => return "modified",
            }
        }
    }
    if complete == roots.len() && !missing {
        "installed"
    } else {
        "needs-repair"
    }
}

fn has_unexpected_files(root: &Path, files: &Map<String, Value>) -> bool {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir() && !local::symlink(&m)) {
                    if !matches!(
                        e.file_name().to_str(),
                        Some("__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache")
                    ) {
                        walk(&p, base, out);
                    }
                } else if let Ok(rel) = p.strip_prefix(base) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    let mut found = Vec::new();
    walk(root, root, &mut found);
    found.iter().any(|f| {
        !files.contains_key(f) && !f.ends_with("/.DS_Store") && f != ".DS_Store"
            || std::fs::symlink_metadata(root.join(f)).is_ok_and(|m| local::symlink(&m))
    })
}

fn locked_folder_files(entry: &Value, folders: &[String], folder: &str) -> Map<String, Value> {
    let files = entry["files"].as_object().into_iter().flatten();
    if entry["slug"].as_str() == Some(folder) {
        return files
            .filter(|(name, _)| {
                !folders
                    .iter()
                    .skip(1)
                    .any(|child| name.starts_with(&format!("skills/{child}/")))
            })
            .map(|(name, hash)| (name.clone(), hash.clone()))
            .collect();
    }
    let prefix = format!("skills/{folder}/");
    files
        .filter_map(|(name, hash)| {
            name.strip_prefix(&prefix)
                .map(|name| (name.to_owned(), hash.clone()))
        })
        .collect()
}

fn entry_state(ws: &Path, entry: &Value) -> &'static str {
    let enabled = entry["enabled"].as_bool() != Some(false);
    let folder_list = entry_folders(entry);
    let mut worst = "installed";
    for folder in &folder_list {
        let own = locked_folder_files(entry, &folder_list, folder);
        match folder_state(ws, folder, &own, enabled) {
            "modified" => return "modified",
            "needs-repair" => worst = "needs-repair",
            _ => {}
        }
    }
    worst
}

fn to_installed(entry: &Value, available: i64, state: &str) -> Value {
    let version = entry["version"].as_i64().unwrap_or(1);
    let state = if state == "installed" && available > version {
        "update-available"
    } else {
        state
    };
    let id = entry["skillId"].as_str().unwrap_or("");
    let mut out = json!({
        "skillId": id,
        "slug": entry["slug"],
        "name": entry["name"],
        "installedVersion": version,
        "availableVersion": available,
        "state": state,
        "enabled": entry["enabled"].as_bool() != Some(false),
        "origin": if id.starts_with("local-skill-") { "local" } else { "marketplace" },
    });
    if let Some(d) = entry["description"]
        .as_str()
        .map(str::trim)
        .filter(|d| !d.is_empty() && d.len() <= DESCRIPTION_MAX)
    {
        out["description"] = json!(d);
    }
    out
}

fn available_version(entry: &Value) -> i64 {
    let id = entry["skillId"].as_str().unwrap_or("");
    let latest = if library::is_local_id(id) {
        library::latest_version(&library::root(), id)
            .and_then(|version| i64::try_from(version).ok())
    } else {
        crate::marketplace::skill(id).and_then(|skill| skill["version"].as_i64())
    };
    latest.unwrap_or_else(|| entry["version"].as_i64().unwrap_or(1))
}

pub fn list_installed(agent: &Agent) -> Result<Value, String> {
    let ws = Path::new(&agent.workspace);
    let lock = read_lock(ws)?;
    let mut out: Vec<Value> = lock["skills"]
        .as_object()
        .map(|m| {
            m.values()
                .map(|e| to_installed(e, available_version(e), entry_state(ws, e)))
                .collect()
        })
        .unwrap_or_default();
    let locked: Vec<String> = lock["skills"]
        .as_object()
        .map(|m| m.values().flat_map(entry_folders).collect())
        .unwrap_or_default();
    out.extend(folder_skills(agent, &locked));
    out.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    Ok(Value::Array(out))
}

fn template_slug(slug: &str) -> bool {
    let mut chars = slug.bytes();
    slug.len() <= 64
        && chars
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && chars.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn embedded_template_skill(
    workspace: &Path,
    folder: &Path,
    slug: &str,
    name: &str,
) -> Result<Value, String> {
    let fail = || format!("The template could not read the skill {name}.");
    let root = workspace.canonicalize().map_err(|_| fail())?;
    let file = folder.join("SKILL.md").canonicalize().map_err(|_| fail())?;
    if !file.starts_with(root)
        || !file.is_file()
        || !template_slug(slug)
        || name.trim().is_empty()
        || crate::js::len(name) > 80
    {
        return Err(fail());
    }
    let mut markdown = String::new();
    std::fs::File::open(file)
        .map_err(|_| fail())?
        .take(MAX_SKILL_FILE_BYTES + 1)
        .read_to_string(&mut markdown)
        .map_err(|_| fail())?;
    if crate::js::len(&markdown) > 65_536 || frontmatter_description(&markdown).is_none() {
        return Err(fail());
    }
    Ok(json!({ "kind": "embedded", "slug": slug, "name": name, "markdown": markdown }))
}

/// Enabled skill references and standalone SKILL.md files for the template preview.
pub(crate) fn template_skills(agent: &Agent) -> Result<Vec<Value>, String> {
    let workspace = Path::new(&agent.workspace);
    let lock = read_lock(workspace)?;
    let entries = lock["skills"].as_object().ok_or("Invalid agent skills.")?;
    let locked: Vec<String> = entries.values().flat_map(entry_folders).collect();
    let mut result = Vec::new();
    for entry in entries.values().filter(|entry| entry["enabled"] != false) {
        let slug = entry["slug"]
            .as_str()
            .filter(|slug| template_slug(slug))
            .ok_or("Invalid agent skill slug.")?;
        let name = entry["name"]
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .ok_or("Invalid agent skill name.")?;
        let id = entry["skillId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("Invalid agent skill ID.")?;
        if id.starts_with("local-skill-") || id.starts_with("github:") {
            let [folder, _] = target_dirs(workspace, slug);
            result.push(embedded_template_skill(workspace, &folder, slug, name)?);
            continue;
        }
        let unsafe_path = entry["files"].as_object().is_some_and(|files| {
            files.keys().any(|file| {
                file.contains(['\\', ':'])
                    || file.split('/').any(|part| matches!(part, "" | "." | ".."))
            })
        });
        if unsafe_path
            || entry_folders(entry)
                .iter()
                .any(|folder| !template_slug(folder))
            || entry_state(workspace, entry) != "installed"
        {
            return Err(format!(
                "The skill {name} needs repair before it can be shared."
            ));
        }
        let version = entry["version"]
            .as_u64()
            .filter(|version| *version > 0)
            .ok_or("Invalid agent skill version.")?;
        let version_id = entry["versionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .or_else(|| {
                let current = crate::marketplace::skill(id)?;
                if current["version"].as_u64() != Some(version) {
                    return None;
                }
                current["versionId"].as_str()
            })
            .ok_or_else(|| format!("The installed version of {name} is unavailable."))?;
        result.push(json!({
            "kind": "marketplace", "skillId": id, "versionId": version_id,
            "slug": slug, "name": name, "version": version,
        }));
    }
    for skill in folder_skills(agent, &locked) {
        if !skill["problem"].is_null() {
            continue;
        }
        let Some((slug, name, location)) = skill["slug"]
            .as_str()
            .zip(skill["name"].as_str())
            .zip(skill["location"].as_str())
            .map(|((slug, name), location)| (slug, name, location))
        else {
            continue;
        };
        if matches!(
            slug,
            "openbot-site-hosting" | "openbot-skill-creator" | "openbot-data"
        ) {
            continue;
        }
        result.push(embedded_template_skill(
            workspace,
            &workspace.join(location),
            slug,
            name,
        )?);
    }
    let mut slugs = std::collections::HashSet::new();
    if result
        .iter()
        .any(|skill| !slugs.insert(skill["slug"].as_str().unwrap_or_default()))
    {
        return Err("The agent has duplicate skill slugs.".into());
    }
    result.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(result)
}

/// Skills the user put in a skill folder by hand (OpenBot's listFolderSkills).
fn folder_skills(agent: &Agent, exclude: &[String]) -> Vec<Value> {
    let ws = Path::new(&agent.workspace);
    let reads = provider_folders(&agent.provider);
    let mut found: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for folder in ALL_WORKSPACE_FOLDERS {
        let Ok(entries) = std::fs::read_dir(ws.join(folder)) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.') && !n.contains(".openbot-") && !exclude.contains(n))
            .collect();
        names.sort();
        names.truncate(MAX_SKILLS_PER_FOLDER);
        for name in names {
            let dir = ws.join(folder).join(&name);
            if dir.join(".openbot-managed").exists() || !dir.join("SKILL.md").exists() {
                continue;
            }
            found.entry(name).or_default().push(folder);
        }
    }
    found
        .into_iter()
        .map(|(slug, folders)| {
            let readable = folders.iter().find(|f| reads.contains(f)).copied();
            let folder = readable.or(folders.first().copied()).unwrap_or(reads[0]);
            let mut skill = json!({
                "skillId": format!("workspace:{slug}"), "slug": slug, "name": slug,
                "installedVersion": 1, "availableVersion": 1, "state": "installed", "enabled": true,
                "origin": "workspace", "location": format!("{folder}/{slug}"),
            });
            let file = ws.join(folder).join(&slug).join("SKILL.md");
            match std::fs::metadata(&file).map(|m| m.len()) {
                Ok(n) if n > MAX_SKILL_FILE_BYTES => skill["problem"] = json!("O SKILL.md desta habilidade é grande demais."),
                _ => match std::fs::read_to_string(&file) {
                    Ok(text) => match frontmatter_description(&text) {
                        Some(d) => skill["description"] = json!(d),
                        None => skill["problem"] = json!("O SKILL.md desta habilidade não tem o cabeçalho com nome e descrição."),
                    },
                    Err(_) => skill["problem"] = json!("Não foi possível ler o SKILL.md desta habilidade."),
                },
            }
            if readable.is_none() && skill.get("problem").is_none() {
                skill["problem"] = json!(format!(
                    "Este provedor não lê habilidades em {folder}. Mova a pasta para {}.",
                    reads[0]
                ));
            }
            skill
        })
        .collect()
}

fn frontmatter_description(text: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rest = text.strip_prefix("---")?;
    let end = rest.find("\n---")?;
    rest[..end].lines().find_map(|line| {
        let v = line
            .trim()
            .strip_prefix("description:")?
            .trim()
            .trim_matches(['"', '\''])
            .trim();
        (!v.is_empty() && v.len() <= DESCRIPTION_MAX).then(|| v.to_string())
    })
}

fn write_folder(target: &Path, files: &Files) -> Result<(), String> {
    for (name, file) in files {
        if !crate::paths::portable_relative(name) {
            return Err("O pacote da habilidade tem um caminho inválido.".into());
        }
        let path = target.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&path, &file.bytes).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if file.executable { 0o700 } else { 0o600 };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

struct FolderChange {
    target: PathBuf,
    stage: Option<PathBuf>,
    backup: Option<PathBuf>,
    installed: bool,
    committed: bool,
}

impl FolderChange {
    fn prepare(target: PathBuf, files: Option<&Files>) -> Result<Self, String> {
        let mut change = Self {
            target,
            stage: None,
            backup: None,
            installed: false,
            committed: false,
        };
        if let Some(files) = files {
            let parent = change.target.parent().ok_or("Invalid skill folder.")?;
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            let stage = parent.join(format!(".skill-stage-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&stage).map_err(|e| e.to_string())?;
            change.stage = Some(stage);
            write_folder(change.stage.as_deref().unwrap(), files)?;
        }
        Ok(change)
    }

    fn apply(&mut self) -> Result<(), String> {
        if self.target.exists() {
            let backup = self
                .target
                .with_file_name(format!(".skill-backup-{}", uuid::Uuid::new_v4()));
            std::fs::rename(&self.target, &backup).map_err(|e| e.to_string())?;
            self.backup = Some(backup);
        }
        if let Some(stage) = &self.stage {
            std::fs::rename(stage, &self.target).map_err(|e| e.to_string())?;
            self.installed = true;
        }
        Ok(())
    }
}

impl Drop for FolderChange {
    fn drop(&mut self) {
        if !self.committed && self.installed {
            let _ = std::fs::remove_dir_all(&self.target);
        }
        if let Some(backup) = &self.backup {
            if self.committed {
                let _ = std::fs::remove_dir_all(backup);
            } else {
                let _ = std::fs::rename(backup, &self.target);
            }
        }
        if let Some(stage) = &self.stage {
            let _ = std::fs::remove_dir_all(stage);
        }
    }
}

fn hashes(files: &Files) -> Map<String, Value> {
    files
        .iter()
        .map(|(name, file)| (name.clone(), json!(sha256_hex(&file.bytes))))
        .collect()
}

fn matches_hashes(target: &Path, files: &Map<String, Value>) -> bool {
    !has_unexpected_files(target, files)
        && files.iter().all(|(name, hash)| {
            let path = target.join(name);
            local::check_paths(target, &path).is_ok()
                && std::fs::read(path)
                    .is_ok_and(|bytes| local::matches_file(name, bytes, hash.as_str()))
        })
}

fn known_skill_copy(
    ws: &Path,
    entry: &Value,
    versions: &[BTreeMap<String, Map<String, Value>>],
) -> bool {
    let enabled = entry["enabled"].as_bool() != Some(false);
    let folders = entry_folders(entry);
    for folder in &folders {
        let old_files = locked_folder_files(entry, &folders, folder);
        let targets = if enabled {
            target_dirs(ws, folder).to_vec()
        } else {
            vec![disabled_dir(ws, folder)]
        };
        for target in targets.into_iter().filter(|path| path.exists()) {
            if !matches_hashes(&target, &old_files)
                && !versions
                    .iter()
                    .filter_map(|version| version.get(folder))
                    .any(|files| matches_hashes(&target, files))
            {
                return false;
            }
        }
    }
    true
}

/// Installs or updates a skill from the Store catalog or the local library.
pub fn install(agent: &Agent, skill_id: &str, replace_modified: bool) -> Result<Value, String> {
    if skill_id.starts_with("local-skill-") {
        let root = library::root();
        let (detail, files) = library::load(&root, skill_id, None)?;
        return install_resolved(agent, &detail, &files, replace_modified, Some(&root));
    }
    let detail =
        crate::marketplace::skill(skill_id).ok_or("Esta habilidade não foi encontrada.")?;
    let mut files = Files::new();
    for (path, b64) in detail["bundle"].as_object().into_iter().flatten() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.as_str().unwrap_or(""))
            .map_err(|e| e.to_string())?;
        files.insert(
            path.clone(),
            BundleFile {
                bytes,
                executable: false,
            },
        );
    }
    install_resolved(agent, detail, &files, replace_modified, None)
}

pub(crate) fn install_catalog_archive(
    agent: &Agent,
    detail: &Value,
    bytes: &[u8],
) -> Result<(), String> {
    if detail["bundleSha256"] != sha256_hex(bytes) {
        return Err("The skill ZIP does not match the reviewed version.".into());
    }
    let files = local::unpack(bytes)?;
    if detail["slug"] != library::slugify(&local::document(&files)?.name) {
        return Err("The skill ZIP metadata does not match the catalog.".into());
    }
    install_resolved(agent, detail, &files, false, None).map(|_| ())
}

fn install_local_at(
    root: &Path,
    agent: &Agent,
    skill_id: &str,
    revision: u64,
) -> Result<Value, String> {
    let (detail, files) = library::load(root, skill_id, Some(revision))?;
    install_resolved(agent, &detail, &files, false, Some(root))
}

fn install_resolved(
    agent: &Agent,
    detail: &Value,
    files: &Files,
    replace_modified: bool,
    library_root: Option<&Path>,
) -> Result<Value, String> {
    let _write = INSTALL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let skill_id = detail["id"].as_str().ok_or("Invalid skill ID.")?;
    let ws = Path::new(&agent.workspace);
    let slug = detail["slug"].as_str().ok_or("Invalid skill folder.")?;
    let (children, folders) = split_folders(slug, files);
    local::check_paths(ws, &lock_path(ws))?;
    let mut lock = read_lock(ws)?;
    let existing = lock["skills"].get(skill_id).cloned();
    let previous = existing.as_ref().map(entry_folders).unwrap_or_default();
    for folder in folders.keys().chain(previous.iter()) {
        if !crate::paths::portable_relative(folder)
            || folder.contains('/')
            || local::reserved(folder)
        {
            return Err("Invalid or reserved skill folder.".into());
        }
        for path in target_dirs(ws, folder)
            .into_iter()
            .chain([disabled_dir(ws, folder)])
        {
            local::check_paths(ws, &path)?;
            if path.exists() && !path.is_dir() {
                return Err("A skill folder is occupied by an existing file.".into());
            }
        }
    }
    let taken = lock["skills"]
        .as_object()
        .into_iter()
        .flatten()
        .any(|(id, entry)| {
            id != skill_id
                && entry_folders(entry)
                    .iter()
                    .any(|folder| folders.contains_key(folder))
        });
    if taken {
        return Err("Outra habilidade instalada já usa a pasta desta habilidade.".into());
    }
    if existing.is_none()
        && lock["skills"]
            .as_object()
            .is_some_and(|map| map.len() >= MAX_AGENT_SKILLS)
    {
        return Err(format!(
            "Um agente pode ter até {MAX_AGENT_SKILLS} habilidades."
        ));
    }
    if let Some(entry) = &existing {
        if entry_state(ws, entry) == "modified" && !replace_modified {
            let version_hashes = |folders: &BTreeMap<String, Files>| {
                folders
                    .iter()
                    .map(|(name, files)| (name.clone(), hashes(files)))
                    .collect()
            };
            let mut known = vec![version_hashes(&folders)];
            if let Some(root) = library_root {
                let current_revision = detail["version"].as_u64();
                for version in library::revisions(&root.join(skill_id)) {
                    if Some(version) != current_revision
                        && let Ok((_, files)) = library::load(root, skill_id, Some(version))
                    {
                        known.push(version_hashes(&split_folders(slug, &files).1));
                    }
                }
            }
            if !known_skill_copy(ws, entry, &known) {
                return Err("Esta habilidade foi alterada no agente. Confirme para substituir as alterações.".into());
            }
        }
    }
    for (folder, files) in &folders {
        if previous.contains(folder) {
            continue;
        }
        if disabled_dir(ws, folder).exists()
            || target_dirs(ws, folder)
                .iter()
                .any(|target| target.exists() && !matches_hashes(target, &hashes(files)))
        {
            return Err(format!(
                "O agente já tem uma habilidade pr?pria chamada {folder}."
            ));
        }
    }
    let stay_disabled = existing
        .as_ref()
        .is_some_and(|entry| entry["enabled"].as_bool() == Some(false));
    let targets = |folder: &str| {
        if stay_disabled {
            vec![disabled_dir(ws, folder)]
        } else {
            target_dirs(ws, folder).to_vec()
        }
    };
    let mut pending = Vec::new();
    for (folder, files) in &folders {
        for target in targets(folder) {
            pending.push(FolderChange::prepare(target, Some(files))?);
        }
    }
    for folder in previous
        .iter()
        .filter(|folder| !folders.contains_key(*folder))
    {
        for target in targets(folder) {
            pending.push(FolderChange::prepare(target, None)?);
        }
    }
    let mut entry = json!({
        "skillId": skill_id,
        "versionId": detail["versionId"],
        "slug": slug,
        "name": detail["name"],
        "version": detail["version"],
        "bundleSha256": detail["bundleSha256"],
        "receiptId": existing.as_ref().and_then(|entry| entry["receiptId"].as_str().map(str::to_string)).unwrap_or_else(uuid4),
        "files": hashes(files),
        "description": detail["description"],
    });
    if stay_disabled {
        entry["enabled"] = json!(false);
    }
    if !children.is_empty() {
        entry["folders"] = json!(children);
    }
    lock["skills"][skill_id] = entry.clone();
    for change in &mut pending {
        change.apply()?;
    }
    write_lock(ws, &lock)?;
    for change in &mut pending {
        change.committed = true;
    }
    Ok(to_installed(
        &entry,
        detail["version"].as_i64().unwrap_or(1),
        "installed",
    ))
}

fn remove_folder(ws: &Path, folder: &str, enabled: bool) {
    if enabled {
        for t in target_dirs(ws, folder) {
            let _ = std::fs::remove_dir_all(t);
        }
    }
    let _ = std::fs::remove_dir_all(disabled_dir(ws, folder));
}

pub fn uninstall(agent: &Agent, skill_id: &str, remove_modified: bool) -> Result<Value, String> {
    let _write = INSTALL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let ws = Path::new(&agent.workspace);
    let mut lock = read_lock(ws)?;
    let Some(entry) = lock["skills"].get(skill_id).cloned() else {
        return Ok(Value::Null);
    };
    if entry_state(ws, &entry) == "modified" && !remove_modified {
        return Err(
            "Esta habilidade foi alterada no agente. Confirme para remover as alterações.".into(),
        );
    }
    for folder in entry_folders(&entry) {
        remove_folder(ws, &folder, entry["enabled"].as_bool() != Some(false));
    }
    lock["skills"].as_object_mut().map(|m| m.remove(skill_id));
    write_lock(ws, &lock)?;
    Ok(Value::Null)
}

pub fn set_enabled(agent: &Agent, skill_id: &str, enabled: bool) -> Result<Value, String> {
    let _write = INSTALL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let ws = Path::new(&agent.workspace);
    let mut lock = read_lock(ws)?;
    let entry = lock["skills"]
        .get(skill_id)
        .cloned()
        .ok_or("Esta habilidade não foi encontrada.")?;
    let currently = entry["enabled"].as_bool() != Some(false);
    let state = entry_state(ws, &entry);
    if currently == enabled {
        return Ok(to_installed(
            &entry,
            entry["version"].as_i64().unwrap_or(1),
            state,
        ));
    }
    if !enabled {
        match state {
            "modified" => {
                return Err("Não dá para desativar uma habilidade alterada no agente.".into());
            }
            "needs-repair" => {
                return Err("Esta habilidade precisa ser reparada antes de ser desativada.".into());
            }
            _ => {}
        }
    }
    for folder in entry_folders(&entry) {
        let disabled = disabled_dir(ws, &folder);
        let [a, c] = target_dirs(ws, &folder);
        if enabled {
            if !disabled.exists() {
                return Err("Esta habilidade precisa ser reparada antes de ser ativada.".into());
            }
            if a.exists() || c.exists() {
                return Err("A pasta do provedor já tem uma habilidade com este nome.".into());
            }
            copy_dir(&disabled, &a)?;
            copy_dir(&disabled, &c)?;
            let _ = std::fs::remove_dir_all(&disabled);
        } else {
            copy_dir(&a, &disabled)?;
            let _ = std::fs::remove_dir_all(&a);
            let _ = std::fs::remove_dir_all(&c);
        }
    }
    let mut entry = entry;
    if enabled {
        entry.as_object_mut().map(|m| m.remove("enabled"));
    } else {
        entry["enabled"] = json!(false);
    }
    lock["skills"][skill_id] = entry.clone();
    write_lock(ws, &lock)?;
    Ok(to_installed(
        &entry,
        entry["version"].as_i64().unwrap_or(1),
        entry_state(ws, &entry),
    ))
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for e in std::fs::read_dir(from)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if src.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn choose_package(backend: &crate::ipc::Backend) -> Result<Value, String> {
    use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult};

    let pt = crate::tray::portuguese_in(&backend.store);
    let parent = backend
        .app
        .get()
        .and_then(|app| app.get_webview_window("main"));
    let (title, folder, zip, cancel) = if pt {
        (
            "Escolha uma pasta de habilidade ou um ZIP",
            "Pasta",
            "Arquivo ZIP",
            "Cancelar",
        )
    } else {
        (
            "Choose a skill folder or ZIP",
            "Folder",
            "ZIP file",
            "Cancel",
        )
    };
    let mut format =
        MessageDialog::new()
            .set_title(title)
            .set_buttons(MessageButtons::YesNoCancelCustom(
                folder.into(),
                zip.into(),
                cancel.into(),
            ));
    if let Some(window) = &parent {
        format = format.set_parent(window);
    }
    backend.skill_package_drafts.choose(|| {
        let choice = format.show();
        let mut picker = FileDialog::new();
        if let Some(window) = &parent {
            picker = picker.set_parent(window);
        }
        match choice {
            MessageDialogResult::Custom(label) if label == folder => picker.pick_folder(),
            MessageDialogResult::Custom(label) if label == zip => picker
                .add_filter(
                    if pt {
                        "Pacotes de habilidades"
                    } else {
                        "Skill packages"
                    },
                    &["zip"],
                )
                .pick_file(),
            _ => None,
        }
    })
}

pub fn handle(b: &crate::ipc::Backend, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    let agent_of = |id: Option<&str>| {
        b.store
            .agent(id.unwrap_or(""))
            .ok_or_else(|| "Agente não encontrado.".to_string())
    };
    Some(match channel {
        // agent:admin:*-skill(s) run the same SkillsService calls as skills:* (agent-admin-handlers.ts).
        "skills:list-installed" | "agent:admin:list-skills" => {
            agent_of(p.as_str().or(p["agentId"].as_str())).and_then(|a| list_installed(&a))
        }
        "skills:install" | "agent:admin:install-skill" => {
            agent_of(p["agentId"].as_str()).and_then(|a| {
                install(
                    &a,
                    p["skillId"].as_str().unwrap_or(""),
                    p["replaceModified"].as_bool() == Some(true),
                )
            })
        }
        "skills:uninstall" | "agent:admin:uninstall-skill" => agent_of(p["agentId"].as_str())
            .and_then(|a| {
                uninstall(
                    &a,
                    p["skillId"].as_str().unwrap_or(""),
                    p["removeModified"].as_bool() == Some(true),
                )
            }),
        "skills:set-enabled" | "agent:admin:set-skill-enabled" => agent_of(p["agentId"].as_str())
            .and_then(|a| {
                set_enabled(
                    &a,
                    p["skillId"].as_str().unwrap_or(""),
                    p["enabled"].as_bool() == Some(true),
                )
            }),
        // coverage-partial: skills:choose-package — prévia local de pasta e ZIP; publicação no catálogo pendente
        "skills:choose-package" => choose_package(b),
        // coverage-partial: skills:submit — validação local do pacote e dos dados da revisão; envio autenticado pendente
        "skills:submit" => b.skill_package_drafts.submit(p),
        "skills:local-create" | "skills:local-revise" | "skills:local-install" => {
            local::request(b, channel, p)
        }
        "skills:local-list" => Ok(Value::Array(library::list())),
        "skills:local-get" => library::get(
            p["skillId"].as_str().or(p.as_str()).unwrap_or(""),
            p["revision"].as_u64(),
        ),
        // Library skills with the agents that have them (OpenBot's listLibrary).
        "agent:admin:list-library-skills" => {
            let mut holders: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for agent in b.store.agents() {
                if let Ok(lock) = read_lock(Path::new(&agent.workspace)) {
                    for id in lock["skills"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(k, _)| k)
                    {
                        if id.starts_with("local-skill-") {
                            holders
                                .entry(id.clone())
                                .or_default()
                                .push(agent.id.clone());
                        }
                    }
                }
            }
            Ok(Value::Array(
                library::list()
                    .iter()
                    .map(|s| {
                        let id = s["id"].as_str().unwrap_or("");
                        json!({ "id": id, "name": s["name"], "description": s["description"], "agentIds": holders.get(id).cloned().unwrap_or_default() })
                    })
                    .collect(),
            ))
        }
        "agent:admin:delete-library-skills" => (|| {
            let ids: Vec<String> = p["skillIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            for id in &ids {
                for agent in b.store.agents() {
                    if read_lock(Path::new(&agent.workspace))
                        .is_ok_and(|l| l["skills"].get(id).is_some())
                    {
                        uninstall(&agent, id, true)?;
                    }
                }
                library::delete(id)?;
            }
            Ok(Value::Null)
        })(),
        _ => return None,
    })
}

fn uuid4() -> String {
    let mut b = [0u8; 16];
    for (i, chunk) in sha2::Sha256::digest(format!(
        "{}{}",
        crate::store::new_id(),
        crate::store::now_ms()
    ))
    .iter()
    .take(16)
    .enumerate()
    {
        b[i] = *chunk;
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(ws: &Path) -> Agent {
        Agent {
            workspace: ws.to_string_lossy().into_owned(),
            provider: "claude".into(),
            ..Agent::default()
        }
    }

    #[test]
    fn install_disable_enable_uninstall() {
        let dir =
            std::env::temp_dir().join(format!("openrust-skill-test-{}", crate::store::new_id()));
        let a = agent(&dir);
        let id = crate::marketplace::catalog()
            .skills
            .iter()
            .find(|s| s["slug"] == "decision-quality-check")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let installed = install(&a, &id, false).unwrap();
        assert_eq!(installed["state"], "installed");
        assert!(
            dir.join(".claude/skills/decision-quality-check/SKILL.md")
                .exists()
        );
        assert!(
            dir.join(".agents/skills/decision-quality-check/SKILL.md")
                .exists()
        );
        assert_eq!(list_installed(&a).unwrap()[0]["state"], "installed");
        // A local edit makes it "modified".
        std::fs::write(
            dir.join(".claude/skills/decision-quality-check/SKILL.md"),
            "changed",
        )
        .unwrap();
        assert_eq!(list_installed(&a).unwrap()[0]["state"], "modified");
        install(&a, &id, true).unwrap();
        let off = set_enabled(&a, &id, false).unwrap();
        assert_eq!(off["enabled"], false);
        assert!(!dir.join(".claude/skills/decision-quality-check").exists());
        set_enabled(&a, &id, true).unwrap();
        assert_eq!(list_installed(&a).unwrap()[0]["state"], "installed");
        uninstall(&a, &id, false).unwrap();
        assert_eq!(list_installed(&a).unwrap(), json!([]));
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// OpenBot's local skill library (src/main/local-skill-library.ts): skills an
/// agent wrote, kept as `local-skills/local-skill-<uuid>/<revision>/bundle.zip`.
pub mod library {
    use super::local::{self, Files};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use std::io::Read;
    use std::path::{Path, PathBuf};

    pub fn root() -> PathBuf {
        crate::paths::root().join(".openrust").join("local-skills")
    }

    pub(super) fn is_local_id(id: &str) -> bool {
        id.strip_prefix("local-skill-").is_some_and(|rest| {
            rest.len() == 36
                && rest.bytes().all(|byte| {
                    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) || byte == b'-'
                })
        })
    }

    pub(super) fn revisions(folder: &Path) -> Vec<u64> {
        std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| {
                let name = entry.file_name();
                let text = name.to_str()?;
                let number = text.parse::<u64>().ok()?;
                (number >= 1 && number.to_string() == text).then_some(number)
            })
            .collect()
    }

    pub(super) fn latest_version(root: &Path, id: &str) -> Option<u64> {
        if !is_local_id(id) {
            return None;
        }
        let folder = root.join(id);
        local::check_paths(root, &folder).ok()?;
        revisions(&folder).into_iter().max()
    }

    pub fn get(id: &str, requested: Option<u64>) -> Result<Value, String> {
        get_at(&root(), id, requested)
    }

    pub(super) fn get_at(root: &Path, id: &str, requested: Option<u64>) -> Result<Value, String> {
        load(root, id, requested).map(|(detail, _)| detail)
    }

    pub(super) fn load(
        root: &Path,
        id: &str,
        requested: Option<u64>,
    ) -> Result<(Value, Files), String> {
        if !is_local_id(id) {
            return Err("Esta habilidade local não foi encontrada.".into());
        }
        let folder = root.join(id);
        local::check_paths(root, &folder)?;
        if !folder.is_dir() {
            return Err("Esta habilidade local não foi encontrada.".into());
        }
        let revs = revisions(&folder);
        let latest = revs
            .iter()
            .max()
            .copied()
            .ok_or("Esta habilidade local não tem revisões.")?;
        let revision = match requested {
            None => latest,
            Some(r) if revs.contains(&r) => r,
            Some(r) => {
                return Err(format!(
                    "A revisão {r} não existe. A mais recente é {latest}."
                ));
            }
        };
        let folder = folder.join(revision.to_string());
        let archive = folder.join("bundle.zip");
        local::check_paths(root, &archive)?;
        let mut bytes = Vec::new();
        const MAX_READ: u64 = 10 * 1024 * 1024 + 1;
        std::fs::File::open(archive)
            .and_then(|file| file.take(MAX_READ).read_to_end(&mut bytes))
            .map_err(|e| e.to_string())?;
        let files = local::unpack(&bytes)?;
        let document = local::document(&files)?;
        let icon_url = files
            .get("assets/icon.png")
            .map(|file| &file.bytes)
            .filter(|bytes| bytes.len() <= 512 * 1024 && bytes.starts_with(b"\x89PNG\r\n\x1a\n"))
            .map(|bytes| {
                use base64::Engine;
                format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                )
            });
        let updated = std::fs::metadata(&folder)
            .and_then(|m| m.modified())
            .ok()
            .map(|time| {
                let ms = time
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_millis() as i64);
                crate::ob::iso(ms)
            });
        let mut detail = json!({
            "id": id, "slug": slugify(&document.name), "name": document.name, "description": document.description,
            "files": files.keys().collect::<Vec<_>>(), "version": revision, "versionId": revision.to_string(),
            "category": "other", "creatorName": "Local", "installs": 0, "featured": false,
            "iconUrl": icon_url, "updatedAt": updated, "bundleSha256": format!("{:x}", Sha256::digest(&bytes)),
            "instructions": document.instructions,
        });
        if let Some(example) = document.example {
            detail["examplePrompt"] = json!(example);
        }
        Ok((detail, files))
    }

    pub(crate) fn slugify(name: &str) -> String {
        let slug = catalog_slug(name);
        if slug.is_empty() {
            return format!(
                "skill-{:.12}",
                format!("{:x}", Sha256::digest(name.trim().as_bytes()))
            );
        }
        slug
    }

    pub(super) fn catalog_slug(name: &str) -> String {
        let lower = name.to_lowercase();
        let normalized =
            icu_normalizer::DecomposingNormalizerBorrowed::new_nfkd().normalize(&lower);
        let mut out = String::new();
        let mut dash = false;
        for ch in normalized.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch);
                dash = false;
            } else if !dash && !out.is_empty() {
                out.push('-');
                dash = true;
            }
        }
        out.truncate(out.trim_end_matches('-').len().min(64));
        out
    }

    pub fn list() -> Vec<Value> {
        list_at(&root())
    }

    pub(super) fn list_at(root: &Path) -> Vec<Value> {
        let mut out: Vec<Value> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .filter(|id| is_local_id(id))
            .filter_map(|id| get_at(root, &id, None).ok())
            .filter(|detail| !detail["slug"].as_str().is_some_and(local::reserved))
            .collect();
        out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        out
    }

    pub fn delete(id: &str) -> Result<(), String> {
        if !is_local_id(id) {
            return Err("Esta habilidade local não foi encontrada.".into());
        }
        let _write = local::LIBRARY_WRITES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = root();
        let dir = root.join(id);
        local::check_paths(&root, &dir)?;
        if dir.exists() {
            std::fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
