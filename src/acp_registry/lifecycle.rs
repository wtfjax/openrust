use super::{Distribution, Entry, Record, package, records, registry_id, save_records, target};
use crate::{custom_agents, ipc::Backend, store::Store};
use rusqlite::TransactionBehavior;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BUSY: &str = "An ACP registry operation is already running for this entry.";
const ACTIVE: &str = "Wait for active ACP work before changing this installation.";
const STORAGE: &str = "The local ACP runtime files could not be accessed.";
const SAVE: &str = "The ACP installation record could not be saved.";
const MODIFIED: &str = "The managed ACP runtime contains changed or unexpected files.";

struct Request<'a> {
    id: &'a str,
    profile: &'a str,
    name: Option<&'a str>,
    distribution: Option<Distribution>,
}

fn parse_id(value: &Value) -> Result<&str, String> {
    value
        .as_str()
        .filter(|id| registry_id(id))
        .ok_or_else(|| "Invalid registry agent ID.".into())
}

fn optional(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !crate::js::is_undefined(value))
}

impl<'a> Request<'a> {
    fn parse(input: &'a Value) -> Result<Self, String> {
        let error = "Invalid registry installation request.";
        let id = parse_id(&input["registryId"])?;
        let profile = input["customAgentId"]
            .as_str()
            .filter(|value| custom_agents::valid_id(value))
            .ok_or(error)?;
        let name = optional(input.get("name"))
            .map(|value| {
                value
                    .as_str()
                    .filter(|name| crate::js::len(name) <= 80)
                    .map(crate::js::trim)
                    .filter(|name| !name.is_empty())
                    .ok_or(error)
            })
            .transpose()?;
        let distribution = optional(input.get("distribution"))
            .map(|value| serde_json::from_value(value.clone()).map_err(|_| error))
            .transpose()?;
        Ok(Self {
            id,
            profile,
            name,
            distribution,
        })
    }
}

#[derive(Default)]
pub(crate) struct Lifecycle {
    operations: Mutex<State>,
    catalog: Mutex<Option<(Instant, Arc<[Entry]>)>>,
}

#[derive(Default)]
struct State {
    active: BTreeMap<String, Arc<AtomicBool>>,
    failed: BTreeMap<String, String>,
}

impl Lifecycle {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.operations
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn catalog(&self) -> Result<Arc<[Entry]>, String> {
        let mut cache = self
            .catalog
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some((updated, entries)) = &*cache
            && updated.elapsed() < Duration::from_secs(60)
        {
            return Ok(entries.clone());
        }
        let entries: Arc<[Entry]> = match package::live(&AtomicBool::new(false)) {
            Ok(rows) if !rows.is_empty() => rows.iter().map(package::LiveEntry::summary).collect(),
            _ => match cache.as_ref() {
                Some((_, entries)) => entries.clone(),
                None => Arc::from(super::catalog()?),
            },
        };
        *cache = Some((Instant::now(), entries.clone()));
        Ok(entries)
    }

    pub(super) fn status(&self) -> Value {
        let state = self.state();
        Value::Array(state.active.keys().map(|id| {
            json!({ "registryId": id, "state": "installing", "message": null })
        }).chain(state.failed.iter().map(|(id, message)| {
            json!({ "registryId": id, "state": "failed", "message": message })
        })).collect())
    }

    pub(super) fn cancel(&self, input: &Value) -> Result<(), String> {
        let id = parse_id(input)?;
        if let Some(cancel) = self.state().active.get(id) {
            cancel.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn install(
        &self,
        store: &Store,
        root: &Path,
        request: &Request<'_>,
        catalog: impl FnOnce(&AtomicBool) -> Result<Vec<package::LiveEntry>, String>,
        download: impl FnOnce(&package::Binary, &mut File, &AtomicBool) -> Result<(), String>,
    ) -> Result<Vec<custom_agents::Profile>, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut state = self.state();
            if state.active.contains_key(request.id) || state.active.len() >= 4 {
                return Err(BUSY.into());
            }
            state.failed.remove(request.id);
            state.active.insert(request.id.into(), cancel.clone());
        }
        let result = self.prepare(store, root, request, &cancel, catalog, download);
        let mut state = self.state();
        state.active.remove(request.id);
        if let Err(error) = &result
            && !cancel.load(Ordering::Acquire)
        {
            if state.failed.len() >= 256 {
                state.failed.pop_first();
            }
            state
                .failed
                .insert(request.id.into(), crate::js::slice(error, 2048));
        }
        result
    }

    fn prepare(
        &self,
        store: &Store,
        root: &Path,
        request: &Request<'_>,
        cancel: &AtomicBool,
        catalog: impl FnOnce(&AtomicBool) -> Result<Vec<package::LiveEntry>, String>,
        download: impl FnOnce(&package::Binary, &mut File, &AtomicBool) -> Result<(), String>,
    ) -> Result<Vec<custom_agents::Profile>, String> {
        if !cfg!(windows)
            || !matches!(std::env::consts::ARCH, "x86_64" | "aarch64")
            || request
                .distribution
                .is_some_and(|mode| mode != Distribution::Binary)
        {
            return Err("Only verified native Windows ACP packages can be installed.".into());
        }
        let initial = {
            let db = store.db();
            let saved = custom_agents::load(&db)?
                .into_iter()
                .find(|profile| profile.id == request.profile);
            if saved.as_ref().is_some_and(|profile| {
                !records(&db, root).is_ok_and(|records| {
                    records.iter().any(|record| {
                        record.registry_id == request.id
                            && record.custom_agent_id == profile.id
                            && record.command == profile.command
                    })
                })
            }) {
                return Err(
                    "This ACP profile belongs to a different installation or was edited.".into(),
                );
            }
            saved
        };
        if initial.is_none() && !custom_agents::new_id_allowed(request.profile) {
            return Err("Enter a valid custom agent ID.".into());
        }
        let catalog = catalog(cancel)?;
        let entry = catalog
            .iter()
            .find(|entry| entry.id == request.id)
            .ok_or("The ACP registry entry was not found.")?;
        let binary = entry.binary(&target())?;
        let generation = uuid::Uuid::new_v4().to_string();
        let versions = versions(root, true)?.ok_or(STORAGE)?;
        let staging = tempfile::Builder::new()
            .prefix(".installing-")
            .tempdir_in(&versions)
            .map_err(|_| STORAGE)?;
        let downloaded = staging.path().join("download");
        let mut file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&downloaded)
            .map_err(|_| STORAGE)?;
        download(binary, &mut file, cancel)?;
        let runtime = staging.path().join("runtime");
        let (command, files) = package::extract(binary, file, &runtime, cancel)?;
        fs::remove_file(downloaded).map_err(|_| STORAGE)?;
        let name = initial
            .as_ref()
            .map(|profile| profile.name.clone())
            .unwrap_or_else(|| {
                let fallback = crate::js::trim(&entry.name);
                crate::js::slice(
                    request.name.unwrap_or(if fallback.is_empty() {
                        &entry.id
                    } else {
                        fallback
                    }),
                    80,
                )
            });
        let preserved = initial
            .as_ref()
            .map(|profile| profile.env_names.as_slice())
            .unwrap_or_default();
        let environment: Vec<_> = preserved
            .iter()
            .map(|name| json!({"name": name, "value": null}))
            .chain(
                binary
                    .env
                    .iter()
                    .filter(|(name, _)| !preserved.iter().any(|old| old.eq_ignore_ascii_case(name)))
                    .map(|(name, value)| json!({"name": name, "value": value})),
            )
            .collect();
        let destination = versions.join(&generation);
        let command = destination.join(command.strip_prefix(staging.path()).map_err(|_| STORAGE)?);
        let command = command.to_str().ok_or(STORAGE)?.to_owned();
        let input = json!({
            "id": request.profile, "name": name, "command": command, "args": binary.args,
            "env": environment, "usagePrompt": initial.as_ref().and_then(|profile| profile.usage_prompt.as_deref()),
        });
        let record = Record {
            registry_id: entry.id.clone(),
            custom_agent_id: request.profile.into(),
            version: entry.version.clone(),
            distribution: Distribution::Binary,
            removed: false,
            generation,
            command,
            files: Some(files),
        };
        // Take the operation lock before the provider lock and database. Cancellation can
        // still win until this point. The profile and its record share one SQL transaction.
        let _state = self.state();
        package::check(cancel)?;
        let activity = store.provider_activity();
        if activity.contains_key("acp") {
            return Err(ACTIVE.into());
        }
        let mut db = store.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| SAVE)?;
        let mut records = records(&tx, root)?;
        let rows = custom_agents::save_registry_profile(&tx, &input, initial.as_ref())?;
        crate::provider_runtimes::publish_runtime_directory(staging.path(), &destination)
            .map_err(|_| STORAGE)?;
        let commit = (|| {
            records.push(record);
            save_records(&tx, &records)?;
            tx.commit().map_err(|_| SAVE)?;
            Ok::<_, String>(())
        })();
        if let Err(error) = commit {
            let _ = fs::remove_dir_all(&destination);
            return Err(error);
        }
        Ok(rows)
    }

    pub(super) fn remove(&self, store: &Store, root: &Path, input: &Value) -> Result<(), String> {
        let id = parse_id(input)?;
        let mut state = self.state();
        if state.active.contains_key(id) {
            return Err(BUSY.into());
        }
        let activity = store.provider_activity();
        if activity.contains_key("acp") {
            return Err(ACTIVE.into());
        }
        let mut db = store.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| SAVE)?;
        let mut saved = records(&tx, root)?;
        if !saved
            .iter()
            .any(|record| record.registry_id == id && !record.removed)
        {
            state.failed.remove(id);
            return Ok(());
        }
        let mut retired = Vec::new();
        let mut generations = BTreeSet::new();
        if let Some(versions) = versions(root, false)? {
            let profiles = custom_agents::load(&tx)?;
            for record in saved
                .iter()
                .filter(|record| record.registry_id == id && !record.removed)
            {
                let Some(manifest) = &record.files else {
                    continue;
                };
                if !generations.insert(&record.generation) {
                    return Err(super::INVALID.into());
                }
                let generation = versions.join(&record.generation);
                if profiles
                    .iter()
                    .filter(|profile| profile.id != record.custom_agent_id)
                    .any(|profile| {
                        Path::new(&profile.command)
                            .canonicalize()
                            .is_ok_and(|path| path.starts_with(&generation))
                    })
                {
                    return Err("Another ACP profile still references this installation.".into());
                }
                verify(&generation, manifest)?;
            }
            for record in saved
                .iter()
                .filter(|record| record.registry_id == id && !record.removed)
            {
                let Some(manifest) = &record.files else {
                    continue;
                };
                if let Some(item) = Retired::new(&versions, &record.generation, manifest)? {
                    retired.push(item);
                }
            }
        }
        for record in saved.iter_mut().filter(|record| record.registry_id == id) {
            record.removed = true;
        }
        save_records(&tx, &saved)?;
        tx.commit().map_err(|_| SAVE)?;
        state.failed.remove(id);
        for item in &mut retired {
            item.restore = false;
        }
        for item in retired {
            item.unlink()?;
        }
        Ok(())
    }
}

pub(super) fn install(b: &Backend, root: &Path, input: &Value) -> Result<Value, String> {
    let request = Request::parse(input)?;
    let profiles =
        b.acp_registry
            .install(&b.store, root, &request, package::live, package::download)?;
    Ok(custom_agents::changed(b, &profiles, request.profile))
}

fn versions(root: &Path, create: bool) -> Result<Option<PathBuf>, String> {
    let data = root.parent().and_then(Path::parent).ok_or(STORAGE)?;
    let meta = data.symlink_metadata().map_err(|_| STORAGE)?;
    if !meta.is_dir() || !crate::provider_runtimes::real_entry(&meta) {
        return Err(STORAGE.into());
    }
    let versions = root.join("versions");
    for directory in [root.parent().ok_or(STORAGE)?, root, versions.as_path()] {
        if create {
            crate::provider_runtimes::create_runtime_directory(directory).map_err(|_| STORAGE)?;
        } else {
            match directory.symlink_metadata() {
                Ok(meta) if meta.is_dir() && crate::provider_runtimes::real_entry(&meta) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                _ => return Err(STORAGE.into()),
            }
        }
    }
    versions
        .canonicalize()
        .map(Some)
        .map_err(|_| STORAGE.into())
}

fn verify(generation: &Path, manifest: &BTreeMap<String, String>) -> Result<bool, String> {
    let meta = match generation.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(STORAGE.into()),
    };
    if !meta.is_dir()
        || !crate::provider_runtimes::real_entry(&meta)
        || generation.canonicalize().ok().as_deref() != Some(generation)
    {
        return Err(MODIFIED.into());
    }
    let payload = generation.join("runtime");
    if fs::read_dir(generation).map_err(|_| STORAGE)?.count() != 1 {
        return Err(MODIFIED.into());
    }
    let mut pending = vec![payload.clone()];
    let mut actual = BTreeSet::new();
    let mut budget = 32_768u32;
    while let Some(dir) = pending.pop() {
        let meta = dir.symlink_metadata().map_err(|_| MODIFIED)?;
        if !meta.is_dir() || !crate::provider_runtimes::real_entry(&meta) {
            return Err(MODIFIED.into());
        }
        for entry in fs::read_dir(dir).map_err(|_| STORAGE)? {
            budget = budget.checked_sub(1).ok_or(MODIFIED)?;
            let path = entry.map_err(|_| STORAGE)?.path();
            let raw = path
                .strip_prefix(&payload)
                .ok()
                .and_then(Path::to_str)
                .ok_or(MODIFIED)?;
            let relative = raw.replace(std::path::MAIN_SEPARATOR, "/");
            let meta = path.symlink_metadata().map_err(|_| MODIFIED)?;
            if meta.is_dir() {
                if !manifest
                    .range(format!("{relative}/")..)
                    .next()
                    .is_some_and(|(name, _)| {
                        name.strip_prefix(&relative)
                            .is_some_and(|tail| tail.starts_with('/'))
                    })
                {
                    return Err(MODIFIED.into());
                }
                pending.push(path);
            } else {
                package::verify_file(&path, manifest.get(&relative).ok_or(MODIFIED)?)?;
                actual.insert(relative);
            }
        }
    }
    if actual.iter().ne(manifest.keys()) {
        return Err(MODIFIED.into());
    }
    Ok(true)
}

struct Retired {
    original: PathBuf,
    retired: PathBuf,
    manifest: BTreeMap<String, String>,
    restore: bool,
}

impl Retired {
    fn new(
        versions: &Path,
        generation: &str,
        manifest: &BTreeMap<String, String>,
    ) -> Result<Option<Self>, String> {
        let original = versions.join(generation);
        if !verify(&original, manifest)? {
            return Ok(None);
        }
        let retired = versions.join(format!(".retired-{}", uuid::Uuid::new_v4()));
        crate::provider_runtimes::publish_runtime_directory(&original, &retired)
            .map_err(|_| STORAGE)?;
        Ok(Some(Self {
            original,
            retired,
            manifest: manifest.clone(),
            restore: true,
        }))
    }

    fn unlink(self) -> Result<(), String> {
        if verify(&self.retired, &self.manifest)? {
            let runtime = self.retired.join("runtime");
            let mut directories = BTreeSet::new();
            for (name, digest) in &self.manifest {
                let file = runtime.join(name);
                let parent = file.parent().ok_or(STORAGE)?;
                if parent.canonicalize().ok().as_deref() != Some(parent) {
                    return Err(MODIFIED.into());
                }
                crate::provider_runtimes::unlink_runtime_file(&file, digest)
                    .map_err(|_| MODIFIED)?;
                directories.extend(
                    parent
                        .ancestors()
                        .take_while(|dir| *dir != self.retired)
                        .map(Path::to_owned),
                );
            }
            for directory in directories.iter().rev() {
                fs::remove_dir(directory).map_err(|_| STORAGE)?;
            }
            fs::remove_dir(&self.retired).map_err(|_| STORAGE)?;
        }
        Ok(())
    }
}

impl Drop for Retired {
    fn drop(&mut self) {
        if self.restore {
            let _ =
                crate::provider_runtimes::publish_runtime_directory(&self.retired, &self.original);
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::Write;

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0; 70];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 64;
        bytes[64..68].copy_from_slice(b"PE\0\0");
        let machine = if cfg!(target_arch = "aarch64") {
            0xaa64_u16
        } else {
            0x8664
        };
        bytes[68..].copy_from_slice(&machine.to_le_bytes());
        bytes
    }

    fn entries(url: &str, digest: String, version: &str) -> Vec<package::LiveEntry> {
        package::LiveEntry::bytes(&serde_json::to_vec(&json!({
            "agents": [{
                "id": "fixture-agent", "name": "Fixture Agent", "version": version,
                "description": "Local fixture", "distribution": {
                    "binary": { (target()): { "archive": url, "cmd": "bin/fixture.exe", "sha256": digest, "args": ["--fixture"] } }
                }
            }]
        })).unwrap()).unwrap()
    }

    fn archive(bytes: &[u8], name: &str) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
        zip.finish().unwrap().into_inner()
    }

    const RELEASE: &str = "https://github.com/example/fixture/releases/download/v1/fixture.zip";

    fn install_fixture(
        lifecycle: &Lifecycle,
        store: &Store,
        root: &Path,
        bytes: &[u8],
        digest: String,
        version: &str,
    ) -> Result<Vec<custom_agents::Profile>, String> {
        let payload = json!({ "registryId": "fixture-agent", "customAgentId": "fixture-profile", "name": "My Fixture" });
        lifecycle.install(
            store,
            root,
            &Request::parse(&payload).unwrap(),
            |_| Ok(entries(RELEASE, digest, version)),
            |_, file, _| file.write_all(bytes).map_err(|e| e.to_string()),
        )
    }

    #[test]
    fn installs_and_updates_profiles_atomically_and_only_removes_managed_files() {
        let fixture_dir = tempfile::tempdir().unwrap();
        let root = fixture_dir.path().join(".openrust/acp-registry");
        let lifecycle = Lifecycle::default();
        let store = Store::memory();
        let bundle = archive(&fixture(), "bin/fixture.exe");
        let digest = format!("{:x}", Sha256::digest(&bundle));
        let rows =
            install_fixture(&lifecycle, &store, &root, &bundle, digest.clone(), "1.0.0").unwrap();
        assert_eq!(rows[0].name, "My Fixture");
        assert!(Path::new(&rows[0].command).is_file());
        let old_command = rows[0].command.clone();
        assert_eq!(
            super::super::list_and_search(&store, &root, None, &[]).unwrap()[0]["version"],
            "1.0.0"
        );
        assert!(
            install_fixture(&lifecycle, &store, &root, &bundle, "a".repeat(64), "2.0.0").is_err()
        );
        assert_eq!(
            custom_agents::load(&store.db()).unwrap()[0].command,
            old_command
        );
        assert_eq!(lifecycle.status()[0]["state"], "failed");
        let rows = install_fixture(&lifecycle, &store, &root, &bundle, digest, "2.0.0").unwrap();
        assert_ne!(rows[0].command, old_command);
        assert_eq!(lifecycle.status(), json!([]));

        let remove = json!("fixture-agent");
        {
            let _active = crate::provider_use::acquire(&store, "acp").unwrap();
            assert_eq!(
                lifecycle.remove(&store, &root, &remove).unwrap_err(),
                ACTIVE
            );
        }
        let extra = Path::new(&rows[0].command).with_file_name("not-managed.txt");
        fs::write(&extra, "keep me").unwrap();
        assert!(lifecycle.remove(&store, &root, &remove).is_err());
        assert_eq!(fs::read_to_string(&extra).unwrap(), "keep me");
        assert!(Path::new(&old_command).is_file());
        fs::remove_file(extra).unwrap();
        lifecycle.remove(&store, &root, &remove).unwrap();
        assert!(!Path::new(&old_command).exists());
        assert!(!Path::new(&rows[0].command).exists());
        assert_eq!(
            super::super::list_and_search(&store, &root, None, &[]).unwrap(),
            json!([])
        );
        assert_eq!(
            custom_agents::load(&store.db()).unwrap()[0].id,
            "fixture-profile"
        );
        assert_eq!(fs::read_dir(root.join("versions")).unwrap().count(), 0);
    }

    #[test]
    fn cancel_during_download_removes_staging_and_does_not_save_a_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".openrust/acp-registry");
        let lifecycle = Lifecycle::default();
        let store = Store::memory();
        let bundle = archive(&fixture(), "bin/fixture.exe");
        let payload = json!({ "registryId": "fixture-agent", "customAgentId": "fixture-profile" });
        let request = Request::parse(&payload).unwrap();
        let result = lifecycle.install(
            &store,
            &root,
            &request,
            |_| {
                Ok(entries(
                    RELEASE,
                    format!("{:x}", Sha256::digest(&bundle)),
                    "1.0.0",
                ))
            },
            |_, file, _| {
                assert_eq!(lifecycle.status()[0]["state"], "installing");
                assert!(
                    lifecycle
                        .remove(&store, &root, &json!("fixture-agent"))
                        .is_err()
                );
                lifecycle.cancel(&json!("fixture-agent")).unwrap();
                file.write_all(&bundle).unwrap();
                Ok(())
            },
        );
        assert_eq!(result.err().as_deref(), Some(package::CANCELLED));
        assert!(custom_agents::load(&store.db()).unwrap().is_empty());
        assert_eq!(lifecycle.status(), json!([]));
        assert_eq!(fs::read_dir(root.join("versions")).unwrap().count(), 0);
    }

    #[test]
    fn refuses_traversal_and_unpinned_binaries_before_profile_activation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".openrust/acp-registry");
        let lifecycle = Lifecycle::default();
        let store = Store::memory();
        let bundle = archive(&fixture(), "../outside.exe");
        let result = install_fixture(
            &lifecycle,
            &store,
            &root,
            &bundle,
            format!("{:x}", Sha256::digest(&bundle)),
            "1.0.0",
        );
        assert!(result.is_err());
        assert!(custom_agents::load(&store.db()).unwrap().is_empty());
        assert_eq!(fs::read_dir(root.join("versions")).unwrap().count(), 0);
        for url in [
            "https://127.0.0.1/fixture.exe",
            "http://github.com/example/fixture/releases/download/v1/fixture.exe",
        ] {
            assert!(
                entries(url, "a".repeat(64), "1.0.0")[0]
                    .binary(&target())
                    .is_err()
            );
        }
        assert!(
            entries(RELEASE, String::new(), "1.0.0")[0]
                .binary(&target())
                .is_err()
        );
    }

    #[test]
    fn removal_migrates_legacy_records_without_deleting_unverified_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".openrust/acp-registry");
        let versions = versions(&root, true).unwrap().unwrap();
        let generation = "00000000-0000-0000-0000-000000000001";
        let folder = versions.join(generation);
        fs::create_dir(&folder).unwrap();
        let command = folder.join("fixture.txt");
        fs::write(&command, "legacy data").unwrap();
        let store = Store::memory();
        custom_agents::save_registry_profile(
            &store.db(),
            &json!({
                "id": "fixture-profile", "name": "Legacy", "command": command, "usagePrompt": null
            }),
            None,
        )
        .unwrap();
        fs::write(root.join("installed.json"), serde_json::to_vec(&json!([{
            "registryId": "fixture-agent", "customAgentId": "fixture-profile",
            "version": "1.0.0", "distribution": "binary", "generation": generation, "command": command
        }])).unwrap()).unwrap();
        assert_eq!(
            super::super::list_and_search(&store, &root, None, &[]).unwrap()[0]["version"],
            "1.0.0"
        );
        Lifecycle::default()
            .remove(&store, &root, &json!("fixture-agent"))
            .unwrap();
        assert_eq!(
            super::super::list_and_search(&store, &root, None, &[]).unwrap(),
            json!([])
        );
        assert_eq!(fs::read_to_string(command).unwrap(), "legacy data");
        assert!(root.join("installed.json").exists());
    }

    #[test]
    fn stages_raw_and_tar_binaries_without_starting_them() {
        let bytes = fixture();
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "bin/fixture.exe", bytes.as_slice())
            .unwrap();
        let bundle = tar.into_inner().unwrap().finish().unwrap();
        for (name, bytes) in [("fixture.exe", bytes), ("fixture.tar.gz", bundle)] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join(".openrust/acp-registry");
            let payload =
                json!({ "registryId": "fixture-agent", "customAgentId": "fixture-profile" });
            let request = Request::parse(&payload).unwrap();
            let url = format!("https://github.com/example/fixture/releases/download/v1/{name}");
            let store = Store::memory();
            let profiles = Lifecycle::default()
                .install(
                    &store,
                    &root,
                    &request,
                    |_| {
                        Ok(entries(
                            &url,
                            format!("{:x}", Sha256::digest(&bytes)),
                            "1.0.0",
                        ))
                    },
                    |_, file, _| file.write_all(&bytes).map_err(|e| e.to_string()),
                )
                .unwrap();
            assert_eq!(&fs::read(&profiles[0].command).unwrap()[..2], b"MZ");
        }
    }
}
