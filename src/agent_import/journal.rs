use super::apply::{Receipt, error};
use crate::store::Store;
use fs4::fs_std::FileExt;
use rusqlite::{Connection, OptionalExtension, params};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS agent_imports (
    token TEXT PRIMARY KEY,
    selection TEXT NOT NULL,
    pending TEXT,
    receipt TEXT
);
CREATE TABLE IF NOT EXISTS hermes_import_links (
    profile_path TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE
);
";

const TREES: [&str; 2] = ["Agents", "avatars"];
const OWNER: &str = ".openrust-import-owner";

pub(super) fn lock(root: &Path) -> Result<File, String> {
    let folder = root.join(".openrust");
    fs::create_dir_all(&folder).map_err(error)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(folder.join("agent-import.lock"))
        .map_err(error)?;
    if !FileExt::try_lock_exclusive(&file).map_err(error)? {
        return Err("Another local agent import is in progress. Try again.".into());
    }
    Ok(file)
}

pub(super) fn receipt(store: &Store, token: &str) -> Result<Option<(String, Receipt)>, String> {
    let found: Option<(String, String)> = store
        .db()
        .query_row(
            "SELECT selection, receipt FROM agent_imports WHERE token=?1 AND receipt IS NOT NULL",
            [token],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(error)?;
    found
        .map(|(selection, text)| Ok((selection, serde_json::from_str(&text).map_err(error)?)))
        .transpose()
}

pub(super) fn replay(
    store: &Store,
    token: &str,
    selection: &str,
) -> Result<Option<Receipt>, String> {
    match receipt(store, token)? {
        Some((previous, receipt)) if previous == selection => Ok(Some(receipt)),
        Some(_) => Err("This import token was already used for a different selection.".into()),
        None => Ok(None),
    }
}

pub(super) fn finish(store: &Store, root: &Path, result: Result<(), String>) -> Result<(), String> {
    match (result, recover_locked(store, root)) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(err)) => {
            eprintln!("[agent-import] {err}");
            Ok(())
        }
        (Err(err), Ok(())) => Err(err),
        (Err(err), Err(cleanup)) => Err(format!("{err} Import recovery is pending: {cleanup}")),
    }
}

// The list of reserved paths is committed before any folders are created. The receipt is
// committed with the database records, after the staged folders have been published.
pub(super) fn begin(
    store: &Store,
    root: &Path,
    token: &str,
    selection: &str,
    ids: &[String],
) -> Result<(), String> {
    for tree in TREES {
        let parent = root.join(tree);
        if check_parent(&parent)? {
            for id in ids {
                if metadata(&staging(&parent, token, id))?.is_some()
                    || metadata(&parent.join(id))?.is_some()
                {
                    return Err("An import destination already exists.".into());
                }
            }
        }
    }
    store
        .db()
        .execute(
            "INSERT INTO agent_imports(token, selection, pending) VALUES (?1, ?2, ?3)",
            params![token, selection, serde_json::to_string(ids).map_err(error)?],
        )
        .map_err(error)?;
    Ok(())
}

pub(super) fn complete(db: &Connection, token: &str, receipt: &Receipt) -> Result<(), String> {
    let updated = db
        .execute(
            "UPDATE agent_imports SET receipt=?2 WHERE token=?1 AND pending IS NOT NULL",
            params![token, serde_json::to_string(receipt).map_err(error)?],
        )
        .map_err(error)?;
    if updated != 1 {
        return Err("The pending agent import journal entry is missing.".into());
    }
    db.execute(
        "DELETE FROM agent_imports WHERE rowid IN (
             SELECT rowid FROM agent_imports WHERE pending IS NULL
             ORDER BY rowid DESC LIMIT -1 OFFSET 99
         )",
        [],
    )
    .map_err(error)?;
    Ok(())
}

fn staging(parent: &Path, token: &str, id: &str) -> PathBuf {
    parent.join(format!(".openrust-import-{token}-{id}"))
}

fn metadata(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(error(err)),
    }
}

fn ordinary(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

fn check_parent(parent: &Path) -> Result<bool, String> {
    match metadata(parent)? {
        Some(meta) if meta.is_dir() && ordinary(&meta) => Ok(true),
        None => Ok(false),
        _ => Err("An agent import folder is not a regular directory.".into()),
    }
}

pub(super) fn stage(root: &Path, token: &str, id: &str, tree: &str) -> Result<PathBuf, String> {
    let parent = root.join(tree);
    if !check_parent(&parent)? {
        fs::create_dir(&parent).map_err(error)?;
    }
    let path = staging(&parent, token, id);
    fs::create_dir(&path).map_err(error)?;
    let mark = File::create_new(path.join(OWNER)).and_then(|mut file| {
        file.write_all(token.as_bytes())?;
        file.sync_all()
    });
    if let Err(err) = mark {
        let _ = fs::remove_dir_all(&path);
        return Err(error(err));
    }
    Ok(path)
}

fn owns(path: &Path, token: &str) -> Result<bool, String> {
    if !metadata(path)?.is_some_and(|meta| meta.is_dir() && ordinary(&meta)) {
        return Ok(false);
    }
    let marker = path.join(OWNER);
    if !metadata(&marker)?.is_some_and(|meta| meta.is_file() && ordinary(&meta)) {
        return Ok(false);
    }
    let mut body = Vec::new();
    File::open(marker)
        .and_then(|file| file.take(129).read_to_end(&mut body))
        .map_err(error)?;
    Ok(body == token.as_bytes())
}

pub(super) fn publish(root: &Path, token: &str, id: &str) -> Result<(), String> {
    for tree in TREES {
        let parent = root.join(tree);
        let stage = staging(&parent, token, id);
        if !check_parent(&parent)? || !owns(&stage, token)? {
            if tree == "Agents" || metadata(&stage)?.is_some() {
                return Err("An import staging directory is missing or changed.".into());
            }
            continue;
        }
        let final_path = parent.join(id);
        if metadata(&final_path)?.is_some() {
            return Err("An import destination already exists.".into());
        }
        fs::rename(&stage, &final_path).map_err(error)?;
    }
    Ok(())
}

pub(super) fn recover(store: &Store, root: &Path) -> Result<(), String> {
    let pending: bool = store
        .db()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_imports WHERE pending IS NOT NULL)",
            [],
            |row| row.get(0),
        )
        .map_err(error)?;
    if pending {
        let _lock = lock(root)?;
        recover_locked(store, root)?;
    }
    Ok(())
}

pub(super) fn recover_locked(store: &Store, root: &Path) -> Result<(), String> {
    let db = store.db();
    let mut query = db.prepare(
        "SELECT token, pending, receipt IS NOT NULL FROM agent_imports WHERE pending IS NOT NULL",
    ).map_err(error)?;
    let pending = query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })
        .map_err(error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(error)?;
    drop(query);
    for (token, pending, committed) in pending {
        let ids: Vec<String> = serde_json::from_str(&pending).map_err(error)?;
        if !uuid::Uuid::parse_str(&token).is_ok_and(|uuid| uuid.to_string() == token)
            || ids.len() > super::MAX_AGENTS
            || ids
                .iter()
                .any(|id| id.len() != 16 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err("The local agent import journal contains invalid paths.".into());
        }
        for tree in TREES {
            let parent = root.join(tree);
            if check_parent(&parent)? {
                for id in &ids {
                    clean(&parent, &token, id, committed)?;
                }
            }
        }
        db.execute(
            if committed {
                "UPDATE agent_imports SET pending=NULL WHERE token=?1"
            } else {
                "DELETE FROM agent_imports WHERE token=?1"
            },
            [&token],
        )
        .map_err(error)?;
    }
    Ok(())
}

fn clean(parent: &Path, token: &str, id: &str, committed: bool) -> Result<(), String> {
    let stage = staging(parent, token, id);
    // The journal reserved this private name before creating it. It may be empty if the
    // process stopped between mkdir and writing the ownership marker.
    if check_parent(&stage)? {
        fs::remove_dir_all(stage).map_err(error)?;
    }
    let published = parent.join(id);
    if owns(&published, token)? {
        if committed {
            fs::remove_file(published.join(OWNER)).map_err(error)?;
        } else {
            fs::remove_dir_all(published).map_err(error)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_zip_receipts_replay_with_an_empty_skipped_list() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("fixture.db")).unwrap();
        let token = uuid::Uuid::new_v4().to_string();
        let old_result = r#"{"agents":[],"channels":[],"skipped_channels":[],"warnings":[]}"#;
        store
            .db()
            .execute(
                "INSERT INTO agent_imports(token, selection, receipt) VALUES (?1, ?2, ?3)",
                params![token, r#"[["zip-agent"],[]]"#, old_result],
            )
            .unwrap();
        let receipt = replay(&store, &token, r#"[["zip-agent"],[]]"#)
            .unwrap()
            .unwrap();
        assert!(receipt.skipped.is_empty());
        assert!(replay(&store, &token, r#"{"hermes":{"default":[]}}"#).is_err());
    }

    #[test]
    fn restart_recovers_stages_and_published_directories_without_touching_other_data() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("disposable.db");
        let token = uuid::Uuid::new_v4().to_string();
        let published = "0000000000000001".to_owned();
        let other = "0000000000000002".to_owned();
        let store = Store::open(&path).unwrap();
        begin(
            &store,
            root.path(),
            &token,
            "[]",
            &[published.clone(), other.clone()],
        )
        .unwrap();
        for tree in TREES {
            stage(root.path(), &token, &published, tree).unwrap();
        }
        publish(root.path(), &token, &published).unwrap();
        let agents = root.path().join("Agents");
        fs::create_dir(staging(&agents, &token, &other)).unwrap();
        fs::create_dir(agents.join(&other)).unwrap();
        fs::write(agents.join(&other).join("keep.txt"), "keep").unwrap();
        drop(store);

        let reopened = Store::open(&path).unwrap();
        recover(&reopened, root.path()).unwrap();
        recover(&reopened, root.path()).unwrap();
        assert!(!agents.join(&published).exists());
        assert!(!root.path().join("avatars").join(&published).exists());
        assert!(!staging(&agents, &token, &other).exists());
        assert!(agents.join(&other).join("keep.txt").is_file());
        assert!(receipt(&reopened, &token).unwrap().is_none());
    }

    #[test]
    fn restart_retains_committed_workspace_and_replay_receipt() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("disposable.db");
        let token = uuid::Uuid::new_v4().to_string();
        let id = "0000000000000001".to_owned();
        let store = Store::open(&path).unwrap();
        begin(&store, root.path(), &token, "[]", std::slice::from_ref(&id)).unwrap();
        let staging = stage(root.path(), &token, &id, "Agents").unwrap();
        fs::write(staging.join("note.txt"), "keep").unwrap();
        publish(root.path(), &token, &id).unwrap();
        let mut db = store.db();
        let tx = db.transaction().unwrap();
        let agent = crate::store::Agent {
            id: id.clone(),
            ..Default::default()
        };
        Store::insert_agent_in(&tx, &agent).unwrap();
        let mut result = Receipt::default();
        result.agents.push(id.clone());
        complete(&tx, &token, &result).unwrap();
        tx.commit().unwrap();
        drop(db);
        drop(store);

        let reopened = Store::open(&path).unwrap();
        recover(&reopened, root.path()).unwrap();
        let published = root.path().join("Agents").join(&id);
        assert_eq!(fs::read(published.join("note.txt")).unwrap(), b"keep");
        assert!(!published.join(OWNER).exists());
        assert_eq!(
            receipt(&reopened, &token).unwrap().unwrap().1.agents,
            vec![id]
        );
    }
}
