//! Provider runtime catalog, local storage measurement and isolated Codex installation.

mod archive;
mod cleanup;
mod install;

pub use cleanup::{measure, removable, remove, remove_removable};
pub(crate) use install::VerifiedCodex;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use url::Url;

const PROVIDERS: &[&str] = &[
    "codex",
    "claude",
    "grok",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "kimi",
    "devin",
    "copilot",
    "mistral",
    "pi",
    "muse",
];
const PINNED: &str = include_str!("../ui/provider-runtime-catalog.json");
const CODEX_RELEASE: &str = "https://api.github.com/repos/openai/codex/releases/latest";
const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;
const MAX_JS_INTEGER: u64 = 9_007_199_254_740_991;
const TIMEOUT: Duration = Duration::from_secs(30);
const RETENTION: Duration = Duration::from_secs(2 * 24 * 60 * 60);
const MAX_ENTRIES: usize = 100_000;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CatalogEntry {
    version: String,
    url: String,
    archive_digest: ArchiveDigest,
    download_bytes: u64,
    installed_bytes: u64,
}

#[derive(Clone, Deserialize, Serialize)]
struct ArchiveDigest {
    algorithm: String,
    hex: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    upstream_commit: String,
    lock_sha256: String,
    entries: BTreeMap<String, BTreeMap<String, CatalogEntry>>,
}

fn catalog() -> Result<&'static Catalog, String> {
    static CATALOG: OnceLock<Result<Catalog, &'static str>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let invalid = "The pinned OpenRust provider runtime catalog is invalid.";
            let pinned: Catalog = serde_json::from_str(PINNED).map_err(|_| invalid)?;
            if !hex(&pinned.upstream_commit, 40)
                || !hex(&pinned.lock_sha256, 64)
                || !pinned
                    .entries
                    .values()
                    .flatten()
                    .all(|(_, entry)| entry.valid())
            {
                return Err(invalid);
            }
            Ok(pinned)
        })
        .as_ref()
        .map_err(|e| (*e).to_owned())
}

impl CatalogEntry {
    fn valid(&self) -> bool {
        let hash_len = match self.archive_digest.algorithm.as_str() {
            "sha256" => 64,
            "sha512" => 128,
            _ => return false,
        };
        !self.version.is_empty()
            && (1..=MAX_JS_INTEGER).contains(&self.download_bytes)
            && (1..=MAX_JS_INTEGER).contains(&self.installed_bytes)
            && hex(&self.archive_digest.hex, hash_len)
            && Url::parse(&self.url).is_ok_and(|url| {
                url.scheme() == "https"
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none()
            })
    }
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("darwin-arm64"),
        ("macos", "x86_64") => Some("darwin-x64"),
        ("linux", "x86_64") => Some("linux-x64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        ("windows", "x86_64") => Some("win32-x64"),
        _ => None,
    }
}

#[derive(Default)]
pub struct Runtimes {
    state: Mutex<State>,
    refresh: Mutex<()>,
    archive_access: Mutex<()>,
    cleanup_access: Mutex<()>,
    finished: Condvar,
}

#[derive(Default)]
struct State {
    revision: u64,
    codex: Option<CatalogEntry>,
    transfer: Option<Transfer>,
    cached_archive: Option<CatalogEntry>,
    installed_version: Option<String>,
    archive_error: Option<String>,
}

struct Transfer {
    cancel: Arc<AtomicBool>,
    completion: Arc<OnceLock<Result<(), String>>>,
    percent: u64,
    finishing: bool,
}

#[derive(Debug)]
struct ArchiveDownload {
    snapshot: Value,
    completion: Option<Arc<OnceLock<Result<(), String>>>>,
}

impl Runtimes {
    pub(crate) fn restore(root: &Path) -> Self {
        if target() == Some(archive::TARGET)
            && let Ok(entry) = catalog().and_then(pinned_codex)
        {
            return Self::with_pinned_install(root, entry);
        }
        Self::default()
    }

    fn with_pinned_install(root: &Path, entry: &CatalogEntry) -> Self {
        Self {
            state: Mutex::new(State {
                installed_version: install::is_installed(root, entry)
                    .then(|| entry.version.clone()),
                ..State::default()
            }),
            ..Self::default()
        }
    }

    pub fn status(&self) -> Result<Value, String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(snapshot(catalog()?, target(), &state))
    }

    pub fn check(&self, emit: impl Fn(Value)) -> Result<Value, String> {
        let Some(target) = target() else {
            return self.status();
        };
        self.check_at(target, CODEX_RELEASE, TIMEOUT, emit)
    }

    pub fn cancel(&self, input: &Value) -> Result<Value, String> {
        let runtime = input
            .as_str()
            .filter(|runtime| PROVIDERS.contains(runtime) || *runtime == "hermes")
            .ok_or("Invalid downloadable provider.")?;
        if (runtime, target()) == ("codex", Some(archive::TARGET)) {
            Ok(self.cancel_archive(catalog()?))
        } else {
            self.status()
        }
    }

    fn cancel_archive(&self, pinned: &Catalog) -> Value {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(transfer) = &state.transfer {
            let cancel = transfer.cancel.clone();
            cancel.store(true, Ordering::Release);
            state = self
                .finished
                .wait_while(state, |state| {
                    state
                        .transfer
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(&active.cancel, &cancel))
                })
                .unwrap_or_else(|e| e.into_inner());
        }
        snapshot(pinned, Some(archive::TARGET), &state)
    }

    fn start_archive(
        self: &Arc<Self>,
        root: PathBuf,
        pinned: &'static Catalog,
        request: archive::Request,
        emit: impl Fn(Value) + Send + Sync + 'static,
    ) -> Result<ArchiveDownload, String> {
        let _access = self
            .archive_access
            .try_lock()
            .map_err(|_| "The Codex archive is being inspected for removal.")?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(transfer) = &state.transfer {
            return Ok(ArchiveDownload {
                snapshot: snapshot(pinned, Some(archive::TARGET), &state),
                completion: Some(transfer.completion.clone()),
            });
        }
        if state.installed_version.as_deref() == Some(request.entry.version.as_str())
            && install::is_installed(&root, &request.entry)
        {
            return Ok(ArchiveDownload {
                snapshot: snapshot(pinned, Some(archive::TARGET), &state),
                completion: None,
            });
        }
        state.installed_version = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let completion = Arc::new(OnceLock::new());
        let worker_completion = completion.clone();
        let runtimes = self.clone();
        let emit = Arc::new(emit);
        let worker_emit = emit.clone();
        std::thread::Builder::new()
            .name("codex-archive".into())
            .spawn(move || {
                let entry = request.entry.clone();
                let transferred = request.receive(&root, &worker_cancel, |bytes| {
                    let mut state = runtimes.state.lock().unwrap_or_else(|e| e.into_inner());
                    let percent = (bytes * 100 / entry.download_bytes).min(99);
                    let Some(transfer) = &mut state.transfer else {
                        return;
                    };
                    if percent > transfer.percent && !worker_cancel.load(Ordering::Acquire) {
                        transfer.percent = percent;
                        state.revision += 1;
                        worker_emit(snapshot(pinned, Some(archive::TARGET), &state));
                    }
                });
                let prepared = transferred.and_then(|archive| {
                    {
                        let mut state = runtimes.state.lock().unwrap_or_else(|e| e.into_inner());
                        archive.commit(&worker_cancel)?;
                        state.cached_archive = Some(entry.clone());
                        if let Some(transfer) = &mut state.transfer {
                            transfer.finishing = true;
                        }
                        state.revision += 1;
                        worker_emit(snapshot(pinned, Some(archive::TARGET), &state));
                    }
                    install::Staged::from_cache(&root, &entry, &worker_cancel)
                });
                let mut state = runtimes.state.lock().unwrap_or_else(|e| e.into_inner());
                let result = prepared.and_then(|staged| staged.promote(&worker_cancel));
                let completed = match result {
                    Ok(()) => {
                        state.installed_version = Some(entry.version);
                        Ok(())
                    }
                    Err(archive::Failure::Cancelled) => {
                        Err("The Codex download was cancelled.".into())
                    }
                    Err(archive::Failure::Failed(message)) => {
                        if !state
                            .transfer
                            .as_ref()
                            .is_some_and(|transfer| transfer.finishing)
                        {
                            state.cached_archive = None;
                        }
                        state.archive_error = Some(message.clone());
                        Err(message)
                    }
                };
                let _ = worker_completion.set(completed);
                state.transfer = None;
                state.revision += 1;
                runtimes.finished.notify_all();
                worker_emit(snapshot(pinned, Some(archive::TARGET), &state));
            })
            .map_err(|error| format!("Could not start the Codex archive download: {error}"))?;
        state.archive_error = None;
        state.transfer = Some(Transfer {
            cancel,
            completion: completion.clone(),
            percent: 0,
            finishing: false,
        });
        state.revision += 1;
        let view = snapshot(pinned, Some(archive::TARGET), &state);
        emit(view.clone());
        Ok(ArchiveDownload {
            snapshot: view,
            completion: Some(completion),
        })
    }

    fn wait_for_archive(&self, download: &ArchiveDownload) -> Result<(), String> {
        let Some(completion) = &download.completion else {
            return Ok(());
        };
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let _state = self
            .finished
            .wait_while(state, |_| completion.get().is_none())
            .unwrap_or_else(|e| e.into_inner());
        completion
            .get()
            .expect("archive completion was recorded")
            .clone()
    }

    fn archive_is_downloading(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .transfer
            .is_some()
    }

    fn codex_reclaimable_bytes(
        &self,
        data: &Path,
        entry: &CatalogEntry,
        now: SystemTime,
        eligible: impl FnOnce() -> bool,
    ) -> Result<u64, String> {
        let Ok(_access) = self.archive_access.try_lock() else {
            return Ok(0);
        };
        if self.archive_is_downloading() || !eligible() {
            return Ok(0);
        }
        let recognized = archive::Removable::inspect(data, entry, now, false)?.is_some();
        Ok(if recognized { entry.download_bytes } else { 0 })
    }

    fn remove_at(
        &self,
        data: &Path,
        pinned: &Catalog,
        entry: &CatalogEntry,
        now: SystemTime,
        delete: impl FnOnce(archive::Removable) -> Result<(), String>,
        emit: impl Fn(Value),
    ) -> Result<Value, String> {
        let _access = self
            .archive_access
            .try_lock()
            .map_err(|_| "The Codex archive is being inspected for removal.")?;
        if self.archive_is_downloading() {
            return Err("Cancel or finish the Codex archive download before removing it.".into());
        }
        let Some(archive) = archive::Removable::inspect(data, entry, now, true)? else {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            return Ok(snapshot(pinned, Some(archive::TARGET), &state));
        };
        delete(archive)?;

        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state
            .cached_archive
            .as_ref()
            .is_some_and(|cached| cached.version == entry.version)
        {
            state.cached_archive = None;
        }
        state.archive_error = None;
        state.revision += 1;
        let view = snapshot(pinned, Some(archive::TARGET), &state);
        emit(view.clone());
        Ok(view)
    }

    fn check_at(
        &self,
        target: &str,
        endpoint: &str,
        timeout: Duration,
        emit: impl Fn(Value),
    ) -> Result<Value, String> {
        let Ok(_refresh) = self.refresh.try_lock() else {
            return Ok(snapshot(
                catalog()?,
                Some(target),
                &self.state.lock().unwrap_or_else(|e| e.into_inner()),
            ));
        };
        let pinned = catalog()?;
        let codex = pinned
            .entries
            .get(target)
            .and_then(|entries| entries.get("codex"))
            .ok_or("The catalog has no Codex artifact for this platform.")?;
        let release = fetch_codex(endpoint, timeout, codex)?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let current = state.codex.as_ref().unwrap_or(codex);
        if stable_version(&release.version)? > stable_version(&current.version)? {
            state.codex = Some(release);
            state.revision += 1;
            emit(snapshot(pinned, Some(target), &state));
        }
        Ok(snapshot(pinned, Some(target), &state))
    }
}

fn start_download(backend: &crate::ipc::Backend, input: &Value) -> Result<ArchiveDownload, String> {
    supported_download(input, target())?;
    let pinned = catalog()?;
    let request = archive::Request::pinned(pinned_codex(pinned)?)?;
    let _selection = crate::installed_cli::hold_selection()?;
    if crate::installed_cli::has_external_codex(&backend.store)? {
        return Err("Codex is using a configured CLI path.".into());
    }
    let ob = backend.ob.clone();
    backend
        .provider_runtimes
        .start_archive(crate::paths::root(), pinned, request, move |view| {
            ob.emit_channel("provider-runtimes:event", view)
        })
}

pub fn download(backend: &crate::ipc::Backend, input: &Value) -> Result<Value, String> {
    Ok(start_download(backend, input)?.snapshot)
}

pub fn update_provider_cli(backend: &crate::ipc::Backend, input: &Value) -> Result<Value, String> {
    let download = start_download(backend, input)?;
    backend.provider_runtimes.wait_for_archive(&download)?;
    Ok(crate::provider_admin::status(
        &backend.store,
        &backend.detected,
    ))
}

fn supported_download(input: &Value, target: Option<&str>) -> Result<(), String> {
    if input.as_str() == Some("codex") && target == Some(archive::TARGET) {
        Ok(())
    } else {
        Err("This OpenRust build only supports the pinned Codex package on Windows x64.".into())
    }
}

fn pinned_codex(pinned: &Catalog) -> Result<&CatalogEntry, String> {
    pinned
        .entries
        .get(archive::TARGET)
        .and_then(|providers| providers.get("codex"))
        .ok_or_else(|| "The catalog has no pinned Codex archive for Windows x64.".into())
}

pub(crate) fn managed_codex_version(data: &Path) -> Option<&'static str> {
    let entry = managed_codex_entry()?;
    install::discovered_cli(data, entry, None).map(|_| entry.version.as_str())
}

fn managed_codex_entry() -> Option<&'static CatalogEntry> {
    (target()? == archive::TARGET).then_some(())?;
    catalog().and_then(pinned_codex).ok()
}

pub(crate) fn selectable_codex(data: &Path) -> Result<Option<VerifiedCodex>, String> {
    let Some(entry) = managed_codex_entry() else {
        return Ok(None);
    };
    let path = install::installation_path(data, &entry.version);
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Ok(_) => install::verify_cli(data, entry, None)
            .map(Some)
            .ok_or_else(|| MANAGED_CODEX_UNAVAILABLE.into()),
        Err(_) => Err(MANAGED_CODEX_UNAVAILABLE.into()),
    }
}

pub(crate) const MANAGED_CODEX_UNAVAILABLE: &str = "The OpenRust Codex installation is missing or changed. Restore it or choose a local executable.";

pub(crate) fn discover_selected_codex(
    data: &Path,
    version: &str,
    receipt_sha256: &str,
) -> Option<PathBuf> {
    let entry = managed_codex_entry()?;
    (entry.version == version).then_some(())?;
    install::discovered_cli(data, entry, Some(receipt_sha256))
}

pub(crate) fn verify_selected_codex(
    data: &Path,
    version: &str,
    receipt_sha256: &str,
) -> Option<VerifiedCodex> {
    let entry = managed_codex_entry()?;
    (entry.version == version).then_some(())?;
    install::verify_cli(data, entry, Some(receipt_sha256))
}

#[cfg(all(test, windows, target_arch = "x86_64"))]
pub(crate) fn write_managed_codex_fixture(data: &Path) -> PathBuf {
    install::write_fixture(data, managed_codex_entry().unwrap())
}

fn snapshot(pinned: &Catalog, target: Option<&str>, state: &State) -> Value {
    let mut entries = target
        .and_then(|id| pinned.entries.get(id))
        .cloned()
        .unwrap_or_default();
    if let Some(codex) = &state.codex {
        entries.insert("codex".into(), codex.clone());
    }
    let status = |runtime: &str| {
        if runtime == "codex" && target == Some(archive::TARGET) {
            let (phase, progress, message) = if let Some(transfer) = &state.transfer {
                if transfer.finishing {
                    (
                        "finishing",
                        None,
                        "Verifying and preparing the local Codex installation.",
                    )
                } else {
                    (
                        "downloading",
                        Some(transfer.percent),
                        "Downloading the pinned Codex archive.",
                    )
                }
            } else if let Some(error) = &state.archive_error {
                ("download-error", None, error.as_str())
            } else if state.installed_version.is_some() {
                (
                    "ready",
                    None,
                    "Codex was installed locally. OpenRust continues to use the selected CLI.",
                )
            } else if state.cached_archive.is_some() {
                (
                    "not-downloaded",
                    None,
                    "The verified Codex archive was saved. Its runtime still needs installation.",
                )
            } else {
                (
                    "not-downloaded",
                    None,
                    "OpenRust can prepare the pinned Codex runtime locally.",
                )
            };
            return json!({
                "phase": phase, "availableVersion": null, "progress": progress,
                "version": state.installed_version, "message": message
            });
        }
        let message = if entries.contains_key(runtime) {
            "This OpenRust build does not install managed runtimes."
        } else {
            "No verified provider runtime is listed for this platform."
        };
        json!({ "phase": "not-downloaded", "availableVersion": null, "progress": null,
            "version": null, "message": message })
    };
    let providers: Map<String, Value> = PROVIDERS
        .iter()
        .map(|id| ((*id).to_owned(), status(id)))
        .collect();
    json!({
        "revision": state.revision,
        "providers": providers,
        "toolRuntimes": { "bun": status("bun") },
        "catalog": {
            "upstreamCommit": pinned.upstream_commit,
            "lockSha256": pinned.lock_sha256,
            "target": target,
            "refreshedProviders": if state.codex.is_some() { &["codex"][..] } else { &[][..] },
            "entries": entries,
            "cachedArchive": state.cached_archive.as_ref().map(|entry| json!({
                "provider": "codex",
                "version": entry.version,
                "downloadBytes": entry.download_bytes,
            })),
            "installedVersion": state.installed_version,
        },
    })
}

fn stable_version(text: &str) -> Result<semver::Version, &'static str> {
    semver::Version::parse(text)
        .ok()
        .filter(|v| v.pre.is_empty() && v.build.is_empty())
        .ok_or("GitHub returned an invalid Codex release version.")
}

fn fetch_codex(
    endpoint: &str,
    timeout: Duration,
    pinned: &CatalogEntry,
) -> Result<CatalogEntry, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .max_redirects(0)
        .http_status_as_error(false)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
        .build()
        .into();
    let mut response = agent
        .get(endpoint)
        .header(
            "User-Agent",
            concat!("OpenRust/", env!("CARGO_PKG_VERSION")),
        )
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|error| match error {
            ureq::Error::Timeout(_) => "The Codex release metadata check timed out.",
            _ => "Could not reach GitHub for Codex release metadata.",
        })?;
    if response.status().as_u16() != 200 {
        return Err(format!(
            "GitHub returned HTTP {} for Codex release metadata.",
            response.status().as_u16()
        ));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_METADATA_BYTES)
        .read_to_string()
        .map_err(|error| match error {
            ureq::Error::Timeout(_) => "The Codex release metadata check timed out.",
            _ => "Could not read the Codex release metadata.",
        })?;
    let release: Value = serde_json::from_str(&body)
        .map_err(|_| "GitHub returned invalid Codex release metadata.")?;
    let tag = release["tag_name"]
        .as_str()
        .ok_or("GitHub returned an invalid Codex release version.")?;
    let version = stable_version(tag.strip_prefix("rust-v").unwrap_or_default())?;
    if release["draft"] != false || release["prerelease"] != false {
        return Err("GitHub did not return a stable Codex release.".into());
    }
    let name = pinned
        .url
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .ok_or("The pinned Codex artifact URL is invalid.")?;
    let invalid = "GitHub returned no verifiable Codex artifact for this platform.";
    let assets = release["assets"].as_array().ok_or(invalid)?;
    let mut matching = assets.iter().filter(|asset| asset["name"] == name);
    let asset = matching
        .next()
        .filter(|_| matching.next().is_none())
        .ok_or(invalid)?;
    let digest = asset["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .ok_or(invalid)?;
    let url = format!("https://github.com/openai/codex/releases/download/{tag}/{name}");
    let entry = CatalogEntry {
        version: version.to_string(),
        url,
        archive_digest: ArchiveDigest {
            algorithm: "sha256".into(),
            hex: digest.into(),
        },
        download_bytes: asset["size"].as_u64().ok_or(invalid)?,
        installed_bytes: pinned.installed_bytes,
    };
    if !entry.valid()
        || asset["state"] != "uploaded"
        || asset["browser_download_url"].as_str() != Some(entry.url.as_str())
    {
        return Err(invalid.into());
    }
    Ok(entry)
}

#[derive(Clone, Copy)]
enum DownloadPolicy {
    Remove,
    KeepCurrent,
    KeepAll,
}

#[cfg(test)]
#[cfg(test)]
fn removable_at(
    data: &Path,
    target: &str,
    entries: &BTreeMap<String, CatalogEntry>,
    now: SystemTime,
    deadline: Instant,
    codex_bytes: impl Fn(&CatalogEntry) -> std::io::Result<u64>,
    policy: impl Fn(&str) -> DownloadPolicy,
) -> std::io::Result<Value> {
    let mut meter = Meter::new(deadline);
    let mut providers = Vec::new();
    for runtime in PROVIDERS.iter().copied().chain(["bun"]) {
        let Some(entry) = entries.get(runtime) else {
            continue;
        };
        if (runtime, target) == ("codex", archive::TARGET) {
            meter.visit()?;
            let bytes = codex_bytes(entry)?;
            if bytes > 0 {
                meter.bytes += bytes;
                providers.push(runtime);
            }
            continue;
        }
        let policy = if runtime == "bun" {
            DownloadPolicy::KeepCurrent
        } else {
            policy(runtime)
        };
        match policy {
            DownloadPolicy::Remove => {
                if meter.versions(data, runtime, target, now, None)? > 0 {
                    providers.push(runtime);
                }
            }
            DownloadPolicy::KeepCurrent => {
                meter.versions(data, runtime, target, now, Some(&entry.version))?;
            }
            DownloadPolicy::KeepAll => {}
        }
    }
    Ok(json!({ "bytes": meter.bytes, "providers": providers }))
}

fn check_codex_removal(
    backend: &crate::ipc::Backend,
    data: &Path,
    entry: &CatalogEntry,
    active: bool,
) -> Result<(), String> {
    if crate::installed_cli::has_choice(&backend.store, "codex") {
        return Err("Codex is using a configured CLI path.".into());
    }
    if active || backend.ob.rt.has_provider_turn("codex") || backend.detected.is_checking() {
        return Err(
            "Wait for Codex activity and CLI detection to finish before removing the archive."
                .into(),
        );
    }
    if cleanup::cached_version_in_use(backend, data, &entry.version)
        .map_err(|error| error.to_string())?
    {
        return Err(
            "A configured or detected CLI is using the cached Codex version directory.".into(),
        );
    }
    let detected = backend.detected.snapshot().unwrap_or_default();
    let cli = detected
        .iter()
        .find(|item| item.id == "codex" && item.available);
    can_remove_codex(
        &entry.version,
        cli.map(|item| item.version.as_deref()),
        crate::provider_use::is_off(&backend.store, "codex"),
    )
}

fn can_remove_codex(version: &str, cli: Option<Option<&str>>, off: bool) -> Result<(), String> {
    match cli {
        Some(reported) => {
            let parsed = reported
                .into_iter()
                .flat_map(str::split_whitespace)
                .find_map(|token| semver::Version::parse(token.trim_start_matches('v')).ok())
                .ok_or("Could not identify the detected Codex version.")?;
            let pinned = stable_version(version)?;
            if (parsed.major, parsed.minor, parsed.patch)
                == (pinned.major, pinned.minor, pinned.patch)
            {
                return Err("The cached archive matches the active Codex version.".into());
            }
        }
        None if !off => return Err("Turn off Codex before removing its cached archive.".into()),
        None => {}
    }
    Ok(())
}

#[cfg(test)]
fn measure_at(
    data: &Path,
    provider: &str,
    target: &str,
    now: SystemTime,
    deadline: Instant,
) -> std::io::Result<(u64, usize)> {
    let mut meter = Meter::new(deadline);
    let versions = meter.versions(data, provider, target, now, None)?;
    Ok((meter.bytes, versions))
}

fn runtime_root(
    data: &Path,
    runtime: &str,
    target: &str,
) -> std::io::Result<Option<std::path::PathBuf>> {
    let Some(mut root) = metadata_if_exists(data)?
        .filter(|meta| meta.is_dir() && real_entry(meta))
        .map(|_| data.to_path_buf())
    else {
        return Ok(None);
    };
    for segment in [".openrust", "provider-runtimes", runtime, target] {
        root.push(segment);
        let Some(meta) = metadata_if_exists(&root)? else {
            return Ok(None);
        };
        if !meta.is_dir() || !real_entry(&meta) {
            return Err(std::io::Error::other(
                "runtime path is not a local directory",
            ));
        }
    }
    Ok(Some(root))
}

fn release_number(name: &str) -> Option<[u64; 3]> {
    let base = name.split('-').next()?;
    let mut parts = base.split('.');
    let release = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(release)
}

fn past_retention(meta: &Metadata, now: SystemTime) -> bool {
    meta.modified()
        .ok()
        .and_then(|at| now.duration_since(at).ok())
        .is_some_and(|age| age >= RETENTION)
}

fn metadata_if_exists(path: &Path) -> std::io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn real_entry(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

pub(crate) fn create_runtime_directory(path: &Path) -> std::io::Result<()> {
    archive::directory(path)
}

pub(crate) fn publish_runtime_directory(source: &Path, destination: &Path) -> std::io::Result<()> {
    archive::publish_new(source, destination)
}

pub(crate) fn unlink_runtime_file(path: &Path, digest: &str) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    let mut file = cleanup::protected_regular_file(path, &meta, true)?
        .ok_or_else(|| std::io::Error::other("The managed runtime file changed."))?;
    if !cleanup::matches_digest(
        &mut file,
        meta.len(),
        digest,
        Instant::now() + Duration::from_secs(30),
    )? {
        return Err(std::io::Error::other("The managed runtime file changed."));
    }
    archive::unlink_protected(file, path)
}

struct Meter {
    deadline: Instant,
    entries: usize,
    bytes: u64,
}

impl Meter {
    fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            entries: 0,
            bytes: 0,
        }
    }

    #[cfg(test)]
    fn versions(
        &mut self,
        data: &Path,
        runtime: &str,
        target: &str,
        now: SystemTime,
        pinned: Option<&str>,
    ) -> std::io::Result<usize> {
        let Some(root) = runtime_root(data, runtime, target)? else {
            return Ok(0);
        };
        let paths = self.expired_versions(&root, now, pinned)?;
        for path in &paths {
            self.tree(path)?;
        }
        Ok(paths.len())
    }

    fn expired_versions(
        &mut self,
        root: &Path,
        now: SystemTime,
        pinned: Option<&str>,
    ) -> std::io::Result<Vec<PathBuf>> {
        let mut expired = Vec::new();
        let mut latest = None;
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            self.visit()?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_dir() || !real_entry(&meta) {
                continue;
            }
            let release = pinned.and_then(|_| release_number(&name));
            latest = latest.max(release);
            if pinned != Some(name.as_ref())
                && meta
                    .modified()
                    .ok()
                    .and_then(|at| now.duration_since(at).ok())
                    .is_some_and(|age| age >= RETENTION)
            {
                expired.push((path, release));
            }
        }
        // Keep the pinned and newest copies for providers still in use, including ties
        // and unknown version formats.
        Ok(expired
            .into_iter()
            .filter_map(|(path, release)| {
                (pinned.is_none() || (release.is_some() && release != latest)).then_some(path)
            })
            .collect())
    }

    fn visit(&mut self) -> std::io::Result<()> {
        if Instant::now() >= self.deadline {
            return Err(std::io::Error::new(
                ErrorKind::TimedOut,
                "storage measurement timed out",
            ));
        }
        self.entries += 1;
        if self.entries > MAX_ENTRIES {
            return Err(std::io::Error::other(
                "storage measurement exceeded its entry limit",
            ));
        }
        Ok(())
    }

    fn add_bytes(&mut self, bytes: u64) -> std::io::Result<()> {
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .filter(|n| *n <= MAX_JS_INTEGER)
            .ok_or_else(|| std::io::Error::other("storage size exceeds the supported range"))?;
        Ok(())
    }

    #[cfg(test)]
    fn tree(&mut self, root: &Path) -> std::io::Result<()> {
        let mut pending = vec![root.to_path_buf()];
        while let Some(root) = pending.pop() {
            for child in fs::read_dir(root)? {
                let child = child?;
                self.visit()?;
                let path = child.path();
                let meta = fs::symlink_metadata(&path)?;
                if !real_entry(&meta) {
                    continue;
                }
                if meta.is_dir() {
                    pending.push(path);
                } else if meta.is_file() {
                    self.add_bytes(meta.len())?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::thread;

    fn response(code: u16, body: String, delay: Duration) -> (String, thread::JoinHandle<()>) {
        response_bytes(code, body.into_bytes(), delay)
    }

    fn response_bytes(
        code: u16,
        body: Vec<u8>,
        delay: Duration,
    ) -> (String, thread::JoinHandle<()>) {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/releases/latest", socket.local_addr().unwrap());
        let worker = thread::spawn(move || {
            let (mut stream, _) = socket.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut headers = BufReader::new(&stream).lines();
            assert_eq!(
                headers.next().unwrap().unwrap(),
                "GET /releases/latest HTTP/1.1"
            );
            for header in headers {
                if header.unwrap().is_empty() {
                    break;
                }
            }
            thread::sleep(delay);
            let _ = write!(
                stream,
                "HTTP/1.1 {code} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        });
        (endpoint, worker)
    }

    fn release_fixture() -> Value {
        let pinned = &catalog().unwrap().entries["win32-x64"]["codex"];
        let name = pinned.url.rsplit('/').next().unwrap();
        json!({
            "tag_name": "rust-v999.0.0",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": name,
                "state": "uploaded",
                "digest": format!("sha256:{}", "a".repeat(64)),
                "size": 123,
                "browser_download_url": format!("https://github.com/openai/codex/releases/download/rust-v999.0.0/{name}"),
            }]
        })
    }

    #[test]
    fn snapshot_has_upstream_status_shape_and_pinned_metadata() {
        let catalog = catalog().unwrap();
        let view = snapshot(catalog, Some("win32-x64"), &State::default());
        assert_eq!(
            view["providers"].as_object().unwrap().len(),
            PROVIDERS.len()
        );
        assert_eq!(view["providers"]["codex"]["phase"], "not-downloaded");
        assert!(view["providers"]["codex"]["availableVersion"].is_null());
        assert_eq!(view["toolRuntimes"]["bun"]["phase"], "not-downloaded");
        assert_eq!(view["catalog"]["target"], "win32-x64");
        assert_eq!(
            view["catalog"]["entries"]["codex"]["url"],
            catalog.entries["win32-x64"]["codex"].url
        );
    }

    #[test]
    fn codex_check_changes_metadata_without_enabling_a_download() {
        let runtimes = Runtimes::default();
        let (url, worker) = response(200, release_fixture().to_string(), Duration::ZERO);
        let (events, receive) = std::sync::mpsc::channel();
        let view = runtimes
            .check_at("win32-x64", &url, TIMEOUT, |event| {
                events.send(event).unwrap()
            })
            .unwrap();
        worker.join().unwrap();
        assert_eq!(view["revision"], 1);
        assert_eq!(receive.try_recv().unwrap(), view);
        assert!(view["providers"]["codex"]["availableVersion"].is_null());
        assert_eq!(view["catalog"]["entries"]["codex"]["version"], "999.0.0");
        assert_eq!(view["catalog"]["entries"]["codex"]["downloadBytes"], 123);
    }

    #[test]
    fn failed_metadata_keeps_the_previous_catalog() {
        let runtimes = Runtimes::default();
        for (code, field, value, expected) in [
            (429, "digest", json!(null), "HTTP 429"),
            (200, "digest", json!("sha256:bad"), "no verifiable"),
            (
                200,
                "browser_download_url",
                json!("https://example.invalid/asset"),
                "no verifiable",
            ),
        ] {
            let mut release = release_fixture();
            release["assets"][0][field] = value;
            let (url, worker) = response(code, release.to_string(), Duration::ZERO);
            let error = runtimes
                .check_at("win32-x64", &url, TIMEOUT, |_| panic!("unexpected event"))
                .unwrap_err();
            worker.join().unwrap();
            assert!(error.contains(expected), "{error}");
            assert_eq!(runtimes.state.lock().unwrap().revision, 0);
        }
    }

    #[test]
    fn metadata_timeout_is_reported() {
        let pinned = &catalog().unwrap().entries["win32-x64"]["codex"];
        let (url, worker) = response(
            200,
            release_fixture().to_string(),
            Duration::from_millis(250),
        );
        let result = fetch_codex(&url, Duration::from_millis(100), pinned);
        worker.join().unwrap();
        assert_eq!(
            result.err().as_deref(),
            Some("The Codex release metadata check timed out.")
        );
    }

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("openrust-runtime-{}", crate::store::new_id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn archive_root(&self) -> PathBuf {
            self.0.join(".openrust/provider-runtimes/codex/win32-x64")
        }

        fn install_root(&self) -> PathBuf {
            self.0
                .join(".openrust/provider-runtime-installs/codex/win32-x64")
        }

        fn write_archive(&self, entry: &CatalogEntry, contents: &[u8]) -> PathBuf {
            let version = self.archive_root().join(&entry.version);
            fs::create_dir_all(&version).unwrap();
            let archive = version.join(entry.url.rsplit('/').next().unwrap());
            fs::write(&archive, contents).unwrap();
            archive
        }
    }

    fn fixture_archive(url: &str, expected: &[u8]) -> archive::Request {
        let mut entry = catalog().unwrap().entries[archive::TARGET]["codex"].clone();
        entry.version = "1.0.0".into();
        entry.archive_digest.hex = format!("{:x}", Sha256::digest(expected));
        entry.download_bytes = expected.len() as u64;
        archive::Request {
            entry,
            url: Url::parse(url).unwrap(),
            allow_redirect: |_| false,
            timeouts: (Duration::from_secs(5), Duration::from_millis(500)),
        }
    }

    #[test]
    fn permits_only_the_pinned_windows_codex_archive_and_github_asset_redirect() {
        let mut entry = catalog().unwrap().entries[archive::TARGET]["codex"].clone();
        assert!(archive::Request::pinned(&entry).is_ok());
        assert!(supported_download(&json!("codex"), Some(archive::TARGET)).is_ok());
        assert!(supported_download(&json!("codex"), Some("linux-x64")).is_err());
        assert!(supported_download(&json!("claude"), Some(archive::TARGET)).is_err());
        assert!(
            supported_download(&json!({ "provider": "codex" }), Some(archive::TARGET)).is_err()
        );
        entry.url.push_str("?source=other");
        assert!(archive::Request::pinned(&entry).is_err());
        assert!(archive::github_asset(
            &Url::parse("https://release-assets.githubusercontent.com/path?sig=fixture").unwrap()
        ));
        for bad in [
            "http://release-assets.githubusercontent.com/path",
            "https://release-assets.githubusercontent.com:8443/path",
            "https://other@release-assets.githubusercontent.com/path",
            "https://release-assets.githubusercontent.com.example.invalid/path",
            "https://github.com/other/project/releases/download/tag/codex.tar.gz",
        ] {
            assert!(!archive::github_asset(&Url::parse(bad).unwrap()));
        }
    }

    #[test]
    fn downloads_and_installs_verified_fixture_without_activating_the_runtime() {
        let scratch = Scratch::new();
        let runtime = Arc::new(Runtimes::default());
        let pinned = catalog().unwrap();
        let data = install::fixture_package("1.0.0", None);
        let (url, server) = response_bytes(200, data.clone(), Duration::ZERO);
        let (send, events) = std::sync::mpsc::channel();
        let download = runtime
            .start_archive(
                scratch.0.clone(),
                pinned,
                fixture_archive(&url, &data),
                move |event| {
                    send.send(event).unwrap();
                },
            )
            .unwrap();
        runtime.wait_for_archive(&download).unwrap();
        let begin = download.snapshot;
        assert_eq!(begin["providers"]["codex"]["phase"], "downloading");
        let mut event = events.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(event, begin);
        let done = loop {
            let next = events.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(
                next["revision"].as_u64().unwrap(),
                event["revision"].as_u64().unwrap() + 1
            );
            if next["providers"]["codex"]["phase"] == "finishing" {
                assert_eq!(event["providers"]["codex"]["progress"], 99);
            } else if next["providers"]["codex"]["phase"] != "downloading" {
                assert_eq!(event["providers"]["codex"]["phase"], "finishing");
                break next;
            }
            event = next;
        };
        assert_eq!(done["providers"]["codex"]["phase"], "ready");
        assert_eq!(done["providers"]["codex"]["version"], "1.0.0");
        assert_eq!(done["catalog"]["cachedArchive"]["version"], "1.0.0");
        assert_eq!(done["catalog"]["installedVersion"], "1.0.0");
        let installed = scratch.install_root().join("1.0.0");
        assert_eq!(
            fs::read(installed.join("bin/codex.exe")).unwrap(),
            b"fixture data, not an executable"
        );
        let record: Value =
            serde_json::from_slice(&fs::read(installed.join("openrust-install.json")).unwrap())
                .unwrap();
        assert_eq!(
            record["archiveSha256"],
            format!("{:x}", Sha256::digest(&data))
        );
        assert_eq!(
            record["files"]["bin/codex.exe"],
            format!("{:x}", Sha256::digest(b"fixture data, not an executable"))
        );
        assert!(record["files"]["LICENSE"].is_string());
        server.join().unwrap();
        let root = scratch.archive_root();
        let version = root.join("1.0.0");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let archive = fs::read_dir(&version)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(fs::read(&archive).unwrap(), data);

        let request = || fixture_archive("http://127.0.0.1:1/unused", &data);
        let cancel = AtomicBool::new(false);
        assert!(matches!(
            request().receive(&scratch.0, &cancel, |_| {}),
            Ok(archive::VerifiedArchive::Cached)
        ));
        fs::write(&archive, vec![0; data.len()]).unwrap();
        assert!(
            matches!(request().receive(&scratch.0, &cancel, |_| {}), Err(archive::Failure::Failed(message)) if message.contains("digest"))
        );
        fs::write(&archive, &data).unwrap();
        let expired = SystemTime::now() + RETENTION * 2;
        let entry = request().entry;
        assert_eq!(
            runtime
                .codex_reclaimable_bytes(&scratch.0, &entry, expired, || true)
                .unwrap(),
            data.len() as u64
        );
        let after_removal = runtime
            .remove_at(
                &scratch.0,
                pinned,
                &entry,
                expired,
                archive::Removable::delete,
                |_| {},
            )
            .unwrap();
        assert!(!archive.exists());
        assert!(after_removal["catalog"]["cachedArchive"].is_null());
        assert_eq!(after_removal["catalog"]["installedVersion"], "1.0.0");
        assert!(installed.join("openrust-install.json").is_file());

        let restarted = Arc::new(Runtimes::with_pinned_install(&scratch.0, &entry));
        let unchanged = restarted
            .start_archive(scratch.0.clone(), pinned, request(), |_| {
                panic!("a complete installation should not start another download");
            })
            .unwrap();
        assert_eq!(unchanged.snapshot["catalog"]["installedVersion"], "1.0.0");
        assert_eq!(unchanged.snapshot["providers"]["codex"]["phase"], "ready");
        assert_eq!(unchanged.snapshot["providers"]["codex"]["version"], "1.0.0");
        restarted.wait_for_archive(&unchanged).unwrap();
        fs::remove_file(installed.join("bin/codex.exe")).unwrap();
        let incomplete = Runtimes::with_pinned_install(&scratch.0, &entry);
        assert!(incomplete.state.lock().unwrap().installed_version.is_none());
    }

    #[test]
    fn reports_installation_failure_and_retains_verified_archive() {
        let scratch = Scratch::new();
        let runtime = Arc::new(Runtimes::default());
        let data = install::fixture_package("2.0.0", None);
        let (url, server) = response_bytes(200, data.clone(), Duration::ZERO);
        let (send, events) = std::sync::mpsc::channel();
        let download = runtime
            .start_archive(
                scratch.0.clone(),
                catalog().unwrap(),
                fixture_archive(&url, &data),
                move |event| {
                    send.send(event).unwrap();
                },
            )
            .unwrap();
        assert!(
            runtime
                .wait_for_archive(&download)
                .unwrap_err()
                .contains("manifest")
        );
        let mut phase = None;
        loop {
            let event = events.recv_timeout(TIMEOUT).unwrap();
            let status = &event["providers"]["codex"];
            if status["phase"] == "download-error" {
                assert_eq!(phase.as_deref(), Some("finishing"));
                assert!(status["message"].as_str().unwrap().contains("manifest"));
                assert_eq!(event["catalog"]["cachedArchive"]["version"], "1.0.0");
                assert!(event["catalog"]["installedVersion"].is_null());
                break;
            }
            phase = status["phase"].as_str().map(str::to_owned);
        }
        server.join().unwrap();
        let cached = scratch
            .archive_root()
            .join("1.0.0")
            .join("codex-package-x86_64-pc-windows-msvc.tar.gz");
        assert_eq!(fs::read(cached).unwrap(), data);
        assert_eq!(fs::read_dir(scratch.install_root()).unwrap().count(), 0);
    }

    #[test]
    fn installation_uses_the_cached_pin_and_cancels_before_promotion() {
        let scratch = Scratch::new();
        let data = install::fixture_package("1.0.0", None);
        let pin = fixture_archive("http://127.0.0.1:1/unused", &data).entry;
        let cache = scratch.write_archive(&pin, &data);
        let cancel = AtomicBool::new(false);
        let install = install::Staged::from_cache(&scratch.0, &pin, &cancel).unwrap();
        assert!(!scratch.install_root().join("1.0.0").exists());
        cancel.store(true, Ordering::Release);
        assert!(matches!(
            install.promote(&cancel),
            Err(archive::Failure::Cancelled)
        ));
        assert_eq!(fs::read_dir(scratch.install_root()).unwrap().count(), 0);
        assert_eq!(fs::read(&cache).unwrap(), data);
        let mut altered = data;
        altered[0] ^= 1;
        fs::write(&cache, altered).unwrap();
        cancel.store(false, Ordering::Release);
        assert!(
            matches!(install::Staged::from_cache(&scratch.0, &pin, &cancel), Err(archive::Failure::Failed(message)) if message.contains("SHA-256"))
        );
        assert_eq!(fs::read_dir(scratch.install_root()).unwrap().count(), 0);
    }

    #[test]
    fn install_preserves_versions_and_late_destination_conflicts() {
        let scratch = Scratch::new();
        let data = install::fixture_package("1.0.0", None);
        let pin = fixture_archive("http://127.0.0.1:1/unused", &data).entry;
        scratch.write_archive(&pin, &data);
        let prior = scratch.install_root().join("0.9.0");
        fs::create_dir_all(&prior).unwrap();
        fs::write(prior.join("active.txt"), "active").unwrap();
        let cancel = AtomicBool::new(false);
        let staged = install::Staged::from_cache(&scratch.0, &pin, &cancel).unwrap();
        let destination = scratch.install_root().join("1.0.0");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("existing.txt"), "keep").unwrap();
        assert!(
            matches!(staged.promote(&cancel), Err(archive::Failure::Failed(message)) if message.contains("preserved"))
        );
        assert!(install::Staged::from_cache(&scratch.0, &pin, &cancel).is_err());
        assert_eq!(fs::read(prior.join("active.txt")).unwrap(), b"active");
        assert_eq!(fs::read(destination.join("existing.txt")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(scratch.install_root()).unwrap().count(), 2);
    }

    #[test]
    fn malformed_packages_do_not_leave_a_staged_or_final_installation() {
        for (version, extra, expected) in [
            ("2.0.0", None, "manifest"),
            (
                "1.0.0",
                Some(("bin/unknown", tar::EntryType::Symlink)),
                "non-regular",
            ),
            (
                "1.0.0",
                Some(("bin/CODEX.exe", tar::EntryType::Regular)),
                "differently cased",
            ),
        ] {
            let scratch = Scratch::new();
            let data = install::fixture_package(version, extra);
            let pin = fixture_archive("http://127.0.0.1:1/unused", &data).entry;
            scratch.write_archive(&pin, &data);
            let result = install::Staged::from_cache(&scratch.0, &pin, &AtomicBool::new(false));
            assert!(
                matches!(result, Err(archive::Failure::Failed(message)) if message.contains(expected))
            );
            assert_eq!(fs::read_dir(scratch.install_root()).unwrap().count(), 0);
        }
    }

    #[test]
    fn rejects_http_errors_bad_sizes_and_bad_digests_without_staging_leftovers() {
        for (code, body, expected, error) in [
            (404, "missing", "good", "HTTP 404"),
            (302, "", "good", "redirect was not trusted"),
            (200, "too long", "good", "pinned download size"),
            (200, "evil", "good", "pinned SHA-256 digest"),
        ] {
            let scratch = Scratch::new();
            let (url, server) = response(code, body.into(), Duration::ZERO);
            let result = fixture_archive(&url, expected.as_bytes()).receive(
                &scratch.0,
                &AtomicBool::new(false),
                |_| {},
            );
            server.join().unwrap();
            assert!(
                matches!(result, Err(archive::Failure::Failed(message)) if message.contains(error))
            );
            assert_eq!(fs::read_dir(scratch.archive_root()).unwrap().count(), 0);
        }
    }

    fn stalled_archive() -> (String, thread::JoinHandle<()>) {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/runtime", socket.local_addr().unwrap());
        let worker = thread::spawn(move || {
            let (mut stream, _) = socket.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            for header in BufReader::new(&stream).lines() {
                if header.unwrap().is_empty() {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\ngood")
                .unwrap();
            // Leave the body unfinished until the receiver closes its side.
            let _ = std::io::Read::read(&mut stream, &mut [0u8; 1]);
        });
        (endpoint, worker)
    }

    #[test]
    fn cancel_waits_for_partial_cleanup_and_duplicate_download_keeps_its_transfer() {
        let scratch = Scratch::new();
        let runtime = Arc::new(Runtimes::default());
        let pinned = catalog().unwrap();
        let (url, server) = stalled_archive();
        let (send, events) = std::sync::mpsc::channel();
        let mut request = fixture_archive(&url, b"gooddata");
        request.timeouts.1 = Duration::from_secs(2);
        runtime
            .start_archive(scratch.0.clone(), pinned, request, move |event| {
                send.send(event).unwrap();
            })
            .unwrap();
        let begin = events.recv_timeout(TIMEOUT).unwrap();
        let progress = loop {
            let event = events.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(event["providers"]["codex"]["phase"], "downloading");
            if event["providers"]["codex"]["progress"] == 50 {
                break event;
            }
        };
        assert_eq!(fs::read_dir(scratch.archive_root()).unwrap().count(), 1);
        let duplicate = runtime
            .start_archive(
                scratch.0.clone(),
                pinned,
                fixture_archive(&url, b"gooddata"),
                |_| panic!("duplicate download started"),
            )
            .unwrap();
        assert_eq!(duplicate.snapshot, progress);
        let waiter = runtime.clone();
        let completion = thread::spawn(move || waiter.wait_for_archive(&duplicate));
        assert_eq!(runtime.cancel(&json!("claude")).unwrap(), progress);
        assert_eq!(runtime.cancel(&json!("hermes")).unwrap(), progress);
        assert!(runtime.cancel(&json!("unknown")).is_err());
        let remove = runtime.remove_at(
            &scratch.0,
            pinned,
            &fixture_archive(&url, b"gooddata").entry,
            SystemTime::now() + RETENTION * 2,
            |_| panic!("removed while downloading"),
            |_| panic!("unexpected removal event"),
        );
        assert!(remove.unwrap_err().contains("download"));
        let done = runtime.cancel_archive(pinned);
        assert!(
            completion
                .join()
                .unwrap()
                .unwrap_err()
                .contains("cancelled")
        );
        assert_eq!(done, events.recv_timeout(TIMEOUT).unwrap());
        assert_ne!(done["revision"], begin["revision"]);
        assert_eq!(done["providers"]["codex"]["phase"], "not-downloaded");
        assert!(done["catalog"]["cachedArchive"].is_null());
        assert_eq!(fs::read_dir(scratch.archive_root()).unwrap().count(), 0);
        assert_eq!(runtime.cancel_archive(pinned), done);
        assert_eq!(
            runtime
                .remove_at(
                    &scratch.0,
                    pinned,
                    &fixture_archive(&url, b"gooddata").entry,
                    SystemTime::now() + RETENTION * 2,
                    |_| panic!("cancelled archive remained removable"),
                    |_| panic!("unexpected removal event"),
                )
                .unwrap(),
            done
        );
        server.join().unwrap();
    }

    #[test]
    fn stalled_body_reports_timeout_and_removes_partial_file() {
        let scratch = Scratch::new();
        let (url, server) = stalled_archive();
        let result =
            fixture_archive(&url, b"gooddata").receive(&scratch.0, &AtomicBool::new(false), |_| {});
        server.join().unwrap();
        assert!(
            matches!(result, Err(archive::Failure::Failed(message)) if message.contains("timed out"))
        );
        assert_eq!(fs::read_dir(scratch.archive_root()).unwrap().count(), 0);
    }

    #[test]
    fn follows_approved_redirect_but_cancels_before_final_promotion() {
        let data = "synthetic archive";
        let (asset_url, asset) = response(200, data.into(), Duration::ZERO);
        let redirect = TcpListener::bind("127.0.0.1:0").unwrap();
        let entry = format!("http://{}/redirect", redirect.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = redirect.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            for header in BufReader::new(&stream).lines() {
                if header.unwrap().is_empty() {
                    break;
                }
            }
            write!(stream, "HTTP/1.1 302 Found\r\nLocation: {asset_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let scratch = Scratch::new();
        let mut request = fixture_archive(&entry, data.as_bytes());
        request.allow_redirect =
            |url| url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
        let cancel = AtomicBool::new(false);
        let verified = request.receive(&scratch.0, &cancel, |_| {}).unwrap();
        assert_eq!(fs::read_dir(scratch.archive_root()).unwrap().count(), 1);
        cancel.store(true, Ordering::Release);
        assert!(matches!(
            verified.commit(&cancel),
            Err(archive::Failure::Cancelled)
        ));
        assert_eq!(fs::read_dir(scratch.archive_root()).unwrap().count(), 0);
        server.join().unwrap();
        asset.join().unwrap();
    }

    #[test]
    fn removal_protects_active_and_unidentified_versions() {
        assert!(can_remove_codex("1.2.3", Some(Some("codex-cli 1.2.3")), true).is_err());
        assert!(can_remove_codex("1.2.3", Some(Some("codex-cli 1.2.3+fixture")), false).is_err());
        assert!(can_remove_codex("1.2.3", Some(Some("unknown")), true).is_err());
        assert!(can_remove_codex("1.2.3", Some(None), true).is_err());
        assert!(can_remove_codex("1.2.3", None, false).is_err());
        assert!(can_remove_codex("1.2.3", None, true).is_ok());
        assert!(can_remove_codex("1.2.3", Some(Some("codex-cli v2.0.0")), false).is_ok());
    }

    #[test]
    fn removes_only_the_expired_recognized_archive_and_emits_new_state() {
        let scratch = Scratch::new();
        let runtime = Runtimes::default();
        let pinned = catalog().unwrap();
        let entry = fixture_archive("http://127.0.0.1:1/unused", b"archive").entry;
        let archive = scratch.write_archive(&entry, b"archive");
        let sibling = archive.with_file_name("unknown.txt");
        fs::write(&sibling, "preserve me").unwrap();
        let mut unknown = entry.clone();
        unknown.version = "1.0.1".into();
        let other = scratch.write_archive(&unknown, b"archive");
        let staging = scratch.archive_root().join(".staging-fixture");
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("partial"), b"unfinished").unwrap();
        runtime.state.lock().unwrap().cached_archive = Some(entry.clone());

        let recent = runtime
            .remove_at(
                &scratch.0,
                pinned,
                &entry,
                SystemTime::now(),
                |_| panic!("recent archive was deleted"),
                |_| panic!("unexpected removal event"),
            )
            .unwrap();
        assert_eq!(recent["catalog"]["cachedArchive"]["version"], entry.version);
        let (send, events) = std::sync::mpsc::channel();
        let stale = SystemTime::now() + RETENTION * 2;
        assert!(
            archive::Removable::inspect(&scratch.0, &entry, stale, false)
                .unwrap()
                .is_some()
        );
        let removed = runtime
            .remove_at(
                &scratch.0,
                pinned,
                &entry,
                stale,
                archive::Removable::delete,
                |view| send.send(view).unwrap(),
            )
            .unwrap();
        assert_eq!(events.try_recv().unwrap(), removed);
        assert_eq!(removed["revision"], 1);
        assert!(removed["catalog"]["cachedArchive"].is_null());
        assert!(!archive.exists());
        assert_eq!(fs::read(sibling).unwrap(), b"preserve me");
        assert_eq!(fs::read(other).unwrap(), b"archive");
        assert_eq!(fs::read(staging.join("partial")).unwrap(), b"unfinished");
        assert_eq!(
            runtime
                .remove_at(
                    &scratch.0,
                    pinned,
                    &entry,
                    stale,
                    |_| panic!("missing archive was deleted"),
                    |_| panic!("unexpected removal event")
                )
                .unwrap(),
            removed
        );
    }

    #[test]
    fn leaves_corrupt_and_linked_archives_untouched() {
        let scratch = Scratch::new();
        let entry = fixture_archive("http://127.0.0.1:1/unused", b"archive").entry;
        let path = scratch.write_archive(&entry, b"changed");
        let stale = SystemTime::now() + RETENTION * 2;
        let inspect = || archive::Removable::inspect(&scratch.0, &entry, stale, true);
        assert!(matches!(inspect(), Err(message) if message.contains("SHA-256")));
        assert_eq!(fs::read(&path).unwrap(), b"changed");
        fs::write(&path, b"archive").unwrap();
        let link = scratch.0.join("hard-link");
        fs::hard_link(&path, &link).unwrap();
        assert!(matches!(inspect(), Ok(None)));
        assert_eq!(fs::read(&path).unwrap(), b"archive");
        assert_eq!(fs::read(&link).unwrap(), b"archive");
    }

    #[test]
    fn conflicts_leave_archive_intact_and_removal_can_retry() {
        let scratch = Scratch::new();
        let runtime = Arc::new(Runtimes::default());
        let pinned = catalog().unwrap();
        let request = || fixture_archive("http://127.0.0.1:1/unused", b"archive");
        let entry = request().entry;
        let file = scratch.write_archive(&entry, b"archive");
        let stale = SystemTime::now() + RETENTION * 2;
        #[cfg(windows)]
        {
            let reader = fs::File::open(&file).unwrap();
            assert!(
                runtime
                    .remove_at(
                        &scratch.0,
                        pinned,
                        &entry,
                        stale,
                        archive::Removable::delete,
                        |_| panic!("locked archive changed")
                    )
                    .is_err()
            );
            drop(reader);
        }
        let blocked = runtime.remove_at(
            &scratch.0,
            pinned,
            &entry,
            stale,
            |_| Err("Codex became active".into()),
            |_| panic!("guard failure changed the archive"),
        );
        assert_eq!(blocked.unwrap_err(), "Codex became active");
        assert_eq!(fs::read(&file).unwrap(), b"archive");
        runtime
            .remove_at(
                &scratch.0,
                pinned,
                &entry,
                stale,
                |archive| {
                    let download =
                        runtime.start_archive(scratch.0.clone(), pinned, request(), |_| {
                            panic!("download started during removal")
                        });
                    assert!(download.unwrap_err().contains("removal"));
                    assert_eq!(runtime.cancel_archive(pinned)["revision"], 0);
                    archive.delete()
                },
                |_| {},
            )
            .unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn measures_only_regular_files_in_local_removable_versions() {
        let scratch = Scratch::new();
        let base = scratch
            .0
            .join(".openrust/provider-runtimes/codex/win32-x64");
        for (version, data) in [
            ("1.0.0", b"123" as &[u8]),
            ("1.1.0", b"45"),
            (".staging-1.2.0", b"ignored"),
        ] {
            let directory = base.join(version).join("bin");
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join("fixture.txt"), data).unwrap();
        }
        let now = SystemTime::now();
        let measure = |provider, time| {
            measure_at(
                &scratch.0,
                provider,
                "win32-x64",
                time,
                Instant::now() + TIMEOUT,
            )
        };
        assert_eq!(measure("codex", now).unwrap(), (0, 0));
        assert_eq!(measure("codex", now + RETENTION * 2).unwrap(), (5, 2));
        assert_eq!(measure("claude", now + RETENTION * 2).unwrap(), (0, 0));
        assert_eq!(
            measure_at(&scratch.0, "codex", "win32-x64", now, Instant::now())
                .unwrap_err()
                .kind(),
            ErrorKind::TimedOut
        );
    }

    #[test]
    fn removable_runtimes_counts_stale_versions_once_and_keeps_local_downloads_in_use() {
        let scratch = Scratch::new();
        let root = scratch.0.join(".openrust/provider-runtimes");
        let entries = &catalog().unwrap().entries["win32-x64"];
        for (runtime, target, version, bytes) in [
            ("codex", "win32-x64", "0.1.0", 5),
            ("codex", "win32-x64", entries["codex"].version.as_str(), 13),
            ("codex", "win32-x64", ".staging-new", 220),
            ("codex", "linux-x64", "0.1.0", 230),
            ("claude", "win32-x64", "1.0.0", 7),
            (
                "claude",
                "win32-x64",
                entries["claude"].version.as_str(),
                29,
            ),
            ("claude", "win32-x64", "9.0.0", 31),
            ("claude", "win32-x64", "10.0.0", 240),
            ("claude", "win32-x64", "unknown-version", 250),
            ("cursor", "win32-x64", "1.0.0", 260),
            ("bun", "win32-x64", "1.0.0", 11),
            ("bun", "win32-x64", entries["bun"].version.as_str(), 270),
            ("unknown-provider", "win32-x64", "1.0.0", 280),
        ] {
            let path = root.join(runtime).join(target).join(version).join("bin");
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("fixture.txt"), vec![0; bytes]).unwrap();
        }
        fs::create_dir_all(root.join("grok/win32-x64/1.0.0")).unwrap();
        let runtime = Runtimes::default();
        let measure = |now, deadline| {
            removable_at(
                &scratch.0,
                "win32-x64",
                entries,
                now,
                deadline,
                |entry| {
                    runtime
                        .codex_reclaimable_bytes(&scratch.0, entry, now, || true)
                        .map_err(std::io::Error::other)
                },
                |id| match id {
                    "codex" | "grok" => DownloadPolicy::Remove,
                    "cursor" => DownloadPolicy::KeepAll,
                    _ => DownloadPolicy::KeepCurrent,
                },
            )
        };
        let now = SystemTime::now();
        assert_eq!(
            measure(now, Instant::now() + TIMEOUT).unwrap(),
            json!({ "bytes": 0, "providers": [] })
        );
        assert_eq!(
            measure(now + RETENTION * 2, Instant::now() + TIMEOUT).unwrap(),
            json!({ "bytes": 49, "providers": ["grok"] })
        );
        assert_eq!(
            measure(now + RETENTION * 2, Instant::now())
                .unwrap_err()
                .kind(),
            ErrorKind::TimedOut
        );
        assert!(root.join("codex/win32-x64/0.1.0/bin/fixture.txt").is_file());
    }

    #[test]
    fn removable_runtimes_rejects_an_unexpected_runtime_root() {
        let scratch = Scratch::new();
        let root = scratch.0.join(".openrust/provider-runtimes");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("claude"), b"not a directory").unwrap();
        let result = removable_at(
            &scratch.0,
            "win32-x64",
            &catalog().unwrap().entries["win32-x64"],
            SystemTime::now() + RETENTION,
            Instant::now() + TIMEOUT,
            |_| Ok(0),
            |_| DownloadPolicy::Remove,
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "runtime path is not a local directory"
        );
    }

    #[test]
    fn storage_uses_verified_bytes_and_keeps_codex_active_or_in_transfer() {
        let scratch = Scratch::new();
        let runtime = Runtimes::default();
        let request = fixture_archive("http://127.0.0.1:1/unused", b"verified archive");
        let path = scratch.write_archive(&request.entry, b"verified archive");
        fs::write(path.with_file_name("unknown.txt"), b"other bytes").unwrap();
        let entries = BTreeMap::from([("codex".to_owned(), request.entry)]);
        let measure = |now, active_version| {
            removable_at(
                &scratch.0,
                archive::TARGET,
                &entries,
                now,
                Instant::now() + TIMEOUT,
                |entry| {
                    runtime
                        .codex_reclaimable_bytes(&scratch.0, entry, now, || {
                            can_remove_codex(&entry.version, active_version, false).is_ok()
                        })
                        .map_err(std::io::Error::other)
                },
                |_| panic!("Codex must not be measured as a generic runtime tree"),
            )
            .unwrap()
        };
        let future = SystemTime::now() + RETENTION * 2;
        let other_version = Some(Some("codex-cli 2.0.0"));
        let empty = json!({ "bytes": 0, "providers": [] });
        assert_eq!(measure(SystemTime::now(), other_version), empty);
        assert_eq!(measure(future, Some(Some("codex-cli 1.0.0"))), empty);
        assert_eq!(
            measure(future, other_version),
            json!({ "bytes": 16, "providers": ["codex"] })
        );
        runtime.state.lock().unwrap().transfer = Some(Transfer {
            cancel: Arc::new(AtomicBool::new(false)),
            completion: Arc::new(OnceLock::new()),
            percent: 0,
            finishing: true,
        });
        assert_eq!(measure(future, other_version), empty);
    }

    #[test]
    fn removed_cache_can_be_recreated_without_touching_other_files() {
        let scratch = Scratch::new();
        let original = fixture_archive("http://127.0.0.1:1/unused", b"archive");
        let archive = scratch.write_archive(&original.entry, b"archive");
        let neighbor = archive.with_file_name("keep.txt");
        fs::write(&neighbor, b"unrecognized").unwrap();
        let future = SystemTime::now() + RETENTION * 2;
        archive::Removable::inspect(&scratch.0, &original.entry, future, true)
            .unwrap()
            .unwrap()
            .delete()
            .unwrap();
        assert!(!archive.exists());
        let (url, server) = response(200, "archive".into(), Duration::ZERO);
        let cancel = AtomicBool::new(false);
        let staged = fixture_archive(&url, b"archive")
            .receive(&scratch.0, &cancel, |_| {})
            .unwrap();
        staged.commit(&cancel).unwrap();
        server.join().unwrap();
        assert_eq!(fs::read(archive).unwrap(), b"archive");
        assert_eq!(fs::read(neighbor).unwrap(), b"unrecognized");
        assert_eq!(fs::read_dir(scratch.archive_root()).unwrap().count(), 1);
    }

    #[test]
    fn publishing_cache_does_not_replace_a_destination_created_in_the_meantime() {
        let cancel = AtomicBool::new(false);
        for version_exists in [false, true] {
            let scratch = Scratch::new();
            let marker = scratch.archive_root().join("1.0.0");
            if version_exists {
                fs::create_dir_all(&marker).unwrap();
            }
            let (url, server) = response(200, "archive".into(), Duration::ZERO);
            let request = fixture_archive(&url, b"archive");
            let entry = request.entry.clone();
            let staged = request.receive(&scratch.0, &cancel, |_| {}).unwrap();
            if version_exists {
                let competing = scratch.write_archive(&entry, b"other contents");
                assert!(staged.commit(&cancel).is_err());
                assert_eq!(fs::read(competing).unwrap(), b"other contents");
            } else {
                fs::create_dir(&marker).unwrap();
                assert!(staged.commit(&cancel).is_err());
                assert_eq!(fs::read_dir(&marker).unwrap().count(), 0);
            }
            server.join().unwrap();
            assert_eq!(fs::read_dir(scratch.archive_root()).unwrap().count(), 1);
        }
    }
}
