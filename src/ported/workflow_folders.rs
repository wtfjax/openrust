//! The Rust port of `packages/contracts/src/ipc-workflow-folders.ts`.
//!
//! OpenRust's `src/workflow_folders.rs` uses the same rules for `workflows:folders` and
//! `workflows:folder-action`. `pruned` and `apply` take the set of workflow ids, which the
//! generated binary wire cannot carry, so rust-anything keeps their originals
//! (`prunedWorkflowFolders`, `applyWorkflowFolderAction`) in TypeScript.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use std::collections::HashSet;

const FOLDERS: usize = 200;
const NAME: usize = 80;
const PLACEMENTS: usize = 10_000;
const WORKFLOWS: usize = 1_000;
const IDENTIFIER: usize = 128;

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn is_undefined(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

fn is_num_marker(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$num").is_some_and(Value::is_string))
}

/// `isDynamicRecord`: a non-null object that is not an array or a marker for a JS primitive.
fn record(value: &Value) -> Option<&Map<String, Value>> {
    value
        .as_object()
        .filter(|_| !is_undefined(value) && !is_num_marker(value))
}

/// `isIdentifier`.
fn is_identifier(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.is_empty() && utf16_len(s) <= IDENTIFIER)
}

/// A key that JavaScript orders first, as an array index.
fn array_index(key: &str) -> Option<u32> {
    let n: u32 = key.parse().ok()?;
    (n != u32::MAX && n.to_string() == key).then_some(n)
}

/// `Object.entries` order: array-index keys ascending, then the other keys as inserted.
fn entries(o: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut indexed: Vec<(u32, (&String, &Value))> = o
        .iter()
        .filter_map(|e| array_index(e.0).map(|n| (n, e)))
        .collect();
    indexed.sort_by_key(|(n, _)| *n);
    indexed
        .into_iter()
        .map(|(_, e)| e)
        .chain(o.iter().filter(|e| array_index(e.0).is_none()))
        .collect()
}

/// `Object.fromEntries`.
fn object(items: Vec<(String, Value)>) -> Value {
    let mut map = Map::new();
    for (k, v) in items {
        map.insert(k, v);
    }
    let ordered = entries(&map)
        .into_iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Value::Object(ordered)
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c| {
        matches!(c, '\t'..='\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
    })
}

fn invalid(label: &str) -> String {
    format!("Invalid {label}.")
}

fn refusal(reason: &str) -> String {
    format!("Workflow folder change refused: {reason}.")
}

/// Port of `workflowFolderName` (`packages/contracts/src/ipc-workflow-folders.ts:51`).
pub fn workflow_folder_name(name: String) -> Result<String, String> {
    let trimmed = js_trim(&name);
    if trimmed.is_empty() || utf16_len(trimmed) > NAME {
        return Err(refusal("name"));
    }
    Ok(trimmed.to_string())
}

/// Port of `workflowFolderActionWorkflowIds` (`packages/contracts/src/ipc-workflow-folders.ts:57`).
pub fn workflow_folder_action_workflow_ids(action: Value) -> Result<Vec<String>, String> {
    if action.is_null() || is_undefined(&action) {
        let what = if action.is_null() {
            "null"
        } else {
            "undefined"
        };
        return Err(format!(
            "TypeError: Cannot read properties of {what} (reading 'type')"
        ));
    }
    let ids = || -> Vec<String> {
        record(&action)
            .and_then(|o| o.get("workflowIds"))
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(|id| id.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    Ok(
        match record(&action)
            .and_then(|o| o.get("type"))
            .and_then(Value::as_str)
        {
            Some("place" | "create") => ids(),
            _ => Vec::new(),
        },
    )
}

fn identifier(value: Option<&Value>, label: &str) -> Result<Value, String> {
    value
        .filter(|v| is_identifier(v))
        .cloned()
        .ok_or_else(|| invalid(label))
}

fn folder_name(value: Option<&Value>) -> Result<Value, String> {
    value
        .filter(|v| {
            v.as_str()
                .is_some_and(|s| !s.is_empty() && utf16_len(s) <= NAME)
        })
        .cloned()
        .ok_or_else(|| invalid("workflow folder name"))
}

fn workflow_ids(value: Option<&Value>) -> Result<Value, String> {
    let list = value
        .and_then(Value::as_array)
        .filter(|l| l.len() <= WORKFLOWS)
        .ok_or_else(|| invalid("workflow folder workflows"))?;
    list.iter()
        .map(|id| identifier(Some(id), "workflow folder workflow"))
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

fn decode_folder(value: &Value) -> Result<(String, Value), String> {
    let o = record(value).ok_or_else(|| invalid("workflow folder"))?;
    let id = identifier(o.get("id"), "workflow folder")?;
    let name = folder_name(o.get("name"))?;
    Ok((
        id.as_str().unwrap_or_default().to_string(),
        json!({ "id": id, "name": name }),
    ))
}

fn decode_placement(value: Option<&Value>) -> Result<Vec<(String, Value)>, String> {
    let o = value
        .and_then(record)
        .filter(|o| o.len() <= PLACEMENTS)
        .ok_or_else(|| invalid("workflow folder placement"))?;
    entries(o)
        .into_iter()
        .map(|(workflow, folder)| {
            if !is_identifier(&Value::String(workflow.clone())) {
                return Err(invalid("workflow folder workflow"));
            }
            Ok((
                workflow.clone(),
                identifier(Some(folder), "workflow folder")?,
            ))
        })
        .collect()
}

fn is_revision(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(n)) => {
            n.as_u64().is_some_and(|n| n <= 9_007_199_254_740_991)
                || n.as_f64()
                    .is_some_and(|f| f >= 0.0 && f.fract() == 0.0 && f <= 9_007_199_254_740_991.0)
        }
        Some(marker) => marker.get("$num").is_some_and(|n| n == "-0") && is_num_marker(marker),
        None => false,
    }
}

/// Port of `decodeWorkflowFoldersSnapshot` (`packages/contracts/src/ipc-workflow-folders.ts:190`).
pub fn decode_workflow_folders_snapshot(value: Value) -> Result<Value, String> {
    let o = record(&value).ok_or_else(|| invalid("workflow folders"))?;
    if !is_revision(o.get("revision")) {
        return Err(invalid("workflow folders revision"));
    }
    let list = o
        .get("folders")
        .and_then(Value::as_array)
        .filter(|l| l.len() <= FOLDERS)
        .ok_or_else(|| invalid("workflow folders"))?;
    let decoded = list
        .iter()
        .map(decode_folder)
        .collect::<Result<Vec<_>, _>>()?;
    let mut ids = HashSet::new();
    let folders: Vec<Value> = decoded
        .into_iter()
        .filter(|(id, _)| ids.insert(id.clone()))
        .map(|(_, f)| f)
        .collect();
    let placement = decode_placement(o.get("placement"))?
        .into_iter()
        .filter(|(_, folder)| folder.as_str().is_some_and(|f| ids.contains(f)))
        .collect();
    Ok(json!({ "revision": o["revision"], "folders": folders, "placement": object(placement) }))
}

fn exact<'a>(value: &'a Value, names: &[&str]) -> Result<&'a Map<String, Value>, String> {
    record(value)
        .filter(|o| o.keys().all(|k| names.contains(&k.as_str())))
        .ok_or_else(|| invalid("workflow folder action"))
}

/// Port of `parseWorkflowFolderAction` (`packages/contracts/src/ipc-workflow-folders.ts:210`).
pub fn parse_workflow_folder_action(value: Value) -> Result<Value, String> {
    let o = record(&value).ok_or_else(|| invalid("workflow folder action"))?;
    let defined =
        |o: &'_ Map<String, Value>, key: &str| o.get(key).filter(|v| !is_undefined(v)).cloned();
    match o.get("type").and_then(Value::as_str) {
        Some("create") => {
            let input = exact(&value, &["type", "id", "name", "workflowIds"])?;
            let id = identifier(input.get("id"), "workflow folder")?;
            let name = folder_name(input.get("name"))?;
            let mut action = json!({ "type": "create", "id": id, "name": name });
            if let Some(ids) = defined(input, "workflowIds") {
                action["workflowIds"] = workflow_ids(Some(&ids))?;
            }
            Ok(action)
        }
        Some("rename") => {
            let input = exact(&value, &["type", "folderId", "name"])?;
            let folder = identifier(input.get("folderId"), "workflow folder")?;
            Ok(
                json!({ "type": "rename", "folderId": folder, "name": folder_name(input.get("name"))? }),
            )
        }
        Some("delete") => {
            let input = exact(&value, &["type", "folderId"])?;
            Ok(
                json!({ "type": "delete", "folderId": identifier(input.get("folderId"), "workflow folder")? }),
            )
        }
        Some("place") => {
            let input = exact(&value, &["type", "workflowIds", "folderId"])?;
            let ids = workflow_ids(input.get("workflowIds"))?;
            let folder = match input.get("folderId") {
                Some(Value::Null) => Value::Null,
                other => identifier(other, "workflow folder")?,
            };
            Ok(json!({ "type": "place", "workflowIds": ids, "folderId": folder }))
        }
        _ => Err(invalid("workflow folder action")),
    }
}

/// `prunedWorkflowFolders`: placements of workflows that no longer exist are dropped.
pub fn pruned(mut snapshot: Value, workflow_ids: &HashSet<String>) -> Value {
    if let Some(placement) = snapshot["placement"].as_object_mut() {
        placement.retain(|workflow, _| workflow_ids.contains(workflow));
    }
    snapshot
}

fn has_folder(current: &Value, folder_id: &str) -> bool {
    current["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|f| f["id"] == folder_id)
}

/// `placed`: the placement with these workflows in this folder, or the refusal reason.
fn placed(
    placement: &Value,
    ids: &[Value],
    folder_id: &str,
    known: &HashSet<String>,
) -> Result<Value, String> {
    if ids.len() > WORKFLOWS {
        return Err("placement-limit".into());
    }
    let mut next = placement.as_object().cloned().unwrap_or_default();
    let mut seen = HashSet::new();
    for id in ids
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| seen.insert(*id))
    {
        if !known.contains(id) {
            return Err("unknown-workflow".into());
        }
        next.insert(id.to_string(), json!(folder_id));
    }
    if next.len() > PLACEMENTS {
        return Err("placement-limit".into());
    }
    Ok(Value::Object(next))
}

/// `applyWorkflowFolderAction`: the next snapshot, or the refusal reason.
pub fn apply(current: &Value, action: &Value, known: &HashSet<String>) -> Result<Value, String> {
    let revision = current["revision"].as_i64().unwrap_or(0) + 1;
    let folders = current["folders"].as_array().cloned().unwrap_or_default();
    let ids = action["workflowIds"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let name = || {
        workflow_folder_name(action["name"].as_str().unwrap_or("").to_string())
            .map_err(|_| "name".to_string())
    };
    match action["type"].as_str() {
        Some("create") => {
            if folders.len() >= FOLDERS {
                return Err("folder-limit".into());
            }
            let id = action["id"].as_str().unwrap_or("");
            if has_folder(current, id) {
                return Err("taken-id".into());
            }
            let folder = json!({ "id": id, "name": name()? });
            let placement = if action.get("workflowIds").is_some() {
                placed(&current["placement"], &ids, id, known)?
            } else {
                current["placement"].clone()
            };
            let mut all = folders;
            all.push(folder);
            Ok(json!({ "revision": revision, "folders": all, "placement": placement }))
        }
        Some("rename") => {
            let folder_id = action["folderId"].as_str().unwrap_or("");
            if !has_folder(current, folder_id) {
                return Err("unknown-folder".into());
            }
            let name = name()?;
            let renamed: Vec<Value> = folders
                .into_iter()
                .map(|f| {
                    if f["id"] == folder_id {
                        json!({ "id": f["id"], "name": name })
                    } else {
                        f
                    }
                })
                .collect();
            if current["folders"]
                .as_array()
                .is_some_and(|before| *before == renamed)
            {
                return Ok(current.clone());
            }
            Ok(
                json!({ "revision": revision, "folders": renamed, "placement": current["placement"] }),
            )
        }
        Some("delete") => {
            let folder_id = action["folderId"].as_str().unwrap_or("");
            if !has_folder(current, folder_id) {
                return Err("unknown-folder".into());
            }
            let mut placement = current["placement"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            placement.retain(|_, f| f != folder_id);
            let kept: Vec<Value> = folders
                .into_iter()
                .filter(|f| f["id"] != folder_id)
                .collect();
            Ok(json!({ "revision": revision, "folders": kept, "placement": placement }))
        }
        Some("place") => {
            let placement = match action["folderId"].as_str() {
                None => {
                    if ids.len() > WORKFLOWS {
                        return Err("placement-limit".into());
                    }
                    let mut p = current["placement"]
                        .as_object()
                        .cloned()
                        .unwrap_or_default();
                    for id in ids.iter().filter_map(Value::as_str) {
                        p.remove(id);
                    }
                    Value::Object(p)
                }
                Some(folder_id) => {
                    if !has_folder(current, folder_id) {
                        return Err("unknown-folder".into());
                    }
                    placed(&current["placement"], &ids, folder_id, known)?
                }
            };
            if placement == current["placement"] {
                return Ok(current.clone());
            }
            Ok(json!({ "revision": revision, "folders": folders, "placement": placement }))
        }
        _ => Ok(current.clone()),
    }
}
