//! Attachments in chat: a port of OpenBot's attachment-files.ts (drafts and message transfers),
//! the attachment part of mailbox-store.ts (`prepareImportedAttachments`, `discardDraft`, the
//! drafts a message takes when it is sent, `resolveAttachment`), attachment-handlers.ts
//! (`chooseAttachments`, `importAttachments`, `openAttachment`, `downloadAttachments`), the
//! `openbot-attachment:` protocol (session-configuration.ts), the "Attached local files" lines
//! of delivery-content.ts and `searchConversationFiles` (conversation-queries.ts).
//!
//! A draft is a copy of the file in `.openrust/attachment-drafts/<id>/`. Sending a message moves
//! its drafts into `Shared/Transfers/<message>/` with OpenBot's transfer manifest, where the
//! agent reads them. Drafts last until OpenRust closes, as in OpenBot.

mod download;

use crate::ipc::Backend;
use crate::store::Store;
use crate::workspace_files::{self as files, FILE_BYTES};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

/// INPUT_LIMITS.attachments / draftAttachments / attachmentName / mimeType / identifier.
const MAX_ATTACHMENTS: usize = 10;
const MAX_DRAFTS: usize = 50;
const NAME_LIMIT: usize = 255;
const MIME_LIMIT: usize = 255;
const IDENTIFIER_LIMIT: usize = 128;
/// ATTACHMENT_LIMITS.totalBytes.
const TOTAL_BYTES: u64 = 250 * 1024 * 1024;
const ATTACHED_FILES_HEADER: &str = "\n\nAttached local files:\n";
pub const ONLY_FILES: &str = "The user shared attached local files.";
const DRAFT_GONE: &str = "An attached file is no longer available. Remove it and attach it again.";
const UNAVAILABLE: &str = "This file is no longer available.";
const TOTAL_TOO_LARGE: &str = "Attachments exceed the 250 MB total limit.";
const WORKFLOW_ASSET_MISSING: &str = "The picture is no longer on the server. Send it again.";
const WORKFLOW_ASSET_TYPE: &str = "Use a PNG, JPEG or WebP picture, an MP4 or MOV video, or an MP3, M4A, WAV, AAC, OGG or FLAC audio file.";

pub fn migrate(conn: &rusqlite::Connection) {
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS attachments (
            id TEXT PRIMARY KEY,
            agent_id TEXT NOT NULL,
            queue_id INTEGER NOT NULL,
            position INTEGER NOT NULL,
            name TEXT NOT NULL,
            size INTEGER NOT NULL,
            mime_type TEXT NOT NULL,
            path TEXT NOT NULL,
            sha256 TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS attachments_queue ON attachments(queue_id, position);",
    );
}

/// A stored file: a draft or a sent message's attachment (StoredAttachment).
#[derive(Clone, Debug)]
pub struct Stored {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub mime_type: String,
    pub path: PathBuf,
    pub sha256: String,
}

impl Stored {
    /// attachmentMetadata: kind and preview kind from the name and MIME type.
    fn metadata(&self) -> (&'static str, &'static str) {
        let mime = self.mime_type.as_str();
        let preview = if mime.starts_with("image/") {
            "image"
        } else if mime == "application/pdf" {
            "pdf"
        } else if mime.starts_with("text/")
            || mime == "application/json"
            || mime == "message/rfc822"
        {
            "text"
        } else {
            "none"
        };
        let svg = mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("image/svg+xml");
        (
            if preview == "image" && !svg {
                "image"
            } else {
                "file"
            },
            preview,
        )
    }

    /// toAttachmentSummary.
    pub fn summary(&self) -> Value {
        let (kind, preview) = self.metadata();
        json!({
            "id": self.id,
            "name": self.name,
            "size": self.size,
            "kind": kind,
            "mimeType": self.mime_type,
            "previewKind": preview,
            "previewUrl": format!("openbot-attachment://file/{}", self.id),
        })
    }

    pub fn is_image(&self) -> bool {
        self.metadata().0 == "image"
    }
}

/// The MIME type OpenBot keeps for a file (attachmentMetadata): the given one, except for
/// media, ZIP and SVG files, whose type comes from the name.
fn mime_for(name: &str, given: Option<&str>) -> String {
    let inferred = files::mime_type_for_name(name);
    if inferred.starts_with("audio/")
        || inferred.starts_with("video/")
        || inferred == "application/zip"
        || inferred == "image/svg+xml"
    {
        return inferred.into();
    }
    given
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .unwrap_or(inferred)
        .to_string()
}

/// isHeifImage: an HEIC photo named like a PNG or JPEG is not an image providers can read.
fn is_heif(header: &[u8]) -> bool {
    if header.len() < 12 || &header[4..8] != b"ftyp" {
        return false;
    }
    let end = (u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize)
        .min(header.len());
    let mut brands = Vec::new();
    let mut offset = 8;
    while offset + 4 <= end {
        brands.push(&header[offset..offset + 4]);
        offset += if offset == 8 { 8 } else { 4 };
    }
    const HEIF: [&[u8]; 9] = [
        b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"mif2", b"msf1",
    ];
    !brands.iter().any(|b| *b == b"avif" || *b == b"avis")
        && brands.iter().any(|b| HEIF.contains(b))
}

fn heif_safe(name: &str, header: &[u8], given: Option<&str>) -> String {
    let mime = mime_for(name, given);
    let image = mime.starts_with("image/") && !mime.eq_ignore_ascii_case("image/svg+xml");
    if image && is_heif(&header[..header.len().min(64)]) {
        "application/octet-stream".into()
    } else {
        mime
    }
}

/// sanitizeName.
pub fn sanitize_name(path: &str) -> String {
    let base = path.rsplit(['\\', '/']).next().unwrap_or("");
    let cleaned: String = {
        let mut out = String::new();
        let mut dash = false;
        for c in base.chars() {
            if c.is_alphanumeric() || matches!(c, '.' | '_' | ' ' | '-') || is_mark(c) {
                out.push(c);
                dash = false;
            } else if !dash {
                out.push('-');
                dash = true;
            }
        }
        out
    };
    let value = crate::js::trim(cleaned.trim_start_matches('.')).to_string();
    if value.is_empty() {
        return "attachment".into();
    }
    let chars: Vec<char> = value.chars().collect();
    let ext_start = value
        .rfind('.')
        .filter(|&i| i > 0)
        .map(|i| value[..i].chars().count());
    match ext_start {
        Some(start) if chars.len() - start < 180 => {
            let ext: String = chars[start..].iter().collect();
            let stem: String = chars[..start]
                .iter()
                .take(180 - (chars.len() - start))
                .collect();
            format!("{stem}{ext}")
        }
        _ => chars.iter().take(180).collect(),
    }
}

fn is_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// uniqueName: `name-2.ext`, `name-3.ext`… for a name already used (case ignored).
fn unique_name(name: &str, used: &mut Vec<String>) -> String {
    if !used.contains(&name.to_lowercase()) {
        used.push(name.to_lowercase());
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.').filter(|&i| i > 0) {
        Some(i) => (&name[..i], &name[i..]),
        None => (name, ""),
    };
    let mut index = 2;
    while used.contains(&format!("{stem}-{index}{ext}").to_lowercase()) {
        index += 1;
    }
    let result = format!("{stem}-{index}{ext}");
    used.push(result.to_lowercase());
    result
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn drafts_root() -> PathBuf {
    crate::paths::root()
        .join(".openrust")
        .join("attachment-drafts")
}

fn transfers_root() -> PathBuf {
    crate::paths::shared().join("Transfers")
}

static DRAFTS: LazyLock<Mutex<Vec<Stored>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// AttachmentFiles.initialize + resetDrafts: drafts from an earlier run are gone.
pub fn init() {
    let _ = std::fs::remove_dir_all(drafts_root());
    let _ = std::fs::create_dir_all(drafts_root());
    let _ = std::fs::create_dir_all(transfers_root());
}

/// inspectSource.
fn inspect_source(path: &str) -> Result<PathBuf, String> {
    let real = std::fs::canonicalize(path)
        .map(files::plain)
        .map_err(|e| e.to_string())?;
    let metadata = std::fs::metadata(&real).map_err(|e| e.to_string())?;
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if !metadata.is_file() {
        return Err(format!("Only regular files can be attached: {name}"));
    }
    if metadata.len() > FILE_BYTES {
        return Err(format!("{name} is larger than the 100 MB limit."));
    }
    Ok(real)
}

pub struct DataInput {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// prepareImportedAttachments / AttachmentFiles.prepareDrafts.
pub fn prepare(paths: &[String], data: Vec<DataInput>) -> Result<Vec<Value>, String> {
    if paths.is_empty() && data.is_empty() {
        return Ok(vec![]);
    }
    if paths.len() + data.len() > MAX_ATTACHMENTS {
        return Err(format!("Choose at most {MAX_ATTACHMENTS} files."));
    }
    if DRAFTS.lock().unwrap_or_else(|e| e.into_inner()).len() + paths.len() + data.len()
        > MAX_DRAFTS
    {
        return Err(format!("Keep at most {MAX_DRAFTS} draft attachments."));
    }
    if paths
        .iter()
        .any(|p| p.is_empty() || crate::js::len(p) > 4096)
    {
        return Err("An attachment path is invalid.".into());
    }
    if data
        .iter()
        .any(|d| crate::js::len(&d.name) > NAME_LIMIT || crate::js::len(&d.mime_type) > MIME_LIMIT)
    {
        return Err("Attachment metadata is too long.".into());
    }
    let mut prepared: Vec<Stored> = Vec::new();
    let result = (|| {
        let mut total = 0u64;
        for source in paths {
            let source = inspect_source(source)?;
            let id = uuid::Uuid::new_v4().to_string();
            let name = sanitize_name(&source.to_string_lossy());
            let dir = drafts_root().join(&id);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let target = dir.join(&name);
            prepared.push(Stored {
                id,
                name: name.clone(),
                size: 0,
                mime_type: String::new(),
                path: target.clone(),
                sha256: String::new(),
            });
            std::fs::copy(&source, &target).map_err(|e| e.to_string())?;
            let bytes = std::fs::read(&target).map_err(|e| e.to_string())?;
            if bytes.is_empty() {
                return Err(format!(
                    "{name} is empty or OpenBot cannot read it. Save the file again, then attach it again."
                ));
            }
            if bytes.len() as u64 > FILE_BYTES {
                return Err(format!("{name} is larger than the 100 MB limit."));
            }
            total += bytes.len() as u64;
            if total > TOTAL_BYTES {
                return Err(TOTAL_TOO_LARGE.into());
            }
            let last = prepared
                .last_mut()
                .ok_or("An attachment path is invalid.")?;
            last.size = bytes.len() as u64;
            last.sha256 = sha256_hex(&bytes);
            last.mime_type = heif_safe(&name, &bytes, None);
        }
        for item in data {
            let name = sanitize_name(if item.name.is_empty() {
                "pasted-image.png"
            } else {
                &item.name
            });
            if item.bytes.is_empty() {
                return Err(format!(
                    "{name} is empty or OpenBot cannot read it. Save the file again, then attach it again."
                ));
            }
            if item.bytes.len() as u64 > FILE_BYTES {
                return Err(format!("{} is larger than the 100 MB limit.", item.name));
            }
            total += item.bytes.len() as u64;
            if total > TOTAL_BYTES {
                return Err(TOTAL_TOO_LARGE.into());
            }
            let id = uuid::Uuid::new_v4().to_string();
            let dir = drafts_root().join(&id);
            let given = files::is_supported_name(&name).then_some(item.mime_type.as_str());
            let mime_type = heif_safe(&name, &item.bytes, given);
            let target = dir.join(&name);
            prepared.push(Stored {
                id,
                name,
                size: item.bytes.len() as u64,
                mime_type,
                path: target.clone(),
                sha256: sha256_hex(&item.bytes),
            });
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            std::fs::write(&target, &item.bytes).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        for draft in &prepared {
            if let Some(dir) = draft.path.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        return Err(e);
    }
    let summaries = prepared.iter().map(Stored::summary).collect();
    DRAFTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(prepared);
    Ok(summaries)
}

/// discardDraft.
pub fn discard_draft(id: &str) {
    let removed = {
        let mut drafts = DRAFTS.lock().unwrap_or_else(|e| e.into_inner());
        drafts
            .iter()
            .position(|d| d.id == id)
            .map(|i| drafts.remove(i))
    };
    if let Some(dir) = removed.as_ref().and_then(|d| d.path.parent()) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn workflow_asset_type(mime: &str) -> bool {
    matches!(
        mime,
        "image/png"
            | "image/jpeg"
            | "image/webp"
            | "video/mp4"
            | "video/quicktime"
            | "audio/mpeg"
            | "audio/mp4"
            | "audio/wav"
            | "audio/aac"
            | "audio/ogg"
            | "audio/flac"
    )
}

fn generated_root() -> PathBuf {
    transfers_root().join("generated")
}

/// Resolve just the exact file owned by this id. A symlink must not redirect it.
fn owned_file(root: &Path, id: &str, name: &str) -> Option<PathBuf> {
    if !uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
        || Path::new(name).file_name()?.to_str()? != name
        || name.contains(['/', '\\', ':'])
    {
        return None;
    }
    let expected = root
        .parent()?
        .canonicalize()
        .ok()?
        .join(root.file_name()?)
        .join(id)
        .join(name);
    let path = root.join(id).join(name).canonicalize().ok()?;
    (path == expected && path.is_file()).then_some(path)
}

/// Copy a managed attachment without trusting its length or recorded digest to remain current.
pub(crate) fn copy_verified(file: &Stored, output: &mut impl Write) -> io::Result<()> {
    copy_verified_with_progress(file, output, |_| {})
}

fn copy_verified_with_progress(
    file: &Stored,
    output: &mut impl Write,
    mut progress: impl FnMut(u64),
) -> io::Result<()> {
    let mut source = File::open(&file.path)?.take(file.size.saturating_add(1));
    let mut digest = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > file.size {
            break;
        }
        digest.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
        progress(size);
    }
    if size != file.size || format!("{:x}", digest.finalize()) != file.sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The attachment changed after it was stored.",
        ));
    }
    Ok(())
}

fn store_workflow_asset(
    drafts_root: &Path,
    generated_root: &Path,
    draft: &Stored,
) -> Result<String, String> {
    if !workflow_asset_type(&draft.mime_type) || draft.size > FILE_BYTES {
        return Err(WORKFLOW_ASSET_TYPE.into());
    }
    let mut source = draft.clone();
    source.path = owned_file(drafts_root, &draft.id, &draft.name).ok_or(WORKFLOW_ASSET_MISSING)?;
    if draft.name.eq_ignore_ascii_case(".openbot-transfer.json") {
        return Err(WORKFLOW_ASSET_TYPE.into());
    }
    fs::create_dir_all(generated_root).map_err(|e| e.to_string())?;
    let desired_root = generated_root
        .parent()
        .ok_or(WORKFLOW_ASSET_MISSING)?
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join("generated");
    if generated_root.canonicalize().map_err(|e| e.to_string())? != desired_root {
        return Err("OpenRust could not keep the workflow attachment.".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let temporary = generated_root.join(format!(".tmp-{id}"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&temporary)
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    fs::create_dir(&temporary).map_err(|e| e.to_string())?;
    let result = (|| -> io::Result<()> {
        let mut file = File::options()
            .create_new(true)
            .write(true)
            .open(temporary.join(&draft.name))?;
        copy_verified(&source, &mut file)?;
        file.sync_all()?;
        drop(file);
        let (kind, preview) = draft.metadata();
        let manifest = json!({
            "version": 2, "kind": "generated-attachment", "generatedAttachmentId": id,
            "createdAt": crate::ob::iso(crate::store::now_ms()),
            "attachments": [{"id": id, "name": draft.name, "relativePath": draft.name, "size": draft.size,
                "kind": kind, "mimeType": draft.mime_type, "previewKind": preview, "sha256": draft.sha256}],
        });
        let mut record = File::options()
            .create_new(true)
            .write(true)
            .open(temporary.join(".openbot-transfer.json"))?;
        serde_json::to_writer_pretty(&mut record, &manifest)?;
        record.write_all(b"\n")?;
        record.sync_all()?;
        drop(record);
        fs::rename(&temporary, generated_root.join(&id))
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&temporary);
        return Err(match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::InvalidData => {
                WORKFLOW_ASSET_MISSING.to_owned()
            }
            _ => "OpenRust could not keep the workflow attachment.".to_owned(),
        });
    }
    Ok(id)
}

pub(crate) fn keep_workflow_asset(draft_id: &str) -> Result<String, String> {
    let mut drafts = DRAFTS.lock().unwrap_or_else(|error| error.into_inner());
    let index = drafts
        .iter()
        .position(|draft| draft.id == draft_id)
        .ok_or(WORKFLOW_ASSET_MISSING)?;
    let root = drafts_root();
    let id = store_workflow_asset(&root, &generated_root(), &drafts[index])?;
    let draft = drafts.remove(index);
    drop(drafts);
    // The stored copy has already been published. A failed cleanup cannot lose it.
    if let Some(source) = owned_file(&root, &draft.id, &draft.name) {
        let _ = fs::remove_file(source);
        let _ = fs::remove_dir(root.join(draft.id));
    }
    crate::storage::invalidate();
    Ok(id)
}

fn stored_workflow_asset(root: &Path, id: &str) -> Option<Stored> {
    let manifest = owned_file(root, id, ".openbot-transfer.json")?;
    let document: Value =
        serde_json::from_reader(File::open(manifest).ok()?.take(16 * 1024)).ok()?;
    let files = document["attachments"].as_array()?;
    let [file] = files.as_slice() else {
        return None;
    };
    let name = file["name"].as_str()?;
    let mime = file["mimeType"].as_str()?;
    if document["version"] != 2
        || document["kind"] != "generated-attachment"
        || document["generatedAttachmentId"] != id
        || file["id"] != id
        || file["relativePath"] != name
        || name.eq_ignore_ascii_case(".openbot-transfer.json")
        || !workflow_asset_type(mime)
    {
        return None;
    }
    let path = owned_file(root, id, name)?;
    Some(Stored {
        id: id.to_owned(),
        name: name.to_owned(),
        mime_type: mime.to_owned(),
        path,
        size: file["size"].as_u64()?,
        sha256: file["sha256"].as_str()?.to_owned(),
    })
}

pub(crate) fn workflow_asset(id: &str) -> Option<Stored> {
    stored_workflow_asset(&generated_root(), id)
}

/// The drafts a message takes, checked before anything is queued.
pub fn take_drafts(ids: &[String]) -> Result<Vec<Stored>, String> {
    let drafts = DRAFTS.lock().unwrap_or_else(|e| e.into_inner());
    let taken: Vec<Stored> = ids
        .iter()
        .map(|id| {
            drafts
                .iter()
                .find(|d| &d.id == id)
                .cloned()
                .ok_or_else(|| DRAFT_GONE.to_string())
        })
        .collect::<Result<_, _>>()?;
    let mut unique = ids.to_vec();
    unique.sort();
    unique.dedup();
    if unique.len() != taken.len() {
        return Err("Duplicate attachment draft.".into());
    }
    if taken.len() > MAX_ATTACHMENTS {
        return Err(format!("Attach at most {MAX_ATTACHMENTS} files."));
    }
    Ok(taken)
}

/// commitMessageTransfer: the files go to `Shared/Transfers/<transfer>/` with the manifest; the
/// drafts are discarded once the message holds its copies.
pub fn commit(
    store: &Store,
    agent_id: &str,
    queue_id: i64,
    drafts: &[Stored],
) -> Result<Vec<Stored>, String> {
    if drafts.is_empty() {
        return Ok(vec![]);
    }
    crate::storage::invalidate();
    let transfer = uuid::Uuid::new_v4().to_string();
    let temporary = transfers_root().join(format!(".tmp-{transfer}"));
    let final_root = transfers_root().join(&transfer);
    let result = (|| {
        std::fs::create_dir_all(&temporary).map_err(|e| e.to_string())?;
        let mut used = Vec::new();
        let mut stored = Vec::new();
        let mut total = 0u64;
        for draft in drafts {
            let source = inspect_source(&draft.path.to_string_lossy())?;
            let name = unique_name(&sanitize_name(&source.to_string_lossy()), &mut used);
            let target = temporary.join(&name);
            std::fs::copy(&source, &target).map_err(|e| e.to_string())?;
            let bytes = std::fs::read(&target).map_err(|e| e.to_string())?;
            if bytes.len() as u64 > FILE_BYTES {
                return Err(format!("{name} is larger than the 100 MB limit."));
            }
            total += bytes.len() as u64;
            if total > TOTAL_BYTES {
                return Err(TOTAL_TOO_LARGE.into());
            }
            stored.push(Stored {
                id: uuid::Uuid::new_v4().to_string(),
                mime_type: heif_safe(&name, &bytes, Some(&draft.mime_type)),
                path: final_root.join(&name),
                size: bytes.len() as u64,
                sha256: sha256_hex(&bytes),
                name,
            });
        }
        let manifest = json!({
            "version": 2,
            "kind": "message-transfer",
            "transferId": transfer,
            "messageId": format!("q{queue_id}"),
            "sender": {"kind": "user"},
            "recipientAgentIds": [agent_id],
            "createdAt": crate::ob::iso(crate::store::now_ms()),
            "attachments": stored.iter().map(|a| {
                let summary = a.summary();
                json!({"id": a.id, "name": a.name, "relativePath": a.name, "size": a.size, "kind": summary["kind"],
                    "mimeType": a.mime_type, "previewKind": summary["previewKind"], "sha256": a.sha256})
            }).collect::<Vec<_>>(),
        });
        std::fs::write(
            temporary.join(".openbot-transfer.json"),
            serde_json::to_string_pretty(&manifest).unwrap_or_default(),
        )
        .map_err(|e| e.to_string())?;
        std::fs::rename(&temporary, &final_root).map_err(|e| e.to_string())?;
        Ok(stored)
    })();
    let stored = match result {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&temporary);
            return Err(e);
        }
    };
    let db = store.db();
    let start: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM attachments WHERE queue_id = ?1",
            [queue_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    for (index, a) in stored.iter().enumerate() {
        let position = start + index as i64;
        let _ = db.execute(
            "INSERT INTO attachments (id, agent_id, queue_id, position, name, size, mime_type, path, sha256, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![a.id, agent_id, queue_id, position, a.name, a.size as i64, a.mime_type, a.path.to_string_lossy(), a.sha256, crate::store::now_ms()],
        );
    }
    drop(db);
    for draft in drafts {
        discard_draft(&draft.id);
    }
    Ok(stored)
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Stored> {
    Ok(Stored {
        id: r.get(0)?,
        name: r.get(1)?,
        size: r.get::<_, i64>(2)?.max(0) as u64,
        mime_type: r.get(3)?,
        path: PathBuf::from(r.get::<_, String>(4)?),
        sha256: r.get(5)?,
    })
}

const COLUMNS: &str = "id, name, size, mime_type, path, sha256";

/// Files referenced by a sent or queued message, excluding drafts and orphan rows.
pub(crate) fn for_backup(store: &Store) -> rusqlite::Result<Vec<(i64, i64, Stored)>> {
    let db = store.db();
    let mut statement = db.prepare(
        "WITH sent AS (
            SELECT agent_id, ext_id, ROW_NUMBER() OVER (ORDER BY id) AS position
            FROM messages
        )
        SELECT a.id, a.name, a.size, a.mime_type, a.path, a.sha256, a.queue_id,
               COALESCE(MIN(sent.position), (SELECT COUNT(*) FROM messages) + a.queue_id)
        FROM attachments a
        LEFT JOIN sent ON sent.agent_id = a.agent_id AND sent.ext_id = 'q' || a.queue_id
        LEFT JOIN queue q ON q.agent_id = a.agent_id AND q.id = a.queue_id
        WHERE sent.position IS NOT NULL OR q.state IN ('pending', 'running')
        GROUP BY a.id
        ORDER BY 8, a.position, a.id",
    )?;
    statement
        .query_map([], |r| Ok((r.get(7)?, r.get(6)?, row(r)?)))?
        .collect()
}

/// The attachments of a queued or sent message.
pub fn of_queue_item(store: &Store, queue_id: i64) -> Vec<Stored> {
    let db = store.db();
    let Ok(mut st) = db.prepare(&format!(
        "SELECT {COLUMNS} FROM attachments WHERE queue_id = ?1 ORDER BY position"
    )) else {
        return vec![];
    };
    st.query_map([queue_id], row)
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

/// The files kept under a lane (a chat or a task).
pub fn of_lane(store: &Store, lane: &str) -> Vec<Stored> {
    let db = store.db();
    let Ok(mut st) = db.prepare(&format!(
        "SELECT {COLUMNS} FROM attachments WHERE agent_id = ?1"
    )) else {
        return vec![];
    };
    st.query_map([lane], row)
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

/// A sent file's bytes go once no message keeps them, when OpenRust manages them.
pub fn remove_file_if_unused(store: &Store, path: &Path) {
    let in_use: bool = store
        .db()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM attachments WHERE path = ?1)",
            [path.to_string_lossy()],
            |r| r.get(0),
        )
        .unwrap_or(true);
    if !in_use && path.starts_with(transfers_root()) {
        let _ = std::fs::remove_file(path);
    }
}

/// draftName: the name of a draft, for the title of a task started with files only.
pub fn draft_name(id: &str) -> Option<String> {
    DRAFTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|d| d.id == id)
        .map(|d| d.name.clone())
}

/// The attachment summaries a message carries, by its `q<id>` message id.
pub fn summaries_for_message(store: &Store, ext_id: Option<&str>) -> Vec<Value> {
    match ext_id
        .and_then(|e| e.strip_prefix('q'))
        .and_then(|n| n.parse::<i64>().ok())
    {
        Some(queue_id) => of_queue_item(store, queue_id)
            .iter()
            .map(Stored::summary)
            .collect(),
        None => vec![],
    }
}

/// The checks of an edit to a queued message's files (updateQueuedMessage): every kept file is
/// the message's, and every draft is still there. Gives the drafts.
pub fn check_edit(
    store: &Store,
    queue_id: i64,
    keep: &[String],
    draft_ids: &[String],
) -> Result<Vec<Stored>, String> {
    let current = of_queue_item(store, queue_id);
    if keep.iter().any(|id| !current.iter().any(|a| &a.id == id)) {
        return Err("This attachment is not in the message.".into());
    }
    let drafts = take_drafts(draft_ids).map_err(|e| {
        if e.starts_with("Duplicate") {
            "Duplicate attachment drafts.".into()
        } else {
            e
        }
    })?;
    if keep.len() + drafts.len() > MAX_ATTACHMENTS {
        return Err(format!("Attach at most {MAX_ATTACHMENTS} files."));
    }
    Ok(drafts)
}

/// A queued message's files after an edit: the kept ones, then the new drafts; the files it no
/// longer holds are deleted.
pub fn replace(
    store: &Store,
    agent_id: &str,
    queue_id: i64,
    keep: &[String],
    drafts: &[Stored],
) -> Result<(), String> {
    let removed: Vec<Stored> = of_queue_item(store, queue_id)
        .into_iter()
        .filter(|a| !keep.contains(&a.id))
        .collect();
    let committed = commit(store, agent_id, queue_id, drafts)?;
    let db = store.db();
    for a in &removed {
        let _ = db.execute("DELETE FROM attachments WHERE id = ?1", [&a.id]);
    }
    for (position, id) in keep.iter().enumerate() {
        let _ = db.execute(
            "UPDATE attachments SET position = ?2 WHERE id = ?1",
            params![id, position as i64 - keep.len() as i64],
        );
    }
    drop(db);
    rewrite_queue_text(store, queue_id, drafts, &committed);
    for a in removed {
        let _ = std::fs::remove_file(&a.path);
    }
    Ok(())
}

/// resolveAttachment: a draft or a message's attachment.
pub fn resolve(store: &Store, id: &str) -> Option<Stored> {
    if let Some(d) = DRAFTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|d| d.id == id)
    {
        return Some(d.clone());
    }
    let attachment = store
        .db()
        .query_row(
            &format!("SELECT {COLUMNS} FROM attachments WHERE id = ?1"),
            [id],
            row,
        )
        .ok();
    attachment.or_else(|| workflow_asset(id))
}

static REFERENCE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"@\[([^\]\r\n]+)\]\(attachment:([^)\r\n]+)\)").expect("valid pattern")
});

/// serializeAttachmentReference.
fn reference(name: &str, id: &str) -> String {
    static BREAKS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\]\r\n]+").expect("valid pattern"));
    let collapsed = BREAKS.replace_all(name, " ");
    let safe_name = Some(crate::js::trim(&collapsed).to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "file".into());
    let safe_id = crate::js::trim(&id.replace([')', '\r', '\n'], "")).to_string();
    format!("@[{safe_name}](attachment:{safe_id})")
}

/// rewriteAttachmentReferences: each `@[name](attachment:id)` points at the file it now names,
/// or becomes its plain name.
pub fn rewrite_references(
    text: &str,
    resolve: impl Fn(&str) -> Option<(String, String)>,
) -> String {
    REFERENCE
        .replace_all(text, |c: &regex::Captures| match resolve(&c[2]) {
            Some((id, name)) => reference(&name, &id),
            None => c[1].to_string(),
        })
        .to_string()
}

/// expandAttachmentReferences: the references read as the files' names.
pub fn expand_references(text: &str, attached: &[Stored]) -> String {
    REFERENCE
        .replace_all(text, |c: &regex::Captures| {
            attached
                .iter()
                .find(|a| a.id == c[2])
                .map(|a| a.name.clone())
                .unwrap_or_else(|| c[1].to_string())
        })
        .to_string()
}

/// The queued message's text after its drafts became files: references to a draft point at the
/// file made from it, references to a kept file stay, any other becomes its name.
pub fn rewrite_queue_text(store: &Store, queue_id: i64, drafts: &[Stored], committed: &[Stored]) {
    let current = of_queue_item(store, queue_id);
    let db = store.db();
    let Ok(text) = db.query_row("SELECT content FROM queue WHERE id = ?1", [queue_id], |r| {
        r.get::<_, String>(0)
    }) else {
        return;
    };
    let rewritten = rewrite_references(&text, |id| {
        if let Some(i) = drafts.iter().position(|d| d.id == id) {
            return committed.get(i).map(|a| (a.id.clone(), a.name.clone()));
        }
        current
            .iter()
            .find(|a| a.id == id)
            .map(|a| (a.id.clone(), a.name.clone()))
    });
    if rewritten != text {
        let _ = db.execute(
            "UPDATE queue SET content = ?2 WHERE id = ?1",
            params![queue_id, rewritten],
        );
    }
}

/// The prompt with the message's files (deliveryPromptInput): an empty message says that the user
/// shared files, and the files are listed with their paths.
pub fn prompt_with_files(prompt: &str, attached: &[Stored]) -> String {
    let expanded = expand_references(prompt, attached);
    if attached.is_empty() {
        return expanded;
    }
    let text = if expanded.trim().is_empty() {
        ONLY_FILES
    } else {
        expanded.as_str()
    };
    let lines: Vec<String> = attached
        .iter()
        .map(|a| format!("- {}: {}", a.name, a.path.display()))
        .collect();
    format!("{text}{ATTACHED_FILES_HEADER}{}", lines.join("\n"))
}

// ---------- the openbot-attachment protocol ----------

/// The `openbot-attachment://file/<id>` protocol: the file itself, with Range support for media.
pub fn serve(store: &Store, uri: &str, range: Option<&str>) -> files::Served {
    let not_found = || files::Served {
        status: 404,
        headers: vec![],
        body: b"Not found".to_vec(),
    };
    let Ok(url) = url::Url::parse(uri) else {
        return not_found();
    };
    let Some(id) = url
        .path_segments()
        .and_then(|mut s| s.rfind(|p| !p.is_empty()))
        .map(files::decode_uri_component)
    else {
        return not_found();
    };
    let Some(a) = resolve(store, &id) else {
        return not_found();
    };
    let Ok(bytes) = std::fs::read(&a.path) else {
        return not_found();
    };
    let mut headers = vec![
        ("Content-Type", a.mime_type.clone()),
        ("Cache-Control", "no-store".to_string()),
        ("X-Content-Type-Options", "nosniff".to_string()),
        ("Access-Control-Allow-Origin", "*".to_string()),
        ("Accept-Ranges", "bytes".to_string()),
        ("Content-Disposition", inline_disposition(&a.name)),
    ];
    let base = a
        .mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if ["text/html", "application/xhtml+xml", "image/svg+xml"].contains(&base.as_str()) {
        headers.push(("Content-Security-Policy", "sandbox".into()));
    }
    let total = bytes.len();
    if let Some((start, end)) = range.and_then(|r| parse_range(r, total)) {
        headers.push(("Content-Range", format!("bytes {start}-{end}/{total}")));
        return files::Served {
            status: 206,
            headers,
            body: bytes[start..=end].to_vec(),
        };
    }
    files::Served {
        status: 200,
        headers,
        body: bytes,
    }
}

fn parse_range(range: &str, total: usize) -> Option<(usize, usize)> {
    let spec = range.trim().strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    if total == 0 {
        return None;
    }
    let (start, end) = if start.is_empty() {
        let suffix: usize = end.parse().ok()?;
        (total.saturating_sub(suffix), total - 1)
    } else {
        let start: usize = start.parse().ok()?;
        let end = if end.is_empty() {
            total - 1
        } else {
            end.parse::<usize>().ok()?.min(total - 1)
        };
        (start, end)
    };
    (start <= end && start < total).then_some((start, end))
}

fn inline_disposition(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(
        "inline; filename=\"{ascii}\"; filename*=UTF-8''{}",
        files::encode_uri_component(name)
    )
}

// ---------- IPC ----------

fn parse_data(list: &Value) -> Result<Vec<DataInput>, String> {
    let invalid = || "Invalid attachment data.".to_string();
    list.as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|item| {
            let name = item["name"]
                .as_str()
                .filter(|n| crate::js::len(n) <= NAME_LIMIT)
                .ok_or_else(invalid)?;
            let mime_type = item["mimeType"]
                .as_str()
                .filter(|m| crate::js::len(m) <= MIME_LIMIT)
                .ok_or_else(invalid)?;
            let bytes = crate::js::bytes(&item["bytes"]).ok_or_else(invalid)?;
            Ok(DataInput {
                name: name.into(),
                mime_type: mime_type.into(),
                bytes,
            })
        })
        .collect()
}

/// parseImportAttachments.
fn parse_import(p: &Value) -> Result<(Vec<String>, Vec<DataInput>), String> {
    let (Some(paths), Some(data)) = (p["paths"].as_array(), p["data"].as_array()) else {
        return Err("Invalid attachment import.".into());
    };
    if paths.len() + data.len() > MAX_ATTACHMENTS {
        return Err(format!("Choose at most {MAX_ATTACHMENTS} files."));
    }
    let paths: Vec<String> = paths
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty() && crate::js::len(s) <= 4096)
                .map(String::from)
        })
        .collect::<Option<_>>()
        .ok_or("Invalid attachment path.")?;
    if let Some(r) = p.get("requestId") {
        let ok = r.as_str().is_some_and(|s| {
            !crate::js::trim(s).is_empty() && crate::js::len(s) <= IDENTIFIER_LIMIT
        });
        if !ok {
            return Err("requestId is required.".into());
        }
    }
    Ok((paths, parse_data(&p["data"])?))
}

fn attachment_id(v: &Value) -> Result<String, String> {
    let s = v
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or("attachmentId is required.")?;
    if crate::js::len(s) > IDENTIFIER_LIMIT {
        return Err("attachmentId is too long.".into());
    }
    Ok(s.to_string())
}

/// chooseAttachments: the Windows file picker over the window.
fn choose(b: &Backend, filter: &str) -> Vec<String> {
    let pt = crate::tray::portuguese_in(&b.store);
    let mut dialog = rfd::FileDialog::new();
    if filter == "images" {
        dialog = dialog.add_filter(
            if pt { "Imagens" } else { "Images" },
            files::image_extensions(),
        );
    }
    if let Some(window) = b
        .app
        .get()
        .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
    {
        dialog = dialog.set_parent(&window);
    }
    dialog
        .pick_files()
        .unwrap_or_default()
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect()
}

/// safeFileName (attachment-handlers.ts).
fn safe_file_name(name: &str) -> String {
    let base = name
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if "<>:\"|?*".contains(c) || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    cleaned.trim_end_matches(['.', ' ']).to_string()
}

/// saveAttachmentArchive: the chosen attachments in one ZIP file.
fn download_archive(b: &Backend, p: &Value) -> Result<(), String> {
    let list = p["attachments"]
        .as_array()
        .filter(|l| l.len() >= 3 && l.len() <= MAX_ATTACHMENTS)
        .ok_or("Invalid attachment list.")?;
    let items: Vec<(String, String)> = list
        .iter()
        .map(|i| {
            let id = attachment_id(&i["id"])?;
            let name = i["name"]
                .as_str()
                .filter(|n| !crate::js::trim(n).is_empty())
                .ok_or("attachment name is required.")?;
            if crate::js::len(name) > NAME_LIMIT {
                return Err("attachment name is too long.".to_string());
            }
            Ok((id, name.to_string()))
        })
        .collect::<Result<_, String>>()?;
    let mut ids: Vec<&String> = items.iter().map(|(id, _)| id).collect();
    ids.sort();
    ids.dedup();
    if ids.len() != items.len() {
        return Err("Duplicate attachments.".into());
    }
    let Some(destination) = files::choose_save_path(b, "attachments.zip") else {
        return Ok(());
    };
    let mut used: Vec<String> = Vec::new();
    let mut total = 0u64;
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(6));
        for (id, name) in &items {
            let a = resolve(&b.store, id).ok_or("Attachment was not found.")?;
            if std::fs::metadata(&a.path).map(|m| m.len()).unwrap_or(0) > FILE_BYTES {
                return Err("A file exceeds the 100 MB limit.".into());
            }
            let bytes = std::fs::read(&a.path).map_err(|e| e.to_string())?;
            total += bytes.len() as u64;
            if total > TOTAL_BYTES {
                return Err(TOTAL_TOO_LARGE.into());
            }
            let safe = Some(safe_file_name(name))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "attachment".into());
            let (stem, ext) = match safe.rfind('.').filter(|&i| i > 0) {
                Some(i) => (safe[..i].to_string(), safe[i..].to_string()),
                None => (safe.clone(), String::new()),
            };
            let mut shown = safe.clone();
            let mut suffix = 2;
            while used.contains(&shown.to_lowercase()) || shown == "__proto__" {
                shown = format!("{stem} ({suffix}){ext}");
                suffix += 1;
            }
            used.push(shown.to_lowercase());
            zip.start_file(format!("./{shown}"), options)
                .map_err(|e| e.to_string())?;
            std::io::Write::write_all(&mut zip, &bytes).map_err(|e| e.to_string())?;
        }
        zip.finish().map_err(|e| e.to_string())?;
    }
    let temporary = PathBuf::from(format!(
        "{}.{}.tmp",
        destination.display(),
        uuid::Uuid::new_v4()
    ));
    let written = std::fs::write(&temporary, buffer.into_inner())
        .and_then(|_| std::fs::rename(&temporary, &destination));
    let _ = std::fs::remove_file(&temporary);
    written.map_err(|e| e.to_string())
}

/// openAttachmentForServer (local).
fn open_attachment(b: &Backend, p: &Value, server: Option<&Value>) -> Result<(), String> {
    let action = p["action"]
        .as_str()
        .filter(|a| ["open", "reveal", "download"].contains(a))
        .ok_or("Invalid attachment action.")?;
    if p.get("size").is_some_and(|size| {
        !size
            .as_f64()
            .is_some_and(|n| n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n))
    }) {
        return Err("Invalid attachment size.".into());
    }
    let id = attachment_id(&p["attachmentId"])?;
    if action == "download" {
        download::require_local(server)?;
        let root = transfers_root();
        return download::save(
            || download::message_attachment(&b.store.db(), &root, &id),
            |suggested| files::choose_save_path(b, suggested),
            |progress| b.ob.emit_channel(download::EVENT, progress),
        );
    }
    open_stored(b, &id, action)
}

/// openAttachmentForServer (local): open, reveal, download through a save dialog, or save in
/// Downloads under a free name.
pub fn open_stored(b: &Backend, id: &str, action: &str) -> Result<(), String> {
    let a = resolve(&b.store, id).ok_or(UNAVAILABLE)?;
    match action {
        "save" => save_in_downloads(&a),
        "download" => {
            let safe_id: String = Path::new(id)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            let suggested = Path::new(&a.name)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "attachment-{}",
                        if safe_id.is_empty() {
                            "attachment".into()
                        } else {
                            safe_id
                        }
                    )
                });
            if let Some(target) = files::choose_save_path(b, &suggested) {
                std::fs::copy(&a.path, target).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        "reveal" => {
            files::show_item_in_folder(&a.path);
            Ok(())
        }
        _ => files::open_or_reveal(&a.path),
    }
}

/// saveInDownloads: `name`, then `name (2)`, ... up to 1000 tries, never over a file.
fn save_in_downloads(a: &Stored) -> Result<(), String> {
    let safe = Some(safe_file_name(&a.name))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "attachment".into());
    let ext = Path::new(&safe)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let stem = &safe[..safe.len() - ext.len()];
    let folder = files::downloads();
    let mut source = std::fs::File::open(&a.path).map_err(|e| e.to_string())?;
    for attempt in 1..=1000 {
        let path = folder.join(if attempt == 1 {
            safe.clone()
        } else {
            format!("{stem} ({attempt}){ext}")
        });
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut target) => {
                return std::io::copy(&mut source, &mut target)
                    .map(|_| ())
                    .map_err(|e| e.to_string());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 1000 => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

/// searchConversationFiles: sent messages' files, newest first, by name.
fn search_files(b: &Backend, p: &Value) -> Result<Value, String> {
    let query = p["query"].as_str().ok_or("Invalid file search.")?;
    let limit = match p.get("limit") {
        None => 50,
        Some(v) => v
            .as_f64()
            .filter(|n| n.fract() == 0.0 && *n >= 1.0)
            .map(|n| (n as usize).min(100))
            .ok_or("The conversation page limit is invalid.")?,
    };
    let offset = match p.get("cursor").and_then(Value::as_str) {
        Some(c) => crate::conversation_reads::decode_cursor(c)?,
        None => 0,
    };
    let normalized = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let db = b.store.db();
    let mut st = db
        .prepare(&format!(
            "SELECT a.agent_id, a.queue_id, a.created_at, {} FROM attachments a
             JOIN messages m ON m.agent_id = a.agent_id AND m.ext_id = 'q' || a.queue_id
             ORDER BY a.created_at DESC, a.id DESC",
            COLUMNS
                .split(", ")
                .map(|c| format!("a.{c}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
        .map_err(|e| e.to_string())?;
    let rows: Vec<(String, i64, i64, Stored)> = st
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                Stored {
                    id: r.get(3)?,
                    name: r.get(4)?,
                    size: r.get::<_, i64>(5)?.max(0) as u64,
                    mime_type: r.get(6)?,
                    path: PathBuf::from(r.get::<_, String>(7)?),
                    sha256: r.get(8)?,
                },
            ))
        })
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|(_, _, _, a)| {
            normalized.is_empty()
                || a.name
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()
                    .contains(&normalized)
        })
        .skip(offset)
        .take(limit + 1)
        .collect();
    let more = rows.len() > limit;
    let results: Vec<Value> = rows
        .iter()
        .take(limit)
        .map(|(agent, queue, created, a)| json!({"agentId": agent, "messageId": format!("q{queue}"), "createdAt": crate::ob::iso(*created), "attachment": a.summary()}))
        .collect();
    Ok(
        json!({"results": results, "nextCursor": if more { Value::String(crate::conversation_reads::encode_cursor(offset + limit)) } else { Value::Null }}),
    )
}

pub fn handle(
    b: &Backend,
    channel: &str,
    p: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:import-attachments" => parse_import(p)
            .and_then(|(paths, data)| prepare(&paths, data))
            .map(Value::from),
        "agent:import-attachment-data" => parse_data(p)
            .and_then(|data| prepare(&[], data))
            .map(Value::from),
        "agent:choose-attachments" => match p["filter"]
            .as_str()
            .filter(|f| *f == "all" || *f == "images")
        {
            Some(filter) => {
                let picked = choose(b, filter);
                prepare(&picked, vec![]).map(Value::from)
            }
            None => Err("Invalid attachment picker filter.".into()),
        },
        "agent:discard-draft-attachment" => attachment_id(p).map(|id| {
            discard_draft(&id);
            Value::Null
        }),
        "agent:open-attachment" => open_attachment(b, p, server).map(|_| Value::Null),
        "agent:download-attachments" => download_archive(b, p).map(|_| Value::Null),
        "agent:stop-attachment-download" => attachment_id(p).map(|_| Value::Null),
        "agent:search-conversation-files" => search_files(b, p),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_workflow_media_in_a_generated_transfer() {
        let root =
            std::env::temp_dir().join(format!("openrust-workflow-asset-{}", uuid::Uuid::new_v4()));
        let drafts = root.join("drafts");
        let generated = root.join("transfers").join("generated");
        let draft_id = uuid::Uuid::new_v4().to_string();
        let name = "example.png";
        let path = drafts.join(&draft_id).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"fixture").unwrap();
        let mut draft = Stored {
            id: draft_id,
            name: name.to_owned(),
            size: 7,
            mime_type: "image/png".to_owned(),
            path,
            sha256: sha256_hex(b"fixture"),
        };
        let id = store_workflow_asset(&drafts, &generated, &draft).unwrap();
        assert_ne!(id, draft.id);
        let kept = stored_workflow_asset(&generated, &id).unwrap();
        assert_eq!(fs::read(kept.path).unwrap(), b"fixture");
        draft.mime_type = "image/svg+xml".to_owned();
        assert_eq!(
            store_workflow_asset(&drafts, &generated, &draft).unwrap_err(),
            WORKFLOW_ASSET_TYPE
        );
        draft.name = "../example.png".to_owned();
        draft.mime_type = "image/png".to_owned();
        assert_eq!(
            store_workflow_asset(&drafts, &generated, &draft).unwrap_err(),
            WORKFLOW_ASSET_MISSING
        );
        assert_eq!(fs::read_dir(&generated).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn names() {
        assert_eq!(
            sanitize_name(r"C:\x\Relatório final (v2).pdf"),
            "Relatório final -v2-.pdf"
        );
        assert_eq!(sanitize_name("...hidden"), "hidden");
        assert_eq!(sanitize_name("???"), "-");
        let mut used = vec![];
        assert_eq!(unique_name("a.txt", &mut used), "a.txt");
        assert_eq!(unique_name("A.txt", &mut used), "A-2.txt");
        assert_eq!(unique_name("a.txt", &mut used), "a-3.txt");
    }

    #[test]
    fn metadata_and_prompt() {
        let a = Stored {
            id: "1".into(),
            name: "x.png".into(),
            size: 3,
            mime_type: mime_for("x.png", Some("image/png")),
            path: PathBuf::from("C:/t/x.png"),
            sha256: String::new(),
        };
        assert_eq!(a.summary()["kind"], "image");
        assert_eq!(a.summary()["previewUrl"], "openbot-attachment://file/1");
        let svg = Stored {
            mime_type: mime_for("d.svg", Some("text/plain")),
            ..a.clone()
        };
        assert_eq!(
            (
                svg.summary()["kind"].clone(),
                svg.summary()["previewKind"].clone()
            ),
            (json!("file"), json!("image"))
        );
        assert_eq!(
            prompt_with_files("", std::slice::from_ref(&a)),
            format!(
                "{ONLY_FILES}\n\nAttached local files:\n- x.png: {}",
                a.path.display()
            )
        );
        assert_eq!(prompt_with_files("hi", &[]), "hi");
        let mut heic = vec![0, 0, 0, 24];
        heic.extend(b"ftypheic\0\0\0\0mif1heic");
        assert_eq!(heif_safe("p.jpg", &heic, None), "application/octet-stream");
        assert_eq!(parse_range("bytes=2-", 10), Some((2, 9)));
        assert_eq!(parse_range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(parse_range("bytes=11-", 10), None);
        let text = "olha @[a.png](attachment:d1) e @[b](attachment:zz)";
        assert_eq!(
            rewrite_references(text, |id| (id == "d1")
                .then(|| ("n1".into(), "a.png".into()))),
            "olha @[a.png](attachment:n1) e b"
        );
        let n1 = Stored {
            id: "n1".into(),
            name: "a.png".into(),
            ..a.clone()
        };
        assert_eq!(
            expand_references("x @[old](attachment:n1)", &[n1]),
            "x a.png"
        );
    }
}
