//! Read-only managed-runtime catalog and local storage measurement.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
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
}

#[derive(Default)]
struct State {
    revision: u64,
    codex: Option<CatalogEntry>,
}

impl Runtimes {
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

fn snapshot(pinned: &Catalog, target: Option<&str>, state: &State) -> Value {
    let mut entries = target
        .and_then(|id| pinned.entries.get(id))
        .cloned()
        .unwrap_or_default();
    if let Some(codex) = &state.codex {
        entries.insert("codex".into(), codex.clone());
    }
    let status = |runtime: &str| {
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

pub fn measure(backend: &crate::ipc::Backend, input: &Value) -> Result<Value, String> {
    let provider = input
        .as_str()
        .filter(|provider| PROVIDERS.contains(provider))
        .ok_or("Invalid managed provider.")?;
    let Some(target) = target() else {
        return Ok(json!({ "bytes": 0, "versions": 0 }));
    };
    let system = backend.detected.snapshot().is_some_and(|list| {
        list.iter()
            .any(|item| item.id == provider && item.available && item.version.is_some())
    });
    if !system && !crate::provider_use::is_off(&backend.store, provider) {
        return Ok(json!({ "bytes": 0, "versions": 0 }));
    }
    let (bytes, versions) = measure_at(
        &crate::paths::root(),
        provider,
        target,
        SystemTime::now(),
        Instant::now() + TIMEOUT,
    )
    .map_err(|error| format!("Could not measure the local provider runtime: {error}"))?;
    Ok(json!({ "bytes": bytes, "versions": versions }))
}

pub fn removable(backend: &crate::ipc::Backend) -> Result<Value, String> {
    let Some(target) = target() else {
        return Ok(json!({ "bytes": 0, "providers": [] }));
    };
    let Some(entries) = catalog()?.entries.get(target) else {
        return Ok(json!({ "bytes": 0, "providers": [] }));
    };
    let detected = backend.detected.snapshot().unwrap_or_default();
    let off = crate::provider_use::off_providers(&backend.store);
    removable_at(
        &crate::paths::root(),
        target,
        entries,
        SystemTime::now(),
        Instant::now() + TIMEOUT,
        |provider| {
            if crate::installed_cli::saved_path(&backend.store, provider).is_some() {
                return DownloadPolicy::KeepAll;
            }
            if provider == "pi"
                && ["inception", "deepseek", "openrouter"]
                    .iter()
                    .any(|id| !off.contains(*id))
            {
                return DownloadPolicy::KeepCurrent;
            }
            let system = detected
                .iter()
                .any(|item| item.id == provider && item.available && item.version.is_some());
            if off.contains(provider) || system {
                DownloadPolicy::Remove
            } else {
                DownloadPolicy::KeepCurrent
            }
        },
    )
    .map_err(|error| format!("Could not measure local provider runtimes: {error}"))
}

#[derive(Clone, Copy)]
enum DownloadPolicy {
    Remove,
    KeepCurrent,
    KeepAll,
}

fn removable_at(
    data: &Path,
    target: &str,
    entries: &BTreeMap<String, CatalogEntry>,
    now: SystemTime,
    deadline: Instant,
    policy: impl Fn(&str) -> DownloadPolicy,
) -> std::io::Result<Value> {
    let mut meter = Meter::new(deadline);
    let mut providers = Vec::new();
    for runtime in PROVIDERS.iter().copied().chain(["bun"]) {
        let Some(entry) = entries.get(runtime) else {
            continue;
        };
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

fn metadata_if_exists(path: &Path) -> std::io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn real_entry(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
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
        let mut versions = 0;
        for (path, release) in expired {
            // OpenRust has no active managed version. Keep the pinned and newest copies
            // for providers still in use, including ties and unknown version formats.
            if pinned.is_some() && (release.is_none() || release == latest) {
                continue;
            }
            self.tree(&path)?;
            versions += 1;
        }
        Ok(versions)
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
                    self.bytes = self
                        .bytes
                        .checked_add(meta.len())
                        .filter(|n| *n <= MAX_JS_INTEGER)
                        .ok_or_else(|| {
                            std::io::Error::other("storage size exceeds the supported range")
                        })?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::thread;

    fn response(code: u16, body: String, delay: Duration) -> (String, thread::JoinHandle<()>) {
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
                "HTTP/1.1 {code} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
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

    fn scratch() -> Scratch {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("openrust-runtime-{}", crate::store::new_id()));
        fs::create_dir(&path).unwrap();
        Scratch(path)
    }

    #[test]
    fn measures_only_regular_files_in_local_removable_versions() {
        let scratch = scratch();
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
        let scratch = scratch();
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
        let measure = |now, deadline| {
            removable_at(
                &scratch.0,
                "win32-x64",
                entries,
                now,
                deadline,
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
            json!({ "bytes": 67, "providers": ["codex", "grok"] })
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
        let scratch = scratch();
        let root = scratch.0.join(".openrust/provider-runtimes");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("codex"), b"not a directory").unwrap();
        let result = removable_at(
            &scratch.0,
            "win32-x64",
            &catalog().unwrap().entries["win32-x64"],
            SystemTime::now() + RETENTION,
            Instant::now() + TIMEOUT,
            |_| DownloadPolicy::Remove,
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "runtime path is not a local directory"
        );
    }
}
