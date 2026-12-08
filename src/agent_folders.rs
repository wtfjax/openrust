//! An agent's extra folders and the folders it must not change (`agent:folders:*`): a port of
//! OpenBot's agent-folders.ts, agent-folder-handlers.ts and the checks in ipc-agent-folders.ts.
//! The folders are saved on the agent as `additionalFolders` and `excludedFolders`.

use crate::ipc::Backend;
use crate::store::Agent;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// AGENT_FOLDER_LIMIT.
const LIMIT: usize = 32;
/// INPUT_LIMITS.path.
const PATH_LIMIT: usize = 4096;
const INVALID: &str = "Invalid agent folder input.";

/// One change at a time (oneAtATimePerKey; one lock is enough for a desktop app).
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn meta(a: &Agent) -> Map<String, Value> {
    serde_json::from_str::<Value>(&a.meta)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn paths_of(a: &Agent, key: &str) -> Vec<String> {
    meta(a)
        .get(key)
        .and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub fn additional(a: &Agent) -> Vec<String> {
    paths_of(a, "additionalFolders")
}

fn excluded(a: &Agent) -> Vec<String> {
    paths_of(a, "excludedFolders")
}

pub(crate) fn is_directory(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_dir())
}

/// A canonical path in the form Node prints it (no `\\?\` prefix).
fn plain(path: PathBuf) -> String {
    let s = path.to_string_lossy().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    }
}

/// realFolder: the real path, else the resolved one.
pub(crate) fn real_folder(path: &str) -> String {
    match std::fs::canonicalize(path) {
        Ok(p) => plain(p),
        Err(_) => std::path::absolute(path)
            .map(plain)
            .unwrap_or_else(|_| path.to_string()),
    }
}

fn separator_at(path: &str, index: usize) -> bool {
    matches!(path.as_bytes().get(index), Some(b'/' | b'\\'))
}

/// folderInside.
pub(crate) fn inside(root: &str, path: &str) -> bool {
    if path == root {
        return true;
    }
    let trimmed = if !root.is_empty() && separator_at(root, root.len() - 1) {
        &root[..root.len() - 1]
    } else {
        root
    };
    path.starts_with(trimmed) && separator_at(path, trimmed.len())
}

fn list(a: &Agent) -> Value {
    let folders: Vec<Value> = additional(a)
        .iter()
        .map(|p| json!({ "path": p, "found": is_directory(p) }))
        .collect();
    json!({
        "workspace": real_folder(&a.workspace),
        "shared": real_folder(&crate::paths::shared().to_string_lossy()),
        "folders": folders,
        "excluded": excluded(a),
    })
}

fn save(b: &Backend, a: &Agent, key: &str, paths: Vec<String>) -> Result<Value, String> {
    let mut a = a.clone();
    let mut m = meta(&a);
    m.insert(key.into(), json!(paths));
    a.meta = Value::Object(m).to_string();
    b.store.update_agent(&a).map_err(|e| e.to_string())?;
    b.ob.event(json!({ "type": "agents-changed", "agents": b.ob.agents() }));
    Ok(list(&a))
}

fn require_agent(b: &Backend, id: &str) -> Result<Agent, String> {
    b.store
        .agent(id)
        .ok_or_else(|| "Unknown agent.".to_string())
}

/// isProtectedFolder: a drive root, OpenRust's own folders, or a folder that holds them.
pub(crate) fn is_protected(path: &str, roots: &[String]) -> bool {
    let openrust = real_folder(&crate::paths::root().to_string_lossy());
    let user_data = real_folder(&crate::paths::root().join(".openrust").to_string_lossy());
    let drive_root = Path::new(path).parent().is_none();
    drive_root
        || inside(&user_data, path)
        || inside(&openrust, path)
        || [openrust.clone(), user_data.clone()]
            .iter()
            .chain(roots)
            .any(|root| inside(path, root))
}

/// checkAdd.
fn check_add(a: &Agent, picked: &str, others: &[String]) -> Value {
    if !is_directory(picked) {
        return json!({ "outcome": "refused", "path": picked, "refusal": "missing" });
    }
    let path = real_folder(picked);
    let workspace = real_folder(&a.workspace);
    let shared = real_folder(&crate::paths::shared().to_string_lossy());
    let coverage = if others.contains(&path) {
        Some(("already-added", path.clone()))
    } else if inside(&workspace, &path) {
        Some(("in-workspace", workspace.clone()))
    } else if inside(&shared, &path) {
        Some(("in-shared", shared.clone()))
    } else {
        others
            .iter()
            .find(|f| inside(f, &path))
            .map(|f| ("in-folder", f.clone()))
    };
    if let Some((reason, folder)) = coverage {
        return json!({ "outcome": "covered", "path": path, "coverage": { "reason": reason, "folder": folder } });
    }
    if is_protected(&path, &[workspace, shared]) {
        return json!({ "outcome": "refused", "path": path, "refusal": "protected" });
    }
    if others.iter().filter(|f| !inside(&path, f)).count() >= LIMIT {
        return json!({ "outcome": "refused", "path": path, "refusal": "limit" });
    }
    json!({ "outcome": "ready", "path": path })
}

fn with_list(mut v: Value, list: Value) -> Value {
    v["list"] = list;
    v
}

fn add(b: &Backend, id: &str, picked: &str, replace: Option<&str>) -> Result<Value, String> {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let a = require_agent(b, id)?;
    let current = additional(&a);
    let others: Vec<String> = current
        .iter()
        .filter(|f| Some(f.as_str()) != replace)
        .cloned()
        .collect();
    let checked = check_add(&a, picked, &others);
    if checked["outcome"] != "ready" {
        return Ok(with_list(checked, list(&a)));
    }
    let path = checked["path"].as_str().unwrap_or_default().to_string();
    let kept: Vec<String> = others
        .iter()
        .filter(|f| !inside(&path, f))
        .cloned()
        .collect();
    let replacing = replace.is_some_and(|r| current.iter().any(|f| f == r));
    let next: Vec<String> = if replacing {
        current
            .iter()
            .filter_map(|f| {
                if Some(f.as_str()) == replace {
                    Some(path.clone())
                } else if kept.contains(f) {
                    Some(f.clone())
                } else {
                    None
                }
            })
            .collect()
    } else {
        kept.iter().cloned().chain([path.clone()]).collect()
    };
    let saved = save(b, &a, "additionalFolders", next)?;
    if replacing {
        return Ok(json!({ "outcome": "replaced", "path": path, "list": saved }));
    }
    let replaced: Vec<&String> = others.iter().filter(|f| !kept.contains(f)).collect();
    Ok(json!({ "outcome": "added", "path": path, "replaced": replaced, "list": saved }))
}

fn exclude(b: &Backend, id: &str, picked: &str) -> Result<Value, String> {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let a = require_agent(b, id)?;
    if !is_directory(picked) {
        return Ok(
            json!({ "outcome": "refused", "path": picked, "refusal": "missing", "list": list(&a) }),
        );
    }
    let path = real_folder(picked);
    let current = list(&a);
    let mut roots = vec![
        current["workspace"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        current["shared"].as_str().unwrap_or_default().to_string(),
    ];
    roots.extend(additional(&a));
    if roots.contains(&path) {
        return Ok(
            json!({ "outcome": "refused", "path": path, "refusal": "root", "list": current }),
        );
    }
    if !roots.iter().any(|r| inside(r, &path)) {
        return Ok(
            json!({ "outcome": "refused", "path": path, "refusal": "outside", "list": current }),
        );
    }
    let excluded = excluded(&a);
    if let Some(folder) = excluded.iter().find(|f| inside(f, &path)) {
        return Ok(
            json!({ "outcome": "covered", "path": path, "folder": folder, "list": current }),
        );
    }
    let kept: Vec<String> = excluded
        .iter()
        .filter(|f| !inside(&path, f))
        .cloned()
        .collect();
    if kept.len() >= LIMIT {
        return Ok(
            json!({ "outcome": "refused", "path": path, "refusal": "limit", "list": current }),
        );
    }
    let replaced: Vec<&String> = excluded.iter().filter(|f| !kept.contains(f)).collect();
    let replaced = json!(replaced);
    let saved = save(
        b,
        &a,
        "excludedFolders",
        kept.into_iter().chain([path.clone()]).collect(),
    )?;
    Ok(json!({ "outcome": "excluded", "path": path, "replaced": replaced, "list": saved }))
}

fn remove_from(
    b: &Backend,
    id: &str,
    path: &str,
    key: &str,
    outcome: &str,
) -> Result<Value, String> {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let a = require_agent(b, id)?;
    let current = paths_of(&a, key);
    if !current.iter().any(|f| f == path) {
        return Ok(json!({ "outcome": outcome, "path": path, "list": list(&a) }));
    }
    let saved = save(
        b,
        &a,
        key,
        current.into_iter().filter(|f| f != path).collect(),
    )?;
    Ok(json!({ "outcome": outcome, "path": path, "list": saved }))
}

/// A native folder picker over the app's window (pickFolder).
pub(crate) fn pick_folder(b: &Backend, title: &str, start: Option<&str>) -> Option<String> {
    let mut dialog = rfd::FileDialog::new().set_title(title);
    if let Some(start) = start.filter(|s| is_directory(s)) {
        dialog = dialog.set_directory(start);
    }
    if let Some(window) = b
        .app
        .get()
        .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
    {
        dialog = dialog.set_parent(&window);
    }
    dialog
        .pick_folder()
        .map(|p| p.to_string_lossy().to_string())
}

fn bounded(v: &Value, max: usize) -> Option<&str> {
    v.as_str().filter(|s| crate::js::len(s) <= max)
}

fn identifier(v: &Value) -> Option<&str> {
    bounded(v, 128).filter(|s| !s.is_empty())
}

/// parseAgentFolderInput.
fn folder_input(p: &Value) -> Result<(String, String), String> {
    let id = identifier(&p["agentId"])
        .filter(|_| p.is_object())
        .ok_or(INVALID)?;
    let path = bounded(&p["path"], PATH_LIMIT)
        .filter(|s| !s.is_empty())
        .ok_or(INVALID)?;
    Ok((id.into(), path.into()))
}

/// parseAgentId.
fn agent_id(p: &Value) -> Result<String, String> {
    let s = p
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or("agentId is required.")?;
    if crate::js::len(s) > 128 {
        return Err("agentId is too long.".into());
    }
    Ok(s.into())
}

fn optional_replace(p: &Value) -> Result<Option<String>, String> {
    match p.get("replace") {
        None => Ok(None),
        Some(v) => bounded(v, PATH_LIMIT)
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| INVALID.to_string()),
    }
}

pub fn handle(b: &Backend, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    let pt = || crate::tray::portuguese_in(&b.store);
    Some(match channel {
        "agent:folders:list" => agent_id(p).and_then(|id| Ok(list(&require_agent(b, &id)?))),
        "agent:folders:add" => (|| {
            let (id, path) = folder_input(p)?;
            add(b, &id, &path, optional_replace(p)?.as_deref())
        })(),
        "agent:folders:remove" => folder_input(p)
            .and_then(|(id, path)| remove_from(b, &id, &path, "additionalFolders", "removed")),
        "agent:folders:exclusions:add" => {
            folder_input(p).and_then(|(id, path)| exclude(b, &id, &path))
        }
        "agent:folders:exclusions:remove" => folder_input(p)
            .and_then(|(id, path)| remove_from(b, &id, &path, "excludedFolders", "included")),
        "agent:folders:choose" => (|| {
            let id = identifier(&p["agentId"])
                .filter(|_| p.is_object())
                .ok_or(INVALID)?
                .to_string();
            let replace = optional_replace(p)?;
            let a = require_agent(b, &id)?;
            let title = if pt() {
                format!("Escolha uma pasta para {}", a.name)
            } else {
                format!("Choose a folder for {}", a.name)
            };
            let start = replace
                .as_deref()
                .and_then(|r| Path::new(r).parent())
                .map(|p| p.to_string_lossy().to_string());
            match pick_folder(b, &title, start.as_deref()) {
                None => Ok(json!({ "outcome": "cancelled", "list": list(&a) })),
                Some(picked) => add(b, &id, &picked, replace.as_deref()),
            }
        })(),
        "agent:folders:exclusions:choose" => (|| {
            let id = agent_id(p)?;
            let a = require_agent(b, &id)?;
            let title = if pt() {
                format!("Escolha uma pasta que {} não deve alterar", a.name)
            } else {
                format!("Choose a folder that {} must not change", a.name)
            };
            let start = additional(&a)
                .into_iter()
                .next()
                .unwrap_or_else(|| a.workspace.clone());
            match pick_folder(b, &title, Some(&start)) {
                None => Ok(json!({ "outcome": "cancelled", "list": list(&a) })),
                Some(picked) => exclude(b, &id, &picked),
            }
        })(),
        "agent:folders:browse" => (|| {
            let valid = identifier(&p["agentId"]).is_some()
                && (p["path"].is_null() && p.get("path").is_some()
                    || bounded(&p["path"], PATH_LIMIT).is_some_and(|s| !s.is_empty()));
            if !valid || !p.is_object() {
                return Err(INVALID.to_string());
            }
            // OpenBot browses folders only on a remote host.
            Err("This folder is not available on the host computer.".to_string())
        })(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_inside() {
        assert!(inside(r"C:\a", r"C:\a\b"));
        assert!(inside(r"C:\a\", r"C:\a\b"));
        assert!(inside(r"C:\a", r"C:\a"));
        assert!(!inside(r"C:\a", r"C:\ab"));
        assert!(!inside(r"C:\a\b", r"C:\a"));
    }

    #[test]
    fn real_folders_have_no_prefix() {
        let here = real_folder(".");
        assert!(!here.starts_with(r"\\?\"));
        assert!(Path::new(&here).is_absolute());
    }
}
