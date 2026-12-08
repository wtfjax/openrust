//! Skills installed in an agent's workspace, as OpenBot keeps them
//! (src/main/skill-marketplace-service.ts and skill-folder-discovery.ts):
//! each skill is copied to `.agents/skills/<slug>` and `.claude/skills/<slug>`,
//! `.openbot/skills-lock.json` records the installed files and their hashes, and
//! a disabled skill moves to `.openbot/skills-disabled/<slug>`.

use crate::store::Agent;
use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

const MANAGED_FOLDERS: [&str; 2] = [".agents/skills", ".claude/skills"];
/// OpenBot's INPUT_LIMITS.agentSkills.
const MAX_AGENT_SKILLS: usize = 100;
const MAX_SKILLS_PER_FOLDER: usize = 200;
const MAX_SKILL_FILE_BYTES: u64 = 256 * 1024;
const DESCRIPTION_MAX: usize = 1024;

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
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        format!(
            "{}\n",
            serde_json::to_string_pretty(lock).unwrap_or_default()
        ),
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

fn entry_folders(entry: &Value) -> Vec<String> {
    let mut out = vec![entry["slug"].as_str().unwrap_or("").to_string()];
    if let Some(list) = entry["folders"].as_array() {
        out.extend(list.iter().filter_map(|f| f.as_str().map(str::to_string)));
    }
    out
}

/// Files of one skill bundle split into its folders (a pack installs its
/// `skills/<slug>-<child>/` entries as folders of their own).
fn split_folders(
    slug: &str,
    files: &BTreeMap<String, Vec<u8>>,
) -> (Vec<String>, BTreeMap<String, BTreeMap<String, Vec<u8>>>) {
    let children: Vec<String> = files
        .keys()
        .filter_map(|p| {
            let rest = p.strip_prefix("skills/")?.strip_suffix("/SKILL.md")?;
            (!rest.contains('/') && rest.starts_with(&format!("{slug}-"))).then(|| rest.to_string())
        })
        .collect();
    let mut folders: BTreeMap<String, BTreeMap<String, Vec<u8>>> = BTreeMap::new();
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
                if p.is_dir() {
                    walk(&p, base, out);
                } else if let Ok(rel) = p.strip_prefix(base) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    let mut found = Vec::new();
    walk(root, root, &mut found);
    found
        .iter()
        .any(|f| !files.contains_key(f) && !f.contains("__pycache__") && !f.ends_with(".pyc"))
}

fn entry_state(ws: &Path, entry: &Value) -> &'static str {
    let enabled = entry["enabled"].as_bool() != Some(false);
    let files = entry["files"].as_object().cloned().unwrap_or_default();
    let slug = entry["slug"].as_str().unwrap_or("");
    let folder_list = entry_folders(entry);
    let mut worst = "installed";
    for folder in &folder_list {
        // A pack's lock lists every file by its path in the bundle.
        let own: Map<String, Value> = if folder == slug {
            files
                .iter()
                .filter(|(k, _)| {
                    !folder_list
                        .iter()
                        .skip(1)
                        .any(|c| k.starts_with(&format!("skills/{c}/")))
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        } else {
            files
                .iter()
                .filter_map(|(k, v)| {
                    k.strip_prefix(&format!("skills/{folder}/"))
                        .map(|r| (r.to_string(), v.clone()))
                })
                .collect()
        };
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
    crate::marketplace::skill(id)
        .and_then(|s| s["version"].as_i64())
        .unwrap_or_else(|| entry["version"].as_i64().unwrap_or(1))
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

fn write_folder(target: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(target);
    for (name, bytes) in files {
        if name.split('/').any(|part| part == ".." || part.is_empty()) {
            return Err("O pacote da habilidade tem um caminho inválido.".into());
        }
        let path = target.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A skill's details and bundle files: from the Store catalog, or from the local library.
fn resolve(skill_id: &str) -> Result<(Value, BTreeMap<String, Vec<u8>>), String> {
    let mut files = BTreeMap::new();
    if skill_id.starts_with("local-skill-") {
        let detail = library::get(skill_id, None)?;
        let rev = detail["version"].as_u64().unwrap_or(1);
        let bytes = std::fs::read(
            library::root()
                .join(skill_id)
                .join(rev.to_string())
                .join("bundle.zip"),
        )
        .map_err(|e| e.to_string())?;
        files.extend(library::bundle_files(&bytes)?);
        return Ok((detail, files));
    }
    let detail =
        crate::marketplace::skill(skill_id).ok_or("Esta habilidade não foi encontrada.")?;
    for (path, b64) in detail["bundle"].as_object().into_iter().flatten() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.as_str().unwrap_or(""))
            .map_err(|e| e.to_string())?;
        files.insert(path.clone(), bytes);
    }
    Ok((detail.clone(), files))
}

/// Installs (or updates) a Store skill from the catalog into the agent's workspace.
pub fn install(agent: &Agent, skill_id: &str, replace_modified: bool) -> Result<Value, String> {
    let (detail, files) = resolve(skill_id)?;
    let detail = &detail;
    let ws = Path::new(&agent.workspace);
    let slug = detail["slug"].as_str().unwrap_or("").to_string();
    let (children, folders) = split_folders(&slug, &files);
    let mut lock = read_lock(ws)?;
    let existing = lock["skills"].get(skill_id).cloned();
    let taken = lock["skills"]
        .as_object()
        .into_iter()
        .flatten()
        .any(|(id, e)| id != skill_id && entry_folders(e).iter().any(|f| folders.contains_key(f)));
    if taken {
        return Err("Outra habilidade instalada já usa a pasta desta habilidade.".into());
    }
    if existing.is_none() && lock["skills"].as_object().map_or(0, |m| m.len()) >= MAX_AGENT_SKILLS {
        return Err(format!(
            "Um agente pode ter até {MAX_AGENT_SKILLS} habilidades."
        ));
    }
    if let Some(e) = &existing {
        if entry_state(ws, e) == "modified" && !replace_modified {
            return Err(
                "Esta habilidade foi alterada no agente. Confirme para substituir as alterações."
                    .into(),
            );
        }
    }
    let owned: Vec<String> = lock["skills"]
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(_, e)| entry_folders(e))
        .collect();
    for folder in folders.keys() {
        if owned.contains(folder) {
            continue;
        }
        if disabled_dir(ws, folder).exists() || target_dirs(ws, folder).iter().any(|t| t.exists()) {
            return Err(format!(
                "O agente já tem uma habilidade própria chamada {folder}."
            ));
        }
    }
    let stay_disabled = existing
        .as_ref()
        .is_some_and(|e| e["enabled"].as_bool() == Some(false));
    for (folder, folder_files) in &folders {
        let targets: Vec<PathBuf> = if stay_disabled {
            vec![disabled_dir(ws, folder)]
        } else {
            target_dirs(ws, folder).to_vec()
        };
        for target in targets {
            write_folder(&target, folder_files)?;
        }
    }
    if let Some(e) = &existing {
        for folder in entry_folders(e) {
            if !folders.contains_key(&folder) {
                remove_folder(ws, &folder, !stay_disabled);
            }
        }
    }
    let mut entry = json!({
        "skillId": skill_id,
        "versionId": detail["versionId"],
        "slug": slug,
        "name": detail["name"],
        "version": detail["version"],
        "bundleSha256": detail["bundleSha256"],
        "receiptId": existing.as_ref().and_then(|e| e["receiptId"].as_str().map(str::to_string)).unwrap_or_else(uuid4),
        "files": files.iter().map(|(k, v)| (k.clone(), json!(sha256_hex(v)))).collect::<Map<_, _>>(),
        "description": detail["description"],
    });
    if stay_disabled {
        entry["enabled"] = json!(false);
    }
    if !children.is_empty() {
        entry["folders"] = json!(children);
    }
    lock["skills"][skill_id] = entry.clone();
    write_lock(ws, &lock)?;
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
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use std::io::Read;
    use std::path::PathBuf;

    pub fn root() -> PathBuf {
        crate::paths::root().join(".openrust").join("local-skills")
    }

    fn is_local_id(id: &str) -> bool {
        id.strip_prefix("local-skill-").is_some_and(|rest| {
            rest.len() == 36 && rest.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        })
    }

    fn revisions(id: &str) -> Vec<u64> {
        std::fs::read_dir(root().join(id))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| {
                e.file_name()
                    .to_str()
                    .and_then(|n| n.parse::<u64>().ok())
                    .filter(|n| *n >= 1)
            })
            .collect()
    }

    pub fn bundle_files(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
        let mut archive =
            zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for i in 0..archive.len() {
            let mut f = archive.by_index(i).map_err(|e| e.to_string())?;
            if f.is_dir() {
                continue;
            }
            let mut data = Vec::new();
            f.read_to_end(&mut data).map_err(|e| e.to_string())?;
            out.push((f.name().replace('\\', "/"), data));
        }
        Ok(out)
    }

    /// One revision as a Store skill (MarketplaceSkillDetail), like OpenBot's LocalSkillLibrary.get.
    pub fn get(id: &str, requested: Option<u64>) -> Result<Value, String> {
        if !is_local_id(id) {
            return Err("Esta habilidade local não foi encontrada.".into());
        }
        let revs = revisions(id);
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
        let dir = root().join(id).join(revision.to_string());
        let bytes = std::fs::read(dir.join("bundle.zip")).map_err(|e| e.to_string())?;
        let files = bundle_files(&bytes)?;
        let text = files
            .iter()
            .find(|(n, _)| n == "SKILL.md")
            .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
            .ok_or("O pacote não tem SKILL.md.")?;
        let (meta, body) = split_frontmatter(&text);
        let field = |k: &str| {
            meta.lines().find_map(|l| {
                l.trim()
                    .strip_prefix(&format!("{k}:"))
                    .map(|v| v.trim().trim_matches(['"', '\'']).to_string())
            })
        };
        let name = field("name")
            .filter(|n| !n.is_empty())
            .ok_or("O SKILL.md não tem nome.")?;
        let icon = files
            .iter()
            .find(|(n, _)| n == "assets/icon.png")
            .map(|(_, b)| b);
        let icon_url = icon
            .filter(|b| {
                b.len() <= 512 * 1024
                    && b.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
            })
            .map(|b| {
                use base64::Engine;
                format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(b)
                )
            });
        let updated = std::fs::metadata(&dir)
            .and_then(|m| m.modified())
            .ok()
            .map(|t| {
                let ms = t
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                crate::ob::iso(ms)
            });
        let mut names: Vec<String> = files.iter().map(|(n, _)| n.clone()).collect();
        names.sort();
        let mut detail = json!({
            "id": id, "slug": slugify(&name), "name": name, "description": field("description").unwrap_or_default(),
            "files": names, "version": revision, "versionId": revision.to_string(), "category": "other",
            "creatorName": "Local", "installs": 0, "featured": false, "iconUrl": icon_url, "updatedAt": updated,
            "bundleSha256": Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "instructions": body.trim(),
        });
        if let Some(ex) = field("example-prompt").filter(|e| !e.is_empty() && e.len() <= 1000) {
            detail["examplePrompt"] = json!(ex);
        }
        Ok(detail)
    }

    fn split_frontmatter(text: &str) -> (String, String) {
        if let Some(rest) = text.strip_prefix("---") {
            if let Some(end) = rest.find("\n---") {
                let after = &rest[end + 4..];
                return (
                    rest[..end].to_string(),
                    after.trim_start_matches(['\r', '\n']).to_string(),
                );
            }
        }
        (String::new(), text.to_string())
    }

    pub fn slugify(name: &str) -> String {
        let mut out = String::new();
        let mut dash = false;
        for c in name.to_lowercase().chars() {
            if c.is_ascii_alphanumeric() {
                out.push(c);
                dash = false;
            } else if !dash && !out.is_empty() {
                out.push('-');
                dash = true;
            }
        }
        out.trim_end_matches('-').to_string()
    }

    pub fn list() -> Vec<Value> {
        let _ = std::fs::create_dir_all(root());
        let mut out: Vec<Value> = std::fs::read_dir(root())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| is_local_id(n) && !revisions(n).is_empty())
            .filter_map(|id| get(&id, None).ok())
            .collect();
        out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        out
    }

    pub fn delete(id: &str) -> Result<(), String> {
        if !is_local_id(id) {
            return Err("Esta habilidade local não foi encontrada.".into());
        }
        let dir = root().join(id);
        if dir.exists() {
            std::fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
