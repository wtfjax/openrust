//! Read-only preview of the local data eligible for instance transfer.

use crate::skills::{MANAGED_FOLDERS, collapse_transfer_skill_packs, safe_file, symlink};
use crate::store::Store;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs::{self, Metadata, ReadDir};
use std::io;
use std::path::Path;

const MAX_AGENTS: usize = 500;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
// The backup's agent roster order and memory projection, with only public profile fields.
// In particular, no provider credentials, conversation rows or routine instructions are loaded.
const AGENTS_SQL: &str = "
    WITH roster AS (
        SELECT id, name, workspace, position, created_at,
               CASE WHEN json_valid(meta) THEN meta ELSE '{}' END AS profile
        FROM agents
    )
    SELECT id, name, workspace, json_object(
               'title', profile -> '$.title',
               'avatarSeed', profile -> '$.avatarSeed',
               'avatarHue', profile -> '$.avatarHue',
               'avatar', json_object('version', profile -> '$.avatar.version',
                                     'type', profile -> '$.avatar.type')
           ), (SELECT COUNT(*) FROM routines WHERE agent_id=roster.id)
    FROM roster ORDER BY position, created_at
";

struct Profile {
    id: String,
    name: String,
    workspace: String,
    fields: Map<String, Value>,
    routines: i64,
    memories: i64,
}

fn require_local(server: Option<&Value>) -> Result<(), String> {
    match server.and_then(crate::agent_profile::identifier) {
        Some(crate::ob::LOCAL_SERVER) => Ok(()),
        Some(_) => {
            Err("Instance transfer summaries are only available on the local server.".into())
        }
        None => Err("A valid serverId is required.".into()),
    }
}

pub(crate) fn summary(store: &Store, server: Option<&Value>) -> Result<Value, String> {
    require_local(server)?;
    // Release the database lock before enumerating workspace metadata.
    let profiles = roster(&store.db())?;
    Ok(json!({"agents": profiles.iter().map(agent_summary).collect::<Vec<_>>() }))
}

fn roster(db: &Connection) -> Result<Vec<Profile>, String> {
    const READ_ERROR: &str = "OpenRust could not read the instance transfer summary.";
    let mut statement = db.prepare(AGENTS_SQL).map_err(|_| READ_ERROR)?;
    let mut rows = statement.query([]).map_err(|_| READ_ERROR)?;
    let mut profiles = Vec::new();
    while let Some(row) = rows.next().map_err(|_| READ_ERROR)? {
        let id: String = row.get(0).map_err(|_| READ_ERROR)?;
        if crate::agent_duplicate::is_pending(&id) {
            continue;
        }
        if id.is_empty() || crate::js::len(&id) > 128 || profiles.len() == MAX_AGENTS {
            return Err("The local agent roster exceeds the instance transfer limits.".into());
        }
        let fields: String = row.get(3).map_err(|_| READ_ERROR)?;
        profiles.push(Profile {
            memories: crate::memories::count(db, &id).map_err(|_| READ_ERROR)?,
            id,
            name: row.get(1).map_err(|_| READ_ERROR)?,
            workspace: row.get(2).map_err(|_| READ_ERROR)?,
            fields: serde_json::from_str(&fields).map_err(|_| READ_ERROR)?,
            routines: row.get(4).map_err(|_| READ_ERROR)?,
        });
    }
    Ok(profiles)
}

fn agent_summary(profile: &Profile) -> Value {
    let workspace = Path::new(&profile.workspace);
    let (file_count, file_bytes) = workspace_totals(workspace).unwrap_or_default();
    let skill_count = skill_count(workspace).unwrap_or_default();
    let seed = profile.fields["avatarSeed"]
        .as_str()
        .filter(|seed| crate::ob::valid_seed(seed))
        .unwrap_or(&profile.id);
    let hue = profile.fields["avatarHue"].as_f64().and_then(|hue| {
        [0, 30, 55, 100, 150, 185, 215, 245, 280, 320]
            .into_iter()
            .find(|n| f64::from(*n) == hue)
    });
    json!({
        "id": profile.id,
        "name": crate::js::slice(&profile.name, 80),
        "title": crate::js::slice(profile.fields["title"].as_str().unwrap_or(""), 120),
        "avatarSeed": seed,
        "avatarHue": hue,
        "avatarUrl": crate::agent_duplicate::avatar_url(&profile.id, &profile.fields),
        "skillCount": skill_count,
        "routineCount": profile.routines,
        "memoryCount": profile.memories,
        "fileCount": file_count,
        "fileBytes": file_bytes,
    })
}

fn missing_as_none<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn regular_metadata(path: &Path) -> io::Result<Option<Metadata>> {
    Ok(missing_as_none(fs::symlink_metadata(path))?.filter(|metadata| !symlink(metadata)))
}

fn directory_entries(path: &Path) -> io::Result<Option<ReadDir>> {
    if regular_metadata(path)?.is_some_and(|metadata| metadata.is_dir()) {
        return missing_as_none(fs::read_dir(path));
    }
    Ok(None)
}

fn workspace_totals(root: &Path) -> io::Result<(u64, u64)> {
    let (mut count, mut bytes) = (0u64, 0u64);
    let mut pending = vec![(root.to_owned(), String::new())];
    while let Some((directory, prefix)) = pending.pop() {
        for entry in directory_entries(&directory)?.into_iter().flatten() {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !safe_file(&name) {
                continue;
            }
            let relative = format!("{prefix}{name}");
            if relative.eq_ignore_ascii_case(".openbot")
                || MANAGED_FOLDERS
                    .iter()
                    .any(|folder| relative.eq_ignore_ascii_case(folder))
            {
                continue;
            }
            let path = entry.path();
            let Some(metadata) = regular_metadata(&path)? else {
                continue;
            };
            if metadata.is_dir() {
                pending.push((path, format!("{relative}/")));
            } else if metadata.is_file() {
                count = (count + 1).min(MAX_SAFE_INTEGER);
                bytes = bytes.saturating_add(metadata.len()).min(MAX_SAFE_INTEGER);
            }
        }
    }
    Ok((count, bytes))
}

fn skill_count(root: &Path) -> io::Result<usize> {
    if !regular_metadata(root)?.is_some_and(|metadata| metadata.is_dir()) {
        return Ok(0);
    }
    let mut slugs = BTreeSet::new();
    for folder in MANAGED_FOLDERS {
        let (provider, skills) = folder.split_once('/').expect("managed skill folder");
        let provider = root.join(provider);
        if !regular_metadata(&provider)?.is_some_and(|metadata| metadata.is_dir()) {
            continue;
        }
        for entry in directory_entries(&provider.join(skills))?
            .into_iter()
            .flatten()
        {
            let entry = entry?;
            let Ok(slug) = entry.file_name().into_string() else {
                continue;
            };
            if slugs.contains(&slug) || !safe_file(&slug) {
                continue;
            }
            let (mut has_document, mut managed) = (false, false);
            for item in directory_entries(&entry.path())?.into_iter().flatten() {
                let item = item?;
                match item.file_name().to_str() {
                    Some("SKILL.md") => {
                        has_document = regular_metadata(&item.path())?.is_some_and(|m| m.is_file());
                    }
                    Some(".openbot-managed.json" | ".openbot-managed") => {
                        managed = regular_metadata(&item.path())?.is_some_and(|m| m.is_file());
                        if managed {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if has_document && !managed {
                slugs.insert(slug);
            }
        }
    }
    collapse_transfer_skill_packs(root, &mut slugs);
    Ok(slugs.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_file(root: &Path, name: &str, contents: &[u8]) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn counts_eligible_workspace_files_and_folds_skill_pack_children() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = &temp.path().join("agent");
        for (name, bytes) in [("notes.txt", &b"abc"[..]), ("docs/empty.txt", &b""[..])] {
            fixture_file(workspace, name, bytes);
        }
        for name in [
            ".env.fixture",
            "docs/example-private-key.txt",
            "docs/ARCHIVE.ZIP",
            ".git/config",
            "docs/node_modules/module.js",
            ".openbot/internal.txt",
            ".agents/skills/pack/SKILL.md",
            ".agents/skills/pack-child/SKILL.md",
            ".claude/skills/pack/SKILL.md",
            ".claude/skills/local/SKILL.md",
            ".agents/skills/managed/SKILL.md",
            ".agents/skills/managed/.openbot-managed.json",
            ".agents/skills/incomplete/readme.md",
        ] {
            fixture_file(workspace, name, b"synthetic");
        }
        fixture_file(
            workspace,
            ".openbot/skills-lock.json",
            br#"{"skills":{"fixture":{"slug":"pack","folders":["pack-child"]}}}"#,
        );
        assert_eq!(workspace_totals(workspace).unwrap(), (2, 3));
        assert_eq!(skill_count(workspace).unwrap(), 2);
        assert_eq!(
            workspace_totals(&temp.path().join("absent")).unwrap(),
            (0, 0)
        );
    }

    #[test]
    fn projects_only_public_profile_fields_and_per_agent_totals() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE agents (id TEXT, name TEXT, workspace TEXT, position INTEGER,
                                  created_at INTEGER, meta TEXT, api_key TEXT);
             CREATE TABLE routines (agent_id TEXT, active INTEGER, instruction TEXT);
             CREATE TABLE projection_agent_memories (agent_id TEXT, body TEXT);
             INSERT INTO agents VALUES ('first', 'First', '', 0, 2, 'legacy', 'synthetic-key');
             INSERT INTO routines VALUES ('first', 1, 'synthetic body'), ('first', 0, 'inactive');
             INSERT INTO projection_agent_memories VALUES ('first', 'synthetic memory');",
        )
        .unwrap();
        let profile = json!({
            "title": "Second agent", "avatarSeed": "second-avatar", "avatarHue": 30,
            "customEnvironment": "synthetic environment",
        });
        db.execute(
            "INSERT INTO agents VALUES ('second', 'Second', '', 1, 1, ?1, 'synthetic-key')",
            [profile.to_string()],
        )
        .unwrap();
        let agents: Vec<_> = roster(&db).unwrap().iter().map(agent_summary).collect();
        assert_eq!(
            agents,
            vec![
                json!({"id":"first", "name":"First", "title":"", "avatarSeed":"first",
                "avatarHue":null, "avatarUrl":null, "routineCount":2, "memoryCount":1,
                "fileCount":0, "fileBytes":0, "skillCount":0}),
                json!({"id":"second", "name":"Second", "title":"Second agent", "avatarSeed":"second-avatar",
                "avatarHue":30, "avatarUrl":null, "routineCount":0, "memoryCount":0,
                "fileCount":0, "fileBytes":0, "skillCount":0}),
            ]
        );
    }

    #[test]
    fn requires_the_local_server_before_reading() {
        assert!(require_local(Some(&json!("local"))).is_ok());
        assert!(require_local(Some(&json!("remote"))).is_err());
        assert!(require_local(Some(&Value::Null)).is_err());
        assert!(require_local(None).is_err());
    }
}
