//! Local skill packages have immutable revisions and can be installed independently.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use super::{DESCRIPTION_MAX, MANAGED_FOLDERS, library};
use crate::store::Agent;

const MAX_BYTES: u64 = 10 * 1024 * 1024;
const MAX_FILES: usize = 200;
const MAX_REVISION: u64 = 9_007_199_254_740_991;
const CHANGED: &str = "The skill changed. Read its latest revision before revising it.";
const SUGGESTION_RECEIPT: &str = "suggestion-receipt";
const RESERVED: &[&str] = &[
    "openbot-site-hosting",
    "openbot-skill-creator",
    "openbot-data",
];
const TOO_LARGE: &str = "The skill package exceeds 10 MiB.";
const UNSAFE: &str = "The skill package contains an unsafe file path.";
const LINK: &str = "Skill paths must not contain symbolic links.";
const INVALID: &str = "Invalid local skill request.";
pub(super) static LIBRARY_WRITES: Mutex<()> = Mutex::new(());

#[derive(Clone)]
pub(super) struct BundleFile {
    pub(super) bytes: Vec<u8>,
    pub(super) executable: bool,
}

pub(super) type Files = BTreeMap<String, BundleFile>;

pub(super) struct Document<'a> {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) example: Option<String>,
    pub(super) instructions: &'a str,
}

pub(crate) fn split_markdown(text: &str) -> Result<(&str, &str), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (opening, text) = text
        .split_once('\n')
        .ok_or("SKILL.md needs YAML frontmatter.")?;
    if opening.trim_end() != "---" {
        return Err("SKILL.md needs YAML frontmatter.".into());
    }
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end_matches(['\n', '\r']) == "---" {
            return Ok((&text[..offset], text[offset + line.len()..].trim()));
        }
        offset += line.len();
    }
    Err("SKILL.md needs YAML frontmatter.".into())
}

pub(super) fn document(files: &Files) -> Result<Document<'_>, String> {
    let frontmatter = files
        .get("SKILL.md")
        .ok_or("The package has no SKILL.md.")?;
    let text = std::str::from_utf8(&frontmatter.bytes).map_err(|_| "SKILL.md must be UTF-8.")?;
    let (metadata, instructions) = split_markdown(text)?;
    let data = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(metadata)
        .map_err(|_| "Invalid SKILL.md metadata.")?;
    let name = data["name"].as_str().unwrap_or_default().trim().to_owned();
    let description = data["description"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if name.is_empty()
        || crate::js::len(&name) > 80
        || description.is_empty()
        || crate::js::len(&description) > DESCRIPTION_MAX
    {
        return Err("SKILL.md needs a name and description.".into());
    }
    let example = data["example-prompt"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty() && crate::js::len(value) <= 1000)
        .map(str::to_owned);
    Ok(Document {
        name,
        description,
        example,
        instructions,
    })
}

fn quote_plain_metadata(file: &mut BundleFile) -> Result<(), String> {
    let text = std::str::from_utf8(&file.bytes).map_err(|_| "SKILL.md must be UTF-8.")?;
    let (metadata, _) = split_markdown(text)?;
    if serde_yaml_ng::from_str::<serde_yaml_ng::Value>(metadata).is_ok() {
        return Ok(());
    }
    let field = regex::Regex::new(r"^([A-Za-z][A-Za-z0-9_-]*):[ \t]+(\S.*)$").unwrap();
    let colon = regex::Regex::new(r":(\s|$)").unwrap();
    let mut repaired = String::new();
    for raw in metadata.split_inclusive('\n') {
        let line = raw.trim_end();
        if let Some(parts) = field.captures(line) {
            let value = &parts[2];
            if !value.starts_with([
                '"', '\'', '|', '>', '[', '{', '&', '*', '!', '%', '@', '\x60', '#',
            ]) && colon.is_match(value)
            {
                repaired.push_str(&parts[1]);
                repaired.push_str(": ");
                repaired.push_str(&serde_json::to_string(value).map_err(|e| e.to_string())?);
                repaired.push_str(&raw[line.len()..]);
                continue;
            }
        }
        repaired.push_str(raw);
    }
    let opening = text.find('\n').unwrap() + 1;
    let mut replacement = String::from(&text[..opening]);
    replacement.push_str(&repaired);
    replacement.push_str(&text[opening + metadata.len()..]);
    file.bytes = replacement.into_bytes();
    Ok(())
}

pub(super) fn matches_file(name: &str, bytes: Vec<u8>, hash: Option<&str>) -> bool {
    if Some(super::sha256_hex(&bytes).as_str()) == hash {
        return true;
    }
    if name != "SKILL.md" {
        return false;
    }
    let mut file = BundleFile {
        bytes,
        executable: false,
    };
    quote_plain_metadata(&mut file).is_ok() && Some(super::sha256_hex(&file.bytes).as_str()) == hash
}

pub(crate) fn reserved(slug: &str) -> bool {
    RESERVED.contains(&slug)
}

pub(crate) fn safe_file(path: &str) -> bool {
    if !crate::paths::portable_relative(path) {
        return false;
    }
    let path = path.to_ascii_lowercase();
    let file = path.rsplit('/').next().unwrap_or("");
    !path
        .split('/')
        .any(|part| matches!(part, ".git" | "node_modules"))
        && !file.starts_with(".env")
        && !file
            .find("private")
            .is_some_and(|at| file[at + "private".len()..].contains("key"))
        && !file
            .rsplit_once('.')
            .is_some_and(|(_, ext)| matches!(ext, "zip" | "tar" | "tgz" | "gz" | "7z" | "rar"))
}

pub(crate) fn symlink(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

pub(crate) fn check_paths(root: &Path, target: &Path) -> Result<(), String> {
    let relative = target.strip_prefix(root).map_err(|_| UNSAFE)?;
    let mut current = root.to_owned();
    for component in std::iter::once(None).chain(relative.components().map(Some)) {
        if let Some(std::path::Component::Normal(segment)) = component {
            current.push(segment);
        } else if component.is_some() {
            return Err(UNSAFE.into());
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if symlink(&metadata) => return Err(LINK.into()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

pub(super) fn unpack(bytes: &[u8]) -> Result<Files, String> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_BYTES {
        return Err(TOO_LARGE.into());
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    if archive.len() > MAX_FILES {
        return Err("The skill package contains more than 200 entries.".into());
    }
    let mut files = Files::new();
    let mut size = 0;
    let mut seen = BTreeSet::new();
    for index in 0..archive.len() {
        let member = archive.by_index(index).map_err(|e| e.to_string())?;
        let name = member.name().replace('\\', "/");
        let mode = member.unix_mode().unwrap_or(0);
        if !safe_file(name.trim_end_matches('/'))
            || !matches!(mode & 0o170000, 0 | 0o040000 | 0o100000)
            || (mode & 0o170000 == 0o040000 && !member.is_dir())
            || !seen.insert(name.trim_end_matches('/').to_lowercase())
        {
            return Err(UNSAFE.into());
        }
        if member.is_dir() {
            continue;
        }
        let mut bytes = Vec::new();
        let declared = member.size();
        if declared > MAX_BYTES - size {
            return Err(TOO_LARGE.into());
        }
        member
            .take(declared + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 != declared {
            return Err("The skill ZIP has an invalid file size.".into());
        }
        size += declared;
        files.insert(
            name,
            BundleFile {
                bytes,
                executable: mode & 0o111 != 0,
            },
        );
    }
    if !files.contains_key("SKILL.md") {
        if let Some(prefix) = files
            .first_key_value()
            .and_then(|(path, _)| path.split_once('/'))
            .map(|(root, _)| format!("{root}/"))
            .filter(|prefix| files.keys().all(|path| path.starts_with(prefix)))
        {
            files = files
                .into_iter()
                .map(|(path, file)| (path[prefix.len()..].to_owned(), file))
                .collect();
        }
    }
    let names: BTreeSet<_> = files.keys().map(|path| path.to_lowercase()).collect();
    if names.iter().any(|name| {
        name.match_indices('/')
            .any(|(at, _)| names.contains(&name[..at]))
    }) {
        return Err(UNSAFE.into());
    }
    Ok(files)
}

pub(super) fn read_package(path: &Path) -> Result<Vec<u8>, String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| "The selected skill package could not be read.")?;
    if symlink(&metadata) {
        return Err(LINK.into());
    }
    if metadata.is_dir() {
        zip_files(&directory_files(path)?)
    } else if metadata.is_file() {
        read_zip(path, &metadata)
    } else {
        Err("Choose a skill folder or ZIP file.".into())
    }
}

fn read_zip(path: &Path, metadata: &Metadata) -> Result<Vec<u8>, String> {
    const UNREADABLE: &str = "The selected skill ZIP could not be read.";
    if metadata.len() > MAX_BYTES {
        return Err(TOO_LARGE.into());
    }
    let file = File::open(path).map_err(|_| UNREADABLE)?;
    if !file.metadata().map_err(|_| UNREADABLE)?.is_file() {
        return Err("Choose a regular skill ZIP file.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    Ok(bytes)
}

fn directory_files(root: &Path) -> Result<Files, String> {
    fn visit(dir: &Path, root: &Path, files: &mut Files, total: &mut u64) -> Result<(), String> {
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_str().ok_or(UNSAFE)?;
            if matches!(name, ".git" | "node_modules" | ".DS_Store") {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if symlink(&metadata) {
                return Err(LINK.into());
            }
            if metadata.is_dir() {
                if !matches!(
                    name,
                    "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache"
                ) {
                    visit(&path, root, files, total)?;
                }
                continue;
            }
            if !metadata.is_file() {
                return Err("The skill source contains a special file.".into());
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|_| UNSAFE)?
                .to_str()
                .ok_or(UNSAFE)?
                .replace('\\', "/");
            if !safe_file(&relative) {
                return Err(UNSAFE.into());
            }
            if files.len() >= MAX_FILES {
                return Err("The skill package contains more than 200 files.".into());
            }
            let remaining = MAX_BYTES - *total;
            if metadata.len() > remaining {
                return Err(TOO_LARGE.into());
            }
            let mut bytes = Vec::new();
            File::open(path)
                .and_then(|file| file.take(remaining + 1).read_to_end(&mut bytes))
                .map_err(|e| e.to_string())?;
            if bytes.len() as u64 > remaining {
                return Err(TOO_LARGE.into());
            }
            *total += bytes.len() as u64;
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt;
                metadata.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            files.insert(relative, BundleFile { bytes, executable });
        }
        Ok(())
    }

    let mut files = Files::new();
    visit(root, root, &mut files, &mut 0)?;
    Ok(files)
}

fn zip_files(files: &Files) -> Result<Vec<u8>, String> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, file) in files {
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(if file.executable { 0o755 } else { 0o644 });
        zip.start_file(name, options).map_err(|e| e.to_string())?;
        zip.write_all(&file.bytes).map_err(|e| e.to_string())?;
    }
    Ok(zip.finish().map_err(|e| e.to_string())?.into_inner())
}

fn pack(root: &Path) -> Result<Vec<u8>, String> {
    let mut files = directory_files(root)?;
    quote_plain_metadata(
        files
            .get_mut("SKILL.md")
            .ok_or("The package has no SKILL.md.")?,
    )?;
    pack_files(&files)
}

fn pack_files(files: &Files) -> Result<Vec<u8>, String> {
    let bytes = zip_files(files)?;
    document(&unpack(&bytes)?)?;
    Ok(bytes)
}

fn source(workspace: &str, source_path: &str) -> Result<(PathBuf, String), String> {
    let relative = source_path
        .split('/')
        .filter(|part| *part != ".")
        .collect::<Vec<_>>()
        .join("/");
    if source_path.split('/').any(str::is_empty) || !crate::paths::portable_relative(&relative) {
        return Err("Choose a folder relative to the agent workspace.".into());
    }
    let workspace = fs::canonicalize(workspace).map_err(|e| e.to_string())?;
    let path = workspace.join(&relative);
    check_paths(&workspace, &path)?;
    if !path.is_dir() {
        return Err("The skill source must be a folder.".into());
    }
    Ok((path, relative))
}

fn publish(
    root: &Path,
    id: &str,
    revision: u64,
    bytes: &[u8],
    receipt: Option<&str>,
) -> Result<Value, String> {
    write_revision(root, id, revision, bytes, receipt)?;
    library::get_at(root, id, Some(revision))
}

fn write_revision(
    root: &Path,
    id: &str,
    revision: u64,
    bytes: &[u8],
    receipt: Option<&str>,
) -> Result<(), String> {
    let folder = root.join(id);
    check_paths(root, &folder)?;
    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let staging = folder.join(format!(".stage-{}", uuid::Uuid::new_v4()));
    let target = folder.join(revision.to_string());
    if target.exists() {
        return Err(CHANGED.into());
    }
    fs::create_dir(&staging).map_err(|e| e.to_string())?;
    let result = (|| -> std::io::Result<()> {
        let mut file = File::create_new(staging.join("bundle.zip"))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if let Some(receipt) = receipt {
            let mut record = File::create_new(staging.join(SUGGESTION_RECEIPT))?;
            record.write_all(receipt.as_bytes())?;
            record.sync_all()?;
        }
        fs::rename(&staging, &target)
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(error.to_string());
    }
    Ok(())
}

/// Tracks revisions created by one template install while library writers are serialized.
pub(crate) struct TemplateRevisions<'a> {
    root: &'a Path,
    existing: Vec<Value>,
    added: Vec<(String, u64, bool)>,
    slugs: BTreeSet<String>,
    _write: MutexGuard<'static, ()>,
}

impl<'a> TemplateRevisions<'a> {
    pub(crate) fn new(root: &'a Path) -> Self {
        let write = LIBRARY_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        Self {
            root,
            existing: library::list_at(root),
            added: Vec::new(),
            slugs: BTreeSet::new(),
            _write: write,
        }
    }

    pub(crate) fn install(&mut self, agent: &Agent, markdown: &str) -> Result<(), String> {
        let files = Files::from([(
            "SKILL.md".into(),
            BundleFile {
                bytes: markdown.as_bytes().to_vec(),
                executable: false,
            },
        )]);
        let slug = library::slugify(&document(&files)?.name);
        if reserved(&slug) || !self.slugs.insert(slug.clone()) {
            return Err("The template contains a duplicate or reserved skill name.".into());
        }
        let existing = self.existing.iter().find(|skill| skill["slug"] == slug);
        let (id, revision, created) = if let Some(existing) = existing {
            let id = existing["id"].as_str().ok_or(INVALID)?;
            let version = existing["version"].as_u64().ok_or(INVALID)?;
            let (_, current_files) = library::load(self.root, id, Some(version))?;
            if current_files["SKILL.md"].bytes == markdown.as_bytes() {
                return super::install_local_at(self.root, agent, id, version).map(|_| ());
            }
            (id.to_owned(), next_revision(existing, version)?, false)
        } else {
            (format!("local-skill-{}", uuid::Uuid::new_v4()), 1, true)
        };
        let bytes = pack_files(&files)?;
        if let Err(error) = write_revision(self.root, &id, revision, &bytes, None) {
            if created {
                let _ = fs::remove_dir(self.root.join(&id));
            }
            return Err(error);
        }
        self.added.push((id.clone(), revision, created));
        super::install_local_at(self.root, agent, &id, revision).map(|_| ())
    }

    pub(crate) fn commit(mut self) {
        self.added.clear();
    }

    pub(crate) fn rollback(&mut self) -> Result<(), String> {
        let mut failure = None;
        for (id, revision, created) in self.added.drain(..).rev() {
            let parent = self.root.join(id);
            let folder = parent.join(revision.to_string());
            let result = check_paths(self.root, &folder).and_then(|()| {
                let withdrawn =
                    folder.with_file_name(format!(".withdrawn-{}", uuid::Uuid::new_v4()));
                fs::rename(&folder, &withdrawn).map_err(|e| e.to_string())?;
                fs::remove_file(withdrawn.join("bundle.zip")).map_err(|e| e.to_string())?;
                fs::remove_dir(withdrawn).map_err(|e| e.to_string())?;
                if created {
                    fs::remove_dir(parent).map_err(|e| e.to_string())?;
                }
                Ok(())
            });
            if let Err(error) = result {
                failure = Some(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

impl Drop for TemplateRevisions<'_> {
    fn drop(&mut self) {
        let _ = self.rollback();
    }
}

fn create(root: &Path, agent: &Agent, source_path: &str) -> Result<Value, String> {
    let _write = LIBRARY_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let (path, relative) = source(&agent.workspace, source_path)?;
    let bytes = pack(&path)?;
    let files = unpack(&bytes)?;
    let document = document(&files)?;
    let slug = library::slugify(&document.name);
    if reserved(&slug) {
        return Err(format!("The skill name {slug} is reserved."));
    }
    if library::list_at(root)
        .iter()
        .any(|skill| skill["slug"].as_str() == Some(slug.as_str()))
    {
        return Err(format!("A local skill already uses the name {slug}."));
    }
    let id = format!("local-skill-{}", uuid::Uuid::new_v4());
    let detail = publish(root, &id, 1, &bytes, None)?;
    if !MANAGED_FOLDERS
        .iter()
        .any(|folder| relative == format!("{folder}/{slug}"))
    {
        super::install_local_at(root, agent, &id, 1)
            .map_err(|reason| format!("Skill {id} was saved as revision 1, but installation failed: {reason}. Retry installing revision 1."))?;
    }
    Ok(detail)
}

fn revise(
    root: &Path,
    agent: &Agent,
    id: &str,
    expected: u64,
    source_path: &str,
) -> Result<Value, String> {
    let _write = LIBRARY_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let current = library::get_at(root, id, None)?;
    let next = next_revision(&current, expected)?;
    let (path, _) = source(&agent.workspace, source_path)?;
    let bytes = pack(&path)?;
    let files = unpack(&bytes)?;
    if current["slug"] != library::slugify(&document(&files)?.name) {
        return Err("Keep the skill name when publishing a revision.".into());
    }
    let installed = super::read_lock(Path::new(&agent.workspace))?["skills"]
        .get(id)
        .is_some();
    let detail = publish(root, id, next, &bytes, None)?;
    if installed {
        super::install_local_at(root, agent, id, next)
            .map_err(|reason| format!("Skill {id} was saved as revision {next}, but your installed copy was not replaced: {reason}. Retry installing revision {next}."))?;
    }
    Ok(detail)
}

fn next_revision(current: &Value, expected: u64) -> Result<u64, String> {
    if current["version"].as_u64() != Some(expected) {
        return Err(CHANGED.into());
    }
    expected
        .checked_add(1)
        .filter(|revision| *revision <= MAX_REVISION)
        .ok_or_else(|| INVALID.into())
}

pub(super) struct LearnedDraft<'a> {
    pub id: &'a str,
    pub expected: Option<u64>,
    pub name: &'a str,
    pub description: &'a str,
    pub instructions: &'a str,
    pub receipt: &'a str,
}

fn learned_bundle(draft: &LearnedDraft<'_>, mut files: Files) -> Result<Vec<u8>, String> {
    let mut metadata = if let Some(original) = files.get("SKILL.md") {
        let text = std::str::from_utf8(&original.bytes).map_err(|_| INVALID)?;
        let (metadata, _) = split_markdown(text)?;
        serde_yaml_ng::from_str::<serde_yaml_ng::Mapping>(metadata).map_err(|_| INVALID)?
    } else {
        let mut metadata = serde_yaml_ng::Mapping::new();
        metadata.insert("name".into(), draft.name.into());
        metadata
    };
    metadata.insert("description".into(), draft.description.into());
    let metadata = serde_yaml_ng::to_string(&metadata).map_err(|_| INVALID)?;
    let bytes = format!("---\n{metadata}---\n\n{}\n", draft.instructions).into_bytes();
    if let Some(markdown) = files.get_mut("SKILL.md") {
        markdown.bytes = bytes;
    } else {
        files.insert(
            "SKILL.md".into(),
            BundleFile {
                bytes,
                executable: false,
            },
        );
    }
    document(&files)?;
    pack_files(&files)
}

fn recovered_locked(
    root: &Path,
    agent: &Agent,
    id: &str,
    receipt: &str,
) -> Result<Option<Value>, String> {
    if !library::is_local_id(id) {
        return Err(INVALID.into());
    }
    let folder = root.join(id);
    check_paths(root, &folder)?;
    let versions = library::revisions(&folder);
    for revision in versions.iter().copied() {
        let marker = folder.join(revision.to_string()).join(SUGGESTION_RECEIPT);
        check_paths(root, &marker)?;
        let mut found = String::new();
        match File::open(marker).and_then(|file| file.take(65).read_to_string(&mut found)) {
            Ok(_) if found == receipt => {}
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        }
        let workspace = Path::new(&agent.workspace);
        check_paths(workspace, &super::lock_path(workspace))?;
        let installed = super::read_lock(workspace)?["skills"][id]["version"]
            .as_u64()
            .unwrap_or(0);
        if installed < revision {
            if versions.iter().any(|version| *version > revision) {
                return Err(CHANGED.into());
            }
            super::install_local_at(root, agent, id, revision)?;
        }
        return Ok(Some(library::get_at(root, id, Some(revision))?));
    }
    Ok(None)
}

pub(super) fn recover_learned(
    root: &Path,
    agent: &Agent,
    id: &str,
    receipt: &str,
) -> Result<Option<Value>, String> {
    let _write = LIBRARY_WRITES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    recovered_locked(root, agent, id, receipt)
}

pub(super) fn save_learned(
    root: &Path,
    agent: &Agent,
    draft: LearnedDraft<'_>,
) -> Result<Value, String> {
    let _write = LIBRARY_WRITES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(detail) = recovered_locked(root, agent, draft.id, draft.receipt)? {
        return Ok(detail);
    }
    let (next, files) = if let Some(expected) = draft.expected {
        let (current, files) = library::load(root, draft.id, None)?;
        (next_revision(&current, expected)?, files)
    } else {
        let slug = library::slugify(draft.name);
        if reserved(&slug)
            || library::list_at(root)
                .iter()
                .any(|skill| skill["slug"] == slug)
        {
            return Err("This local skill name is already in use or reserved.".into());
        }
        (1, Files::new())
    };
    let bytes = learned_bundle(&draft, files)?;
    let detail = publish(root, draft.id, next, &bytes, Some(draft.receipt))?;
    if let Err(error) = super::install_local_at(root, agent, draft.id, next) {
        let revision = root.join(draft.id).join(next.to_string());
        let withdrawn = revision.with_file_name(format!(".withdrawn-{}", uuid::Uuid::new_v4()));
        if check_paths(root, &revision).is_ok() && fs::rename(&revision, &withdrawn).is_ok() {
            let _ = fs::remove_file(withdrawn.join("bundle.zip"));
            let _ = fs::remove_file(withdrawn.join(SUGGESTION_RECEIPT));
            let _ = fs::remove_dir(withdrawn);
        }
        return Err(error);
    }
    Ok(detail)
}

pub(super) fn request(
    backend: &crate::ipc::Backend,
    channel: &str,
    payload: &Value,
) -> Result<Value, String> {
    let object = payload.as_object().ok_or(INVALID)?;
    let exact_keys: &[&str] = match channel {
        "skills:local-create" => &["agentId", "sourcePath"],
        "skills:local-revise" => &["agentId", "sourcePath", "skillId", "expectedRevision"],
        "skills:local-install" => &["agentId", "skillId", "revision"],
        _ => unreachable!(),
    };
    if object.len() != exact_keys.len() || !exact_keys.iter().all(|key| object.contains_key(*key)) {
        return Err(INVALID.into());
    }
    let agent_id = payload["agentId"]
        .as_str()
        .filter(|id| !id.is_empty() && crate::js::len(id) <= 128)
        .ok_or(INVALID)?;
    let agent = backend
        .store
        .agent(agent_id)
        .ok_or("Choose a local agent.")?;
    let source_path = || {
        payload["sourcePath"]
            .as_str()
            .filter(|path| !path.is_empty() && crate::js::len(path) <= 4096)
            .ok_or(INVALID)
    };
    let id = || {
        payload["skillId"]
            .as_str()
            .filter(|id| library::is_local_id(id))
            .ok_or(INVALID)
    };
    let revision = |key: &str| {
        payload[key]
            .as_u64()
            .filter(|rev| (1..=MAX_REVISION).contains(rev))
            .ok_or(INVALID)
    };
    let root = library::root();
    match channel {
        "skills:local-create" => create(&root, &agent, source_path()?),
        "skills:local-revise" => revise(
            &root,
            &agent,
            id()?,
            revision("expectedRevision")?,
            source_path()?,
        ),
        "skills:local-install" => {
            super::install_local_at(&root, &agent, id()?, revision("revision")?)
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview_package(pick: impl FnOnce() -> Option<PathBuf>) -> Result<Value, String> {
        super::super::submission::Drafts::default().choose(pick)
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("openrust-skill-revision-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(root.join("workspace/draft")).unwrap();
            Self(root)
        }

        fn agent(&self) -> Agent {
            Agent {
                workspace: self.0.join("workspace").to_string_lossy().into_owned(),
                ..Agent::default()
            }
        }

        fn library(&self) -> PathBuf {
            self.0.join("library")
        }

        fn draft(&self, name: &str, body: &str) {
            fs::write(self.0.join("workspace/draft/SKILL.md"), format!(
                "---\nname: {name}\ndescription: Useful for: repeatable work\nexample-prompt: \"Try this\"\n---\n{body}\n"
            )).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn previews_a_wrapped_zip_and_returns_null_on_cancel() {
        let fixture = Fixture::new();
        let path = fixture.0.join("skill.zip");
        let mut zip = ZipWriter::new(File::create_new(&path).unwrap());
        for (name, content) in [
            ("package/z.txt", "Synthetic asset"),
            (
                "package/SKILL.md",
                "---\nname: Café Tools\ndescription: \"  Synthetic skill  \"\n---\nFixture instructions\n",
            ),
            ("package/notes/a.txt", "Synthetic notes"),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        let size = zip.finish().unwrap().metadata().unwrap().len();
        assert_eq!(preview_package(|| None).unwrap(), Value::Null);
        let preview = preview_package(|| Some(path.clone())).unwrap();
        assert!(uuid::Uuid::parse_str(preview["draftId"].as_str().unwrap()).is_ok());
        assert_eq!(
            preview,
            serde_json::json!({
                "draftId": preview["draftId"],
                "name": "Café Tools",
                "description": "Synthetic skill",
                "slug": "cafe-tools",
                "files": ["SKILL.md", "notes/a.txt", "z.txt"],
                "size": size,
            })
        );
        assert!(!fixture.library().exists());
    }

    #[test]
    fn rejects_over_limit_or_invalid_previews() {
        let fixture = Fixture::new();
        assert!(preview_package(|| Some(fixture.0.clone())).is_err());
        let path = fixture.0.join("selected.zip");
        File::create_new(&path)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert_eq!(
            preview_package(|| Some(path.clone())).unwrap_err(),
            TOO_LARGE
        );
        fs::write(&path, b"not a ZIP").unwrap();
        assert!(preview_package(|| Some(path.clone())).is_err());

        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        zip.start_file("SKILL.md", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"---\nname: Test\ndescription: Fixture\n---\n")
            .unwrap();
        for index in 0..MAX_FILES {
            zip.start_file(format!("asset-{index}.txt"), SimpleFileOptions::default())
                .unwrap();
        }
        drop(zip.finish().unwrap());
        assert!(
            preview_package(|| Some(path.clone()))
                .unwrap_err()
                .contains("200 entries")
        );

        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        zip.start_file(
            "SKILL.md",
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        let block = [0; 64 * 1024];
        for _ in 0..=MAX_BYTES / block.len() as u64 {
            zip.write_all(&block).unwrap();
        }
        let compressed = zip.finish().unwrap().metadata().unwrap().len();
        assert!(compressed < MAX_BYTES);
        assert_eq!(
            preview_package(|| Some(path.clone())).unwrap_err(),
            TOO_LARGE
        );

        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        zip.start_file("package/../SKILL.md", SimpleFileOptions::default())
            .unwrap();
        drop(zip.finish().unwrap());
        assert_eq!(preview_package(|| Some(path)).unwrap_err(), UNSAFE);
    }

    #[test]
    fn previews_selected_folder_and_equivalent_zip_with_the_same_contract() {
        let fixture = Fixture::new();
        let folder = fixture.0.join("workspace/draft");
        let markup = "---\nname: Café Tools\ndescription: \"  Synthetic skill  \"\n---\nFixture instructions\n";
        fs::write(folder.join("SKILL.md"), markup).unwrap();
        for directory in [
            "notes",
            ".git",
            "node_modules",
            "notes/__pycache__",
            ".ruff_cache",
        ] {
            fs::create_dir_all(folder.join(directory)).unwrap();
            fs::write(folder.join(directory).join("asset.txt"), b"fixture").unwrap();
        }
        fs::write(folder.join(".DS_Store"), b"fixture").unwrap();
        let mut selected_folder = preview_package(|| Some(folder.clone())).unwrap();
        let bytes = zip_files(&directory_files(&folder).unwrap()).unwrap();
        let archive = fixture.0.join("equivalent.zip");
        fs::write(&archive, &bytes).unwrap();
        let mut selected_zip = preview_package(|| Some(archive)).unwrap();
        let folder_id = selected_folder
            .as_object_mut()
            .unwrap()
            .remove("draftId")
            .unwrap();
        let zip_id = selected_zip
            .as_object_mut()
            .unwrap()
            .remove("draftId")
            .unwrap();
        assert!(uuid::Uuid::parse_str(folder_id.as_str().unwrap()).is_ok());
        assert_ne!(folder_id, zip_id);
        assert_eq!(selected_folder, selected_zip);
        assert_eq!(
            selected_folder,
            serde_json::json!({
                "name": "Café Tools",
                "description": "Synthetic skill",
                "slug": "cafe-tools",
                "files": ["SKILL.md", "notes/asset.txt"],
                "size": bytes.len(),
            })
        );
        assert_eq!(fs::read_to_string(folder.join("SKILL.md")).unwrap(), markup);
        assert!(!fixture.library().exists());
    }

    #[test]
    fn rejects_folder_previews_that_fail_the_package_limits() {
        let fixture = Fixture::new();
        let folder = fixture.0.join("workspace/draft");
        let markdown = folder.join("SKILL.md");
        assert!(preview_package(|| Some(folder.clone())).is_err());
        fs::write(
            &markdown,
            "---\nname: Fixture\ndescription: Broken: metadata\n---\n",
        )
        .unwrap();
        assert!(preview_package(|| Some(folder.clone())).is_err());
        fs::write(&markdown, "---\nname: Fixture\ndescription: Sample\n---\n").unwrap();

        let unsafe_path = folder.join(".env.local");
        fs::write(&unsafe_path, b"fixture").unwrap();
        assert_eq!(
            preview_package(|| Some(folder.clone())).unwrap_err(),
            UNSAFE
        );
        fs::remove_file(unsafe_path).unwrap();

        let large = folder.join("large.txt");
        File::create_new(&large)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert_eq!(
            preview_package(|| Some(folder.clone())).unwrap_err(),
            TOO_LARGE
        );
        fs::remove_file(large).unwrap();

        for index in 0..MAX_FILES {
            File::create_new(folder.join(format!("asset-{index}.txt"))).unwrap();
        }
        assert!(
            preview_package(|| Some(folder))
                .unwrap_err()
                .contains("200 files")
        );
        assert!(!fixture.library().exists());
    }

    #[test]
    fn publishes_and_installs_selected_revisions_without_overwriting_an_edit() {
        let fixture = Fixture::new();
        let agent = fixture.agent();
        let root = fixture.library();
        let workspace = Path::new(&agent.workspace);
        fixture.draft("Local Test Skill", "First body");
        let first = create(&root, &agent, "draft").unwrap();
        let id = first["id"].as_str().unwrap();
        assert_eq!(first["version"], 1);
        assert_eq!(first["description"], "Useful for: repeatable work");
        assert_eq!(first["examplePrompt"], "Try this");
        assert!(create(&root, &agent, "draft").is_err());

        let disabled = super::super::set_enabled(&agent, id, false).unwrap();
        assert_eq!(disabled["enabled"], false);
        fixture.draft("Local Test Skill", "Second body");
        let second = revise(&root, &agent, id, 1, "./draft").unwrap();
        assert_eq!(second["version"], 2);
        assert!(revise(&root, &agent, id, 1, "draft").is_err());
        let old = super::super::install_local_at(&root, &agent, id, 1).unwrap();
        assert_eq!(old["installedVersion"], 1);
        assert_eq!(old["enabled"], false);
        let installed = workspace.join(".openbot/skills-disabled/local-test-skill/SKILL.md");
        assert!(
            fs::read_to_string(&installed)
                .unwrap()
                .contains("First body")
        );
        fs::write(&installed, "edited").unwrap();
        fixture.draft("Local Test Skill", "Third body");
        let error = revise(&root, &agent, id, 2, "draft").unwrap_err();
        assert!(error.contains("saved as revision 3"));
        assert_eq!(fs::read_to_string(&installed).unwrap(), "edited");
        assert_eq!(library::get_at(&root, id, None).unwrap()["version"], 3);
        assert_eq!(
            library::get_at(&root, id, Some(2)).unwrap()["instructions"],
            "Second body"
        );
    }

    #[test]
    fn installs_from_an_identical_workspace_copy_and_repairs_a_known_revision() {
        let fixture = Fixture::new();
        let agent = fixture.agent();
        let workspace = Path::new(&agent.workspace);
        let root = fixture.library();
        fixture.draft("Local Test Skill", "First body");
        let managed = workspace.join(".agents/skills/local-test-skill");
        fs::create_dir_all(managed.parent().unwrap()).unwrap();
        fs::rename(workspace.join("draft"), &managed).unwrap();
        let first = create(&root, &agent, ".agents/skills/local-test-skill").unwrap();
        let id = first["id"].as_str().unwrap();
        super::super::install_local_at(&root, &agent, id, 1).unwrap();

        fs::create_dir_all(workspace.join("draft")).unwrap();
        fixture.draft("Local Test Skill", "Second body");
        revise(&root, &agent, id, 1, "draft").unwrap();
        let second = fs::read(managed.join("SKILL.md")).unwrap();
        super::super::install_local_at(&root, &agent, id, 1).unwrap();
        fs::write(managed.join("SKILL.md"), second).unwrap();
        super::super::install_local_at(&root, &agent, id, 1).unwrap();
        assert!(
            fs::read_to_string(managed.join("SKILL.md"))
                .unwrap()
                .contains("First body")
        );
    }

    #[test]
    fn learned_revision_keeps_assets_and_withdraws_only_failed_installation() {
        let fixture = Fixture::new();
        let agent = fixture.agent();
        let root = fixture.library();
        let workspace = Path::new(&agent.workspace);
        fixture.draft("Example Review", "Original example instructions.");
        fs::write(workspace.join("draft/example.txt"), b"Example asset").unwrap();
        let initial = create(&root, &agent, "draft").unwrap();
        let id = initial["id"].as_str().unwrap();
        let edit = |expected, receipt| LearnedDraft {
            id,
            expected: Some(expected),
            name: "Example Review",
            description: "Use the original example procedure",
            instructions: "Original example instructions. Check each field.",
            receipt,
        };
        let second = save_learned(&root, &agent, edit(1, "example-receipt-two")).unwrap();
        assert_eq!(second["version"], 2);
        assert_eq!(second["examplePrompt"], "Try this");
        let (_, files) = library::load(&root, id, Some(2)).unwrap();
        assert_eq!(files["example.txt"].bytes, b"Example asset");
        assert_eq!(
            library::get_at(&root, id, Some(1)).unwrap()["instructions"],
            "Original example instructions."
        );
        assert_eq!(
            save_learned(&root, &agent, edit(1, "example-stale-receipt")).unwrap_err(),
            CHANGED
        );
        assert_eq!(
            save_learned(&root, &agent, edit(1, "example-receipt-two")).unwrap()["version"],
            2
        );

        let installed = workspace.join(".agents/skills/example-review/SKILL.md");
        fs::write(&installed, "example user edit").unwrap();
        assert!(save_learned(&root, &agent, edit(2, "example-failed-receipt")).is_err());
        assert_eq!(library::get_at(&root, id, None).unwrap()["version"], 2);
        assert_eq!(fs::read_to_string(installed).unwrap(), "example user edit");
    }

    #[test]
    fn bom_preview_and_learned_revision_preserve_the_original_skill() {
        let fixture = Fixture::new();
        let agent = fixture.agent();
        let root = fixture.library();
        let imported = Path::new(&agent.workspace).join("imported/hermes/skills/notes");
        fs::create_dir_all(&imported).unwrap();
        let original = "\u{feff}---\r\nname: Notes\r\ndescription: A synthetic note skill.\r\n---\r\n\r\nKeep the original steps.\r\n";
        fs::write(imported.join("SKILL.md"), original).unwrap();
        fs::write(imported.join("fixture.txt"), b"Example asset").unwrap();

        let folder_preview = preview_package(|| Some(imported.clone())).unwrap();
        assert_eq!(folder_preview["slug"], "notes");
        assert_eq!(folder_preview["description"], "A synthetic note skill.");
        let archive = fixture.0.join("notes.zip");
        fs::write(
            &archive,
            zip_files(&directory_files(&imported).unwrap()).unwrap(),
        )
        .unwrap();
        let zip_preview = preview_package(|| Some(archive)).unwrap();
        assert_eq!(zip_preview["files"], folder_preview["files"]);
        assert_eq!(zip_preview["size"], folder_preview["size"]);
        assert!(!root.exists());

        let first = create(&root, &agent, "imported/hermes/skills/notes").unwrap();
        let id = first["id"].as_str().unwrap();
        assert_eq!(first["version"], 1);
        assert_eq!(
            super::super::template_skills(&agent).unwrap()[0]["markdown"],
            original
        );
        let next = save_learned(
            &root,
            &agent,
            LearnedDraft {
                id,
                expected: Some(1),
                name: "Notes",
                description: "A reviewed note skill.",
                instructions: "Keep the original steps. Then check the result.",
                receipt: "example-bom-receipt",
            },
        )
        .unwrap();
        assert_eq!(next["version"], 2);
        let (_, old_files) = library::load(&root, id, Some(1)).unwrap();
        let (_, new_files) = library::load(&root, id, Some(2)).unwrap();
        assert_eq!(old_files["SKILL.md"].bytes, original.as_bytes());
        assert_eq!(
            new_files["fixture.txt"].bytes,
            old_files["fixture.txt"].bytes
        );
        super::super::install_local_at(&root, &agent, id, 1).unwrap();
        assert_eq!(
            super::super::template_skills(&agent).unwrap()[0]["markdown"],
            original
        );
    }

    #[test]
    fn rejects_unsafe_packages_before_publishing() {
        let fixture = Fixture::new();
        let agent = fixture.agent();
        let root = fixture.library();
        fixture.draft("openbot-data", "Body");
        assert!(create(&root, &agent, "draft").is_err());
        assert!(create(&root, &agent, "draft/../draft").is_err());
        assert!(create(&root, &agent, "C:/draft").is_err());
        fixture.draft("Valid Skill", "Body");
        fs::write(fixture.0.join("workspace/draft/.env.local"), b"dummy").unwrap();
        assert!(create(&root, &agent, "draft").is_err());
        assert!(library::list_at(&root).is_empty());

        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("C:/outside", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"dummy").unwrap();
        assert!(unpack(&zip.finish().unwrap().into_inner()).is_err());
    }
}
