use super::archive::{self, Failure, TARGET, check_cancel};
use super::{CatalogEntry, hex, metadata_if_exists, real_entry, stable_version};
use flate2::read::MultiGzDecoder;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const PACKAGE_MANIFEST: &str = "codex-package.json";
const INSTALL_MANIFEST: &str = "openrust-install.json";
const ENTRYPOINT: &str = "bin/codex.exe";
const LICENSE: &[u8] = include_bytes!("codex-LICENSE");
const LICENSE_SHA256: &str = "d17f227e4df5da1600391338865ce0f3055211760a36688f816941d58232d8dc";
const REQUIRED: &[&str] = &[
    ENTRYPOINT,
    "bin/codex-code-mode-host.exe",
    "bin/codex-exec-server.exe",
    "codex-path/rg.exe",
    "codex-resources/codex-command-runner.exe",
    "codex-resources/codex-windows-sandbox-setup.exe",
];
const MAX_ENTRIES: usize = 4096;
const MAX_PACKAGE_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_INSTALL_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_TAR_OVERHEAD: u64 = 16 * 1024 * 1024;
const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);

pub(super) struct Staged {
    temp: tempfile::TempDir,
    destination: PathBuf,
}

pub(super) fn is_installed(data: &Path, entry: &CatalogEntry) -> bool {
    read_installation(data, entry).is_some()
}

pub(super) fn installation_path(data: &Path, version: &str) -> PathBuf {
    data.join(".openrust/provider-runtime-installs/codex")
        .join(TARGET)
        .join(version)
}

struct Installation {
    path: PathBuf,
    receipt: File,
    receipt_sha256: String,
    files: BTreeMap<String, String>,
}

#[derive(Debug)]
pub(crate) struct VerifiedCodex {
    pub(crate) executable: PathBuf,
    pub(crate) version: String,
    pub(crate) receipt_sha256: String,
    // The Windows handles deny writes and renames until the turn ends.
    _locked: Vec<File>,
}

fn read_installation(data: &Path, entry: &CatalogEntry) -> Option<Installation> {
    stable_version(&entry.version).ok()?;
    let mut path = data.to_path_buf();
    for part in [
        ".openrust",
        "provider-runtime-installs",
        "codex",
        TARGET,
        &entry.version,
    ] {
        path.push(part);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_dir() || !real_entry(&meta) {
            return None;
        }
    }

    let receipt = path.join(INSTALL_MANIFEST);
    let meta = fs::symlink_metadata(&receipt).ok()?;
    if meta.len() > MAX_INSTALL_MANIFEST_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    let file = super::cleanup::protected_regular_file(&receipt, &meta, false).ok()??;
    (&file)
        .take(MAX_INSTALL_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 != meta.len() {
        return None;
    }
    let record: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    if record["layoutVersion"] != 1
        || record["runtime"] != "codex"
        || record["target"] != TARGET
        || record["version"] != entry.version
        || record["archiveSha256"] != entry.archive_digest.hex
    {
        return None;
    }

    let files: BTreeMap<String, String> = serde_json::from_value(record["files"].clone()).ok()?;
    if files.len() > MAX_ENTRIES
        || files.get("LICENSE").map(String::as_str) != Some(LICENSE_SHA256)
        || !files.contains_key(PACKAGE_MANIFEST)
        || files.iter().any(|(name, digest)| {
            (name != "LICENSE" && safe_path(name.as_bytes(), false).ok() != Some(name))
                || !hex(digest, 64)
        })
    {
        return None;
    }
    for directory in ["bin", "codex-path", "codex-resources"] {
        let meta = fs::symlink_metadata(path.join(directory)).ok()?;
        if !meta.is_dir() || !real_entry(&meta) {
            return None;
        }
    }
    for file in REQUIRED {
        let meta = fs::symlink_metadata(path.join(file)).ok()?;
        if !meta.is_file() || !real_entry(&meta) || meta.len() == 0 || !files.contains_key(*file) {
            return None;
        }
    }
    Some(Installation {
        path,
        receipt: file,
        receipt_sha256: format!("{:x}", Sha256::digest(bytes)),
        files,
    })
}

pub(super) fn discovered_cli(
    data: &Path,
    entry: &CatalogEntry,
    expected_receipt: Option<&str>,
) -> Option<PathBuf> {
    let install = read_installation(data, entry)?;
    if expected_receipt.is_some_and(|expected| expected != install.receipt_sha256) {
        return None;
    }
    Some(install.path.join(ENTRYPOINT))
}

pub(super) fn verify_cli(
    data: &Path,
    entry: &CatalogEntry,
    expected_receipt: Option<&str>,
) -> Option<VerifiedCodex> {
    let root = data.canonicalize().ok()?;
    let path = installation_path(&root, &entry.version);
    let mut locked = Vec::new();
    #[cfg(windows)]
    {
        // Keep the version directory attached while its files are being verified and used.
        let mut directory = root.clone();
        for part in [
            ".openrust",
            "provider-runtime-installs",
            "codex",
            TARGET,
            &entry.version,
        ] {
            directory.push(part);
            locked.push(lock_directory(&directory)?);
        }
    }
    let install = read_installation(data, entry)?;
    if expected_receipt.is_some_and(|expected| expected != install.receipt_sha256) {
        return None;
    }
    if install.path.canonicalize().ok()? != path {
        return None;
    }
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    locked.push(install.receipt);
    let mut pending = vec![path.clone()];
    let mut verified = 0;
    let mut visited = 0;
    let mut bytes = 0_u64;
    let limit = entry
        .installed_bytes
        .saturating_mul(2)
        .min(MAX_EXTRACTED_BYTES)
        + MAX_INSTALL_MANIFEST_BYTES;
    while let Some(directory) = pending.pop() {
        for child in fs::read_dir(directory).ok()? {
            visited += 1;
            if visited > MAX_ENTRIES + 2 || Instant::now() >= deadline {
                return None;
            }
            let child = child.ok()?.path();
            let relative = child
                .strip_prefix(&path)
                .ok()?
                .to_str()?
                .replace(std::path::MAIN_SEPARATOR, "/");
            let meta = fs::symlink_metadata(&child).ok()?;
            if !real_entry(&meta) {
                return None;
            }
            if meta.is_dir() {
                safe_path(relative.as_bytes(), true).ok()?;
                #[cfg(windows)]
                locked.push(lock_directory(&child)?);
                pending.push(child);
                continue;
            }
            if relative == INSTALL_MANIFEST {
                continue;
            }
            bytes = bytes
                .checked_add(meta.len())
                .filter(|size| *size <= limit)?;
            let digest = install.files.get(&relative)?;
            let mut file = super::cleanup::protected_regular_file(&child, &meta, false).ok()??;
            if !super::cleanup::matches_digest(&mut file, meta.len(), digest, deadline).ok()? {
                return None;
            }
            locked.push(file);
            verified += 1;
        }
    }
    if verified != install.files.len() {
        return None;
    }
    Some(VerifiedCodex {
        executable: path.join(ENTRYPOINT),
        version: entry.version.clone(),
        receipt_sha256: install.receipt_sha256,
        _locked: locked,
    })
}

#[cfg(windows)]
fn lock_directory(path: &Path) -> Option<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_dir() && real_entry(&meta)).then_some(file)
}

impl Staged {
    pub(super) fn from_cache(
        data: &Path,
        entry: &CatalogEntry,
        cancel: &AtomicBool,
    ) -> Result<Self, Failure> {
        let input = archive::open_verified_cache(data, entry, cancel)?;
        let mut root = data.to_path_buf();
        for part in [".openrust", "provider-runtime-installs", "codex", TARGET] {
            check_cancel(cancel)?;
            root.push(part);
            archive::directory(&root).map_err(install_io)?;
        }
        let destination = root.join(&entry.version);
        require_new_destination(&destination)?;
        let temp = tempfile::Builder::new()
            .prefix(".installing-")
            .tempdir_in(&root)
            .map_err(install_io)?;
        if let Err(error) = extract(input, temp.path(), entry, cancel) {
            temp.close().map_err(install_io)?;
            return Err(error);
        }
        Ok(Self { temp, destination })
    }

    pub(super) fn promote(self, cancel: &AtomicBool) -> Result<(), Failure> {
        let result = (|| {
            check_cancel(cancel)?;
            require_new_destination(&self.destination)?;
            archive::publish_new(self.temp.path(), &self.destination).map_err(install_io)
        })();
        if let Err(error) = result {
            self.temp.close().map_err(install_io)?;
            return Err(error);
        }
        let _ = self.temp.keep();
        Ok(())
    }
}

fn require_new_destination(path: &Path) -> Result<(), Failure> {
    if metadata_if_exists(path).map_err(install_io)?.is_some() {
        return Err(failure("An existing Codex installation was preserved."));
    }
    Ok(())
}

fn extract(
    input: impl Read,
    staging: &Path,
    entry: &CatalogEntry,
    cancel: &AtomicBool,
) -> Result<(), Failure> {
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    let limit = entry
        .installed_bytes
        .saturating_mul(2)
        .min(MAX_EXTRACTED_BYTES);
    let reader = MultiGzDecoder::new(input).take(limit + MAX_TAR_OVERHEAD + 1);
    let mut tar = tar::Archive::new(reader);
    let mut files = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut names = HashMap::new();
    let mut bytes = 0u64;

    for (index, item) in tar.entries().map_err(install_io)?.enumerate() {
        check_deadline(cancel, deadline)?;
        if index >= MAX_ENTRIES {
            return Err(failure("The Codex package contains too many entries."));
        }
        let mut item = item.map_err(install_io)?;
        let kind = item.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(failure("The Codex package contained a non-regular entry."));
        }
        let path_bytes = item.path_bytes();
        let path = safe_path(&path_bytes, kind.is_dir())?;
        if !seen.insert(path.to_owned()) {
            return Err(failure("The Codex package repeated a path."));
        }
        let output = staging.join(path);
        for name in path_prefixes(path) {
            let previous = names
                .entry(name.to_ascii_lowercase())
                .or_insert_with(|| name.to_owned());
            if previous != name {
                return Err(failure(
                    "The Codex package contained differently cased names for the same path.",
                ));
            }
        }
        let length = item.size();
        if kind.is_dir() {
            if length != 0 {
                return Err(failure(
                    "The Codex package used an invalid directory entry.",
                ));
            }
            directories(staging, &output)?;
            continue;
        }
        bytes = bytes
            .checked_add(length)
            .filter(|size| *size <= limit)
            .ok_or_else(|| failure("The extracted Codex package exceeds its size limit."))?;
        if path == PACKAGE_MANIFEST && length > MAX_PACKAGE_MANIFEST_BYTES {
            return Err(failure("The Codex package manifest is too large."));
        }
        let parent = output
            .parent()
            .ok_or_else(|| failure("Invalid staged Codex file path."))?;
        directories(staging, parent)?;
        let path = path.to_owned();
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(output)
            .map_err(install_io)?;
        let mut hash = Sha256::new();
        let mut remaining = length;
        let mut buffer = [0; 64 * 1024];
        while remaining != 0 {
            check_deadline(cancel, deadline)?;
            let count = remaining.min(buffer.len() as u64) as usize;
            item.read_exact(&mut buffer[..count]).map_err(install_io)?;
            file.write_all(&buffer[..count]).map_err(install_io)?;
            hash.update(&buffer[..count]);
            remaining -= count as u64;
        }
        file.sync_all().map_err(install_io)?;
        files.insert(path, format!("{:x}", hash.finalize()));
    }

    let mut padding = tar.into_inner();
    let mut buffer = [0; 8192];
    loop {
        check_deadline(cancel, deadline)?;
        let count = padding.read(&mut buffer).map_err(install_io)?;
        if padding.limit() == 0 || buffer[..count].iter().any(|byte| *byte != 0) {
            return Err(failure(
                "The Codex package has invalid or oversized trailing data.",
            ));
        }
        if count == 0 {
            break;
        }
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(staging.join(PACKAGE_MANIFEST)).map_err(install_io)?)
            .map_err(|_| failure("The Codex package manifest is invalid."))?;
    for (key, expected) in [
        ("layoutVersion", json!(1)),
        ("variant", json!("codex")),
        ("version", json!(entry.version)),
        ("target", json!("x86_64-pc-windows-msvc")),
        ("entrypoint", json!("bin/codex.exe")),
        ("execServer", json!("bin/codex-exec-server.exe")),
        ("pathDir", json!("codex-path")),
        ("resourcesDir", json!("codex-resources")),
    ] {
        if manifest[key] != expected {
            return Err(failure(
                "The Codex package manifest does not match the pinned release.",
            ));
        }
    }
    for file in REQUIRED {
        if !files.contains_key(*file)
            || fs::metadata(staging.join(file)).map_err(install_io)?.len() == 0
        {
            return Err(failure(
                "The Codex package is missing a required executable.",
            ));
        }
    }
    if format!("{:x}", Sha256::digest(LICENSE)) != LICENSE_SHA256 {
        return Err(failure("The bundled Codex license does not match the pin."));
    }
    write_file(&staging.join("LICENSE"), LICENSE)?;
    files.insert("LICENSE".to_owned(), LICENSE_SHA256.to_owned());
    let record = json!({
        "layoutVersion": 1, "runtime": "codex", "version": entry.version, "target": TARGET,
        "archiveSha256": entry.archive_digest.hex, "files": files,
    });
    write_file(
        &staging.join(INSTALL_MANIFEST),
        record.to_string().as_bytes(),
    )?;
    check_deadline(cancel, deadline)
}

fn directories(staging: &Path, destination: &Path) -> Result<(), Failure> {
    let relative = destination
        .strip_prefix(staging)
        .map_err(|_| failure("The Codex package path escaped staging."))?;
    let mut path = staging.to_path_buf();
    for part in relative {
        path.push(part);
        archive::directory(&path).map_err(install_io)?;
    }
    Ok(())
}

fn path_prefixes(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/')
        .map(move |(index, _)| &path[..index])
        .chain(std::iter::once(path))
}

fn safe_path(bytes: &[u8], directory: bool) -> Result<&str, Failure> {
    let invalid = || failure("The Codex package contained an unsafe path.");
    let path = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let path = path.strip_prefix("./").unwrap_or(path);
    let path = if directory {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    let root = path.split('/').next().unwrap_or_default();
    if path.len() > 220 || path.split('/').count() > 16 {
        return Err(invalid());
    }
    if path != PACKAGE_MANIFEST && !["bin", "codex-path", "codex-resources"].contains(&root) {
        return Err(invalid());
    }
    if (path == PACKAGE_MANIFEST && directory)
        || (!directory && path == root && root != PACKAGE_MANIFEST)
        || !path.split('/').all(safe_component)
    {
        return Err(invalid());
    }
    Ok(path)
}

fn safe_component(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with('.')
        || !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    {
        return false;
    }
    let name = part
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(name.len() == 4
            && matches!(&name[..3], "COM" | "LPT")
            && name.as_bytes()[3].is_ascii_digit())
}

fn write_file(path: &Path, data: &[u8]) -> Result<(), Failure> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(install_io)?;
    file.write_all(data).map_err(install_io)?;
    file.sync_all().map_err(install_io)
}

fn check_deadline(cancel: &AtomicBool, deadline: Instant) -> Result<(), Failure> {
    check_cancel(cancel)?;
    if Instant::now() >= deadline {
        return Err(failure("The local Codex installation timed out."));
    }
    Ok(())
}

fn failure(message: &str) -> Failure {
    Failure::Failed(message.into())
}

fn install_io(error: io::Error) -> Failure {
    Failure::Failed(format!(
        "Could not prepare the local Codex installation: {error}"
    ))
}

#[cfg(test)]
pub(super) fn fixture_package(version: &str, extra: Option<(&str, tar::EntryType)>) -> Vec<u8> {
    let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut package = tar::Builder::new(gzip);
    // The pinned release producer uses Python tarfile, which adds PAX timestamp records.
    package
        .append_pax_extensions([("mtime", b"1770000000.125".as_slice())])
        .unwrap();
    let mut add = |path: &str, bytes: &[u8], kind: tar::EntryType| {
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(kind);
        package.append_data(&mut header, path, bytes).unwrap();
    };
    let manifest = json!({
        "layoutVersion": 1, "variant": "codex", "version": version,
        "target": "x86_64-pc-windows-msvc", "entrypoint": "bin/codex.exe",
        "execServer": "bin/codex-exec-server.exe", "pathDir": "codex-path",
        "resourcesDir": "codex-resources",
    });
    add(
        PACKAGE_MANIFEST,
        manifest.to_string().as_bytes(),
        tar::EntryType::Regular,
    );
    for file in REQUIRED {
        add(
            file,
            b"fixture data, not an executable",
            tar::EntryType::Regular,
        );
    }
    if let Some((path, kind)) = extra {
        add(path, b"", kind);
    }
    package.into_inner().unwrap().finish().unwrap()
}

#[cfg(all(test, windows, target_arch = "x86_64"))]
pub(super) fn write_fixture(data: &Path, entry: &CatalogEntry) -> PathBuf {
    let path = installation_path(data, &entry.version);
    fs::create_dir_all(&path).unwrap();
    extract(
        fixture_package(&entry.version, None).as_slice(),
        &path,
        entry,
        &AtomicBool::new(false),
    )
    .unwrap();
    path.join(ENTRYPOINT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn atomic_move_refuses_existing_empty_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let staged = fixture.path().join("staged");
        let existing = fixture.path().join("existing");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("fixture"), b"source").unwrap();
        fs::create_dir(&existing).unwrap();
        assert!(archive::publish_new(&staged, &existing).is_err());
        assert_eq!(fs::read_dir(&existing).unwrap().count(), 0);
        assert_eq!(fs::read(staged.join("fixture")).unwrap(), b"source");
    }

    #[test]
    fn package_paths_require_regular_windows_names_and_pinned_roots() {
        for path in [
            "",
            "bin/../outside",
            "bin/x:stream",
            "bin/NUL.txt",
            "bin/COM1",
            "bin/app.exe.",
            "bin/first~1.exe",
            "bin/a\\b",
            "/bin/abs.exe",
            "extra/file",
            "bin//file",
        ] {
            assert!(safe_path(path.as_bytes(), false).is_err(), "{path}");
        }
        assert_eq!(
            safe_path(b"./bin/codex.exe", false).unwrap(),
            "bin/codex.exe"
        );
        assert_eq!(
            safe_path(b"codex-resources/voice/bin/", true).unwrap(),
            "codex-resources/voice/bin"
        );
    }
}
