//! Workflow folders, ported from OpenBot's WorkflowFoldersStore
//! (src/backend/workflow-folders-store.ts) and WorkflowFoldersService
//! (src/main/workflow-folders-service.ts). The folder rules themselves are the rust-anything
//! port of packages/contracts/src/ipc-workflow-folders.ts (`crate::ported::workflow_folders`).

use crate::ob::Ob;
use crate::ported::workflow_folders as rules;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Mutex;

const KEY: &str = "workflow-folders";
const STORED_VERSION: i64 = 1;

/// One change at a time, as OpenBot's operation queue.
static WRITES: Mutex<()> = Mutex::new(());

fn empty() -> Value {
    json!({ "revision": 0, "folders": [], "placement": {} })
}

fn stored(ob: &Ob) -> Value {
    ob.store
        .setting(KEY)
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|v| v["version"] == STORED_VERSION)
        .and_then(|v| rules::decode_workflow_folders_snapshot(v).ok())
        .unwrap_or_else(empty)
}

fn workflow_ids(ob: &Ob) -> Result<HashSet<String>, String> {
    Ok(crate::workflows::list(&ob.store)?
        .iter()
        .filter_map(|s| s["id"].as_str().map(String::from))
        .collect())
}

/// `refusalText`.
fn refusal_text(reason: &str) -> String {
    match reason {
        "name" => "A folder name must have 1 to 80 characters.".into(),
        "folder-limit" => "A server can have up to 200 workflow folders.".into(),
        "placement-limit" => "Too many workflows are in folders.".into(),
        "unknown-folder" => "The folder does not exist or is already deleted.".into(),
        "unknown-workflow" => "This workflow no longer exists.".into(),
        _ => "Invalid workflow folder.".into(),
    }
}

fn read(ob: &Ob) -> Result<Value, String> {
    let ids = workflow_ids(ob)?;
    Ok(rules::pruned(stored(ob), &ids))
}

fn change(ob: &Ob, action: Value) -> Result<Value, String> {
    let _one = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let ids = workflow_ids(ob)?;
    let current = rules::pruned(stored(ob), &ids);
    let next = rules::apply(&current, &action, &ids).map_err(|reason| refusal_text(&reason))?;
    if next != current {
        let mut saved = json!({ "version": STORED_VERSION });
        for (key, value) in next.as_object().into_iter().flatten() {
            saved[key] = value.clone();
        }
        ob.store.set_setting(KEY, &saved.to_string());
        ob.event(json!({ "type": "workflow-folders-changed" }));
    }
    Ok(rules::pruned(next, &ids))
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "workflows:folders" => read(ob),
        "workflows:folder-action" => rules::parse_workflow_folder_action(p.clone())
            .map_err(|e| e.trim_start_matches("Error: ").to_string())
            .and_then(|a| change(ob, a)),
        _ => return None,
    })
}
