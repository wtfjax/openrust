//! Library folder organization over the files stored by OpenRust.

use crate::ob::{LOCAL_SERVER, Ob};
use crate::store::Store;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

const SETTING: &str = "library-folders-v1";
const MAX_FOLDERS: usize = 500;
const MAX_NAME: usize = 80;
const MAX_DEPTH: usize = 5;
const MAX_PLACEMENTS: usize = 20_000;
const MAX_FILES: usize = 2_000;
const BAD_ACTION: &str = "Invalid library folder action.";
const UNKNOWN_FOLDER: &str = "The folder does not exist or is already deleted.";
const UNKNOWN_FILE: &str = "The file does not exist or is already deleted.";
const OTHER_AGENT: &str = "A file can go only into a folder of its agent.";
const TOO_DEEP: &str = "Library folders can go only 5 levels deep.";
const FOLDER_LIMIT: &str = "A server can have up to 500 Library folders.";
const FILE_LIMIT: &str = "Too many files are in Library folders.";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Folder {
    id: String,
    agent_id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct Snapshot {
    revision: u64,
    folders: Vec<Folder>,
    placement: BTreeMap<String, String>,
}

enum Action {
    Create(Folder, Vec<String>),
    Rename(String, String),
    Delete(String),
    Move {
        id: String,
        parent: Option<String>,
        before: Option<String>,
    },
    Place(Vec<String>, Option<String>),
    Restore(Vec<(usize, Folder)>, BTreeMap<String, String>),
}

fn identifier(value: &Value, label: &str) -> Result<String, String> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && crate::js::len(text) <= 128)
        .map(str::to_owned)
        .ok_or_else(|| format!("Invalid {label}."))
}

fn optional_id(value: Option<&Value>, label: &str) -> Result<Option<String>, String> {
    value.map(|v| identifier(v, label)).transpose()
}

fn nullable_id(value: Option<&Value>, label: &str) -> Result<Option<String>, String> {
    if value == Some(&Value::Null) {
        return Ok(None);
    }
    identifier(value.unwrap_or(&Value::Null), label).map(Some)
}

fn folder_name(value: &Value) -> Result<String, String> {
    let name = value
        .as_str()
        .filter(|text| !text.is_empty() && crate::js::len(text) <= MAX_NAME)
        .ok_or("Invalid library folder name.")?;
    let trimmed = crate::js::trim(name);
    if trimmed.is_empty() {
        return Err(format!(
            "A folder name must have 1 to {MAX_NAME} characters."
        ));
    }
    Ok(trimmed.to_owned())
}

fn parse_folder(value: &Value) -> Result<Folder, String> {
    if !value.is_object() {
        return Err("Invalid library folder.".into());
    }
    Ok(Folder {
        id: identifier(&value["id"], "library folder")?,
        agent_id: identifier(&value["agentId"], "library folder agent")?,
        name: folder_name(&value["name"])?,
        parent_id: optional_id(value.get("parentId"), "library folder parent")?,
    })
}

fn parse_file_ids(value: &Value) -> Result<Vec<String>, String> {
    value
        .as_array()
        .filter(|ids| ids.len() <= MAX_FILES)
        .ok_or("Invalid library folder files.")?
        .iter()
        .map(|id| identifier(id, "library folder file"))
        .collect()
}

fn parse_placement(value: &Value) -> Result<BTreeMap<String, String>, String> {
    value
        .as_object()
        .filter(|items| items.len() <= MAX_PLACEMENTS)
        .ok_or("Invalid library folder files.")?
        .iter()
        .map(|(id, folder)| {
            Ok((
                identifier(&json!(id), "library folder file")?,
                identifier(folder, "library folder")?,
            ))
        })
        .collect()
}

fn exact(value: &Value, fields: &[&str]) -> Result<(), String> {
    if value.as_object().is_some_and(|obj| {
        obj.keys()
            .all(|key| key == "type" || fields.contains(&key.as_str()))
    }) {
        Ok(())
    } else {
        Err(BAD_ACTION.into())
    }
}

fn parse(value: &Value) -> Result<Action, String> {
    let folder_id = || identifier(&value["folderId"], "library folder");
    match value["type"].as_str() {
        Some("create") => {
            exact(value, &["id", "agentId", "name", "parentId", "fileIds"])?;
            let folder = parse_folder(value)?;
            let files = value
                .get("fileIds")
                .map(parse_file_ids)
                .transpose()?
                .unwrap_or_default();
            Ok(Action::Create(folder, files))
        }
        Some("rename") => {
            exact(value, &["folderId", "name"])?;
            Ok(Action::Rename(folder_id()?, folder_name(&value["name"])?))
        }
        Some("delete") => {
            exact(value, &["folderId"])?;
            Ok(Action::Delete(folder_id()?))
        }
        Some("move") => {
            exact(value, &["folderId", "parentId", "beforeFolderId"])?;
            Ok(Action::Move {
                id: folder_id()?,
                parent: nullable_id(value.get("parentId"), "library folder parent")?,
                before: nullable_id(value.get("beforeFolderId"), "library folder")?,
            })
        }
        Some("place") => {
            exact(value, &["fileIds", "folderId"])?;
            Ok(Action::Place(
                parse_file_ids(&value["fileIds"])?,
                nullable_id(value.get("folderId"), "library folder")?,
            ))
        }
        Some("restore") => {
            exact(value, &["folders", "placement"])?;
            let entries = value["folders"]
                .as_array()
                .filter(|items| items.len() <= MAX_FOLDERS)
                .ok_or("Invalid library folders.")?;
            let mut folders = Vec::new();
            for entry in entries {
                if !entry.is_object() {
                    return Err("Invalid library folder.".into());
                }
                let index = entry["index"]
                    .as_u64()
                    .filter(|n| *n <= 9_007_199_254_740_991)
                    .ok_or("Invalid library folder position.")?;
                folders.push((
                    index.min(MAX_FOLDERS as u64) as usize,
                    parse_folder(&entry["folder"])?,
                ));
            }
            folders.sort_by_key(|(index, _)| *index);
            Ok(Action::Restore(
                folders,
                parse_placement(&value["placement"])?,
            ))
        }
        _ => Err(BAD_ACTION.into()),
    }
}

impl Snapshot {
    fn index(&self, id: &str) -> Result<usize, String> {
        self.folders
            .iter()
            .position(|f| f.id == id)
            .ok_or_else(|| UNKNOWN_FOLDER.into())
    }

    fn depth(&self, folder: &Folder) -> usize {
        let mut depth = 1;
        let mut parent = &folder.parent_id;
        while let Some(index) = parent.as_deref().and_then(|id| self.index(id).ok()) {
            depth += 1;
            if depth > MAX_DEPTH {
                break;
            }
            parent = &self.folders[index].parent_id;
        }
        depth
    }

    fn branch(&self, id: &str) -> HashMap<String, usize> {
        let mut levels = HashMap::from([(id.to_owned(), 1)]);
        for depth in 1..MAX_DEPTH {
            for folder in &self.folders {
                if let Some(parent) = &folder.parent_id
                    && levels.get(parent) == Some(&depth)
                {
                    levels.insert(folder.id.clone(), depth + 1);
                }
            }
        }
        levels
    }

    fn normalize_tree(&mut self) {
        // Resolve roots first. Any remaining cycle or over-depth branch restarts at a root.
        let agents: HashMap<_, _> = self
            .folders
            .iter()
            .map(|folder| (&folder.id, &folder.agent_id))
            .collect();
        let mut children: HashMap<String, Vec<usize>> = HashMap::new();
        let mut root_order = Vec::new();
        for (i, folder) in self.folders.iter().enumerate() {
            match &folder.parent_id {
                Some(parent)
                    if parent != &folder.id && agents.get(parent) == Some(&&folder.agent_id) =>
                {
                    children.entry(parent.clone()).or_default().push(i);
                }
                _ => root_order.push(i),
            }
        }
        root_order.extend(0..self.folders.len());
        let mut seen = HashSet::new();
        for root in root_order {
            if !seen.insert(root) {
                continue;
            }
            self.folders[root].parent_id = None;
            let mut queue = std::collections::VecDeque::from([(root, 1)]);
            while let Some((parent, level)) = queue.pop_front() {
                if level == MAX_DEPTH {
                    continue;
                }
                let id = self.folders[parent].id.clone();
                for &child in children.get(&id).into_iter().flatten() {
                    if seen.insert(child) {
                        self.folders[child].parent_id = Some(id.clone());
                        queue.push_back((child, level + 1));
                    }
                }
            }
        }
    }

    fn remove_folders(&mut self, ids: &HashSet<String>) {
        self.folders.retain(|folder| !ids.contains(&folder.id));
        self.placement.retain(|_, folder| !ids.contains(folder));
    }

    fn place(
        &mut self,
        db: &Connection,
        files: Vec<String>,
        folder: &Folder,
    ) -> Result<(), String> {
        for file in files {
            let owner = file_agent(db, &file)?.ok_or(UNKNOWN_FILE)?;
            if owner != folder.agent_id {
                return Err(OTHER_AGENT.into());
            }
            self.placement.insert(file, folder.id.clone());
        }
        Ok(())
    }

    fn add(&mut self, db: &Connection, folder: Folder, index: usize) -> Result<(), String> {
        if self.folders.len() >= MAX_FOLDERS {
            return Err(FOLDER_LIMIT.into());
        }
        if !db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1)",
                [&folder.agent_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|error| error.to_string())?
        {
            return Err("Agent not found.".into());
        }
        self.folders.insert(index.min(self.folders.len()), folder);
        Ok(())
    }

    fn move_folder(
        &mut self,
        id: &str,
        parent: Option<String>,
        before: Option<&str>,
    ) -> Result<(), String> {
        let index = self.index(id)?;
        let folder = &self.folders[index];
        if let Some(parent) = &parent {
            let branch = self.branch(id);
            if branch.contains_key(parent) {
                return Err("This folder cannot go there.".into());
            }
            let target = &self.folders[self.index(parent)?];
            if target.agent_id != folder.agent_id {
                return Err(OTHER_AGENT.into());
            }
            if self.depth(target) + branch.values().copied().max().unwrap_or(1) > MAX_DEPTH {
                return Err(TOO_DEEP.into());
            }
        }
        if let Some(before) = before.filter(|before| *before != id) {
            let sibling = &self.folders[self.index(before)?];
            if sibling.agent_id != folder.agent_id || sibling.parent_id != parent {
                return Err(UNKNOWN_FOLDER.into());
            }
        }
        let mut folder = self.folders.remove(index);
        folder.parent_id = parent;
        let at = before
            .and_then(|id| self.index(id).ok())
            .unwrap_or(self.folders.len());
        self.folders.insert(at, folder);
        Ok(())
    }

    fn apply(&mut self, db: &Connection, action: Action) -> Result<(), String> {
        match action {
            Action::Create(folder, file_ids) => {
                if self.index(&folder.id).is_ok() {
                    return Err("Invalid library folder.".into());
                }
                if let Some(parent) = &folder.parent_id {
                    let target = &self.folders[self.index(parent)?];
                    if target.agent_id != folder.agent_id {
                        return Err(OTHER_AGENT.into());
                    }
                    if self.depth(target) >= MAX_DEPTH {
                        return Err(TOO_DEEP.into());
                    }
                }
                self.place(db, file_ids, &folder)?;
                self.add(db, folder, self.folders.len())?;
            }
            Action::Rename(id, name) => {
                let index = self.index(&id)?;
                self.folders[index].name = name;
            }
            Action::Delete(id) => {
                self.index(&id)?;
                self.remove_folders(&self.branch(&id).into_keys().collect());
            }
            Action::Move { id, parent, before } => {
                self.move_folder(&id, parent, before.as_deref())?
            }
            Action::Place(files, Some(id)) => {
                let folder = self.folders[self.index(&id)?].clone();
                self.place(db, files, &folder)?;
            }
            Action::Place(files, None) => {
                for file in files {
                    self.placement.remove(&file);
                }
            }
            Action::Restore(entries, placement) => {
                for (index, folder) in entries {
                    if self.index(&folder.id).is_err() {
                        self.add(db, folder, index)?;
                    }
                }
                self.normalize_tree();
                for (file, id) in placement {
                    if let Ok(index) = self.index(&id)
                        && !self.placement.contains_key(&file)
                        && file_agent(db, &file)?.as_deref() == Some(&self.folders[index].agent_id)
                    {
                        self.placement.insert(file, id);
                    }
                }
            }
        }
        if self.placement.len() > MAX_PLACEMENTS {
            return Err(FILE_LIMIT.into());
        }
        Ok(())
    }
}

fn file_agent(db: &Connection, file: &str) -> Result<Option<String>, String> {
    db.prepare_cached("SELECT agent_id FROM attachments WHERE id=?1")
        .and_then(|mut stmt| stmt.query_row([file], |row| row.get(0)).optional())
        .map_err(|error| error.to_string())
}

fn snapshot(db: &Connection) -> Result<Snapshot, String> {
    let stored: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            [SETTING],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    match stored {
        Some(value) => serde_json::from_str(&value).map_err(|error| error.to_string()),
        None => Ok(Snapshot::default()),
    }
}

fn mutate_in(
    db: &Connection,
    apply: impl FnOnce(&Connection, &mut Snapshot) -> Result<(), String>,
) -> Result<(Snapshot, bool), String> {
    let previous = snapshot(db)?;
    let mut next = previous.clone();
    apply(db, &mut next)?;
    let changed = previous != next;
    if changed {
        next.revision += 1;
        let value = serde_json::to_string(&next).map_err(|error| error.to_string())?;
        Store::set_setting_in(db, SETTING, &value).map_err(|error| error.to_string())?;
    }
    Ok((next, changed))
}

fn change(
    ob: &Ob,
    apply: impl FnOnce(&Connection, &mut Snapshot) -> Result<(), String>,
) -> Result<Value, String> {
    let mut connection = ob.store.db();
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let (next, changed) = mutate_in(&tx, apply)?;
    tx.commit().map_err(|error| error.to_string())?;
    drop(connection);
    if changed {
        emit(ob);
    }
    Ok(json!(next))
}

pub fn emit(ob: &Ob) {
    ob.event(json!({"type": "library-folders-changed"}));
}

pub fn remove_agent(ob: &Ob, id: &str) {
    let _ = change(ob, |_, state| {
        let folders = state
            .folders
            .iter()
            .filter(|folder| folder.agent_id == id)
            .map(|folder| folder.id.clone())
            .collect();
        state.remove_folders(&folders);
        Ok(())
    });
}

/// Remove a placement in the same transaction that deletes the stored file.
pub fn remove_file(db: &Connection, id: &str) -> Result<bool, String> {
    mutate_in(db, |_, state| {
        state.placement.remove(id);
        Ok(())
    })
    .map(|(_, changed)| changed)
}

pub fn handle(
    ob: &Ob,
    channel: &str,
    payload: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    let change_requested = match channel {
        "storage:get-library-folders" => false,
        "storage:change-library-folders" => true,
        _ => return None,
    };
    Some((|| {
        let server = identifier(server.unwrap_or(&Value::Null), "server id")?;
        if change_requested {
            let action = parse(payload)?;
            if server != LOCAL_SERVER {
                return Err("Library folders are not supported by this connection.".into());
            }
            change(ob, |db, state| state.apply(db, action))
        } else if server == LOCAL_SERVER {
            snapshot(&ob.store.db()).map(|snapshot| json!(snapshot))
        } else {
            Ok(Value::Null)
        }
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_and_file_ownership_survive_delete_and_restore() {
        let store = Store::memory();
        for id in ["agent-one", "agent-two"] {
            store
                .insert_agent(&crate::store::Agent {
                    id: id.into(),
                    name: id.into(),
                    ..Default::default()
                })
                .unwrap();
        }
        let db = store.db();
        for (file, owner) in [("file-one", "agent-one"), ("file-two", "agent-two")] {
            db.execute(
                "INSERT INTO attachments VALUES (?1, ?2, 1, 0, ?1, 0, '', '', '', 0)",
                [file, owner],
            )
            .unwrap();
        }
        let run = |value| mutate_in(&db, |db, state| state.apply(db, parse(&value)?));
        let (root, _) =
            run(json!({"type":"create", "id":"root", "agentId":"agent-one", "name":" Work "}))
                .unwrap();
        assert_eq!(root.folders[0].name, "Work");
        let (filed, changed) = run(json!({"type":"create", "id":"child", "agentId":"agent-one", "name":"Nested", "parentId":"root", "fileIds":["file-one"]})).unwrap();
        assert!(changed);
        assert_eq!(filed.placement["file-one"], "child");
        assert_eq!(
            run(
                json!({"type":"move", "folderId":"root", "parentId":"child", "beforeFolderId":null})
            ),
            Err("This folder cannot go there.".into())
        );
        assert_eq!(
            run(json!({"type":"place", "fileIds":["file-two"], "folderId":"child"})),
            Err(OTHER_AGENT.into())
        );
        assert_eq!(snapshot(&db).unwrap(), filed);

        let (deleted, _) = run(json!({"type":"delete", "folderId":"root"})).unwrap();
        assert!(deleted.folders.is_empty());
        assert!(deleted.placement.is_empty());
        let (restored, _) = run(json!({"type":"restore", "folders":[
            {"index":0, "folder":filed.folders[0]}, {"index":1, "folder":filed.folders[1]}
        ], "placement":{"file-one":"child", "file-two":"child", "missing":"root"}}))
        .unwrap();
        assert_eq!(restored.folders, filed.folders);
        assert_eq!(restored.placement, filed.placement);
        assert_eq!(restored.revision, 4);
        assert!(remove_file(&db, "file-one").unwrap());
        assert!(snapshot(&db).unwrap().placement.is_empty());
    }
}
