//! Local delivery of a chat attachment selected in the conversation.

use super::{COLUMNS, FILE_BYTES, Stored, UNAVAILABLE, owned_file, row, safe_file_name};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

// coverage-partial: agent:attachment-download — progresso no salvamento individual local; a interface original acompanha apenas transferências remotas
pub(super) const EVENT: &str = "agent:attachment-download";

pub(super) fn require_local(server: Option<&Value>) -> Result<(), String> {
    if server.is_some_and(|id| id.as_str() != Some(crate::ob::LOCAL_SERVER)) {
        return Err("Attachment download is only available on the local server.".into());
    }
    Ok(())
}

pub(super) fn message_attachment(db: &Connection, root: &Path, id: &str) -> Option<Stored> {
    // A pending delivery owns its files before it appears in messages. In both cases
    // the attachment and message must share the same lane, including when moved to a task.
    let mut attachment = db
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM attachments a WHERE a.id = ?1
                 AND (
                    EXISTS (SELECT 1 FROM agents WHERE id = a.agent_id)
                    OR EXISTS (SELECT 1 FROM agent_tasks t JOIN agents p ON p.id = t.agent_id
                               WHERE t.id = a.agent_id)
                 )
                 AND (
                    EXISTS (SELECT 1 FROM messages m
                            WHERE m.agent_id = a.agent_id AND m.ext_id = 'q' || a.queue_id)
                    OR EXISTS (SELECT 1 FROM queue q
                               WHERE q.agent_id = a.agent_id AND q.id = a.queue_id)
                 )"
            ),
            [id],
            row,
        )
        .ok()?;
    let relative = attachment.path.strip_prefix(root).ok()?;
    let container = relative.parent()?.to_str()?;
    if relative.file_name()?.to_str()? != attachment.name {
        return None;
    }
    attachment.path = owned_file(root, container, &attachment.name)?;
    Some(attachment)
}

pub(super) fn save(
    load: impl Fn() -> Option<Stored>,
    pick: impl FnOnce(&str) -> Option<PathBuf>,
    mut emit: impl FnMut(Value),
) -> Result<(), String> {
    let initial = load().ok_or(UNAVAILABLE)?;
    let suggested = safe_file_name(&initial.name);
    let Some(destination) = pick(if suggested.is_empty() {
        "attachment"
    } else {
        &suggested
    }) else {
        return Ok(());
    };
    let attachment = load()
        .filter(|current| current.path == initial.path && current.sha256 == initial.sha256)
        .ok_or(UNAVAILABLE)?;
    let total = attachment.size;
    if total > FILE_BYTES {
        return Err("A file exceeds the 100 MB limit.".into());
    }
    if destination
        .canonicalize()
        .is_ok_and(|path| path == attachment.path)
    {
        return Err("Choose a different destination for the attachment.".into());
    }

    let mut progress = |received| {
        emit(json!({
            "serverId": crate::ob::LOCAL_SERVER,
            "attachmentId": attachment.id,
            "received": received,
            "total": total,
        }));
    };
    let candidate =
        destination.with_file_name(format!(".openbot-download-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&candidate).map_err(|e| e.to_string())?;
    if total > 0 {
        progress(0);
    }
    let mut last = 0;
    let result = super::copy_verified_with_progress(&attachment, &mut file, |received| {
        if received < total && received - last >= 1024 * 1024 {
            progress(received);
            last = received;
        }
    })
    .and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| fs::rename(&candidate, destination));
    if let Err(error) = result {
        let _ = fs::remove_file(candidate);
        return Err(error.to_string());
    }
    progress(total);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    struct Fixture {
        dir: PathBuf,
        root: PathBuf,
        source: PathBuf,
        db: Connection,
    }

    impl Fixture {
        fn new(bytes: &[u8]) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("openrust-chat-download-{}", uuid::Uuid::new_v4()));
            let root = dir.join("Transfers");
            let container = root.join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(&container).unwrap();
            let source = container.join("example.txt");
            fs::write(&source, bytes).unwrap();
            let db = Connection::open_in_memory().unwrap();
            super::super::migrate(&db);
            db.execute_batch(
                "CREATE TABLE agents (id TEXT PRIMARY KEY);
                 CREATE TABLE agent_tasks (id TEXT PRIMARY KEY, agent_id TEXT);
                 CREATE TABLE messages (agent_id TEXT, ext_id TEXT);
                 CREATE TABLE queue (id INTEGER PRIMARY KEY, agent_id TEXT);
                 INSERT INTO agents VALUES ('owner'), ('other');
                 INSERT INTO messages VALUES ('owner', 'q7');",
            )
            .unwrap();
            db.execute(
                "INSERT INTO attachments VALUES ('file-1', 'owner', 7, 0, 'example.txt', ?1, 'text/plain', ?2, ?3, 0)",
                params![bytes.len() as i64, source.to_str().unwrap(), super::super::sha256_hex(bytes)],
            )
            .unwrap();
            Self {
                dir,
                root,
                source,
                db,
            }
        }

        fn attachment(&self) -> Option<Stored> {
            message_attachment(&self.db, &self.root, "file-1")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn local_download_saves_exact_bytes_and_reports_progress() {
        let bytes = vec![b'x'; 2 * 1024 * 1024 + 1];
        let fixture = Fixture::new(&bytes);
        let target = fixture.dir.join("saved.txt");
        let mut events = Vec::new();
        save(
            || fixture.attachment(),
            |name| {
                assert_eq!(name, "example.txt");
                Some(target.clone())
            },
            |value| events.push(value),
        )
        .unwrap();
        assert_eq!(fs::read(target).unwrap(), bytes);
        assert_eq!(
            events,
            [0, 1024 * 1024, 2 * 1024 * 1024, bytes.len()]
                .map(|received| json!({
                    "serverId": "local", "attachmentId": "file-1", "received": received, "total": bytes.len()
                }))
        );
    }

    #[test]
    fn local_download_requires_a_message_and_a_live_owner() {
        let fixture = Fixture::new(b"synthetic");
        fixture
            .db
            .execute("UPDATE messages SET agent_id = 'other'", [])
            .unwrap();
        assert!(save(|| fixture.attachment(), |_| panic!(), |_| panic!()).is_err());
        fixture
            .db
            .execute_batch(
                "INSERT INTO agent_tasks VALUES ('task', 'owner');
                 INSERT INTO queue VALUES (7, 'task');
                 UPDATE attachments SET agent_id = 'task';",
            )
            .unwrap();
        assert!(fixture.attachment().is_some());
        fixture
            .db
            .execute("DELETE FROM agents WHERE id = 'owner'", [])
            .unwrap();
        assert!(fixture.attachment().is_none());
        assert!(require_local(Some(&json!("joined"))).is_err());
    }

    #[test]
    fn local_download_cancels_and_preserves_destination_on_failed_verification() {
        let fixture = Fixture::new(b"original");
        save(|| fixture.attachment(), |_| None, |_| panic!()).unwrap();
        let target = fixture.dir.join("saved.txt");
        fs::write(&target, b"previous").unwrap();
        fs::write(&fixture.source, b"modified").unwrap();
        let mut received = Vec::new();
        assert!(
            save(
                || fixture.attachment(),
                |_| Some(target.clone()),
                |value| received.push(value["received"].as_u64().unwrap()),
            )
            .is_err()
        );
        assert_eq!(received, [0]);
        assert_eq!(fs::read(&target).unwrap(), b"previous");
        assert_eq!(fs::read_dir(&fixture.dir).unwrap().count(), 2);

        // Recheck ownership after the save dialog returns.
        assert!(
            save(
                || fixture.attachment(),
                |_| {
                    fixture.db.execute("DELETE FROM messages", []).unwrap();
                    Some(target.clone())
                },
                |_| panic!(),
            )
            .is_err()
        );
        assert_eq!(fs::read(target).unwrap(), b"previous");
    }

    #[test]
    fn local_download_rejects_a_path_outside_the_transfer_container() {
        let fixture = Fixture::new(b"valid source");
        let outside = fixture.dir.join("example.txt");
        fs::write(&outside, b"unrelated data").unwrap();
        fixture
            .db
            .execute(
                "UPDATE attachments SET path = ?1",
                [outside.to_str().unwrap()],
            )
            .unwrap();
        assert!(fixture.attachment().is_none());
    }
}
