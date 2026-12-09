use super::archive::{self, Failure, TARGET, check_cancel};
use super::{CatalogEntry, hex, metadata_if_exists, real_entry, stable_version};
use flate2::read::MultiGzDecoder;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const PACKAGE_MANIFEST: &str = "codex-package.json";
const INSTALL_MANIFEST: &str = "openrust-install.json";
const LICENSE: &[u8] = include_bytes!("codex-LICENSE");
const LICENSE_SHA256: &str = "d17f227e4df5da1600391338865ce0f3055211760a36688f816941d58232d8dc";
const REQUIRED: &[&str] = &[
    "bin/codex.exe",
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

fn read_installation(data: &Path, entry: &CatalogEntry) -> Option<()> {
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
    if !meta.is_file() || !real_entry(&meta) || meta.len() > MAX_INSTALL_MANIFEST_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(receipt)
        .ok()?
        .take(MAX_INSTALL_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_INSTALL_MANIFEST_BYTES {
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

    for directory in ["bin", "codex-path", "codex-resources"] {
        let meta = fs::symlink_metadata(path.join(directory)).ok()?;
        if !meta.is_dir() || !real_entry(&meta) {
            return None;
        }
    }
    for file in REQUIRED {
        let meta = fs::symlink_metadata(path.join(file)).ok()?;
        if !meta.is_file()
            || !real_entry(&meta)
            || meta.len() == 0
            || !record["files"][*file]
                .as_str()
                .is_some_and(|digest| hex(digest, 64))
        {
            return None;
        }
    }
    Some(())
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
