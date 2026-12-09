//! Prepare local drafts and report bytes written for an import request.

use super::{
    DataInput, FILE_BYTES, MAX_ATTACHMENTS, MAX_DRAFTS, MIME_LIMIT, NAME_LIMIT, Stored,
    TOTAL_BYTES, TOTAL_TOO_LARGE, files, heif_safe, inspect_source, parse_import, sanitize_name,
    sha256_hex,
};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;

// coverage-partial: agent:attachment-import-progress — progresso da gravação local na janela que iniciou a importação; transferência remota pendente
pub(super) const EVENT: &str = "agent:attachment-import-progress";

pub(super) fn request(
    root: &Path,
    drafts: &Mutex<Vec<Stored>>,
    payload: &Value,
    server: Option<&Value>,
    renderer: &str,
    mut emit: impl FnMut(&str, Value),
) -> Result<Vec<Value>, String> {
    if server.is_some_and(|id| id.as_str() != Some(crate::ob::LOCAL_SERVER)) {
        return Err("Attachment import is only available on the local server.".into());
    }
    let (paths, data, request_id) = parse_import(payload)?;
    prepare(root, drafts, &paths, data, |sent, total| {
        if let Some(request_id) = request_id {
            emit(
                renderer,
                json!({
                    "serverId": crate::ob::LOCAL_SERVER,
                    "requestId": request_id,
                    "sent": sent,
                    "total": total,
                }),
            );
        }
    })
}

struct SourceFile {
    name: String,
    file: File,
    size: u64,
}

impl SourceFile {
    fn open(path: &str) -> Result<Self, String> {
        let path = inspect_source(path)?;
        let name = sanitize_name(&path.to_string_lossy());
        let file = File::open(path).map_err(|error| error.to_string())?;
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_file() {
            return Err(format!("Only regular files can be attached: {name}"));
        }
        let size = metadata.len();
        check_size(&name, size)?;
        Ok(Self { name, file, size })
    }
}

fn check_size(name: &str, size: u64) -> Result<(), String> {
    if size == 0 {
        return Err(format!(
            "{name} is empty or OpenBot cannot read it. Save the file again, then attach it again."
        ));
    }
    if size > FILE_BYTES {
        return Err(format!("{name} is larger than the 100 MB limit."));
    }
    Ok(())
}

fn input_name(input: &DataInput) -> String {
    sanitize_name(if input.name.is_empty() {
        "pasted-image.png"
    } else {
        &input.name
    })
}

fn write_draft(
    root: &Path,
    prepared: &mut Vec<Stored>,
    name: String,
    bytes: &[u8],
    given: Option<&str>,
    written: &mut impl FnMut(usize),
) -> Result<(), String> {
    let id = uuid::Uuid::new_v4().to_string();
    let directory = root.join(&id);
    let path = directory.join(&name);
    fs::create_dir(&directory).map_err(|error| error.to_string())?;
    let draft = Stored {
        id,
        mime_type: heif_safe(&name, bytes, given),
        size: bytes.len() as u64,
        sha256: sha256_hex(bytes),
        path,
        name,
    };
    let target = File::create_new(&draft.path);
    prepared.push(draft);
    let mut target = target.map_err(|error| error.to_string())?;
    for chunk in bytes.chunks(256 * 1024) {
        target.write_all(chunk).map_err(|error| error.to_string())?;
        written(chunk.len());
    }
    target.sync_all().map_err(|error| error.to_string())
}

pub(super) fn prepare(
    root: &Path,
    drafts: &Mutex<Vec<Stored>>,
    paths: &[String],
    data: Vec<DataInput>,
    mut progress: impl FnMut(u64, u64),
) -> Result<Vec<Value>, String> {
    let count = paths.len() + data.len();
    if count == 0 {
        return Ok(Vec::new());
    }
    if count > MAX_ATTACHMENTS {
        return Err(format!("Choose at most {MAX_ATTACHMENTS} files."));
    }
    let limit_error = || format!("Keep at most {MAX_DRAFTS} draft attachments.");
    if drafts.lock().unwrap_or_else(|e| e.into_inner()).len() + count > MAX_DRAFTS {
        return Err(limit_error());
    }
    if paths
        .iter()
        .any(|path| path.is_empty() || crate::js::len(path) > 4096)
    {
        return Err("An attachment path is invalid.".into());
    }
    let source_files = paths
        .iter()
        .map(|path| SourceFile::open(path))
        .collect::<Result<Vec<_>, _>>()?;
    let mut total = source_files.iter().map(|file| file.size).sum::<u64>();
    for item in &data {
        if crate::js::len(&item.name) > NAME_LIMIT || crate::js::len(&item.mime_type) > MIME_LIMIT {
            return Err("Attachment metadata is too long.".into());
        }
        let size = item.bytes.len() as u64;
        check_size(&input_name(item), size)?;
        total += size;
    }
    if total > TOTAL_BYTES {
        return Err(TOTAL_TOO_LARGE.into());
    }

    fs::create_dir_all(root).map_err(|error| error.to_string())?;
    progress(0, total);
    let mut sent = 0;
    let mut last = 0;
    let mut written = |len| {
        sent += len as u64;
        if sent < total && sent - last >= 1024 * 1024 {
            progress(sent, total);
            last = sent;
        }
    };
    let mut prepared = Vec::with_capacity(count);
    let result = (|| {
        for SourceFile { name, file, size } in source_files {
            let mut bytes = Vec::new();
            file.take(size + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| error.to_string())?;
            if bytes.len() as u64 != size {
                return Err(format!("{name} changed during import. Attach it again."));
            }
            write_draft(root, &mut prepared, name, &bytes, None, &mut written)?;
        }
        for item in data {
            let name = input_name(&item);
            let given = files::is_supported_name(&name).then_some(item.mime_type.as_str());
            write_draft(root, &mut prepared, name, &item.bytes, given, &mut written)?;
        }
        let mut drafts = drafts.lock().unwrap_or_else(|e| e.into_inner());
        if drafts.len() + prepared.len() > MAX_DRAFTS {
            return Err(limit_error());
        }
        let summaries = prepared.iter().map(Stored::summary).collect();
        drafts.append(&mut prepared);
        Ok(summaries)
    })();
    if result.is_ok() {
        // The preload delivers the terminal completed/error event from the invoke result.
        progress(total, total);
    } else {
        for draft in prepared {
            if let Some(directory) = draft.path.parent() {
                let _ = fs::remove_dir_all(directory);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("openrust-import-progress-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn import_progress_targets_its_renderer_and_finishes_after_drafts_are_saved() {
        let fixture = Fixture::new();
        let root = fixture.0.join("drafts");
        let source = fixture.0.join("example.txt");
        let bytes = vec![b'x'; 1024 * 1024 + 1];
        fs::write(&source, &bytes).unwrap();
        let drafts = Mutex::new(Vec::new());
        let total = bytes.len() + 4;
        let payload = json!({
            "paths": [source],
            "data": [{ "name": "inline.txt", "mimeType": "text/plain", "bytes": { "__openrustBytes": "dGVzdA==" } }],
            "requestId": "fixture-request",
            "renderer": "main",
        });
        for (index, renderer) in ["chat-fixture", "main"].into_iter().enumerate() {
            let mut events = Vec::new();
            let result = request(
                &root,
                &drafts,
                &payload,
                Some(&json!("local")),
                renderer,
                |target, progress| {
                    assert_eq!(target, renderer);
                    if progress["sent"] == progress["total"] {
                        let saved = drafts.lock().unwrap();
                        let saved = &saved[index * 2..];
                        assert_eq!(saved.len(), 2);
                        assert_eq!(fs::read(&saved[0].path).unwrap(), bytes);
                        assert_eq!(fs::read(&saved[1].path).unwrap(), b"test");
                    }
                    events.push(progress);
                },
            )
            .unwrap();
            assert_eq!(result[0]["name"], "example.txt");
            assert_eq!(result[1]["name"], "inline.txt");
            assert_eq!(events, [0, 1024 * 1024, total].map(|sent| json!({
                "serverId": "local", "requestId": "fixture-request", "sent": sent, "total": total
            })));
        }
    }

    #[test]
    fn import_progress_leaves_no_drafts_or_completion_when_a_source_changes() {
        let fixture = Fixture::new();
        let root = fixture.0.join("drafts");
        let first = fixture.0.join("first.txt");
        let second = fixture.0.join("second.txt");
        fs::write(&first, vec![b'x'; 1024 * 1024 + 1]).unwrap();
        fs::write(&second, b"original").unwrap();
        let drafts = Mutex::new(Vec::new());
        let payload = json!({ "paths": [first, second], "data": [], "requestId": "will-fail" });
        let mut sent = Vec::new();
        let error = request(
            &root,
            &drafts,
            &payload,
            None,
            "main",
            |target, progress| {
                assert_eq!(target, "main");
                assert_eq!(progress["requestId"], "will-fail");
                let current = progress["sent"].as_u64().unwrap();
                if current > 0 {
                    fs::write(&second, b"x").unwrap();
                }
                sent.push(current);
            },
        )
        .unwrap_err();
        assert!(error.contains("changed during import"));
        assert_eq!(sent, [0, 1024 * 1024]);
        assert!(drafts.lock().unwrap().is_empty());
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    fn import_progress_keeps_legacy_requests_silent_and_rejects_remote_scope() {
        let fixture = Fixture::new();
        let root = fixture.0.join("drafts");
        let source = fixture.0.join("example.txt");
        fs::write(&source, b"fixture").unwrap();
        let drafts = Mutex::new(Vec::new());
        let mut payload = json!({ "paths": [source], "data": [] });
        assert_eq!(
            request(&root, &drafts, &payload, None, "main", |_, _| panic!())
                .unwrap()
                .len(),
            1
        );
        payload["requestId"] = json!(" ");
        assert!(request(&root, &drafts, &payload, None, "main", |_, _| panic!()).is_err());
        payload["requestId"] = json!("remote-request");
        assert!(
            request(
                &root,
                &drafts,
                &payload,
                Some(&json!("remote")),
                "main",
                |_, _| panic!()
            )
            .is_err()
        );
        assert_eq!(drafts.lock().unwrap().len(), 1);
    }
}
