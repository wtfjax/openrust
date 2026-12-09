//! Storage usage (backend/storage-usage.ts, database/storage-usage-queries.ts and the local side of
//! main/ipc/storage-handlers.ts): what the files a chat, an agent or the whole machine keep take
//! on disk, for the chat Files panel, the agent's storage and Settings > Storage.
//!
//! OpenRust keeps one conversation per agent (its `threadId`) and its files are the attachments
//! of sent and queued messages, so the stored files are the `attachments` rows. A file is placed in
//! a conversation once its message is in the chat.

use crate::ipc::Backend;
use crate::store::Store;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const FILES_LIMIT: usize = 2_000;
const CONVERSATIONS_LIMIT: usize = 200;
const AGENTS_LIMIT: usize = 500;
const TITLE_LIMIT: usize = 255;
const IDENTIFIER_LIMIT: usize = 128;
const WALK_ENTRY_LIMIT: usize = 100_000;
const CACHE_TTL: Duration = Duration::from_secs(60);
const SCOPES: [&str; 4] = ["host", "agent", "conversation", "channel"];
const CLEARABLE: [&str; 2] = ["caches", "logs"];

const AGENT_MISSING: &str = "The agent does not exist.";
const CHANNEL_NOT_FOUND: &str = "Channel not found.";
const FILE_GONE: &str = "The file does not exist or is already deleted.";

/// Scans by scope, kept for a minute (StorageUsageService's cache).
static CACHE: LazyLock<Mutex<HashMap<String, (Instant, Value)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// StorageUsageService.invalidate: the next read scans again.
pub fn invalidate() {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[derive(Debug, PartialEq)]
struct Input {
    scope: String,
    agent_id: Option<String>,
    conversation_id: Option<String>,
    channel_id: Option<String>,
    force: bool,
}

fn invalid(label: &str) -> String {
    format!("Invalid {label}.")
}

fn identifier(v: Option<&Value>, label: &str) -> Result<Option<String>, String> {
    match v {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|s| !s.is_empty() && crate::js::len(s) <= IDENTIFIER_LIMIT)
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| invalid(label)),
    }
}

/// parseGetStorageUsageInput.
fn parse_input(p: &Value) -> Result<Input, String> {
    let input = p.as_object().ok_or_else(|| invalid("storage request"))?;
    let scope = input
        .get("scope")
        .and_then(Value::as_str)
        .filter(|s| SCOPES.contains(s))
        .ok_or_else(|| invalid("storage scope"))?;
    let force = match input.get("force") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| invalid("storage refresh flag"))?,
    };
    let agent_id = identifier(input.get("agentId"), "storage agent")?;
    let conversation_id = identifier(input.get("conversationId"), "storage conversation")?;
    let channel_id = identifier(input.get("channelId"), "storage channel")?;
    if scope == "agent" && agent_id.is_none() {
        return Err(invalid("storage agent"));
    }
    if scope == "conversation" && conversation_id.is_none() {
        return Err(invalid("storage conversation"));
    }
    if (scope == "channel") != channel_id.is_some() {
        return Err(invalid("storage channel"));
    }
    Ok(Input {
        scope: scope.into(),
        agent_id,
        conversation_id,
        channel_id,
        force,
    })
}

/// A conversation (StorageThread): an agent's chat.
struct Thread {
    id: String,
    agent_id: String,
    title: String,
}

/// A stored file with where it shows and what it takes (MeasuredFile).
struct Measured {
    stored: crate::attachments::Stored,
    agent_id: String,
    /// The conversation and message it shows in, once sent.
    placed: Option<(String, String)>,
    created_at: i64,
    bytes: u64,
    available: bool,
}

fn wire_id(value: &str) -> Option<&str> {
    Some(value).filter(|v| !v.is_empty() && crate::js::len(v) <= IDENTIFIER_LIMIT)
}

fn title(text: &str) -> String {
    crate::js::slice(text, TITLE_LIMIT)
}

/// storageThreads: every agent's conversation, or one agent's.
fn threads(store: &Store, agent_id: Option<&str>) -> Vec<Thread> {
    let mut list: Vec<Thread> = store
        .agents()
        .iter()
        .filter(|a| agent_id.is_none_or(|id| a.id == id))
        .map(|a| Thread {
            id: crate::ob::public_thread(a),
            agent_id: a.id.clone(),
            title: a.name.clone(),
        })
        .collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    list
}

/// storageThreadSize: the messages of a conversation and the bytes they take.
fn thread_size(store: &Store, agent_id: &str) -> (u64, u64) {
    store
        .db()
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(length(CAST(content AS BLOB))), 0) FROM messages WHERE agent_id = ?1",
            [agent_id],
            |r| Ok((r.get::<_, i64>(0)?.max(0) as u64, r.get::<_, i64>(1)?.max(0) as u64)),
        )
        .unwrap_or((0, 0))
}

/// The stored files (MailboxStore.listStoredFiles) with their conversation once sent.
fn stored_files(store: &Store) -> Vec<(crate::attachments::Stored, String, i64, i64, bool)> {
    let db = store.db();
    let Ok(mut st) = db.prepare(
        "SELECT a.id, a.name, a.size, a.mime_type, a.path, a.sha256, a.agent_id, a.queue_id, a.created_at,
                EXISTS (SELECT 1 FROM messages m WHERE m.agent_id = a.agent_id AND m.ext_id = 'q' || a.queue_id)
         FROM attachments a ORDER BY a.created_at, a.id",
    ) else {
        return vec![];
    };
    st.query_map([], |r| {
        Ok((
            crate::attachments::Stored {
                id: r.get(0)?,
                name: r.get(1)?,
                size: r.get::<_, i64>(2)?.max(0) as u64,
                mime_type: r.get(3)?,
                path: PathBuf::from(r.get::<_, String>(4)?),
                sha256: r.get(5)?,
            },
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
            r.get(9)?,
        ))
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

/// StorageUsageScanner.measureFiles: the files in scope, with their size on disk.
fn measure_files(store: &Store, input: &Input, threads: &[Thread]) -> Vec<Measured> {
    let thread_of: HashMap<&str, &Thread> =
        threads.iter().map(|t| (t.agent_id.as_str(), t)).collect();
    stored_files(store)
        .into_iter()
        .filter_map(|(stored, agent_id, queue_id, created_at, sent)| {
            let placed = if sent {
                thread_of
                    .get(agent_id.as_str())
                    .map(|t| (t.id.clone(), format!("q{queue_id}")))
            } else {
                None
            };
            let in_scope = input.scope == "host"
                || placed.is_some()
                || (input.scope == "agent" && input.agent_id.as_deref() == Some(agent_id.as_str()));
            if !in_scope {
                return None;
            }
            let info = std::fs::symlink_metadata(&stored.path)
                .ok()
                .filter(|m| m.is_file());
            Some(Measured {
                agent_id,
                placed,
                created_at,
                bytes: info.as_ref().map_or(0, |m| m.len()),
                available: info.is_some(),
                stored,
            })
        })
        .collect()
}

/// uniqueBytes: a file kept twice at one path counts once.
fn unique_bytes<'a>(files: impl IntoIterator<Item = &'a Measured>) -> u64 {
    let by_path: HashMap<&Path, u64> = files
        .into_iter()
        .map(|f| (f.stored.path.as_path(), f.bytes))
        .collect();
    by_path.values().sum()
}

/// largestFirst: the biggest rows up to the limit, and whether some were cut.
fn largest_first(mut rows: Vec<(u64, Value)>, limit: usize) -> (Vec<Value>, bool) {
    rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    let cut = rows.len() > limit;
    (
        rows.into_iter().take(limit).map(|(_, row)| row).collect(),
        cut,
    )
}

/// The bytes under a folder, up to 100,000 entries (measureTree).
fn measure_tree(root: &Path) -> (u64, bool) {
    let Ok(start) = std::fs::canonicalize(root) else {
        return (0, true);
    };
    if !std::fs::symlink_metadata(&start).is_ok_and(|m| m.is_dir()) {
        return (0, true);
    }
    let mut pending = vec![start];
    let (mut bytes, mut entries) = (0u64, 0usize);
    while let Some(dir) = pending.pop() {
        let Ok(children) = std::fs::read_dir(&dir) else {
            continue;
        };
        for child in children.flatten() {
            entries += 1;
            if entries > WALK_ENTRY_LIMIT {
                return (bytes, false);
            }
            let Ok(kind) = child.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(child.path());
            } else if kind.is_file() {
                bytes += child.metadata().map_or(0, |m| m.len());
            }
        }
    }
    (bytes, true)
}

fn file_size(path: &Path) -> u64 {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map_or(0, |m| m.len())
}

/// The folders OpenRust keeps (StorageRoots).
struct Roots {
    database: PathBuf,
    downloads: PathBuf,
    caches: Vec<PathBuf>,
    logs: Vec<PathBuf>,
    data: PathBuf,
}

fn roots() -> Roots {
    let app = crate::paths::root().join(".openrust");
    // WebView2's caches, the Chromium caches OpenBot clears from Electron's profile.
    let web = dirs::data_local_dir()
        .unwrap_or_default()
        .join("org.openrust.desktop")
        .join("EBWebView");
    let profile = web.join("Default");
    Roots {
        database: crate::paths::database(),
        downloads: app.join("downloads"),
        caches: vec![
            profile.join("Cache"),
            profile.join("Code Cache"),
            profile.join("GPUCache"),
            web.join("ShaderCache"),
            web.join("GrShaderCache"),
        ],
        logs: vec![app.clone()],
        data: crate::paths::root(),
    }
}

/// The log files of a folder (`*.log`, `*.log.1`, ...).
fn log_files(dir: &Path) -> Vec<PathBuf> {
    static LOG_FILE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\.log(\.\d+)?$").expect("valid pattern"));
    std::fs::read_dir(dir)
        .map(|children| {
            children
                .flatten()
                .filter(|c| {
                    c.file_type().is_ok_and(|t| t.is_file())
                        && LOG_FILE.is_match(&c.file_name().to_string_lossy())
                })
                .map(|c| c.path())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn safe_bytes(value: u64) -> Value {
    if value <= 9_007_199_254_740_991 {
        json!(value)
    } else {
        Value::Null
    }
}

/// diskSpace: free and total bytes of the disk OpenRust keeps its data on.
fn disk(path: &Path) -> Value {
    match (fs4::available_space(path), fs4::total_space(path)) {
        (Ok(free), Ok(total)) => {
            json!({"freeBytes": safe_bytes(free), "totalBytes": safe_bytes(total)})
        }
        _ => json!({"freeBytes": null, "totalBytes": null}),
    }
}

fn breakdown(category: &str, bytes: u64) -> Value {
    json!({"category": category, "bytes": bytes, "removable": CLEARABLE.contains(&category)})
}

fn agent_row(
    agent_id: &str,
    workspace_bytes: u64,
    files: &[Measured],
    threads: &[Thread],
    sizes: &HashMap<String, (u64, u64)>,
) -> (u64, Value) {
    let chats: Vec<&Thread> = threads.iter().filter(|t| t.agent_id == agent_id).collect();
    let owned: Vec<&Measured> = files
        .iter()
        .filter(|f| match &f.placed {
            None => f.agent_id == agent_id,
            Some((thread, _)) => chats.iter().any(|t| &t.id == thread),
        })
        .collect();
    let chat_bytes: u64 = chats
        .iter()
        .map(|t| sizes.get(&t.id).map_or(0, |s| s.1))
        .sum();
    let bytes = workspace_bytes + unique_bytes(owned.iter().copied()) + chat_bytes;
    (
        bytes,
        json!({"agentId": agent_id, "bytes": bytes, "fileCount": owned.len(), "conversationCount": chats.len()}),
    )
}

/// StorageUsageScanner.scan.
fn scan(store: &Store, input: &Input) -> Result<Value, String> {
    let scanned_at = crate::ob::iso(crate::store::now_ms());
    let agents = store.agents();
    let scope_agent = input
        .agent_id
        .as_deref()
        .and_then(|id| agents.iter().find(|a| a.id == id));
    if input.scope == "agent" && scope_agent.is_none() {
        return Err(AGENT_MISSING.into());
    }
    // OpenRust has no channels yet (channelFiles gives nothing for every channel).
    if input.scope == "channel" {
        return Err(CHANNEL_NOT_FOUND.into());
    }
    let mut threads = threads(store, input.agent_id.as_deref());
    if input.scope == "conversation" {
        threads.retain(|t| Some(&t.id) == input.conversation_id.as_ref());
    }
    let files = measure_files(store, input, &threads);
    let sizes: HashMap<String, (u64, u64)> = threads
        .iter()
        .map(|t| (t.id.clone(), thread_size(store, &t.agent_id)))
        .collect();

    let mut truncated = false;
    let (conversations, cut) = largest_first(
        threads
            .iter()
            .filter_map(|t| {
                let (id, agent) = (wire_id(&t.id)?, wire_id(&t.agent_id)?);
                let shown: Vec<&Measured> = files.iter().filter(|f| f.placed.as_ref().is_some_and(|(thread, _)| thread == &t.id)).collect();
                let (messages, bytes) = sizes.get(&t.id).copied().unwrap_or((0, 0));
                let total = bytes + unique_bytes(shown.iter().copied());
                Some((total, json!({"id": id, "title": title(&t.title), "agentId": agent, "bytes": total, "fileCount": shown.len(), "messageCount": messages})))
            })
            .collect(),
        CONVERSATIONS_LIMIT,
    );
    truncated |= cut;
    let thread_titles: HashMap<&str, &str> = threads
        .iter()
        .map(|t| (t.id.as_str(), t.title.as_str()))
        .collect();
    let (file_rows, cut) = largest_first(
        files
            .iter()
            .map(|f| {
                let mut row = f.stored.summary();
                let conversation = f.placed.as_ref().and_then(|(thread, _)| {
                    let id = wire_id(thread)?;
                    Some(json!({"id": id, "title": title(thread_titles.get(thread.as_str()).copied().unwrap_or(""))}))
                });
                let message = f.placed.as_ref().filter(|(thread, _)| wire_id(thread).is_some()).and_then(|(_, m)| wire_id(m));
                let agent = if input.scope == "agent" { input.agent_id.as_deref() } else { Some(f.agent_id.as_str()) };
                let obj = row.as_object_mut().expect("summary is an object");
                obj.insert("source".into(), json!("attachment"));
                obj.insert("agentId".into(), json!(agent.and_then(wire_id)));
                obj.insert("conversation".into(), conversation.unwrap_or(Value::Null));
                obj.insert("messageId".into(), json!(message));
                obj.insert("createdAt".into(), json!(crate::ob::iso(f.created_at)));
                obj.insert("status".into(), json!(if f.available { "available" } else { "missing" }));
                obj.insert("deletable".into(), json!(true));
                (f.bytes, row)
            })
            .collect(),
        FILES_LIMIT,
    );
    truncated |= cut;

    let attachments = unique_bytes(&files);
    let chat_bytes: u64 = sizes.values().map(|s| s.1).sum();
    let roots = roots();
    let mut agent_rows = vec![];
    let breakdown = match (input.scope.as_str(), scope_agent) {
        ("host", _) => {
            let mut by_workspace: HashMap<&str, u64> = HashMap::new();
            let mut complete = true;
            let mut measure = |path: &Path| {
                let (bytes, whole) = measure_tree(path);
                complete &= whole;
                bytes
            };
            for path in agents
                .iter()
                .map(|a| a.workspace.as_str())
                .collect::<HashSet<_>>()
            {
                by_workspace.insert(path, measure(Path::new(path)));
            }
            let downloads = measure(&roots.downloads);
            let caches: u64 = roots.caches.iter().map(|p| measure(p)).sum();
            let logs: u64 = roots
                .logs
                .iter()
                .flat_map(|d| log_files(d))
                .map(|p| file_size(&p))
                .sum();
            let database: u64 = ["", "-wal", "-shm"]
                .iter()
                .map(|s| file_size(Path::new(&format!("{}{s}", roots.database.display()))))
                .sum();
            truncated |= !complete;
            let (rows, cut) = largest_first(
                agents
                    .iter()
                    .filter(|a| wire_id(&a.id).is_some())
                    .map(|a| {
                        agent_row(
                            &a.id,
                            by_workspace.get(a.workspace.as_str()).copied().unwrap_or(0),
                            &files,
                            &threads,
                            &sizes,
                        )
                    })
                    .collect(),
                AGENTS_LIMIT,
            );
            agent_rows = rows;
            truncated |= cut;
            vec![
                breakdown("workspaces", by_workspace.values().sum()),
                breakdown("attachments", attachments),
                breakdown("generated", 0),
                breakdown("chats", database),
                breakdown("downloads", downloads),
                breakdown("caches", caches),
                // OpenRust runs the providers' own installed CLIs and downloads no runtimes.
                breakdown("runtimes", 0),
                breakdown("logs", logs),
            ]
        }
        ("agent", Some(agent)) => {
            let (workspace, complete) = measure_tree(Path::new(&agent.workspace));
            truncated |= !complete;
            agent_rows = vec![agent_row(&agent.id, workspace, &files, &threads, &sizes).1];
            vec![
                breakdown("workspaces", workspace),
                breakdown("attachments", attachments),
                breakdown("generated", 0),
                breakdown("chats", chat_bytes),
            ]
        }
        _ => vec![
            breakdown("attachments", attachments),
            breakdown("generated", 0),
            breakdown("chats", chat_bytes),
        ],
    };

    let mut usage = json!({
        "scope": input.scope,
        "agentId": input.agent_id,
        "conversationId": input.conversation_id,
        "scannedAt": scanned_at,
        "freeBytes": disk(&roots.data)["freeBytes"],
        "breakdown": breakdown,
        "agents": agent_rows,
        "conversations": conversations,
        "files": file_rows,
        "truncated": truncated,
    });
    if let Some(channel) = &input.channel_id {
        usage["channelId"] = json!(channel);
    }
    Ok(usage)
}

/// StorageUsageService.usage: the cached scan unless it is older than a minute or forced.
fn usage(store: &Store, input: &Input) -> Result<Value, String> {
    let key = json!([
        input.scope,
        input.agent_id,
        input.conversation_id,
        input.channel_id
    ])
    .to_string();
    if !input.force {
        if let Some((at, scan)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            if at.elapsed() < CACHE_TTL {
                return Ok(scan.clone());
            }
        }
    }
    let scanned = scan(store, input)?;
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (Instant::now(), scanned.clone()));
    Ok(scanned)
}

/// StorageUsageService.deleteFile (MailboxStore.deleteStoredFile): the file leaves its message,
/// and its bytes are removed once no other file keeps them.
fn delete_file(store: &Store, file_id: &str) -> Result<bool, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let path: Option<String> = tx
        .query_row(
            "SELECT path FROM attachments WHERE id = ?1",
            [file_id],
            |r| r.get(0),
        )
        .ok();
    let Some(path) = path else {
        return Err(FILE_GONE.into());
    };
    tx.execute("DELETE FROM attachments WHERE id = ?1", [file_id])
        .map_err(|e| e.to_string())?;
    let library_changed = crate::library_folders::remove_file(&tx, file_id)?;
    let in_use: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM attachments WHERE path = ?1)",
            [&path],
            |r| r.get(0),
        )
        .unwrap_or(true);
    tx.commit().map_err(|error| error.to_string())?;
    drop(db);
    invalidate();
    let managed = Path::new(&path).starts_with(crate::paths::shared().join("Transfers"));
    if !in_use && managed {
        let _ = std::fs::remove_file(&path);
    }
    Ok(library_changed)
}

/// clearStorageCategory: the log files, or everything inside the cache folders.
fn clear(category: &str) {
    let roots = roots();
    if category == "logs" {
        for path in roots.logs.iter().flat_map(|d| log_files(d)) {
            let _ = std::fs::remove_file(path);
        }
    } else {
        for dir in &roots.caches {
            for child in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = child.path();
                let _ = if child.file_type().is_ok_and(|t| t.is_dir()) {
                    std::fs::remove_dir_all(path)
                } else {
                    std::fs::remove_file(path)
                };
            }
        }
    }
    invalidate();
}

fn file_id(p: &Value) -> Result<String, String> {
    let request = p.as_object().ok_or_else(|| invalid("file request"))?;
    identifier(request.get("fileId"), "file")?.ok_or_else(|| invalid("file"))
}

pub fn handle(
    b: &Backend,
    channel: &str,
    p: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    Some(match channel {
        "storage:get-usage" => parse_input(p).and_then(|input| usage(&b.store, &input)),
        "storage:get-disk" => Ok(disk(&roots().data)),
        // coverage-partial: storage:remove-removable-runtimes — instalações locais identificadas por manifesto e cache verificado do Codex no Windows x64.
        "storage:get-removable-runtimes" | "storage:remove-removable-runtimes" => {
            if !p.is_null() || server.is_some_and(|id| id.as_str() != Some(crate::ob::LOCAL_SERVER))
            {
                Err(invalid("removable runtimes request"))
            } else if channel == "storage:get-removable-runtimes" {
                crate::provider_runtimes::removable(b)
            } else {
                let result = crate::provider_runtimes::remove_removable(b);
                invalidate();
                result
            }
        }
        "storage:get-machine-metrics" => match server.and_then(Value::as_str) {
            Some(crate::ob::LOCAL_SERVER) => Ok(crate::machine_metrics::read(&roots().data)),
            Some(_) => Ok(Value::Null),
            None => Err("Invalid agent request.".into()),
        },
        "storage:open-location" => (|| {
            let request = p.as_object().ok_or_else(|| invalid("location request"))?;
            let id =
                identifier(request.get("agentId"), "agent")?.ok_or_else(|| invalid("agent"))?;
            let agent = b.store.agent(&id).ok_or(AGENT_MISSING)?;
            let workspace = Path::new(&agent.workspace);
            if !workspace.is_dir() {
                return Err("The workspace folder does not exist.".into());
            }
            crate::workspace_files::open_path(workspace)?;
            Ok(Value::Null)
        })(),
        "storage:delete-file" => {
            file_id(p)
                .and_then(|id| delete_file(&b.store, &id))
                .map(|library_changed| {
                    if library_changed {
                        crate::library_folders::emit(&b.ob);
                    }
                    Value::Null
                })
        }
        "storage:clear" => p
            .as_object()
            .ok_or_else(|| invalid("clear request"))
            .and_then(|r| {
                r.get("category")
                    .and_then(Value::as_str)
                    .filter(|c| CLEARABLE.contains(c))
                    .ok_or_else(|| invalid("storage category"))
            })
            .map(|category| {
                clear(category);
                Value::Null
            }),
        "storage:open-file" => (|| {
            let id = file_id(p)?;
            let action = p["action"]
                .as_str()
                .filter(|a| ["open", "reveal", "download", "save"].contains(a))
                .ok_or_else(|| invalid("file action"))?;
            crate::attachments::open_stored(b, &id, action)
        })()
        .map(|_| Value::Null),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input() {
        assert_eq!(
            parse_input(&json!(1)),
            Err("Invalid storage request.".into())
        );
        assert_eq!(
            parse_input(&json!({"scope": "x"})),
            Err("Invalid storage scope.".into())
        );
        assert_eq!(
            parse_input(&json!({"scope": "agent"})),
            Err("Invalid storage agent.".into())
        );
        assert_eq!(
            parse_input(&json!({"scope": "conversation"})),
            Err("Invalid storage conversation.".into())
        );
        assert_eq!(
            parse_input(&json!({"scope": "host", "channelId": "c"})),
            Err("Invalid storage channel.".into())
        );
        assert_eq!(
            parse_input(&json!({"scope": "host", "force": 1})),
            Err("Invalid storage refresh flag.".into())
        );
        let ok =
            parse_input(&json!({"scope": "conversation", "conversationId": "t1", "force": true}))
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            (ok.conversation_id.as_deref(), ok.force),
            (Some("t1"), true)
        );
    }

    #[test]
    fn conversation_files() {
        let store = Store::memory();
        let dir = std::env::temp_dir().join(format!("openrust-storage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let file = dir.join("a.txt");
        std::fs::write(&file, b"hello").unwrap_or_default();
        let agent = crate::store::Agent {
            id: "a1".into(),
            name: "Ana".into(),
            provider: "claude".into(),
            workspace: dir.to_string_lossy().into(),
            ..Default::default()
        };
        store.insert_agent(&agent).unwrap_or_else(|e| panic!("{e}"));
        let thread = crate::ob::public_thread(&agent);
        {
            let db = store.db();
            db.execute(
                "INSERT INTO attachments (id, agent_id, queue_id, position, name, size, mime_type, path, sha256, created_at) VALUES ('f1', ?1, 7, 0, 'a.txt', 5, 'text/plain', ?2, '', 0)",
                rusqlite::params![agent.id, file.to_string_lossy()],
            )
            .unwrap_or_default();
            db.execute("INSERT INTO messages (agent_id, role, content, created_at, ext_id) VALUES (?1, 'user', 'oi', 0, 'q7')", [&agent.id]).unwrap_or_default();
        }
        let input = parse_input(&json!({"scope": "conversation", "conversationId": thread}))
            .unwrap_or_else(|e| panic!("{e}"));
        let usage = scan(&store, &input).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(usage["files"][0]["id"], "f1");
        assert_eq!(usage["files"][0]["conversation"]["id"], json!(thread));
        assert_eq!(usage["files"][0]["messageId"], "q7");
        assert_eq!(usage["files"][0]["status"], "available");
        assert_eq!(usage["conversations"][0]["fileCount"], 1);
        assert_eq!(usage["conversations"][0]["bytes"], 5 + 2);
        let other = parse_input(&json!({"scope": "conversation", "conversationId": "nope"}))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            scan(&store, &other).map(|u| u["files"].as_array().map_or(0, Vec::len)),
            Ok(0)
        );
        assert_eq!(delete_file(&store, "f1"), Ok(false));
        assert_eq!(delete_file(&store, "f1"), Err(FILE_GONE.into()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
