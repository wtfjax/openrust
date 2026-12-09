//! Local backup and privacy-filtered diagnostics from Settings.

use crate::{
    attachments::{self, Stored},
    ipc::Backend,
    ob::Ob,
};
use chrono::Utc;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use zip::{ZipWriter, write::SimpleFileOptions};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const BACKUP_ROOT: &str = "OpenBot Backup";
const PRIVACY: &str = "Contains no conversations, URLs, email addresses, tokens, file contents, file paths, or raw error messages.";
const BACKUP_AGENT_FIELDS: &[&str] = &[
    "id",
    "provider",
    "name",
    "title",
    "description",
    "notifications",
    "model",
    "reasoningEffort",
    "threadId",
    "preview",
    "updatedAt",
    "avatarSeed",
    "avatarHue",
    "avatarUrl",
];
const DELIVERY_STATUSES: &[&str] = &[
    "queued",
    "starting",
    "running",
    "completed",
    "failed",
    "interrupted",
    "cancelled",
];

fn destination(backend: &Backend, name: &str, filter: &str, extension: &str) -> Option<PathBuf> {
    let date = Utc::now().format("%Y-%m-%d");
    let mut dialog = rfd::FileDialog::new()
        .set_file_name(format!("OpenBot-{name}-{date}.{extension}"))
        .add_filter(filter, &[extension]);
    if let Some(directory) = dirs::document_dir() {
        dialog = dialog.set_directory(directory);
    }
    if let Some(window) = backend
        .app
        .get()
        .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
    {
        dialog = dialog.set_parent(&window);
    }
    dialog.save_file()
}

pub fn handle(backend: &Backend, channel: &str) -> Option<Result<Value, String>> {
    let (name, filter, extension) = match channel {
        "maintenance:export-data" => ("backup", "ZIP archive", "zip"),
        // coverage-partial: maintenance:export-diagnostics — inclui estado e histórico do atualizador Rust; faltam histórico do Electron e sessões de controle
        "maintenance:export-diagnostics" => ("diagnostics", "JSON document", "json"),
        _ => return None,
    };
    Some((|| {
        let Some(path) = destination(backend, name, filter, extension) else {
            return Ok(json!({"saved": false}));
        };
        let root = crate::paths::root();
        if extension == "zip" {
            let manifest = backup_manifest(&backend.ob)?;
            let attachments = crate::attachments::for_backup(&backend.store)
                .map_err(|_| "OpenRust could not read the backup attachments.")?;
            write_backup(&path, &root, &manifest, &attachments)
                .map_err(|error| format!("OpenRust could not save the backup: {error}"))?;
        } else {
            let document = collect_diagnostics(backend, &root)?;
            write_atomic(&path, |file| write_json(file, &document))
                .map_err(|error| format!("OpenRust could not save diagnostics: {error}"))?;
        }
        Ok(json!({"saved": true}))
    })())
}

fn project(value: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|&key| value.get(key).map(|value| (key.to_owned(), value.clone())))
        .collect()
}

fn now() -> String {
    crate::ob::iso(crate::store::now_ms())
}

fn backup_manifest(ob: &Ob) -> Result<Value, String> {
    let mut agents = Vec::new();
    let mut memories = Vec::new();
    let mut conversations = Vec::new();
    let mut queues = Vec::new();
    for summary in array(&ob.agents()) {
        let Some(id) = summary["id"].as_str() else {
            continue;
        };
        agents.push(project(summary, BACKUP_AGENT_FIELDS));
        memories.extend(
            crate::memories::list(&ob.store.db(), id)
                .map_err(|_| "OpenRust could not read the backup memories.")?
                .iter()
                .map(|memory| memory.json(id)),
        );
        let mut snapshot = ob.snapshot(id);
        if let Some(messages) = snapshot["messages"].as_array_mut() {
            // The upstream snapshot keeps the latest 100 visible messages per agent.
            messages.drain(..messages.len().saturating_sub(100));
        }
        conversations.push(snapshot);
        queues.push(ob.queue(id));
    }
    Ok(json!({
        "schemaVersion": 4,
        "exportedAt": now(),
        "application": {"name": "OpenBot", "version": VERSION},
        "scope": {
            "includes": ["agent profiles", "agent memories", "conversation snapshots", "queues", "attachments"],
            "excludes": ["Codex credentials", "OpenCode Go key", "custom provider API keys",
                "custom agent environment values", "browser cookies", "agent workspace files"],
        },
        "agents": agents, "memories": memories, "conversations": conversations, "queues": queues,
    }))
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn collect_diagnostics(backend: &Backend, root: &Path) -> Result<Value, String> {
    let status = crate::status::status(&backend.store, &backend.detected);
    let queues: Vec<_> = array(&backend.ob.agents())
        .iter()
        .filter_map(|agent| agent["id"].as_str())
        .map(|id| backend.ob.queue(id))
        .collect();
    let servers = crate::mcp_servers::handle(
        &backend.store,
        "servers:mcp:list",
        &Value::Null,
        &Value::Null,
    )
    .transpose()?
    .unwrap_or(Value::Null);
    #[cfg(windows)]
    let tab_count =
        crate::browser_runtime::handle(backend, "browser:list-tabs", &Value::Null, None, "main")
            .and_then(Result::ok)
            .and_then(|tabs| tabs.as_array().map(Vec::len));
    #[cfg(not(windows))]
    let tab_count = None;
    let metrics = crate::machine_metrics::read(root);
    Ok(diagnostics(
        &status,
        &queues,
        array(&servers),
        tab_count,
        &metrics,
        &backend.updates,
    ))
}

fn identifier(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    })
}

fn diagnostics(
    status: &Value,
    queues: &[Value],
    servers: &[Value],
    tab_count: Option<usize>,
    metrics: &Value,
    updates: &crate::updates::Updates,
) -> Value {
    let queue_counts: Vec<_> = queues
        .iter()
        .map(|queue| {
            let counts: Map<_, _> = DELIVERY_STATUSES
                .iter()
                .map(|&state| {
                    let count = array(&queue["deliveries"])
                        .iter()
                        .filter(|delivery| delivery["status"] == state)
                        .count();
                    (state.to_owned(), json!(count))
                })
                .collect();
            json!({"agentId": identifier(&queue["agentId"]), "deliveries": counts})
        })
        .collect();
    let servers: Vec<_> = servers.iter().map(|server| json!({
        "mcpServerId": identifier(&server["id"]),
        "transport": server["transport"].as_str().filter(|value| matches!(*value, "stdio" | "http")),
        "enabled": server["enabled"].as_bool().unwrap_or(false),
    })).collect();
    let version = status["cliVersion"]
        .as_str()
        .and_then(|version| version.split(['-', '+']).next())
        .filter(|version| {
            version.len() <= 32
                && version.split('.').count() >= 2
                && version.split('.').all(|component| {
                    !component.is_empty() && component.bytes().all(|byte| byte.is_ascii_digit())
                })
        });
    let capabilities = ["chat", "browser", "computerUse"]
        .map(|key| {
            let value = status["capabilities"][key]
                .as_str()
                .filter(|value| matches!(*value, "ready" | "unavailable" | "setup-required"));
            (key.to_owned(), json!(value))
        })
        .into_iter()
        .collect::<Map<_, _>>();
    let sample: Map<_, _> = [
        "diskUsedBytes",
        "diskFreeBytes",
        "diskTotalBytes",
        "memoryAvailableBytes",
        "memoryTotalBytes",
        "cpuPercent",
        "cpuMillicores",
    ]
    .into_iter()
    .map(|key| (key.to_owned(), json!(metrics[key].as_u64())))
    .collect();
    json!({
        "schemaVersion": 4,
        "generatedAt": now(),
        "application": {"version": VERSION, "packaged": !cfg!(debug_assertions),
            "platform": if cfg!(windows) { "win32" } else if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS },
            "architecture": match std::env::consts::ARCH { "x86_64" => "x64", "aarch64" => "arm64", "x86" => "ia32", arch => arch },
            "osRelease": null, "electron": null, "chromium": null, "node": null},
        "agent": {
            "phase": status["phase"].as_str().filter(|phase| matches!(*phase, "starting" | "ready" | "blocked")),
            "cliVersion": version,
            "authentication": status["auth"]["kind"].as_str().filter(|kind| *kind == "unknown"),
            "capabilities": capabilities, "fullAccess": status["fullAccess"].as_bool(),
            "agentCount": queues.len(), "queues": queue_counts,
        },
        "mcpServers": {"count": servers.len(), "enabledCount": servers.iter().filter(|server| server["enabled"] == true).count(), "servers": servers},
        "browser": {"tabCount": tab_count, "activeControlCount": null},
        "resources": {"device": null, "sampleIntervalMs": null, "lastSample": sample,
            "lastStallProfile": null, "today": null, "previousDay": null},
        "update": updates.diagnostics(),
        "trace": [],
        "privacy": PRIVACY,
    })
}

fn write_json(mut target: impl Write, document: &Value) -> io::Result<()> {
    serde_json::to_writer_pretty(&mut target, document)?;
    target.write_all(b"\n")
}

fn write_atomic(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let candidate = path.with_file_name(format!(".openbot-export-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&candidate)?;
    let result = write(&mut file).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| fs::rename(&candidate, path));
    if result.is_err() {
        let _ = fs::remove_file(candidate);
    }
    result
}

fn archive_segment(value: &str) -> String {
    static INVALID: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"[^\p{L}\p{M}\p{N}._ -]+").expect("valid attachment name pattern")
    });
    let base = value.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned = INVALID.replace_all(base, "-");
    let segment: String = cleaned.trim_start_matches('.').chars().take(120).collect();
    if segment.is_empty() {
        "item".to_owned()
    } else {
        segment
    }
}

fn managed_file(transfers: &Path, attachment: &Stored) -> io::Result<Option<File>> {
    let path = match fs::canonicalize(&attachment.path) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !path.starts_with(transfers) || !fs::metadata(&path)?.is_file() {
        return Ok(None);
    }
    File::open(path).map(Some)
}

fn copy_attachment(mut file: File, output: &mut impl Write, attachment: &Stored) -> io::Result<()> {
    let mut digest = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > attachment.size {
            break;
        }
        digest.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
    }
    if size != attachment.size || format!("{:x}", digest.finalize()) != attachment.sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "A managed attachment changed after it was stored.",
        ));
    }
    Ok(())
}

fn write_backup(
    path: &Path,
    root: &Path,
    manifest: &Value,
    message_files: &[(i64, i64, Stored)],
) -> io::Result<()> {
    write_atomic(path, |file| {
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o600);
        zip.start_file(format!("{BACKUP_ROOT}/openbot-data.json"), options)?;
        write_json(&mut zip, manifest)?;
        // A redirected transfer root must not let the backup read unrelated trees.
        let transfers = root.canonicalize().and_then(|root| {
            let expected = root.join("Shared").join("Transfers");
            expected
                .canonicalize()
                .map(|path| (path == expected).then_some(path))
        });
        match transfers {
            Ok(Some(transfers)) => {
                for (index, queue, attachment) in message_files {
                    let Some(source) = managed_file(&transfers, attachment)? else {
                        continue;
                    };
                    let id = archive_segment(&attachment.id);
                    let name = archive_segment(&attachment.name);
                    zip.start_file(
                        format!("{BACKUP_ROOT}/attachments/{index}-q{queue}/{id}-{name}"),
                        options.large_file(attachment.size >= u64::from(u32::MAX)),
                    )?;
                    copy_attachment(source, &mut zip, attachment)?;
                }
                for asset in attachments::generated_for_backup(&transfers)? {
                    // Upstream omits missing or corrupt generated files before starting an entry.
                    match attachments::copy_verified(&asset, &mut io::sink()) {
                        Ok(()) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                            ) =>
                        {
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                    let name = archive_segment(&asset.name);
                    zip.start_file(
                        format!("{BACKUP_ROOT}/attachments/generated/{}-{name}", asset.id),
                        options,
                    )?;
                    // A change during the second read discards the entire temporary ZIP.
                    attachments::copy_verified(&asset, &mut zip)?;
                }
            }
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        zip.finish()?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        runtime::Runtime,
        store::{Agent, Store},
    };
    use std::sync::Arc;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("openrust-exports-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn stored(id: &str, path: PathBuf, bytes: &[u8]) -> Stored {
        fs::write(&path, bytes).unwrap();
        Stored {
            id: id.into(),
            name: "../amostra!.txt".into(),
            path,
            size: bytes.len() as u64,
            mime_type: "text/plain".into(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
        }
    }

    fn generated(transfers: &Path, name: &str, bytes: &[u8], mime: &str, size: u64) -> Stored {
        let id = uuid::Uuid::new_v4().to_string();
        let directory = transfers.join("generated").join(&id);
        fs::create_dir_all(&directory).unwrap();
        let attachment = stored(&id, directory.join(name), bytes);
        write_json(
            File::create(directory.join(".openbot-transfer.json")).unwrap(),
            &json!({
                "version": 2, "kind": "generated-attachment", "generatedAttachmentId": id,
                "attachments": [{
                    "id": id, "name": name, "relativePath": name, "mimeType": mime,
                    "size": size, "sha256": attachment.sha256,
                }]
            }),
        )
        .unwrap();
        attachment
    }

    #[test]
    fn backup_includes_only_valid_kept_media_under_the_v4_generated_path() {
        let fixture = Fixture::new();
        let transfers = fixture.0.join("Shared").join("Transfers");
        let image = generated(&transfers, "imagem!.png", b"fixture image", "image/png", 13);
        let audio = generated(&transfers, "audio.wav", b"fixture audio", "audio/wav", 13);
        let corrupt = generated(&transfers, "changed.png", b"original", "image/png", 8);
        fs::write(corrupt.path, b"modified").unwrap();
        generated(
            &transfers,
            "large.mp4",
            b"x",
            "video/mp4",
            crate::workspace_files::FILE_BYTES + 1,
        );
        generated(
            &transfers,
            "credentials.json",
            b"PRIVATE",
            "application/json",
            7,
        );
        let loose = transfers
            .join("generated")
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&loose).unwrap();
        fs::write(loose.join("unregistered.png"), b"PRIVATE").unwrap();
        fs::write(transfers.join("local.openbot-workflow.json"), b"PRIVATE").unwrap();

        let candidates =
            attachments::generated_for_backup(&transfers.canonicalize().unwrap()).unwrap();
        assert_eq!(candidates.len(), 3);
        let path = fixture.0.join("backup.zip");
        let manifest = json!({"schemaVersion": 4, "scope": {"includes": ["attachments"]}});
        write_backup(&path, &fixture.0, &manifest, &[]).unwrap();
        let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let archived_manifest: Value =
            serde_json::from_reader(zip.by_name("OpenBot Backup/openbot-data.json").unwrap())
                .unwrap();
        assert_eq!(archived_manifest, manifest);
        assert_eq!(zip.len(), 3);
        for (attachment, name, expected) in [
            (image, "imagem-.png", b"fixture image"),
            (audio, "audio.wav", b"fixture audio"),
        ] {
            let mut contents = Vec::new();
            zip.by_name(&format!(
                "OpenBot Backup/attachments/generated/{}-{name}",
                attachment.id
            ))
            .unwrap()
            .read_to_end(&mut contents)
            .unwrap();
            assert_eq!(&contents, expected);
        }
    }

    #[test]
    fn backup_keeps_the_v4_layout_and_only_referenced_managed_attachments() {
        let fixture = Fixture::new();
        let transfers = fixture.0.join("Shared").join("Transfers");
        fs::create_dir_all(&transfers).unwrap();
        let store = Arc::new(Store::memory());
        let runtime = Runtime::start(store.clone(), Arc::new(|_| {}));
        let ob = Ob::new(store.clone(), runtime, Arc::new(|_, _| {}));
        store
            .insert_agent(&Agent {
                id: "agent-fixture".into(),
                name: "Agente de teste".into(),
                provider: "codex".into(),
                paused: true,
                workspace: "PRIVATE_WORKSPACE".into(),
                api_key: "PRIVATE_API_KEY".into(),
                meta: json!({"title": "Teste", "additionalFolders": ["PRIVATE_FOLDER"]})
                    .to_string(),
                ..Agent::default()
            })
            .unwrap();
        store.add_message_ext(
            "agent-fixture",
            "user",
            "user",
            "Pergunta de teste",
            Some("q10"),
        );
        let queued = store.enqueue("agent-fixture", "user", "user", "Mensagem na fila");
        let managed = stored("attachment-1", transfers.join("managed.txt"), b"fixture");
        let outside = stored(
            "attachment-2",
            fixture.0.join("private.txt"),
            b"PRIVATE_FILE",
        );
        let orphan = stored(
            "attachment-3",
            transfers.join("orphan.txt"),
            b"PRIVATE_ORPHAN",
        );
        {
            let db = store.db();
            db.execute("INSERT INTO projection_agent_memories
                (agent_id, memory_id, text, normalized_text, origin, created_at, updated_at, last_event_sequence)
                VALUES ('agent-fixture', 'memory', 'Memória de teste', 'memória de teste', 'manual', '2026-01-01', '2026-01-01', 1)", []).unwrap();
            for (queue_id, attachment) in [(10, &managed), (queued, &outside), (99, &orphan)] {
                db.execute("INSERT INTO attachments
                      (id, agent_id, queue_id, position, name, size, mime_type, path, sha256, created_at)
                      VALUES (?1, 'agent-fixture', ?2, 0, ?3, ?4, ?5, ?6, ?7, 0)",
                    rusqlite::params![attachment.id, queue_id, attachment.name, attachment.size as i64,
                        attachment.mime_type, attachment.path.to_str().unwrap(), attachment.sha256]).unwrap();
            }
        }
        let manifest = backup_manifest(&ob).unwrap();
        let attachments = crate::attachments::for_backup(&store).unwrap();
        assert_eq!(attachments.len(), 2);
        let path = fixture.0.join("backup.zip");
        write_backup(&path, &fixture.0, &manifest, &attachments).unwrap();
        let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let manifest_file = zip.by_name("OpenBot Backup/openbot-data.json").unwrap();
        let manifest: Value = serde_json::from_reader(manifest_file).unwrap();
        assert_eq!(manifest["schemaVersion"], 4);
        assert_eq!(manifest["agents"][0]["title"], "Teste");
        assert_eq!(manifest["memories"][0]["text"], "Memória de teste");
        assert_eq!(
            manifest["conversations"][0]["messages"][0]["text"],
            "Pergunta de teste"
        );
        assert_eq!(
            manifest["queues"][0]["deliveries"][0]["text"],
            "Mensagem na fila"
        );
        assert!(!manifest.to_string().contains("PRIVATE_"));
        assert_eq!(zip.len(), 2);
        let mut contents = Vec::new();
        zip.by_name("OpenBot Backup/attachments/1-q10/attachment-1-amostra-.txt")
            .unwrap()
            .read_to_end(&mut contents)
            .unwrap();
        assert_eq!(contents, b"fixture");
    }

    #[test]
    fn backup_preserves_existing_destination_if_attachment_changes() {
        let fixture = Fixture::new();
        let transfers = fixture.0.join("Shared").join("Transfers");
        fs::create_dir_all(&transfers).unwrap();
        let attachment = stored("attachment-1", transfers.join("managed.txt"), b"original");
        let path = fixture.0.join("backup.zip");
        fs::write(&path, b"an earlier backup").unwrap();
        fs::write(&attachment.path, b"modified").unwrap();
        let error = write_backup(&path, &fixture.0, &json!({}), &[(1, 1, attachment)]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&path).unwrap(), b"an earlier backup");
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 2);
    }

    #[test]
    fn diagnostics_uses_only_allowlisted_values() {
        let fixture = Fixture::new();
        let private = "https://person@example.test/PRIVATE_TOKEN";
        let status = json!({"phase": "ready", "cliVersion": "3.4.5-test", "auth": {"kind": "unknown", "email": private},
            "capabilities": {"chat": "ready", "browser": private}, "fullAccess": true, "error": private});
        let queues = [json!({"agentId": "agent-fixture", "deliveries": [
            {"status": "queued", "text": private}, {"status": "queued"}, {"status": "failed", "error": private},
        ]})];
        let servers = [
            json!({"id": "mcp-fixture", "transport": "http", "enabled": true,
            "url": private, "headers": [{"value": private}], "path": private}),
        ];
        let metrics = json!({"cpuPercent": 32, "memoryTotalBytes": private, "device": private});
        let updates = crate::updates::Updates::default();
        let document = diagnostics(&status, &queues, &servers, Some(2), &metrics, &updates);
        let path = fixture.0.join("diagnostics.json");
        fs::write(&path, b"an earlier report").unwrap();
        write_atomic(&path, |file| write_json(file, &document)).unwrap();
        let bytes = fs::read(path).unwrap();
        assert!(bytes.ends_with(b"\n"));
        let document: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(document["schemaVersion"], 4);
        assert_eq!(document["agent"]["cliVersion"], "3.4.5");
        assert_eq!(document["agent"]["queues"][0]["deliveries"]["queued"], 2);
        assert_eq!(document["agent"]["queues"][0]["deliveries"]["failed"], 1);
        assert_eq!(
            document["mcpServers"]["servers"][0],
            json!({"mcpServerId": "mcp-fixture", "transport": "http", "enabled": true})
        );
        assert_eq!(document["browser"]["tabCount"], 2);
        assert_eq!(document["resources"]["lastSample"]["cpuPercent"], 32);
        assert_eq!(document["update"]["phase"], "idle");
        assert_eq!(document["update"]["history"], json!([]));
        assert!(!document.to_string().contains(private));
    }
}
