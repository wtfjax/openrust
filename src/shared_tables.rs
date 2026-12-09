//! Read and manage the separate local shared database used by OpenBot's agents.

use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde_json::{Value, json};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// coverage-partial: shared:list-tables — lista tabelas, responsáveis e contagens locais no banco do OpenBot; falta consultar servidores remotos com a capacidade de tabelas compartilhadas.
const LIST: &str = "shared:list-tables";
// coverage-partial: shared:delete-table — remove uma tabela local e seu registro de propriedade na mesma transação; falta a operação nos servidores remotos.
const DELETE: &str = "shared:delete-table";
const UNAVAILABLE: &str = "Shared data is unavailable.";
const LOCAL_ONLY: &str = "Shared data is managed on the computer that runs these agents.";
const INVALID: &str = "Invalid table deletion request.";
const DATABASE: &str = "agent-data.db";
const METADATA: &str = "openbot_metadata";
const SCHEMA_VERSION: i64 = 1;
const MAX_NAME: usize = 64;
const MAX_OWNER: usize = 128;
const ROW_LIMIT: i64 = 500;

fn unavailable(_: impl std::fmt::Display) -> String {
    UNAVAILABLE.into()
}

fn database(root: &Path, mode: OpenFlags) -> Result<Option<Connection>, String> {
    let directory = root.join("Data");
    let path = directory.join(DATABASE);
    crate::skills::check_package_paths(root, &path).map_err(unavailable)?;
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => (),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        _ => return Err(UNAVAILABLE.into()),
    }
    for ending in ["-wal", "-shm", "-journal"] {
        let sidecar = directory.join(format!("{DATABASE}{ending}"));
        crate::skills::check_package_paths(root, &sidecar).map_err(unavailable)?;
        match std::fs::symlink_metadata(sidecar) {
            Ok(metadata) if metadata.is_file() => (),
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            _ => return Err(UNAVAILABLE.into()),
        }
    }
    let mut db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(unavailable)?;
    db.busy_timeout(Duration::from_secs(2))
        .map_err(unavailable)?;
    db.pragma_update(None, "trusted_schema", false)
        .map_err(unavailable)?;
    db.pragma_update(None, "foreign_keys", true)
        .map_err(unavailable)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    db.progress_handler(1_000, Some(move || Instant::now() >= deadline))
        .map_err(unavailable)?;
    Ok(Some(db))
}

fn schema_version(db: &Connection) -> Result<i64, String> {
    let version = db
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .map_err(unavailable)?;
    if version > SCHEMA_VERSION {
        return Err(format!(
            "A newer version of OpenBot made the shared tables file (schema {version}; this version reads {SCHEMA_VERSION})."
        ));
    }
    Ok(version)
}

fn table_names(db: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = db.prepare(
        "SELECT name FROM pragma_table_list
         WHERE schema = 'main' AND type = 'table' AND name COLLATE NOCASE <> ?1
         AND name NOT LIKE 'sqlite~_%' ESCAPE '~'
         ORDER BY name LIMIT ?2",
    )?;
    stmt.query_map((METADATA, ROW_LIMIT), |row| row.get(0))?
        .collect()
}

fn has_metadata(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name=?1)",
        [METADATA],
        |row| row.get(0),
    )
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn list(root: &Path) -> Result<Value, String> {
    let Some(mut db) = database(root, OpenFlags::SQLITE_OPEN_READ_ONLY)? else {
        return Ok(json!([]));
    };
    let tx = db.transaction().map_err(unavailable)?;
    schema_version(&tx)?;
    let has_metadata = has_metadata(&tx).map_err(unavailable)?;
    let names = table_names(&tx).map_err(unavailable)?;
    let mut tables = Vec::with_capacity(names.len());
    for name in names.into_iter().filter(|name| valid_name(name)) {
        let owner = if has_metadata {
            tx.query_row(
                "SELECT owner_agent_id FROM main.openbot_metadata WHERE table_name=?1",
                [&name],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .filter(|owner| !owner.is_empty() && crate::js::len(owner) <= MAX_OWNER)
        } else {
            None
        };
        let count = tx
            .query_row(
                &format!("SELECT COUNT(*) FROM main.{}", quote(&name)),
                [],
                |row| row.get::<_, i64>(0),
            )
            .ok();
        tables.push(json!({"name": name, "ownerAgentId": owner, "rowCount": count}));
    }
    Ok(Value::Array(tables))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && crate::js::len(name) <= MAX_NAME && !name.contains('\0')
}

fn delete(root: &Path, name: &str) -> Result<Value, String> {
    let missing = || format!("There is no table called {name}.");
    let mut db = database(root, OpenFlags::SQLITE_OPEN_READ_WRITE)?.ok_or_else(missing)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let version = schema_version(&tx)?;
    let wanted = crate::js::trim(name).to_lowercase();
    let table = table_names(&tx)
        .map_err(unavailable)?
        .into_iter()
        .find(|table| table.to_lowercase() == wanted)
        .ok_or_else(missing)?;
    tx.execute(&format!("DROP TABLE main.{}", quote(&table)), [])
        .map_err(|error| format!("The shared table could not be deleted: {error}"))?;
    if has_metadata(&tx).map_err(unavailable)? {
        tx.execute(
            "DELETE FROM main.openbot_metadata WHERE table_name=?1",
            [&table],
        )
        .map_err(unavailable)?;
    }
    if version < SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(unavailable)?;
    }
    tx.commit().map_err(unavailable)?;
    Ok(Value::Null)
}

pub(crate) fn handle(
    root: impl FnOnce() -> PathBuf,
    channel: &str,
    payload: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    let local = server.is_none_or(|server| server.is_null() || server == crate::ob::LOCAL_SERVER);
    Some(match channel {
        LIST if local => list(&root()),
        LIST => Ok(json!([])),
        DELETE => (|| {
            let name = payload["name"]
                .as_str()
                .filter(|name| valid_name(name))
                .ok_or(INVALID)?;
            if !local {
                return Err(LOCAL_ONLY.into());
            }
            delete(&root(), name)
        })(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(root: &Path) -> Connection {
        std::fs::create_dir(root.join("Data")).unwrap();
        let db = Connection::open(root.join("Data").join(DATABASE)).unwrap();
        db.execute_batch(
            r#"CREATE TABLE openbot_metadata (table_name TEXT PRIMARY KEY, owner_agent_id TEXT NOT NULL, created_at TEXT NOT NULL);
               CREATE TABLE "Sales ""2026""" (amount INTEGER);
               CREATE TABLE keep (value TEXT);
               INSERT INTO "Sales ""2026""" VALUES (1), (2);
               INSERT INTO keep VALUES ('fixture');
               INSERT INTO openbot_metadata VALUES ('Sales "2026"', 'agent-1', 'fixture');
               CREATE VIEW ignored_view AS SELECT * FROM keep;"#,
        )
        .unwrap();
        db
    }

    #[test]
    fn lists_and_deletes_the_selected_local_table_and_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let db = fixture(dir.path());
        assert_eq!(
            list(dir.path()).unwrap(),
            json!([
                {"name": "Sales \"2026\"", "ownerAgentId": "agent-1", "rowCount": 2},
                {"name": "keep", "ownerAgentId": null, "rowCount": 1}
            ])
        );
        assert!(delete(dir.path(), "OPENBOT_METADATA").is_err());
        assert!(delete(dir.path(), "ignored_view").is_err());
        assert!(delete(dir.path(), "sales\"; DROP TABLE keep; --").is_err());
        assert_eq!(delete(dir.path(), " sales \"2026\" ").unwrap(), Value::Null);
        assert_eq!(
            list(dir.path()).unwrap(),
            json!([
                {"name": "keep", "ownerAgentId": null, "rowCount": 1}
            ])
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM openbot_metadata", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(schema_version(&db).unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn missing_and_remote_databases_are_not_created_or_opened() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(list(dir.path()).unwrap(), json!([]));
        assert!(delete(dir.path(), "missing").is_err());
        assert!(!dir.path().join("Data").exists());
        let remote = Some(json!("remote"));
        let no_disk = || panic!("a remote request must not access local data");
        assert_eq!(
            handle(no_disk, LIST, &Value::Null, remote.as_ref()).unwrap(),
            Ok(json!([]))
        );
        assert_eq!(
            handle(no_disk, DELETE, &json!({"name": "keep"}), remote.as_ref()).unwrap(),
            Err(LOCAL_ONLY.into())
        );
        assert_eq!(
            handle(no_disk, DELETE, &json!({"name": "a".repeat(65)}), None).unwrap(),
            Err(INVALID.into())
        );
    }

    #[test]
    fn rejected_delete_preserves_the_table_and_future_schema_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let db = fixture(dir.path());
        db.execute_batch("CREATE TRIGGER locked_owner BEFORE DELETE ON openbot_metadata BEGIN SELECT RAISE(ABORT, 'locked'); END;").unwrap();
        assert!(delete(dir.path(), "Sales \"2026\"").is_err());
        assert_eq!(list(dir.path()).unwrap()[0]["rowCount"], 2);
        db.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(list(dir.path()).unwrap_err().contains("newer version"));
        assert!(
            delete(dir.path(), "keep")
                .unwrap_err()
                .contains("newer version")
        );
        assert_eq!(
            db.query_row("SELECT value FROM keep", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "fixture"
        );
    }
}
