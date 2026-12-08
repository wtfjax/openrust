//! Read-only checks for stable OpenRust releases.

use chrono::{SecondsFormat, Utc};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_RELEASE: &str = "https://api.github.com/repos/wtfjax/openrust/releases/latest";

pub struct Updates {
    status: Mutex<Value>,
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            status: Mutex::new(status("idle", None, None, None)),
        }
    }
}

impl Updates {
    fn lock(&self) -> MutexGuard<'_, Value> {
        self.status.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> Value {
        self.lock().clone()
    }

    pub fn check(&self, emit: impl Fn(Value)) -> Value {
        self.check_with(LATEST_RELEASE, CURRENT_VERSION, emit)
    }

    fn check_with(&self, endpoint: &str, current: &str, emit: impl Fn(Value)) -> Value {
        {
            let mut state = self.lock();
            if state["phase"] == "checking" {
                return state.clone();
            }
            let previous_check = state["checkedAt"].as_str();
            *state = status("checking", previous_check, None, None);
            emit(state.clone());
        }

        let result = fetch_latest(endpoint).and_then(|latest| {
            let installed = Version::parse(current).map_err(|_| "Invalid OpenRust version.")?;
            Ok(latest.map(|version| (version.cmp_precedence(&installed).is_gt(), version)))
        });
        let checked_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let next = match result {
            Ok(Some((true, version))) => status(
                "idle",
                Some(&checked_at),
                Some(&version.to_string()),
                Some(
                    "A newer OpenRust release was published. This build checks release metadata only.",
                ),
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
        *state = next;
        emit(state.clone());
        state.clone()
    }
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
}

fn fetch_latest(endpoint: &str) -> Result<Option<Version>, &'static str> {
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
    Ok(Some(version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::channel;
    use std::thread;

    fn fixture(code: u16, body: &'static str) -> (String, thread::JoinHandle<()>) {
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
            r#"{"tag_name":"v1.10.0","draft":false,"prerelease":false,"assets":[{"name":"setup.exe","browser_download_url":"https://example.invalid/setup.exe"}]}"#,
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
}
