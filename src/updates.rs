//! Desktop update status, stable release checks and pending relaunches.

use chrono::{DateTime, SecondsFormat, Utc};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;
use url::Url;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_RELEASE: &str = "https://api.github.com/repos/wtfjax/openrust/releases/latest";
const RELEASE_DOWNLOADS: &str = "https://github.com/wtfjax/openrust/releases/download/";
const MAX_DIAGNOSTIC_EVENTS: usize = 20;

pub struct Updates {
    state: Mutex<State>,
    restart_requested: Condvar,
}

struct State {
    release: Value,
    history: VecDeque<Value>,
    waiting_for: Option<Vec<&'static str>>,
    restarting: bool,
}

impl State {
    fn record_release(&mut self, release: Value, at: DateTime<Utc>) {
        if let Some(phase) = diagnostic_phase(&release) {
            if self.history.len() == MAX_DIAGNOSTIC_EVENTS {
                self.history.pop_front();
            }
            self.history.push_back(json!({
                "at": at.to_rfc3339_opts(SecondsFormat::Millis, true),
                "phase": phase,
                "errorCode": diagnostic_error(&release),
            }));
        }
        self.release = release;
    }

    fn snapshot(&self) -> Value {
        let mut status = self.release.clone();
        if let Some(reasons) = &self.waiting_for {
            status["idleRestart"] = json!({ "target": "relaunch", "waitingFor": reasons });
        }
        status
    }
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                release: status("idle", None, None, None),
                history: VecDeque::new(),
                waiting_for: None,
                restarting: false,
            }),
            restart_requested: Condvar::new(),
        }
    }
}

impl Updates {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> Value {
        self.lock().snapshot()
    }

    pub(crate) fn diagnostics(&self) -> Value {
        let state = self.lock();
        let available = state.release["availableVersion"]
            .as_str()
            .and_then(|value| Version::parse(value).ok())
            .map(|version| format!("{}.{}.{}", version.major, version.minor, version.patch));
        let checked_at = state.release["checkedAt"]
            .as_str()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.to_utc().to_rfc3339_opts(SecondsFormat::Millis, true));
        json!({
            "phase": diagnostic_phase(&state.release),
            "currentVersion": CURRENT_VERSION,
            "availableVersion": available,
            "progress": state.release["progress"].as_f64().filter(|value| (0.0..=100.0).contains(value)),
            "checkedAt": checked_at,
            "errorCode": diagnostic_error(&state.release),
            "history": state.history,
        })
    }

    pub fn schedule_relaunch(&self, target: &Value, emit: impl Fn(Value)) -> Result<Value, String> {
        match target.as_str() {
            Some("relaunch") => {}
            Some("update") => return Err("No OpenRust update is ready to install.".into()),
            _ => return Err("A restart target is required.".into()),
        }
        let mut state = self.lock();
        if state.restarting {
            return Err(crate::idle_restart::ALREADY_RESTARTING.into());
        }
        if state.waiting_for.is_none() {
            state.waiting_for = Some(Vec::new());
            emit(state.snapshot());
            self.restart_requested.notify_one();
        }
        Ok(state.snapshot())
    }

    pub fn cancel_relaunch(&self, emit: impl Fn(Value)) -> Result<Value, String> {
        let mut state = self.lock();
        if state.restarting {
            return Err(crate::idle_restart::ALREADY_RESTARTING.into());
        }
        if state.waiting_for.take().is_some() {
            emit(state.snapshot());
        }
        Ok(state.snapshot())
    }

    pub fn wait_for_relaunch(&self) {
        drop(
            self.restart_requested
                .wait_while(self.lock(), |state| {
                    state.waiting_for.is_none() || state.restarting
                })
                .unwrap_or_else(|e| e.into_inner()),
        );
    }

    pub fn advance_relaunch(
        &self,
        immediately: bool,
        readiness: impl FnOnce() -> Vec<&'static str>,
        emit: impl Fn(Value),
    ) -> Result<(Value, bool), String> {
        let mut state = self.lock();
        if state.restarting && immediately {
            return Err(crate::idle_restart::ALREADY_RESTARTING.into());
        }
        if state.restarting || state.waiting_for.is_none() {
            return Ok((state.snapshot(), false));
        }
        let mut reasons = if immediately { Vec::new() } else { readiness() };
        if !immediately && state.release["phase"] == "checking" {
            reasons.push("update-operation");
        }
        let restart = reasons.is_empty();
        if restart || state.waiting_for.as_ref() != Some(&reasons) {
            state.waiting_for = Some(reasons);
            state.restarting = restart;
            emit(state.snapshot());
        }
        Ok((state.snapshot(), restart))
    }

    pub fn check(&self, emit: impl Fn(Value)) -> Value {
        self.check_with(LATEST_RELEASE, CURRENT_VERSION, emit)
    }

    pub fn download(&self) -> Result<Value, String> {
        let state = self.lock();
        let reason = if state.restarting {
            crate::idle_restart::ALREADY_RESTARTING
        } else if state.release["phase"] == "checking" {
            "Wait for the OpenRust release check to finish."
        } else if state.release["latestReleaseVersion"].is_string() {
            state.release["message"]
                .as_str()
                .unwrap_or("This OpenRust release has no downloadable update.")
        } else if state.release["checkedAt"].is_null() || state.release["phase"] == "error" {
            "Check for OpenRust releases before downloading an update."
        } else {
            "No newer stable OpenRust release is available."
        };
        Err(reason.into())
    }

    fn check_with(&self, endpoint: &str, current: &str, emit: impl Fn(Value)) -> Value {
        {
            let mut state = self.lock();
            if state.restarting || state.release["phase"] == "checking" {
                return state.snapshot();
            }
            let previous_check = state.release["checkedAt"].as_str();
            let checking = status("checking", previous_check, None, None);
            state.record_release(checking, Utc::now());
            emit(state.snapshot());
        }

        let result = fetch_latest(endpoint).and_then(|latest| {
            let installed = Version::parse(current).map_err(|_| "Invalid OpenRust version.")?;
            Ok(latest.map(|release| (release.version.cmp_precedence(&installed).is_gt(), release)))
        });
        let finished_at = Utc::now();
        let checked_at = finished_at.to_rfc3339_opts(SecondsFormat::Millis, true);
        let next = match result {
            Ok(Some((true, release))) => status(
                "idle",
                Some(&checked_at),
                Some(&release.version.to_string()),
                Some(release.artifacts.download_blocker()),
            ),
            Ok(Some((false, _))) => status("up-to-date", Some(&checked_at), None, None),
            Ok(None) => status(
                "idle",
                Some(&checked_at),
                None,
                Some("No stable OpenRust release has been published yet."),
            ),
            Err(message) => status("error", Some(&checked_at), None, Some(message)),
        };

        let mut state = self.lock();
        state.record_release(next, finished_at);
        emit(state.snapshot());
        state.snapshot()
    }
}

fn diagnostic_phase(release: &Value) -> Option<&str> {
    release["phase"].as_str().filter(|phase| {
        matches!(
            *phase,
            "idle"
                | "checking"
                | "available"
                | "downloading"
                | "ready"
                | "installing"
                | "up-to-date"
                | "error"
                | "unsupported"
        )
    })
}

fn diagnostic_error(release: &Value) -> Option<&str> {
    release["errorCode"]
        .as_str()
        .filter(|code| matches!(*code, "check_failed" | "download_failed" | "install_failed"))
}

fn status(
    phase: &str,
    checked_at: Option<&str>,
    latest_release_version: Option<&str>,
    message: Option<&str>,
) -> Value {
    json!({
        "phase": phase,
        "currentVersion": CURRENT_VERSION,
        "availableVersion": Value::Null,
        "progress": Value::Null,
        "checkedAt": checked_at,
        "message": message,
        "errorCode": (phase == "error").then_some("check_failed"),
        "latestReleaseVersion": latest_release_version,
    })
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Value>,
}

struct PublishedRelease {
    version: Version,
    artifacts: ArtifactMetadata,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    state: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

enum ArtifactMetadata {
    NoAssets,
    Invalid,
    NoChecksum,
    Checksummed,
}

impl ArtifactMetadata {
    fn download_blocker(&self) -> &'static str {
        match self {
            Self::NoAssets => "This OpenRust release has no uploaded artifacts.",
            Self::Invalid => "This OpenRust release contains invalid artifact metadata.",
            Self::NoChecksum => {
                "This OpenRust release provides no SHA-256 checksum for its artifacts."
            }
            Self::Checksummed => "OpenRust has no trusted updater configured for this release.",
        }
    }
}

fn artifact_metadata(tag: &str, assets: Vec<Value>) -> ArtifactMetadata {
    let mut names = HashSet::new();
    let mut checksummed = false;
    for asset in assets {
        // GitHub can leave an empty placeholder when an asset upload fails.
        if asset["state"] == "starter" {
            continue;
        }
        let Ok(asset) = serde_json::from_value::<ReleaseAsset>(asset) else {
            return ArtifactMetadata::Invalid;
        };
        if asset.state != "uploaded"
            || asset.size == 0
            || asset.name.trim().is_empty()
            || matches!(asset.name.as_str(), "." | "..")
            || asset
                .name
                .chars()
                .any(|c| c == '/' || c == '\\' || c.is_control())
        {
            return ArtifactMetadata::Invalid;
        }
        let mut source = Url::parse(RELEASE_DOWNLOADS).expect("OpenRust release downloads URL");
        source
            .path_segments_mut()
            .expect("HTTPS URL")
            .pop_if_empty()
            .extend([tag, asset.name.as_str()]);
        if Url::parse(&asset.browser_download_url).ok().as_ref() != Some(&source)
            || !names.insert(asset.name)
        {
            return ArtifactMetadata::Invalid;
        }
        if let Some(digest) = asset.digest {
            let hex = digest.strip_prefix("sha256:").unwrap_or_default();
            if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return ArtifactMetadata::Invalid;
            }
            checksummed = true;
        }
    }
    if checksummed {
        // A digest delivered by GitHub describes integrity. OpenRust has no signing or update policy.
        ArtifactMetadata::Checksummed
    } else if names.is_empty() {
        ArtifactMetadata::NoAssets
    } else {
        ArtifactMetadata::NoChecksum
    }
}

fn fetch_latest(endpoint: &str) -> Result<Option<PublishedRelease>, &'static str> {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(10)))
        .max_redirects(0)
        .http_status_as_error(false)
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
        .map_err(|_| "Could not contact GitHub to check for OpenRust releases.")?;
    match response.status().as_u16() {
        200 => {}
        404 => return Ok(None),
        _ => return Err("GitHub did not answer the OpenRust release check."),
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()
        .map_err(|_| "Could not read the OpenRust release metadata.")?;
    let invalid = "GitHub returned invalid OpenRust release metadata.";
    let release: Release = serde_json::from_str(&body).map_err(|_| invalid)?;
    let tag = release
        .tag_name
        .strip_prefix('v')
        .unwrap_or(&release.tag_name);
    let version = Version::parse(tag).map_err(|_| invalid)?;
    if release.draft || release.prerelease || !version.pre.is_empty() {
        return Err(invalid);
    }
    Ok(Some(PublishedRelease {
        version,
        artifacts: artifact_metadata(&release.tag_name, release.assets),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::channel;
    use std::thread;

    fn fixture(code: u16, body: impl Into<String>) -> (String, thread::JoinHandle<()>) {
        let body = body.into();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/releases/latest", server.local_addr().unwrap());
        let worker = thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut lines = BufReader::new(&stream).lines();
            assert_eq!(
                lines.next().unwrap().unwrap(),
                "GET /releases/latest HTTP/1.1"
            );
            for line in lines {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 {code} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        (endpoint, worker)
    }

    #[test]
    fn reports_a_newer_release_without_an_installable_update() {
        let updates = Updates::default();
        let (url, server) = fixture(
            200,
            r#"{"tag_name":"v1.10.0","draft":false,"prerelease":false,"assets":[]}"#,
        );
        assert_eq!(updates.status()["phase"], "idle");
        assert_eq!(updates.status()["checkedAt"], Value::Null);
        let (events, receive) = channel();
        let next = updates.check_with(&url, "1.9.9", |state| events.send(state).unwrap());
        server.join().unwrap();

        assert_eq!(receive.try_recv().unwrap()["phase"], "checking");
        assert_eq!(receive.try_recv().unwrap(), next);
        assert!(receive.try_recv().is_err());
        assert_eq!(updates.status(), next);
        assert_eq!(next["phase"], "idle");
        assert_eq!(next["latestReleaseVersion"], "1.10.0");
        assert_eq!(next["availableVersion"], Value::Null);
        assert_eq!(next["errorCode"], Value::Null);
        assert!(chrono::DateTime::parse_from_rfc3339(next["checkedAt"].as_str().unwrap()).is_ok());
        let diagnostics = updates.diagnostics();
        assert_eq!(diagnostics["phase"], "idle");
        assert_eq!(diagnostics["checkedAt"], next["checkedAt"]);
        assert_eq!(diagnostics["availableVersion"], Value::Null);
        assert_eq!(diagnostics["history"][0]["phase"], "checking");
        assert_eq!(
            diagnostics["history"][1],
            json!({ "at": next["checkedAt"], "phase": "idle", "errorCode": null })
        );
        assert!(diagnostics.get("latestReleaseVersion").is_none());
        assert_eq!(
            updates.download().unwrap_err(),
            "This OpenRust release has no uploaded artifacts."
        );
    }

    #[test]
    fn diagnostics_keep_only_the_latest_safe_update_events() {
        let updates = Updates::default();
        assert_eq!(updates.diagnostics()["history"], json!([]));
        let private = "fixture-token@example.test";
        let first_second = 1_765_000_000;
        {
            let mut state = updates.lock();
            for offset in 0..25 {
                let at = DateTime::from_timestamp(first_second + offset, 0).unwrap();
                let mut entry = status("error", None, None, Some(private));
                entry["url"] = json!("https://example.test/private");
                entry["path"] = json!(r"C:\private\updater.log");
                state.record_release(entry, at);
            }
            let at = DateTime::from_timestamp(first_second + 25, 0).unwrap();
            let entry = json!({
                "phase": "up-to-date",
                "currentVersion": private,
                "availableVersion": "2.0.0+fixture-token",
                "checkedAt": private,
                "progress": 120,
                "errorCode": private,
                "message": private,
            });
            state.record_release(entry, at);
        }
        let report = updates.diagnostics();
        let history = report["history"].as_array().unwrap();
        assert_eq!(history.len(), 20);
        let start = DateTime::from_timestamp(first_second + 6, 0)
            .unwrap()
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        assert_eq!(
            history[0],
            json!({ "at": start, "phase": "error", "errorCode": "check_failed" })
        );
        assert_eq!(history[19]["phase"], "up-to-date");
        assert_eq!(history[19]["errorCode"], Value::Null);
        assert_eq!(report["currentVersion"], CURRENT_VERSION);
        assert_eq!(report["availableVersion"], "2.0.0");
        assert_eq!(report["checkedAt"], Value::Null);
        assert_eq!(report["errorCode"], Value::Null);
        assert_eq!(report["progress"], Value::Null);
        let serialized = report.to_string();
        for segment in [
            "fixture-token",
            "https://",
            "private",
            "updater.log",
            "message",
        ] {
            assert!(!serialized.contains(segment));
        }
    }

    fn checked_artifacts(updates: &Updates, assets: Vec<Value>) -> Value {
        let (endpoint, server) = fixture(
            200,
            json!({"tag_name":"v2.0.0","draft":false,"prerelease":false,"assets":assets})
                .to_string(),
        );
        let checked = updates.check_with(&endpoint, "1.0.0", |_| {});
        server.join().unwrap();
        assert_eq!(checked["latestReleaseVersion"], "2.0.0");
        assert_eq!(checked["availableVersion"], Value::Null);
        assert_eq!(checked["progress"], Value::Null);
        checked
    }

    fn artifact_fixture() -> Value {
        let fake_file = b"OpenRust fixture only";
        json!({
            "name": "fixture.txt",
            "state": "uploaded",
            "size": fake_file.len(),
            "browser_download_url": format!("{RELEASE_DOWNLOADS}v2.0.0/fixture.txt"),
            "digest": format!("sha256:{:x}", Sha256::digest(fake_file)),
        })
    }

    #[test]
    fn a_checksum_is_not_an_installable_update_and_download_does_not_change_status() {
        let updates = Updates::default();
        updates
            .schedule_relaunch(&json!("relaunch"), |_| {})
            .unwrap();
        let checked = checked_artifacts(&updates, vec![artifact_fixture()]);
        assert_eq!(
            updates.download().unwrap_err(),
            "OpenRust has no trusted updater configured for this release."
        );
        assert_eq!(updates.status(), checked);
        assert_eq!(checked["idleRestart"]["target"], "relaunch");

        let (url, server) = fixture(404, "{}");
        updates.check_with(&url, "1.0.0", |_| {});
        server.join().unwrap();
        assert_eq!(
            updates.download().unwrap_err(),
            "No newer stable OpenRust release is available."
        );
    }

    #[test]
    fn absent_checksums_and_upload_placeholders_are_distinguished() {
        let updates = Updates::default();
        let mut no_checksum = artifact_fixture();
        no_checksum["digest"] = Value::Null;
        let checked = checked_artifacts(&updates, vec![no_checksum]);
        assert_eq!(
            updates.download().unwrap_err(),
            "This OpenRust release provides no SHA-256 checksum for its artifacts."
        );
        assert_eq!(updates.status(), checked);
        checked_artifacts(&updates, vec![json!({"state":"starter"})]);
        assert_eq!(
            updates.download().unwrap_err(),
            "This OpenRust release has no uploaded artifacts."
        );
    }

    #[test]
    fn malformed_and_ambiguous_artifacts_are_reported_without_hiding_the_release() {
        let updates = Updates::default();
        for (field, value) in [
            ("digest", json!("sha256:badhash")),
            ("digest", json!(42)),
            ("size", json!(0)),
            ("name", json!("../fixture.txt")),
            (
                "browser_download_url",
                json!("https://example.invalid/fixture.txt"),
            ),
            (
                "browser_download_url",
                json!(format!("{RELEASE_DOWNLOADS}v9.0.0/fixture.txt")),
            ),
        ] {
            let mut asset = artifact_fixture();
            asset[field] = value;
            let checked = checked_artifacts(&updates, vec![asset]);
            assert_eq!(
                updates.download().unwrap_err(),
                "This OpenRust release contains invalid artifact metadata."
            );
            assert_eq!(updates.status(), checked);
        }
        checked_artifacts(&updates, vec![artifact_fixture(), artifact_fixture()]);
        assert_eq!(
            updates.download().unwrap_err(),
            "This OpenRust release contains invalid artifact metadata."
        );
    }

    #[test]
    fn equal_or_older_releases_are_up_to_date() {
        for (code, body) in [
            (
                200,
                r#"{"tag_name":"v1.9.8","draft":false,"prerelease":false}"#,
            ),
            (
                200,
                r#"{"tag_name":"v1.9.9+build.2","draft":false,"prerelease":false}"#,
            ),
        ] {
            let (url, server) = fixture(code, body);
            let status = Updates::default().check_with(&url, "1.9.9+build.1", |_| {});
            server.join().unwrap();
            assert_eq!(status["phase"], "up-to-date");
            assert_eq!(status["availableVersion"], Value::Null);
            assert_eq!(status["latestReleaseVersion"], Value::Null);
        }
    }

    #[test]
    fn errors_do_not_advertise_a_release_and_a_later_check_can_recover() {
        let updates = Updates::default();
        for (code, body) in [
            (403, "{}"),
            (500, "{}"),
            (200, "not json"),
            (
                200,
                r#"{"tag_name":"today","draft":false,"prerelease":false}"#,
            ),
            (
                200,
                r#"{"tag_name":"v2.0.0-beta.1","draft":false,"prerelease":true}"#,
            ),
        ] {
            let (url, server) = fixture(code, body);
            let status = updates.check_with(&url, "1.9.9", |_| {});
            server.join().unwrap();
            assert_eq!(status["phase"], "error");
            assert_eq!(status["errorCode"], "check_failed");
            assert_eq!(status["latestReleaseVersion"], Value::Null);
        }
        let (url, server) = fixture(404, "{}");
        let status = updates.check_with(&url, "1.9.9", |_| {});
        server.join().unwrap();
        assert_eq!(status["phase"], "idle");
        assert_eq!(status["errorCode"], Value::Null);
        assert_eq!(status["latestReleaseVersion"], Value::Null);
        assert!(status["message"].as_str().unwrap().contains("No stable"));
    }

    #[test]
    fn relaunch_waits_for_work_and_can_be_cancelled_without_changing_release_status() {
        let updates = Updates::default();
        let (events, receive) = channel();
        let emit = |state| events.send(state).unwrap();
        let before = updates.status();
        let request = updates.schedule_relaunch(&json!("relaunch"), emit).unwrap();
        assert_eq!(request["idleRestart"]["target"], "relaunch");
        assert_eq!(receive.try_recv().unwrap(), request);
        let (busy, restart) = updates
            .advance_relaunch(false, || vec!["agent-turn", "queued-delivery"], emit)
            .unwrap();
        assert!(!restart);
        assert_eq!(
            busy["idleRestart"]["waitingFor"],
            json!(["agent-turn", "queued-delivery"])
        );
        assert_eq!(receive.try_recv().unwrap(), busy);
        assert_eq!(updates.cancel_relaunch(emit).unwrap(), before);
        assert_eq!(receive.try_recv().unwrap(), before);
        assert!(!updates.advance_relaunch(false, Vec::new, emit).unwrap().1);
        assert!(receive.try_recv().is_err());
    }

    #[test]
    fn a_release_check_and_an_unsupported_install_keep_the_same_pending_relaunch() {
        let updates = Updates::default();
        let scheduled = updates
            .schedule_relaunch(&json!("relaunch"), |_| {})
            .unwrap();
        let (url, server) = fixture(404, "{}");
        let checked = updates.check_with(&url, CURRENT_VERSION, |snapshot| {
            assert_eq!(snapshot["idleRestart"], scheduled["idleRestart"]);
        });
        server.join().unwrap();
        assert!(updates.schedule_relaunch(&json!("update"), |_| {}).is_err());
        assert_eq!(updates.status(), checked);
        assert_eq!(checked["availableVersion"], Value::Null);
    }

    #[test]
    fn explicit_restart_now_only_advances_a_pending_relaunch() {
        let updates = Updates::default();
        let readiness = || panic!("an explicit restart skips waiting");
        assert!(!updates.advance_relaunch(true, readiness, |_| {}).unwrap().1);
        updates
            .schedule_relaunch(&json!("relaunch"), |_| {})
            .unwrap();
        assert!(updates.advance_relaunch(true, readiness, |_| {}).unwrap().1);
        assert!(updates.advance_relaunch(true, readiness, |_| {}).is_err());
        assert!(updates.cancel_relaunch(|_| {}).is_err());
    }

    #[test]
    fn idle_transition_hands_off_relaunch_once() {
        let updates = Updates::default();
        updates
            .schedule_relaunch(&json!("relaunch"), |_| {})
            .unwrap();
        let (waiting, restart) = updates
            .advance_relaunch(false, || vec!["workflow-run"], |_| {})
            .unwrap();
        assert!(!restart);
        assert_eq!(
            waiting["idleRestart"]["waitingFor"],
            json!(["workflow-run"])
        );
        let (ready, restart) = updates.advance_relaunch(false, Vec::new, |_| {}).unwrap();
        assert!(restart);
        assert_eq!(ready["idleRestart"]["waitingFor"], json!([]));
        assert!(!updates.advance_relaunch(false, Vec::new, |_| {}).unwrap().1);
    }
}
