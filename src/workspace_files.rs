//! An agent's workspace files and shared files (the Files panel, file previews and opening
//! files): a port of OpenBot's workspace-paths.ts (`resolveWorkspaceFile`,
//! `listWorkspaceDirectory`, `resolveSharedFile`), file-preview.ts, file-preview-pages.ts, the
//! file part of attachment-handlers.ts (`deliverLocalFile`, `openOrRevealPath`, `chooseSavePath`)
//! and the `openbot-visual:` protocol that serves preview pages (chat-visual-protocol.ts).
//!
//! OpenRust does not track the files an agent's tools touched (`fileHistory`, `workFolders`), so
//! a link that is not in the workspace is looked up only in the agent's added folders.

use crate::ipc::Backend;
use crate::store::Agent;
use base64::Engine;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

/// INPUT_LIMITS.path / identifier.
const PATH_LIMIT: usize = 4096;
const IDENTIFIER_LIMIT: usize = 128;
/// ATTACHMENT_LIMITS.fileBytes.
pub const FILE_BYTES: u64 = 100 * 1024 * 1024;
/// WORKSPACE_DIRECTORY_LIMIT.
const DIRECTORY_LIMIT: usize = 500;
/// FILE_PREVIEW_PAGE_CAPACITY.
const PAGE_CAPACITY: usize = 8;

const PATH_IS_FOLDER: &str =
    "This link points to a folder, not a file. Ask the agent for a link to a file in the folder.";
const NO_APP: &str =
    "No app on this computer opened this file. Download it, then open it from your file manager.";

// ---------- attachment-files.ts ----------

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "avif"];
const MEDIA_EXTENSIONS: &[&str] = &["mp3", "mov"];
const CONTEXT_EXTENSIONS: &[&str] = &[
    "pdf",
    "doc",
    "docx",
    "odt",
    "rtf",
    "xls",
    "xlsx",
    "ods",
    "ppt",
    "pptx",
    "odp",
    "txt",
    "md",
    "markdown",
    "csv",
    "json",
    "jsonl",
    "log",
    "xml",
    "yaml",
    "yml",
    "bash",
    "c",
    "cc",
    "conf",
    "cpp",
    "cs",
    "css",
    "cts",
    "env",
    "eml",
    "fish",
    "go",
    "gradle",
    "h",
    "hpp",
    "htm",
    "html",
    "ini",
    "ipynb",
    "java",
    "js",
    "jsx",
    "kt",
    "kts",
    "lock",
    "mjs",
    "mts",
    "php",
    "properties",
    "ps1",
    "py",
    "rb",
    "rs",
    "scala",
    "sh",
    "sql",
    "svelte",
    "swift",
    "toml",
    "ts",
    "tsx",
    "tex",
    "vue",
    "zsh",
];
const OPENABLE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "avif", "mp3", "mov", "m4a", "wav", "aac", "ogg", "oga",
    "opus", "flac", "mp4", "pdf", "docx", "odt", "rtf", "xlsx", "ods", "pptx", "odp", "eml", "txt",
    "md", "markdown", "csv", "log",
];
pub const XLSX_MIME_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
pub const DOCX_MIME_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

fn base_name_lower(name: &str) -> String {
    name.rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

/// attachmentFileExtension.
pub fn extension(name: &str) -> Option<String> {
    let base = base_name_lower(name);
    let dot = base.rfind('.')?;
    (dot < base.len() - 1).then(|| base[dot + 1..].to_string())
}

/// ATTACHMENT_FILE_EXTENSIONS.
pub fn is_attachment_extension(ext: &str) -> bool {
    IMAGE_EXTENSIONS.contains(&ext)
        || MEDIA_EXTENSIONS.contains(&ext)
        || ["zip", "mp4", "svg"].contains(&ext)
        || CONTEXT_EXTENSIONS.contains(&ext)
}

/// isSupportedAttachmentName.
pub fn is_supported_name(name: &str) -> bool {
    let base = base_name_lower(name);
    ["dockerfile", "makefile", "procfile"].contains(&base.as_str())
        || extension(&base).is_some_and(|e| is_attachment_extension(&e))
}

/// isOpenableAttachmentName.
pub fn is_openable_name(name: &str) -> bool {
    extension(name).is_some_and(|e| OPENABLE_EXTENSIONS.contains(&e.as_str()))
}

/// The image extensions an attachment picker offers (IMAGE_ATTACHMENT_EXTENSIONS).
pub fn image_extensions() -> &'static [&'static str] {
    IMAGE_EXTENSIONS
}

/// attachmentMimeTypeForName.
pub fn mime_type_for_name(name: &str) -> &'static str {
    match extension(name).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("wav") => "audio/wav",
        Some("aac") => "audio/aac",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("mov") => "video/quicktime",
        Some("mp4") => "video/mp4",
        Some("zip") => "application/zip",
        Some("pdf") => "application/pdf",
        Some("svg") => "image/svg+xml",
        Some("eml") => "message/rfc822",
        Some("doc") => "application/msword",
        Some("docx") => DOCX_MIME_TYPE,
        Some("odt") => "application/vnd.oasis.opendocument.text",
        Some("rtf") => "application/rtf",
        Some("xls") => "application/vnd.ms-excel",
        Some("xlsx") => XLSX_MIME_TYPE,
        Some("ods") => "application/vnd.oasis.opendocument.spreadsheet",
        Some("ppt") => "application/vnd.ms-powerpoint",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("odp") => "application/vnd.oasis.opendocument.presentation",
        Some("md" | "markdown") => "text/markdown",
        Some("html" | "htm") => "text/html",
        Some("json" | "jsonl" | "ipynb") => "application/json",
        _ if is_supported_name(name) => "text/plain",
        _ => "application/octet-stream",
    }
}

/// filePreviewKindForFile.
pub fn preview_kind(name: &str, mime: &str) -> &'static str {
    let lower = name.to_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        "markdown"
    } else if mime.starts_with("image/") {
        "image"
    } else if mime == "application/pdf" {
        "pdf"
    } else if mime == XLSX_MIME_TYPE {
        "spreadsheet"
    } else if mime == DOCX_MIME_TYPE {
        "document"
    } else if mime.starts_with("audio/") {
        "audio"
    } else if mime.starts_with("video/") {
        "video"
    } else if mime.starts_with("text/") || mime == "application/json" || mime == "message/rfc822" {
        "text"
    } else {
        "none"
    }
}

// ---------- paths ----------

/// A canonical path in the form Node prints it (no `\\?\` prefix).
pub fn plain(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

/// realpath.
fn realpath(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(plain)
}

fn is_missing(e: &std::io::Error) -> bool {
    // ENOENT, and ENOTDIR (a file used as a folder: Windows reports "path not found" or 267).
    e.kind() == std::io::ErrorKind::NotFound
        || e.kind() == std::io::ErrorKind::NotADirectory
        || e.raw_os_error() == Some(267)
}

fn same_part(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// path.normalize-like: drop `.` and fold `..`.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// path.resolve: absolute and normalized.
fn resolve(path: &Path) -> PathBuf {
    normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// The parts of `candidate` below `root`, if any (path.relative).
fn relative(root: &Path, candidate: &Path) -> Option<PathBuf> {
    let root = resolve(root);
    let candidate = resolve(candidate);
    let mut r = root.components();
    let mut c = candidate.components();
    loop {
        match (r.next(), c.next()) {
            (None, None) => return Some(PathBuf::new()),
            (None, Some(first)) => {
                let mut rest = PathBuf::from(first.as_os_str());
                rest.extend(c);
                return Some(rest);
            }
            (Some(a), Some(b)) if same_part(a.as_os_str(), b.as_os_str()) => {}
            _ => return None,
        }
    }
}

/// isWithin: strictly inside `root`.
pub fn is_within(root: &Path, candidate: &Path) -> bool {
    relative(root, candidate).is_some_and(|r| !r.as_os_str().is_empty())
}

fn same_path(a: &Path, b: &Path) -> bool {
    relative(a, b).is_some_and(|r| r.as_os_str().is_empty())
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_default()
}

/// decodeURIComponent, or the text itself when it does not decode.
pub fn decode_uri_component(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = value
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            match hex {
                Some(b) => {
                    out.push(b);
                    i += 3;
                    continue;
                }
                None => return value.to_string(),
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| value.to_string())
}

/// encodeURIComponent.
pub fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn without_slash_before_drive(path: &str) -> &str {
    let b = path.as_bytes();
    if cfg!(windows)
        && b.len() >= 4
        && (b[0] == b'/' || b[0] == b'\\')
        && b[1].is_ascii_alphabetic()
        && b[2] == b':'
        && (b[3] == b'/' || b[3] == b'\\')
    {
        &path[1..]
    } else {
        path
    }
}

fn join_slashed(root: &Path, rest: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for part in rest.split('/') {
        out.push(part);
    }
    normalize(&out)
}

/// legacyAgentId.
fn legacy_agent_id(id: &str) -> String {
    match id.strip_prefix("agent-") {
        Some(rest)
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') =>
        {
            format!("bot-{rest}")
        }
        _ => id.to_string(),
    }
}

/// workspacePathFromInput.
pub fn workspace_path_from_input(root: &Path, agent_id: &str, input: &str) -> PathBuf {
    let decoded_full = decode_uri_component(crate::js::trim(input));
    let decoded = without_slash_before_drive(&decoded_full);
    let normalized = decoded.replace('\\', "/");
    let legacy = legacy_agent_id(agent_id);
    for prefix in [
        format!("~/OpenBot/Agents/{agent_id}/"),
        format!("OpenBot/Agents/{agent_id}/"),
        format!("~/OpenBot/Bots/{legacy}/"),
        format!("OpenBot/Bots/{legacy}/"),
    ] {
        if let Some(rest) = normalized.strip_prefix(&prefix) {
            return join_slashed(root, rest);
        }
    }
    if let Some(rest) = normalized.strip_prefix("~/") {
        return join_slashed(&home(), rest);
    }
    if Path::new(decoded).is_absolute() {
        PathBuf::from(decoded)
    } else {
        join_slashed(root, &normalized)
    }
}

/// sharedPathFromInput.
fn shared_path_from_input(root: &Path, written: &str) -> PathBuf {
    let input = without_slash_before_drive(written);
    let normalized = input.replace('\\', "/");
    for prefix in ["~/OpenBot/Shared/", "OpenBot/Shared/", "Shared/"] {
        if let Some(rest) = normalized.strip_prefix(prefix) {
            return join_slashed(root, rest);
        }
    }
    if Path::new(input).is_absolute() {
        PathBuf::from(input)
    } else {
        join_slashed(root, &normalized)
    }
}

static LOCATION_SUFFIX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?::\d+(?::\d+)?|#L\d+(?:C\d+)?(?:-L?\d+(?:C\d+)?)?)$")
        .expect("valid pattern")
});

fn without_location(path: &Path) -> PathBuf {
    PathBuf::from(
        LOCATION_SUFFIX
            .replace(&path.to_string_lossy(), "")
            .to_string(),
    )
}

/// homeRelative.
fn home_relative(path: &str) -> String {
    let home = home().to_string_lossy().to_string();
    let sep = std::path::MAIN_SEPARATOR;
    if path == home || path.starts_with(&format!("{home}{sep}")) {
        format!("~{}", &path[home.len()..])
    } else {
        path.to_string()
    }
}

/// rebaseLegacyWorkspacePath: a path under the agent's old `Bots/` (or new `Agents/`) folder.
fn rebase_legacy(workspace: &Path, agent_id: &str, candidate: &Path) -> Option<PathBuf> {
    let parent = workspace.parent()?;
    let legacy = legacy_agent_id(agent_id);
    let name = workspace.file_name()?.to_string_lossy().to_string();
    let parent_name = parent.file_name()?.to_string_lossy().to_string();
    let counterpart = if name == agent_id && parent_name == "Agents" {
        parent.parent()?.join("Bots").join(&legacy)
    } else if name == legacy && parent_name == "Bots" {
        parent.parent()?.join("Agents").join(agent_id)
    } else {
        return None;
    };
    if same_path(&counterpart, workspace) || !is_within(&counterpart, candidate) {
        return None;
    }
    Some(workspace.join(relative(&counterpart, candidate)?))
}

fn realpath_with_legacy_root(agent: &Agent, candidate: &Path) -> std::io::Result<PathBuf> {
    realpath(candidate).or_else(|e| {
        let rebased = (e.kind() == std::io::ErrorKind::NotFound)
            .then(|| rebase_legacy(Path::new(&agent.workspace), &agent.id, candidate))
            .flatten();
        match rebased {
            Some(r) => realpath(&r),
            None => Err(e),
        }
    })
}

#[derive(Default, Clone)]
struct Access {
    allow_outside: bool,
    allowed_roots: Vec<String>,
    allow_root: bool,
    exact_path: bool,
}

/// localWorkspaceAccess.
fn local_access(agent: &Agent) -> Access {
    Access {
        allow_outside: !crate::providers::workspace_only(agent),
        allowed_roots: crate::agent_folders::additional(agent),
        ..Default::default()
    }
}

/// userViewAccess.
fn user_view_access(agent: &Agent) -> Access {
    Access {
        allow_outside: true,
        ..local_access(agent)
    }
}

fn may_access(workspace_root: &Path, allowed: &[PathBuf], access: &Access, path: &Path) -> bool {
    access.allow_outside
        || is_within(workspace_root, path)
        || allowed
            .iter()
            .any(|r| same_path(r, path) || is_within(r, path))
}

struct Resolved {
    workspace_root: PathBuf,
    allowed: Vec<PathBuf>,
    path: PathBuf,
    inside: bool,
    metadata: std::fs::Metadata,
}

fn real_roots(roots: &[String]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter_map(|r| realpath(Path::new(r)).ok())
        .collect()
}

fn with_location_variants(path: &Path) -> Vec<PathBuf> {
    if path.as_os_str().is_empty() {
        return vec![];
    }
    let bare = without_location(path);
    if bare == path {
        vec![path.to_path_buf()]
    } else {
        vec![path.to_path_buf(), bare]
    }
}

/// onlyMatch: the one file the relative path names in exactly one of the folders.
fn only_match(
    folders: &[PathBuf],
    relative_paths: &[PathBuf],
    allowed: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if relative_paths.is_empty() {
        return None;
    }
    let mut found: Vec<PathBuf> = Vec::new();
    for folder in folders {
        for rel in relative_paths {
            if let Ok(f) = realpath(&folder.join(rel)) {
                if allowed(&f) {
                    if !found.contains(&f) {
                        found.push(f);
                    }
                    break;
                }
            }
        }
    }
    (found.len() == 1).then(|| found.remove(0))
}

/// resolveWorkspacePath.
fn resolve_workspace_path(agent: &Agent, input: &str, access: &Access) -> Result<Resolved, String> {
    let workspace = Path::new(&agent.workspace);
    let workspace_root = realpath(workspace).map_err(|e| e.to_string())?;
    let candidate = workspace_path_from_input(workspace, &agent.id, input);
    let allowed_roots = real_roots(&access.allowed_roots);
    let allowed = |p: &Path| may_access(&workspace_root, &allowed_roots, access, p);
    let mut result = realpath_with_legacy_root(agent, &candidate);
    if let Err(e) = &result {
        let bare = without_location(&candidate);
        if is_missing(e) && bare != candidate {
            result = realpath_with_legacy_root(agent, &bare);
        }
    }
    if let Err(e) = &result {
        let requested = decode_uri_component(crate::js::trim(input));
        if is_missing(e)
            && !access.exact_path
            && !Path::new(&requested).is_absolute()
            && !requested.replace('\\', "/").starts_with("~/")
        {
            // findOutsideWorkspace, with no tool history: the agent's added folders.
            let rel = if is_within(workspace, &candidate) {
                relative(workspace, &candidate)
            } else {
                None
            };
            let rels = rel
                .as_deref()
                .map(with_location_variants)
                .unwrap_or_default();
            if let Some(found) = only_match(&allowed_roots, &rels, &allowed) {
                result = Ok(found);
            }
        }
    }
    let path = match result {
        Ok(p) => p,
        Err(e) if is_missing(&e) => {
            return Err(format!(
                "Nothing exists at {} in the agent workspace {}.",
                home_relative(input),
                home_relative(&agent.workspace)
            ));
        }
        Err(e) => return Err(e.to_string()),
    };
    let inside = is_within(&workspace_root, &path)
        || (access.allow_root && same_path(&path, &workspace_root));
    if !inside && !allowed(&path) {
        return Err("Workspace file must be inside the agent workspace.".into());
    }
    let metadata = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    Ok(Resolved {
        workspace_root,
        allowed: allowed_roots,
        path,
        inside,
        metadata,
    })
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

pub struct ResolvedFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub inside: bool,
}

/// resolveLocalWorkspaceFile.
fn resolve_local_workspace_file(
    agent: &Agent,
    input: &str,
    exact: bool,
) -> Result<ResolvedFile, String> {
    let access = if exact {
        Access {
            exact_path: true,
            ..local_access(agent)
        }
    } else {
        user_view_access(agent)
    };
    let r = resolve_workspace_path(agent, input, &access)?;
    if r.metadata.is_dir() {
        return Err(PATH_IS_FOLDER.into());
    }
    if !r.metadata.is_file() {
        return Err("Workspace path is not a file.".into());
    }
    Ok(ResolvedFile {
        name: file_name(&r.path),
        size: r.metadata.len(),
        path: r.path,
        inside: r.inside,
    })
}

/// resolveSharedFile.
fn resolve_shared_file(
    input: &str,
    allow_directory: bool,
    follow_links: bool,
) -> Result<ResolvedFile, String> {
    let shared_path = crate::paths::shared();
    let _ = std::fs::create_dir_all(&shared_path);
    let shared_root = realpath(&shared_path).map_err(|e| e.to_string())?;
    let candidate = resolve(&shared_path_from_input(&shared_path, input));
    let resolved = match realpath(&candidate) {
        Ok(p) => Ok(p),
        Err(e) => {
            let bare = without_location(&candidate);
            if is_missing(&e) && bare != candidate {
                realpath(&bare)
            } else {
                Err(e)
            }
        }
    }
    .map_err(|e| e.to_string())?;
    let written_inside = follow_links
        && [&shared_path, &shared_root]
            .iter()
            .any(|root| is_within(&resolve(root), &candidate));
    if !written_inside && !is_within(&shared_root, &resolved) {
        return Err("Shared file must be inside the shared directory.".into());
    }
    let metadata = std::fs::metadata(&resolved).map_err(|e| e.to_string())?;
    if metadata.is_dir() && !allow_directory {
        return Err(PATH_IS_FOLDER.into());
    }
    if !metadata.is_file() && !metadata.is_dir() {
        return Err("Shared path is not a file.".into());
    }
    Ok(ResolvedFile {
        name: file_name(&resolved),
        size: metadata.len(),
        path: resolved,
        inside: true,
    })
}

/// String.prototype.localeCompare for file names, close to ICU's root collation: spaces and
/// punctuation, then digits, then letters; case is compared last, lowercase first.
pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    fn class(c: char) -> u8 {
        if c.is_alphabetic() {
            2
        } else if c.is_numeric() {
            1
        } else {
            0
        }
    }
    let primary = |s: &str| {
        s.chars()
            .map(|c| (class(c), c.to_lowercase().next().unwrap_or(c)))
            .collect::<Vec<_>>()
    };
    primary(a).cmp(&primary(b)).then_with(|| {
        let tertiary = |s: &str| s.chars().map(|c| c.is_uppercase()).collect::<Vec<_>>();
        tertiary(a).cmp(&tertiary(b))
    })
}

fn modified_ms(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
        .max(0)
}

/// listWorkspaceDirectory with userViewAccess (listLocalWorkspaceDirectory).
fn list_workspace_directory(agent: &Agent, input: &str) -> Result<Value, String> {
    let access = Access {
        allow_root: true,
        ..user_view_access(agent)
    };
    let r = resolve_workspace_path(agent, input, &access)?;
    if !r.metadata.is_dir() {
        return Err("Workspace path is not a folder.".into());
    }
    let allowed = |p: &Path| may_access(&r.workspace_root, &r.allowed, &access, p);
    let encode = |p: &Path| {
        p.to_string_lossy()
            .split(std::path::MAIN_SEPARATOR)
            .map(encode_uri_component)
            .collect::<Vec<_>>()
            .join("/")
    };
    let path_for = |p: &Path| -> String {
        if !r.inside {
            return encode(p);
        }
        match relative(&r.workspace_root, p) {
            Some(inside) if !inside.as_os_str().is_empty() => format!("./{}", encode(&inside)),
            _ => ".".into(),
        }
    };
    let entries = std::fs::read_dir(&r.path).map_err(|e| e.to_string())?;
    let mut candidates: Vec<(String, PathBuf, &'static str)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.contains('\\') {
            continue;
        }
        let entry_path = r.path.join(&name);
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_symlink() && (kind.is_dir() || kind.is_file()) {
            candidates.push((
                name,
                entry_path,
                if kind.is_dir() { "directory" } else { "file" },
            ));
            continue;
        }
        if !kind.is_symlink() {
            continue;
        }
        let Ok(target) = realpath(&entry_path) else {
            continue;
        };
        if !allowed(&target) {
            continue;
        }
        if let Ok(linked) = std::fs::metadata(&target) {
            if linked.is_dir() || linked.is_file() {
                candidates.push((
                    name,
                    target,
                    if linked.is_dir() { "directory" } else { "file" },
                ));
            }
        }
    }
    candidates.sort_by(|l, rt| {
        if l.2 == rt.2 {
            locale_compare(&l.0, &rt.0)
        } else if l.2 == "directory" {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        }
    });
    let shown: Vec<Value> = candidates
        .iter()
        .take(DIRECTORY_LIMIT)
        .filter_map(|(name, target, kind)| {
            let m = std::fs::metadata(target).ok()?;
            let path = path_for(&r.path.join(name));
            (crate::js::len(&path) <= PATH_LIMIT).then(|| {
                json!({
                    "name": name,
                    "path": path,
                    "kind": kind,
                    "size": if *kind == "file" { m.len() } else { 0 },
                    "modifiedAt": modified_ms(&m),
                })
            })
        })
        .collect();
    let parent = r.path.parent().map(Path::to_path_buf);
    let at_root = same_path(&r.path, &r.workspace_root);
    let parent_path = match &parent {
        Some(p) if !at_root && !(!r.inside && !allowed(p)) => Value::String(path_for(p)),
        _ => Value::Null,
    };
    Ok(json!({
        "name": if at_root { file_name(Path::new(&agent.workspace)) } else { file_name(&r.path) },
        "path": path_for(&r.path),
        "root": agent.workspace,
        "parentPath": parent_path,
        "entries": shown,
        "truncated": candidates.len() > DIRECTORY_LIMIT,
    }))
}

// ---------- preview pages (file-preview-pages.ts) ----------

struct Page {
    bytes: Vec<u8>,
    pdf: bool,
    folder: Option<PathBuf>,
    name: Option<String>,
}

static PAGES: LazyLock<Mutex<HashMap<String, Page>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

static VISUAL: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../ui/chat-visual.json")).unwrap_or(Value::Null)
});

fn page_limit() -> u64 {
    VISUAL["pageLimit"].as_u64().unwrap_or(8 * 1024 * 1024)
}

fn base_mime(mime: &str) -> String {
    mime.split(';').next().unwrap_or("").trim().to_lowercase()
}

/// FilePreviewPages.add.
pub fn add_page(
    mime: &str,
    bytes: &[u8],
    folder: Option<PathBuf>,
    name: Option<&str>,
) -> Option<String> {
    let pdf = base_mime(mime) == "application/pdf";
    let limit = if pdf {
        FILE_BYTES
    } else if base_mime(mime) == "text/html" {
        page_limit()
    } else {
        return None;
    };
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    if bytes.len() as u64 > limit || pages.len() >= PAGE_CAPACITY {
        return None;
    }
    let address = format!("openbot-visual://preview/{}", uuid::Uuid::new_v4());
    pages.insert(
        address.clone(),
        Page {
            bytes: bytes.to_vec(),
            pdf,
            folder,
            name: name.map(str::to_string),
        },
    );
    Some(address)
}

/// isFilePreviewPageUrl.
pub fn is_page_url(value: &str) -> bool {
    value
        .strip_prefix("openbot-visual://preview/")
        .is_some_and(|id| {
            id.len() == 36
                && id.char_indices().all(|(i, c)| {
                    if [8, 13, 18, 23].contains(&i) {
                        c == '-'
                    } else {
                        c.is_ascii_digit() || ('a'..='f').contains(&c)
                    }
                })
        })
}

fn bytes_json(bytes: &[u8]) -> Value {
    json!({ "__openrustBytes": base64::engine::general_purpose::STANDARD.encode(bytes) })
}

/// localFilePreview.
pub fn local_preview(path: &Path, name: &str, size: u64, max_bytes: u64) -> Result<Value, String> {
    let mime = mime_type_for_name(name);
    let kind = if size > max_bytes.min(FILE_BYTES) {
        "none"
    } else {
        preview_kind(name, mime)
    };
    let bytes = if kind == "none" {
        None
    } else {
        Some(std::fs::read(path).map_err(|e| e.to_string())?)
    };
    let folder = match &bytes {
        Some(_) if base_mime(mime) == "text/html" => path.parent().and_then(|d| realpath(d).ok()),
        _ => None,
    };
    let page = bytes
        .as_ref()
        .and_then(|b| add_page(mime, b, folder, Some(name)));
    let mut out = json!({
        "name": name,
        "size": size,
        "mimeType": mime,
        "previewKind": kind,
        "bytes": bytes.as_deref().map(bytes_json).unwrap_or(Value::Null),
    });
    if let Some(url) = page {
        out["pageUrl"] = Value::String(url);
    }
    Ok(out)
}

// ---------- the openbot-visual protocol ----------

/// chatVisualDocument.
fn chat_visual_document(
    html: &str,
    theme: Option<&Map<String, Value>>,
    appearance: Option<&str>,
    head: &str,
    bootstrap: bool,
) -> String {
    let mut declarations: Vec<String> = theme
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| {
            let value = value.as_str()?;
            let named = name.len() > 2
                && name.starts_with("--")
                && name[2..]
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-');
            (named && !value.contains(['<', '>', '{', '}', ';']))
                .then(|| format!("{name}:{value};"))
        })
        .collect();
    if let Some(a) = appearance {
        declarations.insert(0, format!("color-scheme:{a};"));
    }
    let theme_style = if declarations.is_empty() {
        String::new()
    } else {
        format!(":root{{{}}}", declarations.join(""))
    };
    let preamble = format!(
        r#"<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><style id="openbot-visual-base">{}{}</style>{}{}"#,
        VISUAL["baseStyle"].as_str().unwrap_or(""),
        theme_style,
        head,
        if bootstrap {
            format!(
                r#"<script id="openbot-visual-bootstrap">{}</script>"#,
                VISUAL["bootstrap"].as_str().unwrap_or("")
            )
        } else {
            String::new()
        }
    );
    static OPENING: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)<(?:!--|script\b|style\b|template\b|textarea\b|title\b)")
            .expect("valid pattern")
    });
    static DOCTYPE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)<!doctype\b[^>]*>").expect("valid pattern"));
    static HEAD: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)<head\b[^>]*>").expect("valid pattern"));
    static HTML: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)<html\b[^>]*>").expect("valid pattern"));
    let opening = OPENING.find(html).map(|m| m.start()).unwrap_or(html.len());
    let standards = match DOCTYPE.find(html) {
        Some(d) if d.start() < opening => "",
        _ => "<!doctype html>",
    };
    for (tag, is_head) in [(&*HEAD, true), (&*HTML, false), (&*DOCTYPE, false)] {
        if let Some(m) = tag.find(html) {
            if m.start() < opening {
                let inserted = if is_head {
                    preamble.clone()
                } else {
                    format!("<head>{preamble}</head>")
                };
                return format!(
                    "{standards}{}{inserted}{}",
                    &html[..m.end()],
                    &html[m.end()..]
                );
            }
        }
    }
    format!("<!doctype html><html><head>{preamble}</head><body>{html}</body></html>")
}

/// withoutResourceHints.
fn without_resource_hints(html: &str) -> String {
    static HINT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)<link\b[^>]*\brel\s*=\s*["']?[^"'>]*\b(?:dns-prefetch|preconnect|prefetch|prerender|preload|modulepreload)\b[^>]*>"#)
            .expect("valid pattern")
    });
    HINT.replace_all(html, "").to_string()
}

pub struct Served {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

fn not_found() -> Served {
    Served {
        status: 404,
        headers: vec![],
        body: b"Not found".to_vec(),
    }
}

/// PAGE_ASSET_TYPES / pageAssetType.
fn page_asset_type(path: &str) -> Option<&'static str> {
    if path.contains(['\0', '\\', ':'])
        || path.split('/').any(|s| s.is_empty() || s.starts_with('.'))
    {
        return None;
    }
    match extension(path)?.as_str() {
        "avif" => Some("image/avif"),
        "css" => Some("text/css; charset=utf-8"),
        "gif" => Some("image/gif"),
        "jpeg" | "jpg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "svg" => Some("image/svg+xml"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn query_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        pair.split_once('=')
            .filter(|(k, _)| *k == name)
            .map(|(_, v)| v)
    })
}

/// The page origin the webview uses for `openbot-visual:` (on Windows WebView2 reaches custom
/// protocols at `http://<scheme>.localhost`).
fn origin() -> &'static str {
    if cfg!(windows) {
        "http://openbot-visual.localhost/preview"
    } else {
        "openbot-visual://preview"
    }
}

/// FilePreviewPages.response for one request URI.
pub fn serve(store: &crate::store::Store, method: &str, uri: &str) -> Served {
    if method != "GET" {
        return not_found();
    }
    if let Some(served) = serve_attachment_page(store, uri) {
        return served;
    }
    // `openbot-visual://preview/<id>[/asset]`; on Windows the webview asks for
    // `http://openbot-visual.localhost/preview/<id>[/asset]`, which Tauri hands over with its own host.
    let Ok(url) = url::Url::parse(uri) else {
        return not_found();
    };
    if !url.username().is_empty() || url.password().is_some() {
        return not_found();
    }
    let path = if url.host_str() == Some("preview") {
        url.path().to_string()
    } else {
        match url.path().strip_prefix("/preview") {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.to_string(),
            _ => return not_found(),
        }
    };
    let path = path.as_str();
    let query = url.query().unwrap_or("");
    let static_page = query_param(query, "static") == Some("1");
    if !query.is_empty() && !static_page {
        return not_found();
    }
    let appearance = query_param(query, "appearance").filter(|a| *a == "light" || *a == "dark");
    let pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let address = format!("openbot-visual://preview{path}");
    if let Some(page) = pages.get(&address).filter(|_| is_page_url(&address)) {
        if page.pdf {
            return Served {
                status: 200,
                headers: vec![
                    ("Content-Type", "application/pdf".into()),
                    ("Cache-Control", "no-store".into()),
                    ("X-Content-Type-Options", "nosniff".into()),
                    (
                        "Content-Disposition",
                        inline_disposition(page.name.as_deref().unwrap_or("")),
                    ),
                ],
                body: page.bytes.clone(),
            };
        }
        if page.bytes.len() as u64 > page_limit() {
            return not_found();
        }
        let html = String::from_utf8_lossy(&page.bytes).to_string();
        static BASE: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"(?i)<base\b[^>]*\bhref\s*=").expect("valid pattern")
        });
        let base = match &page.folder {
            Some(_) if !BASE.is_match(&html) => format!(r#"<base href="{}{path}/">"#, origin()),
            _ => String::new(),
        };
        let theme = appearance.and_then(|a| VISUAL["themes"][a].as_object());
        let no_dns = VISUAL["noDnsPrefetch"].as_str().unwrap_or("");
        let (document, policy) = if static_page {
            (
                chat_visual_document(
                    &without_resource_hints(&html),
                    theme,
                    appearance,
                    &format!("{no_dns}{base}"),
                    false,
                ),
                format!(
                    "sandbox; {}",
                    VISUAL["staticPreviewPolicy"]
                        .as_str()
                        .unwrap_or("default-src 'none'")
                ),
            )
        } else {
            (
                chat_visual_document(&html, None, None, &base, true),
                format!(
                    "sandbox {}",
                    VISUAL["frameSandbox"]
                        .as_str()
                        .unwrap_or("allow-scripts allow-forms")
                ),
            )
        };
        return Served {
            status: 200,
            headers: vec![
                ("Content-Type", "text/html; charset=utf-8".into()),
                ("Content-Security-Policy", policy),
                ("Cache-Control", "no-store".into()),
                ("X-Content-Type-Options", "nosniff".into()),
            ],
            body: document.into_bytes(),
        };
    }
    // An image or style sheet next to an HTML page (#asset).
    let Some((id, asset)) = path.strip_prefix('/').and_then(|p| p.split_once('/')) else {
        return not_found();
    };
    let Some(folder) = pages
        .get(&format!("openbot-visual://preview/{id}"))
        .and_then(|p| p.folder.clone())
    else {
        return not_found();
    };
    drop(pages);
    let decoded = decode_uri_component(asset);
    if decoded == asset && asset.contains('%') {
        return not_found();
    }
    if page_asset_type(&decoded).is_none() {
        return not_found();
    }
    let Ok(file) = realpath(&join_slashed(&folder, &decoded)) else {
        return not_found();
    };
    let Some(inside) = relative(&folder, &file).filter(|r| !r.as_os_str().is_empty()) else {
        return not_found();
    };
    let Some(kind) = page_asset_type(&inside.to_string_lossy().replace('\\', "/")) else {
        return not_found();
    };
    let Ok(body) = std::fs::read(&file) else {
        return not_found();
    };
    let mut headers = vec![
        ("Content-Type", kind.to_string()),
        ("Cache-Control", "no-store".into()),
        ("X-Content-Type-Options", "nosniff".into()),
    ];
    if kind == "image/svg+xml" {
        headers.push(("Content-Security-Policy", "sandbox".into()));
    }
    Served {
        status: 200,
        headers,
        body,
    }
}

/// The `openbot-visual://file/<attachment>` page: an HTML attachment shown as a chat visual, or
/// OpenBot's "This page did not load" page (session-configuration.ts).
fn serve_attachment_page(store: &crate::store::Store, uri: &str) -> Option<Served> {
    let url = url::Url::parse(uri).ok()?;
    let rest = if url.host_str() == Some("file") {
        url.path().to_string()
    } else {
        url.path().strip_prefix("/file")?.to_string()
    };
    let id = rest
        .split('/')
        .rfind(|s| !s.is_empty())
        .map(decode_uri_component);
    let query = url.query().unwrap_or("");
    let appearance = (query_param(query, "static") == Some("1")).then(|| {
        query_param(query, "appearance")
            .filter(|a| *a == "light" || *a == "dark")
            .unwrap_or("")
    });
    let unavailable = |reason: &str| {
        let lang = if crate::tray::portuguese_in(store) {
            "pt"
        } else {
            "en"
        };
        let look = match appearance {
            Some(a) if !a.is_empty() => a,
            _ => "plain",
        };
        Served {
            status: 404,
            headers: vec![
                ("Content-Type", "text/html; charset=utf-8".into()),
                (
                    "Content-Security-Policy",
                    format!(
                        "sandbox; {}",
                        VISUAL["staticPreviewPolicy"]
                            .as_str()
                            .unwrap_or("default-src 'none'")
                    ),
                ),
                ("Cache-Control", "no-store".into()),
                ("X-Content-Type-Options", "nosniff".into()),
            ],
            body: VISUAL["unavailable"][lang][reason][look]
                .as_str()
                .unwrap_or("Not found")
                .as_bytes()
                .to_vec(),
        }
    };
    let Some(attachment) = id.and_then(|id| crate::attachments::resolve(store, &id)) else {
        return Some(unavailable("missing"));
    };
    if base_mime(&attachment.mime_type) != "text/html" {
        return Some(unavailable("unreadable"));
    }
    let bytes = match std::fs::read(&attachment.path) {
        Ok(b) => b,
        Err(e) => {
            return Some(unavailable(if e.kind() == std::io::ErrorKind::NotFound {
                "missing"
            } else {
                "unreadable"
            }));
        }
    };
    if bytes.len() as u64 > page_limit() {
        return Some(unavailable("tooLarge"));
    }
    let html = String::from_utf8_lossy(&bytes).to_string();
    let (document, policy) = match appearance {
        Some(a) => {
            let look = (!a.is_empty()).then_some(a);
            let theme = look.and_then(|a| VISUAL["themes"][a].as_object());
            (
                chat_visual_document(
                    &without_resource_hints(&html),
                    theme,
                    look,
                    VISUAL["noDnsPrefetch"].as_str().unwrap_or(""),
                    false,
                ),
                format!(
                    "sandbox; {}",
                    VISUAL["staticPreviewPolicy"]
                        .as_str()
                        .unwrap_or("default-src 'none'")
                ),
            )
        }
        None => (
            chat_visual_document(&html, None, None, "", true),
            format!(
                "sandbox {}",
                VISUAL["frameSandbox"]
                    .as_str()
                    .unwrap_or("allow-scripts allow-forms")
            ),
        ),
    };
    Some(Served {
        status: 200,
        headers: vec![
            ("Content-Type", "text/html; charset=utf-8".into()),
            ("Content-Security-Policy", policy),
            ("Cache-Control", "no-store".into()),
            ("X-Content-Type-Options", "nosniff".into()),
        ],
        body: document.into_bytes(),
    })
}

/// inlineContentDisposition.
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
    if name.is_empty() {
        "inline".into()
    } else {
        format!(
            "inline; filename=\"{ascii}\"; filename*=UTF-8''{}",
            encode_uri_component(name)
        )
    }
}

// ---------- opening files ----------

/// shell.openPath: the file opens in its default app.
pub fn open_path(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let opened = std::process::Command::new("explorer")
        .arg(path)
        .spawn()
        .is_ok();
    #[cfg(not(windows))]
    let opened = std::process::Command::new("xdg-open")
        .arg(path)
        .status()
        .is_ok_and(|s| s.success());
    if opened { Ok(()) } else { Err(NO_APP.into()) }
}

/// shell.showItemInFolder.
pub fn show_item_in_folder(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(path.parent().unwrap_or(path))
            .spawn();
    }
}

/// openOrRevealPath.
pub fn open_or_reveal(path: &Path) -> Result<(), String> {
    if is_openable_name(&path.to_string_lossy()) {
        open_path(path)
    } else {
        show_item_in_folder(path);
        Ok(())
    }
}

/// The user's Downloads folder (app.getPath("downloads")).
pub fn downloads() -> PathBuf {
    dirs::download_dir().unwrap_or_else(|| home().join("Downloads"))
}

/// chooseSavePath: a native save dialog over the window, starting in Downloads.
pub fn choose_save_path(b: &Backend, suggested: &str) -> Option<PathBuf> {
    let ext = extension(suggested).unwrap_or_default();
    let filter = if crate::tray::portuguese_in(&b.store) {
        "Anexo"
    } else {
        "Attachment"
    };
    let mut dialog = rfd::FileDialog::new()
        .set_directory(downloads())
        .set_file_name(suggested);
    dialog = if ext.is_empty() {
        dialog.add_filter(filter, &["*"])
    } else {
        dialog.add_filter(filter, &[ext.as_str()])
    };
    if let Some(window) = b
        .app
        .get()
        .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
    {
        dialog = dialog.set_parent(&window);
    }
    dialog.save_file()
}

/// deliverLocalFile.
fn deliver_local_file(
    b: &Backend,
    path: &Path,
    name: &str,
    action: &str,
    open: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    match action {
        "reveal" => {
            show_item_in_folder(path);
            Ok(())
        }
        "download" => {
            let suggested = Path::new(name)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| file_name(path));
            if let Some(target) = choose_save_path(b, &suggested) {
                std::fs::copy(path, target).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        _ => open(),
    }
}

// ---------- IPC ----------

fn required(v: &Value, field: &str, max: usize) -> Result<String, String> {
    let s = v
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(s) > max {
        return Err(format!("{field} is too long."));
    }
    Ok(s.to_string())
}

fn file_action(v: &Value) -> Result<String, String> {
    match v {
        Value::Null => Ok("open".into()),
        Value::String(s) if ["open", "reveal", "download"].contains(&s.as_str()) => Ok(s.clone()),
        _ if crate::js::is_undefined(v) => Ok("open".into()),
        _ => Err("Invalid file action.".into()),
    }
}

fn max_bytes(p: &Value) -> Result<u64, String> {
    match p.get("maxBytes") {
        None => Ok(FILE_BYTES),
        Some(v) => v
            .as_f64()
            .filter(|n| n.fract() == 0.0 && *n >= 1.0 && *n <= FILE_BYTES as f64)
            .map(|n| n as u64)
            .ok_or_else(|| "Invalid preview size limit.".into()),
    }
}

fn workspace_input(p: &Value) -> Result<(String, String, String), String> {
    if !p.is_object() {
        return Err("Invalid workspace file request.".into());
    }
    Ok((
        required(&p["agentId"], "agentId", IDENTIFIER_LIMIT)?,
        required(&p["path"], "path", PATH_LIMIT)?,
        file_action(p.get("action").unwrap_or(&Value::Null))?,
    ))
}

fn shared_input(p: &Value) -> Result<(String, String), String> {
    if !p.is_object() {
        return Err("Invalid shared file request.".into());
    }
    Ok((
        required(&p["path"], "path", PATH_LIMIT)?,
        file_action(p.get("action").unwrap_or(&Value::Null))?,
    ))
}

fn agent_for_file(b: &Backend, id: &str) -> Result<Agent, String> {
    b.store
        .agent(id)
        .ok_or_else(|| format!("Unknown agent: {id}"))
}

pub fn handle(b: &Backend, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:list-workspace-directory" => workspace_input(p)
            .and_then(|(id, path, _)| list_workspace_directory(&agent_for_file(b, &id)?, &path)),
        "agent:preview-workspace-file" => (|| {
            let (id, path, _) = workspace_input(p)?;
            let max = max_bytes(p)?;
            let agent = agent_for_file(b, &id)?;
            let file =
                resolve_local_workspace_file(&agent, &path, p["exactPath"] == Value::Bool(true))?;
            local_preview(&file.path, &file.name, file.size, max)
        })(),
        "agent:preview-shared-file" => (|| {
            let (path, _) = shared_input(p)?;
            let max = max_bytes(p)?;
            let file = resolve_shared_file(&path, false, true)?;
            local_preview(&file.path, &file.name, file.size, max)
        })(),
        "agent:open-workspace-file" => (|| {
            let (id, path, action) = workspace_input(p)?;
            let agent = agent_for_file(b, &id)?;
            let file = resolve_local_workspace_file(&agent, &path, false)?;
            deliver_local_file(b, &file.path, &file.name, &action, || {
                if file.inside {
                    open_path(&file.path)
                } else {
                    show_item_in_folder(&file.path);
                    Ok(())
                }
            })?;
            Ok(Value::Null)
        })(),
        "agent:open-shared-file" => (|| {
            let (path, action) = shared_input(p)?;
            let file = resolve_shared_file(&path, action == "reveal", true)?;
            deliver_local_file(b, &file.path, &file.name, &action, || {
                open_or_reveal(&file.path)
            })?;
            Ok(Value::Null)
        })(),
        "agent:release-file-preview" => match p.as_str().filter(|u| is_page_url(u)) {
            Some(url) => {
                PAGES.lock().unwrap_or_else(|e| e.into_inner()).remove(url);
                Ok(Value::Null)
            }
            None => Err("Invalid file preview page URL.".into()),
        },
        "agent:add-preview-page" => match p
            .as_str()
            .filter(|h| crate::js::len(h) as u64 <= page_limit())
        {
            Some(html) => Ok(add_page("text/html", html.as_bytes(), None, None)
                .map(Value::String)
                .unwrap_or(Value::Null)),
            None => Err("Invalid preview page.".into()),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store() -> crate::store::Store {
        crate::store::Store::memory()
    }

    #[test]
    fn mime_and_kind() {
        assert_eq!(mime_type_for_name("a/b/Report.PDF"), "application/pdf");
        assert_eq!(mime_type_for_name("Makefile"), "text/plain");
        assert_eq!(mime_type_for_name("x.bin"), "application/octet-stream");
        assert_eq!(preview_kind("notes.md", "text/markdown"), "markdown");
        assert_eq!(preview_kind("a.xlsx", XLSX_MIME_TYPE), "spreadsheet");
        assert_eq!(preview_kind("a.zip", "application/zip"), "none");
        assert!(is_openable_name("photo.JPG") && !is_openable_name("script.sh"));
    }

    #[test]
    fn paths_from_input() {
        let root = Path::new(if cfg!(windows) { r"C:\ws" } else { "/ws" });
        assert_eq!(
            workspace_path_from_input(root, "a1", "notes/today.md"),
            root.join("notes").join("today.md")
        );
        assert_eq!(
            workspace_path_from_input(root, "a1", "~/OpenBot/Agents/a1/x%20y.txt"),
            root.join("x y.txt")
        );
        assert_eq!(
            workspace_path_from_input(root, "a1", "./a/../b.txt"),
            root.join("b.txt")
        );
        assert_eq!(decode_uri_component("%E0%A4%A"), "%E0%A4%A");
        assert_eq!(encode_uri_component("a b/ç"), "a%20b%2F%C3%A7");
        assert_eq!(
            without_location(Path::new("src/main.rs:12:4")),
            PathBuf::from("src/main.rs")
        );
        assert_eq!(
            without_location(Path::new("a.ts#L3-L9")),
            PathBuf::from("a.ts")
        );
    }

    #[test]
    fn within() {
        let root = Path::new(if cfg!(windows) { r"C:\ws" } else { "/ws" });
        assert!(is_within(root, &root.join("a")));
        assert!(!is_within(root, root));
        assert!(!is_within(root, &root.join("..").join("x")));
    }

    #[test]
    fn listing_and_preview() {
        let dir = std::env::temp_dir().join(format!("openrust-wsf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("b.txt"), "hello").unwrap();
        std::fs::write(dir.join("A.md"), "# hi").unwrap();
        let agent = Agent {
            id: "t".into(),
            workspace: dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let listed = list_workspace_directory(&agent, ".").unwrap();
        let names: Vec<&str> = listed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["sub", "A.md", "b.txt"]);
        assert_eq!(listed["path"], ".");
        assert_eq!(listed["parentPath"], Value::Null);
        assert_eq!(listed["entries"][1]["path"], "./A.md");
        let sub = list_workspace_directory(&agent, "./sub").unwrap();
        assert_eq!(sub["parentPath"], ".");
        let file = resolve_local_workspace_file(&agent, "b.txt:3", false).unwrap();
        let preview = local_preview(&file.path, &file.name, file.size, FILE_BYTES).unwrap();
        assert_eq!(preview["previewKind"], "text");
        assert_eq!(preview["bytes"]["__openrustBytes"], "aGVsbG8=");
        assert!(
            resolve_local_workspace_file(&agent, "sub", false)
                .err()
                .unwrap_or_default()
                .contains("folder")
        );
        assert!(
            resolve_local_workspace_file(&agent, "nope.txt", false)
                .err()
                .unwrap_or_default()
                .starts_with("Nothing exists at nope.txt")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn visual_document() {
        let doc = chat_visual_document("<p>x</p>", None, None, "", false);
        assert!(doc.starts_with("<!doctype html><html><head><meta charset=\"utf-8\">"));
        assert!(doc.ends_with("<body><p>x</p></body></html>"));
        let doc = chat_visual_document(
            "<html><head><title>t</title></head></html>",
            None,
            Some("dark"),
            "",
            false,
        );
        assert!(doc.starts_with("<!doctype html><html><head><meta"));
        assert!(doc.contains(":root{color-scheme:dark;}"));
        let url = add_page("text/html", b"<b>hi</b>", None, None).unwrap();
        assert!(is_page_url(&url));
        let served = serve(&test_store(), "GET", &url);
        assert_eq!(served.status, 200);
        assert!(String::from_utf8_lossy(&served.body).contains("openbot-visual-bootstrap"));
        assert_eq!(
            serve(&test_store(), "GET", &format!("{url}?x=1")).status,
            404
        );
        let id = url.trim_start_matches("openbot-visual://preview/");
        for form in [
            format!("http://openbot-visual.localhost/preview/{id}?static=1&appearance=dark"),
            format!("openbot-visual://localhost/preview/{id}"),
        ] {
            assert_eq!(serve(&test_store(), "GET", &form).status, 200, "{form}");
        }
        let themed = String::from_utf8(
            serve(
                &test_store(),
                "GET",
                &format!("http://openbot-visual.localhost/preview/{id}?static=1&appearance=light"),
            )
            .body,
        )
        .unwrap();
        assert!(
            themed.contains("color-scheme:light;") && !themed.contains("openbot-visual-bootstrap")
        );
    }
}
