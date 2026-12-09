//! Local executable choices for the managed provider ids OpenRust can run.
// coverage-partial: app:choose-installed-cli — escolhe CLIs locais e a cópia verificada do Codex no Windows x64.

use crate::provider_runtimes::{self, MANAGED_CODEX_UNAVAILABLE, VerifiedCodex};
use crate::{ipc::Backend, providers::ProviderDef, store::Store};
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, TryLockError},
};
use tauri::Manager;

pub const SUPPORTED: &[&str] = &[
    "codex",
    "claude",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "kimi",
    "devin",
    "copilot",
    "mistral",
];

const INVALID_CHOICE: &str = "Invalid provider CLI choice.";
const BAD_FILE: &str = "Choose a local executable file for this provider.";
const LOST_FILE: &str =
    "The selected CLI is unavailable. Choose its executable again or restore automatic detection.";
const MANAGED: &str = "managed:";
static SELECTION: Mutex<()> = Mutex::new(());

pub(crate) fn hold_selection() -> Result<std::sync::MutexGuard<'static, ()>, String> {
    match SELECTION.try_lock() {
        Ok(selection) => Ok(selection),
        Err(TryLockError::Poisoned(error)) => Ok(error.into_inner()),
        Err(TryLockError::WouldBlock) => Err("A provider CLI selection is already open.".into()),
    }
}

fn parse(value: &Value) -> Result<(&'static ProviderDef, bool), String> {
    let provider = value["provider"].as_str().ok_or(INVALID_CHOICE)?;
    let installed = value["installed"].as_bool().ok_or(INVALID_CHOICE)?;
    if !SUPPORTED.contains(&provider) {
        return Err(
            "Choosing an installed CLI is unavailable for this provider in OpenRust.".into(),
        );
    }
    Ok((crate::providers::def(provider), installed))
}

fn key(provider: &str) -> String {
    format!("provider-cli:{provider}")
}

pub fn saved_path(store: &Store, provider: &str) -> Option<PathBuf> {
    store
        .setting(&key(provider))
        .filter(|value| provider != "codex" || !value.starts_with(MANAGED))
        .map(PathBuf::from)
}

pub(crate) fn has_choice(store: &Store, provider: &str) -> bool {
    Store::setting_in(&store.db(), &key(provider)).map_or(true, |value| value.is_some())
}

pub(crate) fn has_external_codex(store: &Store) -> Result<bool, String> {
    Ok(matches!(
        saved_choice(store, crate::providers::def("codex")).transpose()?,
        Some(SavedChoice::External(_))
    ))
}

enum SavedChoice {
    External(PathBuf),
    Managed(String),
}

fn saved_choice(store: &Store, provider: &ProviderDef) -> Option<Result<SavedChoice, String>> {
    if !SUPPORTED.contains(&provider.id) {
        return None;
    }
    let value = match Store::setting_in(&store.db(), &key(provider.id)) {
        Ok(value) => value?,
        Err(_) => return Some(Err("The installed CLI choice could not be read.".into())),
    };
    if provider.id == "codex"
        && let Some(managed) = value.strip_prefix(MANAGED)
    {
        return Some(Ok(SavedChoice::Managed(managed.to_owned())));
    }
    Some(Ok(SavedChoice::External(value.into())))
}

#[derive(Debug)]
pub(crate) enum Executable {
    External(PathBuf),
    Managed(VerifiedCodex),
}

impl Executable {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::External(path) => path,
            Self::Managed(codex) => &codex.executable,
        }
    }
}

pub(crate) struct DetectedChoice {
    pub(crate) path: PathBuf,
    pub(crate) managed_version: Option<String>,
}

fn managed_parts(value: &str) -> Result<(&str, &str), String> {
    value
        .split_once(':')
        .ok_or_else(|| MANAGED_CODEX_UNAVAILABLE.into())
}

pub(crate) fn is_managed_path(root: &Path, path: &Path) -> bool {
    let managed = root.join(".openrust/provider-runtime-installs");
    let canonical = fs::canonicalize(path).ok();
    path.starts_with(&managed)
        || fs::canonicalize(managed)
            .ok()
            .zip(canonical)
            .is_some_and(|(managed, path)| path.starts_with(managed))
}

pub(crate) fn configured_executable(
    store: &Store,
    provider: &ProviderDef,
) -> Option<Result<Executable, String>> {
    resolve_chosen(store, provider, &crate::paths::root())
}

fn resolve_chosen(
    store: &Store,
    provider: &ProviderDef,
    root: &Path,
) -> Option<Result<Executable, String>> {
    Some(
        saved_choice(store, provider)?.and_then(|choice| match choice {
            SavedChoice::External(path) => external(provider, root, path).map(Executable::External),
            SavedChoice::Managed(value) => managed_parts(&value).and_then(|(version, sha)| {
                provider_runtimes::verify_selected_codex(root, version, sha)
                    .map(Executable::Managed)
                    .ok_or_else(|| MANAGED_CODEX_UNAVAILABLE.into())
            }),
        }),
    )
}

pub(crate) fn discover_choice(
    store: &Store,
    provider: &ProviderDef,
    root: &Path,
) -> Option<Result<DetectedChoice, String>> {
    Some(
        saved_choice(store, provider)?.and_then(|choice| match choice {
            SavedChoice::External(path) => {
                external(provider, root, path).map(|path| DetectedChoice {
                    path,
                    managed_version: None,
                })
            }
            SavedChoice::Managed(value) => managed_parts(&value).and_then(|(version, sha)| {
                let path = provider_runtimes::discover_selected_codex(root, version, sha)
                    .ok_or(MANAGED_CODEX_UNAVAILABLE)?;
                Ok(DetectedChoice {
                    path,
                    managed_version: Some(version.to_owned()),
                })
            }),
        }),
    )
}

fn external(provider: &ProviderDef, root: &Path, path: PathBuf) -> Result<PathBuf, String> {
    if provider.id == "codex" && is_managed_path(root, &path) {
        return Err("Select the OpenRust Codex runtime from provider settings.".into());
    }
    validate(provider, &path).map_err(|_| LOST_FILE.to_owned())?;
    Ok(path)
}

fn validate(provider: &ProviderDef, path: &Path) -> Result<(), String> {
    if !path.is_absolute() || path.to_str().is_none() || !candidate_name(provider, path) {
        return Err(BAD_FILE.into());
    }
    let info = fs::metadata(path).map_err(|_| BAD_FILE.to_owned())?;
    if !info.is_file() || info.len() == 0 {
        return Err(BAD_FILE.into());
    }

    #[cfg(windows)]
    {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        if extension.eq_ignore_ascii_case("exe") {
            if !is_windows_executable(path).unwrap_or(false) {
                return Err(BAD_FILE.into());
            }
        } else if path
            .to_string_lossy()
            .contains(['&', '|', '<', '>', '(', ')', '^', '%', '!', '"'])
        {
            // Batch launch goes through cmd.exe and treats these characters as shell syntax.
            return Err("Choose a CLI executable rather than a batch file at this path.".into());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o111 == 0 {
            return Err(BAD_FILE.into());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn is_windows_executable(path: &Path) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path)?;
    let mut dos_header = [0; 64];
    file.read_exact(&mut dos_header)?;
    if !dos_header.starts_with(b"MZ") {
        return Ok(false);
    }
    let offset = u32::from_le_bytes(dos_header[60..64].try_into().unwrap());
    if offset < 64 {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut signature = [0; 4];
    file.read_exact(&mut signature)?;
    Ok(signature == *b"PE\0\0")
}

#[cfg(windows)]
fn candidate_name(provider: &ProviderDef, path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    ["exe", "cmd", "bat"]
        .iter()
        .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        && provider
            .exes
            .iter()
            .any(|name| stem.eq_ignore_ascii_case(name))
}

#[cfg(not(windows))]
fn candidate_name(provider: &ProviderDef, path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| provider.exes.contains(&name))
}

enum Choice<'a> {
    Selected(&'a Path),
    Managed(&'a VerifiedCodex),
    Automatic,
    Cancelled,
}

fn apply(store: &Store, provider: &ProviderDef, choice: Choice<'_>) -> Result<bool, String> {
    let _activity = store.provider_activity();
    let result = match choice {
        Choice::Cancelled => return Ok(false),
        Choice::Selected(path) => {
            validate(provider, path)?;
            save(store, provider, path.to_str().ok_or(BAD_FILE)?)
        }
        Choice::Managed(codex) => save(
            store,
            provider,
            &format!("{MANAGED}{}:{}", codex.version, codex.receipt_sha256),
        ),
        Choice::Automatic => store
            .db()
            .execute("DELETE FROM settings WHERE key=?1", [key(provider.id)]),
    };
    result
        .map(|changed| changed > 0)
        .map_err(|_| "The installed CLI choice could not be saved.".into())
}

fn save(store: &Store, provider: &ProviderDef, value: &str) -> rusqlite::Result<usize> {
    store.db().execute(
        "INSERT INTO settings(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE settings.value<>excluded.value",
        params![key(provider.id), value],
    )
}

pub fn choose(backend: &Backend, payload: &Value) -> Result<Value, String> {
    let (provider, installed) = parse(payload)?;
    let _selection = hold_selection()?;
    let root = crate::paths::root();
    let picked;
    let managed;
    let choice = if installed {
        picked = pick(backend, provider)?;
        if provider.id == "codex"
            && picked
                .as_deref()
                .is_some_and(|path| is_managed_path(&root, path))
        {
            return Err("Select the OpenRust Codex runtime from provider settings.".into());
        }
        picked
            .as_deref()
            .map_or(Choice::Cancelled, Choice::Selected)
    } else if provider.id == "codex" {
        let previous = saved_choice(&backend.store, provider).transpose()?;
        managed = provider_runtimes::selectable_codex(&root)?;
        if let Some(codex) = &managed {
            if let Some(SavedChoice::Managed(value)) = previous {
                let (version, receipt) = managed_parts(&value)?;
                if version == codex.version && receipt != codex.receipt_sha256 {
                    return Err(MANAGED_CODEX_UNAVAILABLE.into());
                }
            }
            Choice::Managed(codex)
        } else if matches!(previous, Some(SavedChoice::Managed(_))) {
            return Err(MANAGED_CODEX_UNAVAILABLE.into());
        } else {
            Choice::Automatic
        }
    } else {
        Choice::Automatic
    };
    let automatic = matches!(&choice, Choice::Automatic);
    let changed = apply(&backend.store, provider, choice)?;
    if automatic {
        backend.detected.refresh_automatic_cli(provider);
    }
    let status = crate::provider_admin::status(&backend.store, &backend.detected);
    if changed || automatic {
        backend
            .ob
            .event(json!({ "type": "status", "status": status }));
    }
    Ok(status)
}

fn pick(backend: &Backend, provider: &ProviderDef) -> Result<Option<PathBuf>, String> {
    let window = backend
        .app
        .get()
        .and_then(|app| app.get_webview_window("main"))
        .ok_or("The provider CLI picker needs an open OpenRust window.")?;
    let title = if crate::tray::portuguese_in(&backend.store) {
        format!("Selecionar o executável de {}", provider.label)
    } else {
        format!("Choose the {} executable", provider.label)
    };
    let mut dialog = rfd::FileDialog::new().set_title(title).set_parent(&window);
    #[cfg(windows)]
    {
        dialog = dialog.add_filter("CLI", &["exe", "cmd", "bat"]);
    }
    let starting_path = saved_path(&backend.store, provider.id)
        .or_else(|| crate::providers::resolve_exe(provider).ok());
    if let Some(path) = starting_path {
        if let Some(parent) = path.parent().filter(|dir| dir.is_dir()) {
            dialog = dialog.set_directory(parent);
        }
        if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
            dialog = dialog.set_file_name(name);
        }
    }
    Ok(dialog.pick_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Fixture {
        directory: PathBuf,
        cli: PathBuf,
    }

    impl Fixture {
        fn codex() -> Self {
            let directory =
                std::env::temp_dir().join(format!("openrust-cli-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&directory).unwrap();
            let cli = directory.join(if cfg!(windows) { "codex.exe" } else { "codex" });
            // The candidate has a recognizable name and header. The test never launches it.
            let mut header = [0; 68];
            header[..2].copy_from_slice(b"MZ");
            header[60..64].copy_from_slice(&64_u32.to_le_bytes());
            header[64..].copy_from_slice(b"PE\0\0");
            fs::write(&cli, header).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
            }
            Self { directory, cli }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.cli);
            let _ = fs::remove_dir(&self.directory);
        }
    }

    #[test]
    fn choices_require_a_supported_managed_cli_and_a_boolean() {
        for provider in SUPPORTED {
            let (definition, installed) =
                parse(&json!({ "provider": provider, "installed": true })).unwrap();
            assert_eq!(definition.id, *provider);
            assert!(!definition.exes.is_empty());
            assert!(installed);
        }
        for provider in ["hermes", "grok", "pi", "muse", "acp", "openai"] {
            assert!(parse(&json!({ "provider": provider, "installed": true })).is_err());
        }
        assert!(parse(&json!({ "provider": "codex", "installed": "true" })).is_err());
    }

    #[test]
    fn saved_choice_updates_status_and_launch_resolution_without_a_probe() {
        let store = Arc::new(Store::memory());
        let detector = Arc::new(crate::detect::Detector::new(store.clone()));
        let codex = crate::providers::def("codex");
        let fixture = Fixture::codex();
        assert!(detector.snapshot().is_none());
        assert!(apply(&store, codex, Choice::Selected(&fixture.cli)).unwrap());
        assert!(!apply(&store, codex, Choice::Selected(&fixture.cli)).unwrap());
        assert!(!apply(&store, codex, Choice::Cancelled).unwrap());
        assert_eq!(
            crate::providers::resolve_turn_exe(Some(&store), codex).unwrap(),
            fixture.cli
        );
        let status = crate::provider_admin::status(&store, &detector);
        assert_eq!(status["providers"][0]["id"], "codex");
        assert_eq!(status["providers"][0]["state"], "available");
        assert_eq!(status["providers"][0]["version"], Value::Null);
        assert!(detector.snapshot().is_none());

        fs::remove_file(&fixture.cli).unwrap();
        assert_eq!(
            crate::providers::resolve_turn_exe(Some(&store), codex).unwrap_err(),
            LOST_FILE
        );
        assert_eq!(
            crate::provider_admin::status(&store, &detector)["providers"][0]["message"],
            LOST_FILE
        );
        assert!(apply(&store, codex, Choice::Automatic).unwrap());
        assert!(saved_path(&store, codex.id).is_none());
        assert!(detector.effective_snapshot().1.is_empty());
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn managed_choice_verifies_the_turn_files_and_preserves_the_external_option() {
        let store = Store::memory();
        let data = tempfile::tempdir().unwrap();
        let codex = crate::providers::def("codex");
        let external = Fixture::codex();
        let managed_path = provider_runtimes::write_managed_codex_fixture(data.path());
        let version_dir = managed_path.parent().unwrap().parent().unwrap();
        let receipt_path = version_dir.join("openrust-install.json");
        let receipt = fs::read(&receipt_path).unwrap();
        let original = fs::read(&managed_path).unwrap();
        assert!(apply(&store, codex, Choice::Selected(&external.cli)).unwrap());
        assert_eq!(saved_path(&store, "codex"), Some(external.cli.clone()));
        assert!(is_managed_path(data.path(), &managed_path));
        assert!(resolve_chosen(&store, codex, data.path()).unwrap().is_ok());

        let candidate = provider_runtimes::selectable_codex(data.path())
            .unwrap()
            .unwrap();
        let version = candidate.version.clone();
        assert!(apply(&store, codex, Choice::Managed(&candidate)).unwrap());
        assert!(!apply(&store, codex, Choice::Managed(&candidate)).unwrap());
        assert_eq!(saved_path(&store, "codex"), None);
        drop(candidate);

        let chosen = discover_choice(&store, codex, data.path())
            .unwrap()
            .unwrap();
        assert_eq!(chosen.managed_version.as_deref(), Some(version.as_str()));
        let resolved = resolve_chosen(&store, codex, data.path()).unwrap().unwrap();
        assert!(matches!(&resolved, Executable::Managed(_)));
        assert_eq!(resolved.path(), managed_path.canonicalize().unwrap());
        store.provider_activity().insert("codex".into(), 1);
        assert!(apply(&store, codex, Choice::Selected(&external.cli)).unwrap());
        let next_turn = resolve_chosen(&store, codex, data.path()).unwrap().unwrap();
        assert_eq!(next_turn.path(), external.cli);
        assert!(fs::write(&managed_path, &original).is_err());
        assert!(fs::rename(version_dir, version_dir.with_file_name("moved")).is_err());
        let Executable::Managed(verified) = &resolved else {
            unreachable!()
        };
        assert!(apply(&store, codex, Choice::Managed(verified)).unwrap());
        drop(resolved);
        store.provider_activity().remove("codex");

        let tampered = [b'x'].repeat(original.len());
        fs::write(&managed_path, &tampered).unwrap();
        assert_eq!(
            resolve_chosen(&store, codex, data.path())
                .unwrap()
                .unwrap_err(),
            MANAGED_CODEX_UNAVAILABLE
        );
        fs::write(&managed_path, &original).unwrap();
        fs::write(version_dir.join("bin/unexpected.dll"), b"extra fixture").unwrap();
        assert!(resolve_chosen(&store, codex, data.path()).unwrap().is_err());
        fs::remove_file(version_dir.join("bin/unexpected.dll")).unwrap();

        let mut changed = receipt.clone();
        changed.push(b'\n');
        fs::write(&receipt_path, changed).unwrap();
        assert!(
            discover_choice(&store, codex, data.path())
                .unwrap()
                .is_err()
        );
        assert!(resolve_chosen(&store, codex, data.path()).unwrap().is_err());
        fs::write(&receipt_path, receipt).unwrap();
        fs::remove_file(&managed_path).unwrap();
        assert!(
            discover_choice(&store, codex, data.path())
                .unwrap()
                .is_err()
        );
        assert!(resolve_chosen(&store, codex, data.path()).unwrap().is_err());

        assert!(!apply(&store, codex, Choice::Cancelled).unwrap());
        assert!(apply(&store, codex, Choice::Selected(&external.cli)).unwrap());
        let resolved = resolve_chosen(&store, codex, data.path()).unwrap().unwrap();
        assert_eq!(resolved.path(), external.cli);
    }

    #[test]
    fn rejects_directories_other_provider_names_and_unusable_candidates() {
        let fixture = Fixture::codex();
        let codex = crate::providers::def("codex");
        assert!(validate(codex, &fixture.directory).is_err());
        assert!(
            validate(
                codex,
                Path::new(if cfg!(windows) { "codex.exe" } else { "codex" })
            )
            .is_err()
        );
        assert!(validate(crate::providers::def("claude"), &fixture.cli).is_err());
        #[cfg(windows)]
        fs::write(&fixture.cli, b"This file is not an executable").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fixture.cli, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(validate(codex, &fixture.cli).is_err());
    }
}
