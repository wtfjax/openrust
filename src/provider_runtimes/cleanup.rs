//! Cleanup of recognized installations and the verified archive cache.

use super::{
    Catalog, DownloadPolicy, MAX_METADATA_BYTES, Meter, PROVIDERS, TIMEOUT, archive, catalog,
    check_codex_removal, hex, metadata_if_exists, past_retention, pinned_codex, real_entry,
    release_number, runtime_root, target,
};
use crate::ipc::Backend;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

const INSTALL_RECORD: &str = "openbot-install.json";

fn managed_provider(input: &Value) -> Result<&str, String> {
    input
        .as_str()
        .filter(|runtime| PROVIDERS.contains(runtime))
        .ok_or_else(|| "Invalid managed provider.".into())
}

pub fn measure(backend: &Backend, input: &Value) -> Result<Value, String> {
    let runtime = managed_provider(input)?;
    let Some(target) = target() else {
        return Ok(json!({ "bytes": 0, "versions": 0 }));
    };
    let _cleanup = backend
        .provider_runtimes
        .cleanup_access
        .try_lock()
        .map_err(|_| "Provider runtime cleanup is already in progress.")?;
    let pinned = catalog()?;
    let data = crate::paths::root();
    let now = SystemTime::now();
    let (mut bytes, mut count) =
        provider_installations(backend, &data, runtime, target, now, false)?;
    if (runtime, target) == ("codex", archive::TARGET) {
        if let Some(cached) = cached_archive(backend, &data, pinned, now, false)? {
            bytes = bytes
                .checked_add(cached)
                .filter(|bytes| *bytes <= super::MAX_JS_INTEGER)
                .ok_or("Provider runtime size is out of range.")?;
            count += 1;
        }
    }
    Ok(json!({ "bytes": bytes, "versions": count }))
}

pub fn remove(backend: &Backend, input: &Value) -> Result<Value, String> {
    let runtime = managed_provider(input)?;
    let target = target().ok_or("Provider runtimes are not supported on this platform.")?;
    let _cleanup = backend
        .provider_runtimes
        .cleanup_access
        .try_lock()
        .map_err(|_| "Provider runtime cleanup is already in progress.")?;
    let _selection = crate::installed_cli::hold_selection()?;
    let data = crate::paths::root();
    let now = SystemTime::now();
    provider_installations(backend, &data, runtime, target, now, true)?;
    if (runtime, target) == ("codex", archive::TARGET) {
        cached_archive(backend, &data, catalog()?, now, true)?;
    }
    backend.provider_runtimes.status()
}

fn provider_installations(
    backend: &Backend,
    data: &Path,
    runtime: &str,
    target: &str,
    now: SystemTime,
    delete: bool,
) -> Result<(u64, usize), String> {
    let _archive_access;
    if (runtime, target) == ("codex", archive::TARGET) {
        let access = backend.provider_runtimes.archive_access.try_lock();
        if access.is_err() || backend.provider_runtimes.archive_is_downloading() {
            return if delete {
                Err("Wait for the Codex download or cleanup to finish.".into())
            } else {
                Ok((0, 0))
            };
        }
        _archive_access = access;
    }
    let activity = backend.store.provider_activity();
    let active = activity.contains_key(runtime);
    let _activity = delete.then_some(activity);
    if !matches!(
        policy(backend, data, runtime, active),
        DownloadPolicy::Remove
    ) {
        return if delete {
            Err("The provider runtime is in use or has a configured CLI.".into())
        } else {
            Ok((0, 0))
        };
    }
    let protected = protected_cli_paths(backend);
    let mut meter = Meter::new(Instant::now() + TIMEOUT);
    let count = versions(
        data,
        runtime,
        target,
        None,
        &mut meter,
        now,
        delete,
        |path| {
            !protected.iter().any(|cli| cli.starts_with(path))
                && matches!(
                    policy(backend, data, runtime, active),
                    DownloadPolicy::Remove
                )
        },
    )
    .map_err(|error| format!("Could not inspect {runtime} runtimes: {error}"))?;
    Ok((meter.bytes, count))
}

pub fn removable(backend: &Backend) -> Result<Value, String> {
    let Some(target) = target() else {
        return Ok(json!({ "bytes": 0, "providers": [] }));
    };
    let _cleanup = backend
        .provider_runtimes
        .cleanup_access
        .try_lock()
        .map_err(|_| "Provider runtime cleanup is already in progress.")?;
    scan(
        backend,
        &crate::paths::root(),
        catalog()?,
        target,
        SystemTime::now(),
        false,
    )
}

pub fn remove_removable(backend: &Backend) -> Result<Value, String> {
    let Some(target) = target() else {
        return Ok(json!({ "bytes": 0, "providers": [] }));
    };
    let _cleanup = backend
        .provider_runtimes
        .cleanup_access
        .try_lock()
        .map_err(|_| "Provider runtime cleanup is already in progress.")?;
    let _selection = crate::installed_cli::hold_selection()?;
    let pinned = catalog()?;
    let root = crate::paths::root();
    let now = SystemTime::now();
    scan(backend, &root, pinned, target, now, true)?;
    scan(backend, &root, pinned, target, now, false)
}

fn policy(backend: &Backend, data: &Path, runtime: &str, active: bool) -> DownloadPolicy {
    if active
        || backend.ob.rt.has_provider_turn(runtime)
        || backend.detected.is_checking()
        || crate::installed_cli::has_choice(&backend.store, runtime)
    {
        return DownloadPolicy::KeepAll;
    }
    if runtime == "bun" {
        return DownloadPolicy::KeepCurrent;
    }
    let off = crate::provider_use::off_providers(&backend.store);
    if runtime == "pi"
        && ["inception", "deepseek", "openrouter"]
            .iter()
            .any(|id| !off.contains(*id))
    {
        return DownloadPolicy::KeepCurrent;
    }
    let detected = backend.detected.snapshot().unwrap_or_default();
    if let Some(cli) = detected
        .iter()
        .find(|item| item.id == runtime && item.available)
    {
        let managed_root = data.join(".openrust/provider-runtimes");
        let Some(path) = cli
            .path
            .as_deref()
            .and_then(|path| fs::canonicalize(path).ok())
        else {
            return DownloadPolicy::KeepAll;
        };
        if fs::canonicalize(managed_root).is_ok_and(|root| path.starts_with(root)) {
            return DownloadPolicy::KeepAll;
        }
        if cli.version.is_some() {
            return DownloadPolicy::Remove;
        }
        return DownloadPolicy::KeepCurrent;
    }
    if off.contains(runtime) {
        DownloadPolicy::Remove
    } else {
        DownloadPolicy::KeepCurrent
    }
}

fn protected_cli_paths(backend: &Backend) -> Vec<PathBuf> {
    let detected = backend.detected.snapshot().unwrap_or_default();
    detected
        .iter()
        .filter(|cli| cli.available)
        .filter_map(|cli| cli.path.as_deref())
        .filter_map(|path| fs::canonicalize(path).ok())
        .chain(
            crate::installed_cli::SUPPORTED
                .iter()
                .filter_map(|provider| {
                    crate::installed_cli::saved_path(&backend.store, provider)
                        .and_then(|path| fs::canonicalize(path).ok())
                }),
        )
        .collect()
}

pub(super) fn cached_version_in_use(
    backend: &Backend,
    data: &Path,
    version: &str,
) -> io::Result<bool> {
    let Some(root) = runtime_root(data, "codex", archive::TARGET)? else {
        return Ok(false);
    };
    let version = fs::canonicalize(root)?.join(version);
    Ok(protected_cli_paths(backend)
        .iter()
        .any(|path| path.starts_with(&version)))
}

fn scan(
    backend: &Backend,
    data: &Path,
    pinned: &Catalog,
    target: &str,
    now: SystemTime,
    delete: bool,
) -> Result<Value, String> {
    let Some(entries) = pinned.entries.get(target) else {
        return Ok(json!({ "bytes": 0, "providers": [] }));
    };
    let mut meter = Meter::new(Instant::now() + TIMEOUT);
    let mut providers = BTreeSet::new();
    let mut failed = Vec::new();
    let protected = protected_cli_paths(backend);
    let cached = if target == archive::TARGET {
        cached_archive(backend, data, pinned, now, false)?
    } else {
        None
    };

    for runtime in PROVIDERS.iter().copied().chain(["bun"]) {
        let Some(entry) = entries.get(runtime) else {
            continue;
        };
        let _archive_access;
        if (runtime, target) == ("codex", archive::TARGET) {
            let Ok(access) = backend.provider_runtimes.archive_access.try_lock() else {
                continue;
            };
            if backend.provider_runtimes.archive_is_downloading() {
                continue;
            }
            _archive_access = access;
        }
        // This guard excludes provider starts and switches while the filesystem is changed.
        let activity = backend.store.provider_activity();
        let active = activity.contains_key(runtime);
        let _activity = delete.then_some(activity);
        let keep = match policy(backend, data, runtime, active) {
            DownloadPolicy::KeepAll => continue,
            DownloadPolicy::KeepCurrent => Some(entry.version.as_str()),
            DownloadPolicy::Remove => None,
        };
        let result = versions(
            data,
            runtime,
            target,
            keep,
            &mut meter,
            now,
            delete,
            |path| {
                if protected.iter().any(|cli| cli.starts_with(path)) {
                    return false;
                }
                match policy(backend, data, runtime, active) {
                    DownloadPolicy::KeepAll => false,
                    DownloadPolicy::KeepCurrent => keep.is_some(),
                    DownloadPolicy::Remove => true,
                }
            },
        );
        match result {
            Ok(count) if count > 0 && keep.is_none() => {
                providers.insert(runtime);
            }
            Ok(_) => {}
            Err(error) => failed.push(format!("{runtime}: {error}")),
        }
    }

    if let Some(bytes) = cached {
        if delete {
            if let Err(error) = cached_archive(backend, data, pinned, now, true) {
                failed.push(format!("codex: {error}"));
            }
        } else {
            meter.add_bytes(bytes).map_err(|error| error.to_string())?;
            providers.insert("codex");
        }
    }
    if !failed.is_empty() {
        return Err(format!(
            "Could not {} provider runtimes: {}",
            if delete { "remove" } else { "measure" },
            failed.join(", ")
        ));
    }
    let providers: Vec<_> = PROVIDERS
        .iter()
        .filter(|id| providers.contains(**id))
        .collect();
    Ok(json!({ "bytes": meter.bytes, "providers": providers }))
}

pub(super) fn cached_archive(
    backend: &Backend,
    data: &Path,
    pinned: &Catalog,
    now: SystemTime,
    delete: bool,
) -> Result<Option<u64>, String> {
    let entry = pinned_codex(pinned)?;
    archive::pinned_url(entry)?;
    let eligible = || {
        let active = backend.store.provider_activity();
        check_codex_removal(backend, data, entry, active.contains_key("codex")).is_ok()
    };
    if !eligible() || backend.provider_runtimes.archive_is_downloading() {
        return Ok(None);
    }
    if delete {
        backend.provider_runtimes.remove_at(
            data,
            pinned,
            entry,
            now,
            |archive| {
                let active = backend.store.provider_activity();
                check_codex_removal(backend, data, entry, active.contains_key("codex"))?;
                archive.delete()
            },
            |snapshot| backend.ob.emit_channel("provider-runtimes:event", snapshot),
        )?;
        return Ok(None);
    }
    let bytes = backend
        .provider_runtimes
        .codex_reclaimable_bytes(data, entry, now, eligible)?;
    Ok((bytes > 0).then_some(bytes))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallRecord {
    layout_version: u32,
    runtime: String,
    version: String,
    target: String,
    files: BTreeMap<String, String>,
}

#[derive(Debug, PartialEq, Eq)]
struct InstalledFiles {
    files: BTreeMap<PathBuf, String>,
    directories: BTreeSet<PathBuf>,
    bytes: u64,
}

fn versions(
    data: &Path,
    runtime: &str,
    target: &str,
    keep: Option<&str>,
    meter: &mut Meter,
    now: SystemTime,
    delete: bool,
    eligible: impl Fn(&Path) -> bool,
) -> io::Result<usize> {
    let Some(root) = runtime_root(data, runtime, target)? else {
        return Ok(0);
    };
    let anchor = fs::canonicalize(data)?
        .join(".openrust")
        .join("provider-runtimes")
        .join(runtime)
        .join(target);
    if fs::canonicalize(&root)? != anchor {
        return Err(io::Error::other(
            "runtime path is outside the managed directory",
        ));
    }
    let mut count = 0;
    for path in meter.expired_versions(&root, now, keep)? {
        let Some(version) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if release_number(version).is_none() || !crate::paths::portable_relative(version) {
            continue;
        }
        let candidate = anchor.join(version);
        if !eligible(&candidate) {
            continue;
        }
        let Some(files) = inspect_install(&path, runtime, target, version, meter)? else {
            continue;
        };
        if delete {
            if !eligible(&candidate) || !still_expired(&path, now)? {
                continue;
            }
            if keep.is_some() && !meter.expired_versions(&root, now, keep)?.contains(&path) {
                continue;
            }
            if fs::canonicalize(&root)? != anchor
                || fs::canonicalize(&path)? != anchor.join(version)
            {
                return Err(io::Error::other("runtime path changed during cleanup"));
            }
            detach(&anchor, &path, meter, |staged, meter| {
                if still_expired(staged, now)?
                    && inspect_install(staged, runtime, target, version, meter)?.as_ref()
                        == Some(&files)
                    && still_expired(staged, now)?
                    && eligible(&candidate)
                {
                    Ok(files)
                } else {
                    Err(io::Error::other("runtime changed during cleanup"))
                }
            })?;
        } else {
            meter.add_bytes(files.bytes)?;
        }
        count += 1;
    }
    Ok(count)
}

fn still_expired(path: &Path, now: SystemTime) -> io::Result<bool> {
    Ok(metadata_if_exists(path)?
        .is_some_and(|meta| meta.is_dir() && real_entry(&meta) && past_retention(&meta, now)))
}

fn inspect_install(
    path: &Path,
    runtime: &str,
    target: &str,
    version: &str,
    meter: &mut Meter,
) -> io::Result<Option<InstalledFiles>> {
    // Transfer archives are owned by the pinned archive verifier, even in a version directory
    // with an install record. Removing a verified cache must leave its neighbors intact.
    if (runtime, target) == ("codex", archive::TARGET)
        && metadata_if_exists(&path.join(archive::NAME))?.is_some()
    {
        return Ok(None);
    }
    let manifest = path.join(INSTALL_RECORD);
    let Some(info) = metadata_if_exists(&manifest)? else {
        return Ok(None);
    };
    if !info.is_file() || !real_entry(&info) || info.len() > MAX_METADATA_BYTES {
        return Ok(None);
    }
    let mut manifest_bytes = Vec::new();
    let Some(file) = protected_regular_file(&manifest, &info, false)? else {
        return Ok(None);
    };
    file.take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut manifest_bytes)?;
    if manifest_bytes.len() as u64 != info.len() {
        return Ok(None);
    }
    let Ok(record) = serde_json::from_slice::<InstallRecord>(&manifest_bytes) else {
        return Ok(None);
    };
    if record.layout_version != 1
        || record.runtime != runtime
        || record.target != target
        || record.version != version
        || record.files.is_empty()
    {
        return Ok(None);
    }
    let mut found = InstalledFiles {
        files: BTreeMap::from([(
            PathBuf::from(INSTALL_RECORD),
            format!("{:x}", Sha256::digest(manifest_bytes)),
        )]),
        directories: BTreeSet::new(),
        bytes: info.len(),
    };
    let mut pending = vec![path.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for child in fs::read_dir(directory)? {
            let child = child?.path();
            meter.visit()?;
            let meta = fs::symlink_metadata(&child)?;
            if !real_entry(&meta) {
                return Ok(None);
            }
            let relative = child
                .strip_prefix(path)
                .expect("child of the runtime directory");
            if meta.is_dir() {
                found.directories.insert(relative.to_path_buf());
                pending.push(child);
                continue;
            }
            let Some(relative_name) = relative.to_str().filter(|_| meta.is_file()) else {
                return Ok(None);
            };
            let name = relative_name.replace(std::path::MAIN_SEPARATOR, "/");
            if name == INSTALL_RECORD {
                continue;
            }
            let Some(digest) = record.files.get(&name).filter(|value| hex(value, 64)) else {
                return Ok(None);
            };
            let Some(mut file) = protected_regular_file(&child, &meta, false)? else {
                return Ok(None);
            };
            if !matches_digest(&mut file, meta.len(), digest, meter.deadline)? {
                return Ok(None);
            }
            found.bytes = found
                .bytes
                .checked_add(meta.len())
                .ok_or_else(|| io::Error::other("runtime size overflowed"))?;
            found.files.insert(relative.to_path_buf(), digest.clone());
        }
    }
    Ok((found.files.len() == record.files.len() + 1).then_some(found))
}

pub(super) fn protected_regular_file(
    path: &Path,
    expected: &Metadata,
    delete: bool,
) -> io::Result<Option<File>> {
    if !expected.is_file() || !real_entry(expected) {
        return Ok(None);
    }
    let file = archive::open_protected(path, delete)?;
    let actual = file.metadata()?;
    if !actual.is_file()
        || !real_entry(&actual)
        || actual.len() != expected.len()
        || actual.modified()? != expected.modified()?
        || archive::has_other_links(&file)?
        || (cfg!(windows) && actual.permissions().readonly())
    {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if actual.ino() != expected.ino() || actual.dev() != expected.dev() {
            return Ok(None);
        }
    }
    Ok(Some(file))
}

pub(super) fn matches_digest(
    file: &mut File,
    size: u64,
    digest: &str,
    deadline: Instant,
) -> io::Result<bool> {
    let mut hash = Sha256::new();
    let mut remaining = size;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "runtime verification timed out",
            ));
        }
        let length = file.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        let Some(left) = remaining.checked_sub(length as u64) else {
            return Ok(false);
        };
        remaining = left;
        hash.update(&buffer[..length]);
    }
    Ok(remaining == 0 && format!("{:x}", hash.finalize()).eq_ignore_ascii_case(digest))
}

impl InstalledFiles {
    fn unlink(&self, root: &Path, deadline: Instant) -> io::Result<()> {
        let manifest = Path::new(INSTALL_RECORD);
        let unlink = |relative: &Path, digest: &str| {
            let path = root.join(relative);
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::other("runtime entry has no parent"))?;
            if fs::canonicalize(parent)? != parent {
                return Err(io::Error::other("runtime directory changed during cleanup"));
            }
            let meta = fs::symlink_metadata(&path)?;
            let Some(mut file) = protected_regular_file(&path, &meta, true)? else {
                return Err(io::Error::other("runtime file changed during cleanup"));
            };
            if !matches_digest(&mut file, meta.len(), digest, deadline)? {
                return Err(io::Error::other("runtime file changed during cleanup"));
            }
            archive::unlink_protected(file, &path)
        };
        for (relative, digest) in &self.files {
            if relative != manifest {
                unlink(relative, digest)?;
            }
        }
        for relative in self.directories.iter().rev() {
            let path = root.join(relative);
            if fs::canonicalize(&path)? != path {
                return Err(io::Error::other("runtime directory changed during cleanup"));
            }
            fs::remove_dir(path)?;
        }
        unlink(manifest, &self.files[manifest])?;
        fs::remove_dir(root)
    }
}

fn detach(
    anchor: &Path,
    path: &Path,
    meter: &mut Meter,
    verify: impl FnOnce(&Path, &mut Meter) -> io::Result<InstalledFiles>,
) -> io::Result<()> {
    let root = path
        .parent()
        .ok_or_else(|| io::Error::other("runtime has no parent"))?;
    if fs::canonicalize(root)? != anchor {
        return Err(io::Error::other("runtime path changed during cleanup"));
    }
    let temp = tempfile::Builder::new()
        .prefix(".removing-")
        .tempdir_in(anchor)?
        .keep();
    let staged = temp.join("version");
    if let Err(error) = fs::rename(path, &staged) {
        let _ = fs::remove_dir(temp);
        return Err(error);
    }
    let confined = || -> io::Result<bool> {
        Ok(fs::canonicalize(&temp)?.parent() == Some(anchor)
            && fs::canonicalize(&staged)? == staged
            && fs::symlink_metadata(&staged).is_ok_and(|meta| meta.is_dir() && real_entry(&meta)))
    };
    if !confined()? {
        return Err(io::Error::other("runtime staging path changed"));
    }
    let files = match verify(&staged, meter) {
        Ok(files) => files,
        Err(error) => {
            if matches!(metadata_if_exists(path), Ok(None))
                && fs::canonicalize(root).ok().as_deref() == Some(anchor)
                && confined().unwrap_or(false)
                && fs::rename(&staged, path).is_ok()
            {
                let _ = fs::remove_dir(temp);
            }
            return Err(error);
        }
    };
    if !confined()? {
        return Err(io::Error::other("runtime staging path changed"));
    }
    // Unlink verified members only. If another file appears here, leave it in quarantine.
    files.unlink(&staged, meter.deadline)?;
    fs::remove_dir(temp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_runtimes::RETENTION;
    use std::cell::Cell;
    use std::path::PathBuf;

    const RUNTIME: &str = "claude";
    const TARGET: &str = "win32-x64";
    const BIN: &str = "agent-fixture.txt";

    fn fixture(data: &Path, version: &str, recorded_contents: &[u8]) -> PathBuf {
        fixture_for(data, RUNTIME, version, recorded_contents)
    }

    fn fixture_for(data: &Path, runtime: &str, version: &str, recorded_contents: &[u8]) -> PathBuf {
        let path = data
            .join(".openrust/provider-runtimes")
            .join(runtime)
            .join(TARGET)
            .join(version);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(BIN), b"synthetic executable contents").unwrap();
        fs::write(
            path.join(INSTALL_RECORD),
            json!({
                "layoutVersion": 1, "runtime": runtime, "version": version, "target": TARGET,
                "files": { (BIN): format!("{:x}", Sha256::digest(recorded_contents)) }
            })
            .to_string(),
        )
        .unwrap();
        path
    }

    #[test]
    fn removes_only_expired_verified_releases_and_is_idempotent() {
        let scratch = tempfile::tempdir().unwrap();
        let data = scratch.path();
        let expired = fixture(data, "1.0.0", b"synthetic executable contents");
        let pinned = fixture(data, "2.0.0", b"synthetic executable contents");
        let newest = fixture(data, "3.0.0", b"synthetic executable contents");
        let mixed = fixture(data, "0.8.0", b"synthetic executable contents");
        fs::write(mixed.join("untagged-data.txt"), b"keep").unwrap();
        let unowned = expired.with_file_name("0.9.0");
        fs::create_dir(&unowned).unwrap();
        fs::write(unowned.join(BIN), b"keep").unwrap();
        let staging = expired.with_file_name(".staging-task");
        fs::create_dir(&staging).unwrap();
        let outside = data.join("Shared/Transfers/fixture/outside.txt");
        fs::create_dir_all(outside.parent().unwrap()).unwrap();
        fs::write(&outside, b"keep").unwrap();
        let measure = |now, delete| {
            let mut meter = Meter::new(Instant::now() + TIMEOUT);
            let count = versions(
                data,
                RUNTIME,
                TARGET,
                Some("2.0.0"),
                &mut meter,
                now,
                delete,
                |_| true,
            )
            .unwrap();
            (count, meter.bytes)
        };
        let fresh = fs::metadata(&expired).unwrap().modified().unwrap();
        let stale = fresh + RETENTION * 2;
        assert_eq!(measure(fresh, true), (0, 0));
        assert_eq!(
            measure(stale, false),
            (
                1,
                fs::metadata(expired.join(INSTALL_RECORD)).unwrap().len()
                    + fs::metadata(expired.join(BIN)).unwrap().len()
            )
        );
        assert_eq!(measure(stale, true), (1, 0));
        assert_eq!(measure(stale, true), (0, 0));
        assert!(!expired.exists());
        assert!(pinned.join(BIN).is_file() && newest.join(BIN).is_file() && staging.is_dir());
        for path in [mixed.join("untagged-data.txt"), unowned.join(BIN), outside] {
            assert_eq!(fs::read(path).unwrap(), b"keep");
        }
    }

    #[test]
    fn restores_versions_when_usage_changes_or_verification_fails() {
        let scratch = tempfile::tempdir().unwrap();
        let data = scratch.path();
        let expired = fixture(data, "1.0.0", b"synthetic executable contents");
        let bad = fixture(data, "2.0.0", b"unexpected contents");
        let stale = SystemTime::now() + RETENTION * 2;
        let calls = Cell::new(0);
        let mut meter = Meter::new(Instant::now() + TIMEOUT);
        let result = versions(
            data,
            RUNTIME,
            TARGET,
            Some("2.0.0"),
            &mut meter,
            stale,
            true,
            |_| {
                calls.set(calls.get() + 1);
                calls.get() < 3
            },
        );
        assert!(result.is_err());
        assert_eq!(calls.get(), 3);
        assert!(expired.join(BIN).is_file());
        let mut meter = Meter::new(Instant::now() + TIMEOUT);
        let result = versions(
            data,
            RUNTIME,
            TARGET,
            Some("1.0.0"),
            &mut meter,
            stale,
            true,
            |_| true,
        );
        assert_eq!(result.unwrap(), 0);
        let mut meter = Meter::new(Instant::now() + TIMEOUT);
        assert_eq!(
            versions(
                data,
                RUNTIME,
                TARGET,
                None,
                &mut meter,
                stale,
                false,
                |_| true
            )
            .unwrap(),
            1
        );
        let mut meter = Meter::new(Instant::now() + TIMEOUT);
        assert_eq!(
            versions(data, RUNTIME, TARGET, None, &mut meter, stale, true, |_| {
                true
            })
            .unwrap(),
            1
        );
        assert!(!expired.exists());
        assert_eq!(
            fs::read(bad.join(BIN)).unwrap(),
            b"synthetic executable contents"
        );
    }

    #[test]
    fn transfer_archives_are_separate_from_installations_even_with_a_manifest() {
        let scratch = tempfile::tempdir().unwrap();
        let data = scratch.path();
        let mut entry = pinned_codex(catalog().unwrap()).unwrap().clone();
        let archive_bytes = b"synthetic transfer archive";
        entry.download_bytes = archive_bytes.len() as u64;
        entry.archive_digest.hex = format!("{:x}", Sha256::digest(archive_bytes));
        let version = fixture_for(
            data,
            "codex",
            &entry.version,
            b"synthetic executable contents",
        );
        fs::write(version.join(archive::NAME), archive_bytes).unwrap();
        let marker = version.join(INSTALL_RECORD);
        let mut record: Value = serde_json::from_reader(File::open(&marker).unwrap()).unwrap();
        record["files"][archive::NAME] = json!(entry.archive_digest.hex);
        fs::write(&marker, record.to_string()).unwrap();
        let staging = version.with_file_name(".staging-fixture");
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join(archive::NAME), b"incomplete transfer").unwrap();
        let stale = fs::metadata(&version).unwrap().modified().unwrap() + RETENTION * 2;
        for delete in [false, true] {
            let mut meter = Meter::new(Instant::now() + TIMEOUT);
            assert_eq!(
                versions(
                    data,
                    "codex",
                    TARGET,
                    None,
                    &mut meter,
                    stale,
                    delete,
                    |_| true
                )
                .unwrap(),
                0
            );
            assert_eq!(meter.bytes, 0);
        }
        assert!(
            archive::Removable::inspect(data, &entry, stale, false)
                .unwrap()
                .is_some()
        );
        archive::Removable::inspect(data, &entry, stale, true)
            .unwrap()
            .unwrap()
            .delete()
            .unwrap();
        assert!(!version.join(archive::NAME).exists());
        let mut meter = Meter::new(Instant::now() + TIMEOUT);
        assert_eq!(
            versions(data, "codex", TARGET, None, &mut meter, stale, true, |_| {
                true
            })
            .unwrap(),
            0
        );
        assert!(marker.is_file() && version.join(BIN).is_file());
        assert_eq!(
            fs::read(staging.join(archive::NAME)).unwrap(),
            b"incomplete transfer"
        );
    }

    #[test]
    fn protects_in_use_versions_and_files_linked_to_user_storage() {
        let scratch = tempfile::tempdir().unwrap();
        let data = scratch.path();
        let active = fixture(data, "1.0.0", b"synthetic executable contents");
        let linked = fixture(data, "2.0.0", b"synthetic executable contents");
        let outside = data.join("unmanaged-copy");
        fs::hard_link(linked.join(BIN), &outside).unwrap();
        let chosen_cli = fs::canonicalize(active.join(BIN)).unwrap();
        let stale = fs::metadata(&active).unwrap().modified().unwrap() + RETENTION * 2;
        for delete in [false, true] {
            let mut meter = Meter::new(Instant::now() + TIMEOUT);
            assert_eq!(
                versions(
                    data,
                    RUNTIME,
                    TARGET,
                    None,
                    &mut meter,
                    stale,
                    delete,
                    |candidate| !chosen_cli.starts_with(candidate)
                )
                .unwrap(),
                0
            );
            assert_eq!(meter.bytes, 0);
        }
        assert!(active.join(BIN).is_file() && linked.join(BIN).is_file());
        assert_eq!(fs::read(outside).unwrap(), b"synthetic executable contents");
    }

    #[test]
    fn a_file_added_after_verification_is_never_unlinked() {
        let scratch = tempfile::tempdir().unwrap();
        let version = fixture(scratch.path(), "1.0.0", b"synthetic executable contents");
        let anchor = fs::canonicalize(version.parent().unwrap()).unwrap();
        let late_path = std::cell::RefCell::new(None);
        let mut meter = Meter::new(Instant::now() + TIMEOUT);
        let result = detach(&anchor, &version, &mut meter, |staged, meter| {
            let verified = inspect_install(staged, RUNTIME, TARGET, "1.0.0", meter)?.unwrap();
            let late = staged.join("keep.txt");
            fs::write(&late, b"untracked fixture")?;
            late_path.replace(Some(late));
            Ok(verified)
        });
        assert!(result.is_err());
        assert_eq!(
            fs::read(late_path.into_inner().unwrap()).unwrap(),
            b"untracked fixture"
        );
    }
}
