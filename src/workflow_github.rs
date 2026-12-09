//! Read repository options with the local Windows credential for workflow GitHub requests.

use serde_json::{Value, json};
use std::time::Duration;

mod last_event;

const API: &str = "https://api.github.com";
const PAGE_SIZE: usize = 100;
const OPTION_LIMIT: usize = 500;
const BODY_LIMIT: u64 = 2 * 1024 * 1024;
const DISCONNECTED: &str = "Connect GitHub on the computer that runs this workflow.";
const UNREACHABLE: &str = "OpenRust could not reach GitHub.";
const INVALID_RESPONSE: &str = "GitHub returned invalid repository options.";

fn repository_name(input: &Value) -> Option<&str> {
    let name = input.get("repository")?.as_str()?;
    valid_repository(name).then_some(name)
}

fn valid_repository(name: &str) -> bool {
    let Some((owner, repo)) = name.split_once('/') else {
        return false;
    };
    let owner_ok = owner.len() <= 39
        && owner
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && owner
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-');
    let repo_ok = (1..=100).contains(&repo.len())
        && !matches!(repo, "." | "..")
        && repo
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
    owner_ok && repo_ok
}

#[cfg(windows)]
fn stored_token() -> Result<Option<String>, String> {
    use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
    use windows_sys::Win32::Security::Credentials::{
        CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
    };

    const UNREADABLE: &str = "The local GitHub credential could not be read.";
    let target: Vec<u16> = "OpenRust/workflow-github"
        .encode_utf16()
        .chain([0])
        .collect();
    let mut credential = std::ptr::null_mut::<CREDENTIALW>();
    // CredReadW allocates the credential and its fields as a single block.
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
        return if unsafe { GetLastError() } == ERROR_NOT_FOUND {
            Ok(None)
        } else {
            Err(UNREADABLE.into())
        };
    }
    // A generic credential saved with Credential Manager has a UTF-16LE password.
    let credential = std::ptr::NonNull::new(credential).ok_or(UNREADABLE)?;
    let entry = unsafe { credential.as_ref() };
    let token = if entry.CredentialBlob.is_null() || entry.CredentialBlobSize == 0 {
        None
    } else {
        let blob = unsafe {
            std::slice::from_raw_parts(entry.CredentialBlob, entry.CredentialBlobSize as usize)
        };
        decode_credential(blob)
    };
    unsafe { CredFree(credential.as_ptr().cast()) };
    token.map(Some).ok_or_else(|| UNREADABLE.into())
}

#[cfg(any(windows, test))]
fn decode_credential(blob: &[u8]) -> Option<String> {
    if blob.is_empty() || !blob.len().is_multiple_of(2) {
        return None;
    }
    blob.chunks_exact(2)
        .map(|pair| match pair {
            [byte, 0] if byte.is_ascii_graphic() => Some(char::from(*byte)),
            _ => None,
        })
        .collect()
}

#[cfg(not(windows))]
fn stored_token() -> Result<Option<String>, String> {
    Ok(None)
}

fn label(value: &Value) -> Option<Value> {
    let name = value.get("name")?.as_str()?;
    let color = value.get("color")?.as_str()?;
    (!name.is_empty()
        && name.encode_utf16().count() <= 100
        && color.len() == 6
        && color.bytes().all(|c| c.is_ascii_hexdigit()))
    .then(|| json!({ "name": name, "color": color }))
}

fn assignee(value: &Value) -> Option<Value> {
    let login = value.get("login")?.as_str()?;
    (!login.is_empty() && login.encode_utf16().count() <= 39).then(|| json!(login))
}

fn client_config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .build();
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .max_redirects(0)
        .http_status_as_error(false)
        .tls_config(tls)
}

fn pages(
    agent: &ureq::Agent,
    endpoint: &str,
    token: &str,
    decode: fn(&Value) -> Option<Value>,
) -> Result<Vec<Value>, String> {
    let mut options = Vec::new();
    for page in 1..=OPTION_LIMIT.div_ceil(PAGE_SIZE) {
        let mut response = agent
            .get(format!("{endpoint}?per_page={PAGE_SIZE}&page={page}"))
            .header("Accept", "application/vnd.github+json")
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", "OpenRust")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .call()
            .map_err(|_| UNREACHABLE)?;
        let status = response.status();
        if !status.is_success() {
            let message = match status.as_u16() {
                401 => DISCONNECTED,
                403 if response
                    .headers()
                    .get("x-ratelimit-remaining")
                    .is_some_and(|v| v == "0") =>
                {
                    "GitHub has limited requests for this credential."
                }
                403 | 404 | 410 => "The GitHub credential cannot access this repository.",
                429 => "GitHub has limited requests for this credential.",
                500..=599 => UNREACHABLE,
                _ => "GitHub refused the repository options request.",
            };
            return Err(message.into());
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(BODY_LIMIT)
            .read_to_vec()
            .map_err(|_| INVALID_RESPONSE)?;
        let items: Vec<Value> = serde_json::from_slice(&body).map_err(|_| INVALID_RESPONSE)?;
        let decoded = items
            .iter()
            .map(decode)
            .collect::<Option<Vec<_>>>()
            .ok_or(INVALID_RESPONSE)?;
        let remaining = OPTION_LIMIT - options.len();
        options.extend(decoded.into_iter().take(remaining));
        if items.len() < PAGE_SIZE || options.len() == OPTION_LIMIT {
            break;
        }
    }
    Ok(options)
}

fn options(
    input: &Value,
    server: Option<&Value>,
    load_token: impl FnOnce() -> Result<Option<String>, String>,
    api: &str,
    agent: &ureq::Agent,
) -> Result<Value, String> {
    if server.is_some_and(|id| id.as_str() != Some(crate::ob::LOCAL_SERVER)) {
        return Err("GitHub repository options are only available on the local server.".into());
    }
    let repository = repository_name(input).ok_or("Invalid GitHub repository.")?;
    let token = load_token()?.ok_or(DISCONNECTED)?;
    let endpoint = format!("{api}/repos/{repository}");
    let labels = pages(agent, &format!("{endpoint}/labels"), &token, label)?;
    let people = pages(agent, &format!("{endpoint}/assignees"), &token, assignee)?;
    Ok(json!({ "labels": labels, "people": people }))
}

pub(crate) fn handle(
    store: &crate::store::Store,
    channel: &str,
    input: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    Some(match channel {
        // coverage-partial: workflows:github-options — consulta local com credencial do Windows; faltam conector GitHub App, catálogo e servidores remotos
        "workflows:github-options" => {
            let agent = client_config().https_only(true).build().into();
            options(input, server, stored_token, API, &agent)
        }
        // coverage-partial: workflows:github-run-last-event — recupera o mesmo pedido gravado localmente; novos eventos exigem o conector GitHub.
        "workflows:github-run-last-event" => last_event::get(store, input, server),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Instant;

    const TOKEN: &str = "synthetic-workflow-token";

    fn query(replies: Vec<(&'static str, &'static str, Value)>) -> Result<Value, String> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let fixture = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            for (path, status, body) in replies {
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "Missing request for {path}");
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("{error}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = BufReader::new(&mut socket);
                let mut line = String::new();
                request.read_line(&mut line).unwrap();
                assert_eq!(
                    line.trim_end(),
                    format!("GET /repos/Octo/app/{path} HTTP/1.1")
                );
                let mut headers = Vec::new();
                for line in request.lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    headers.push(line.to_ascii_lowercase());
                }
                assert!(headers.contains(&format!("authorization: bearer {TOKEN}")));
                assert!(headers.contains(&"x-github-api-version: 2022-11-28".to_owned()));
                let body = body.to_string();
                write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let agent = client_config()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .into();
        let result = options(
            &json!({ "repository": "Octo/app", "token": "must-not-be-sent" }),
            Some(&json!("local")),
            || Ok(Some(TOKEN.to_owned())),
            &api,
            &agent,
        );
        fixture.join().unwrap();
        result
    }

    #[test]
    fn loads_multiple_pages_and_shapes_the_contract() {
        let mut replies = Vec::new();
        for path in [
            "labels?per_page=100&page=1",
            "labels?per_page=100&page=2",
            "labels?per_page=100&page=3",
            "labels?per_page=100&page=4",
            "labels?per_page=100&page=5",
        ] {
            replies.push((
                path,
                "200 OK",
                json!(vec![
                    json!({
                        "name": "ready", "color": "AA0055", "description": "omitted"
                    });
                    PAGE_SIZE
                ]),
            ));
        }
        replies.push((
            "assignees?per_page=100&page=1",
            "200 OK",
            json!([{ "login": "octocat", "id": 42 }]),
        ));
        let result = query(replies).unwrap();
        assert_eq!(result["labels"].as_array().unwrap().len(), OPTION_LIMIT);
        assert_eq!(
            result["labels"][0],
            json!({ "name": "ready", "color": "AA0055" })
        );
        assert_eq!(result["people"], json!(["octocat"]));
    }

    #[test]
    fn empty_options_are_success_but_rejected_credentials_are_disconnected() {
        assert_eq!(
            query(vec![
                ("labels?per_page=100&page=1", "200 OK", json!([])),
                ("assignees?per_page=100&page=1", "200 OK", json!([])),
            ]),
            Ok(json!({ "labels": [], "people": [] }))
        );
        for (status, body, message) in [
            (
                "401 Unauthorized",
                json!({ "message": TOKEN }),
                DISCONNECTED,
            ),
            (
                "404 Not Found",
                json!({ "message": TOKEN }),
                "The GitHub credential cannot access this repository.",
            ),
            (
                "503 Service Unavailable",
                json!({ "message": TOKEN }),
                UNREACHABLE,
            ),
            (
                "200 OK",
                json!([{ "name": "ready", "color": "wrong" }]),
                INVALID_RESPONSE,
            ),
        ] {
            assert_eq!(
                query(vec![("labels?per_page=100&page=1", status, body)]),
                Err(message.to_owned())
            );
        }
    }

    #[test]
    fn validates_scope_and_repository_before_loading_the_credential() {
        let agent = client_config().proxy(None).build().into();
        let api = "http://127.0.0.1:1";
        let valid = json!({ "repository": "Octo-org/my.repo_2" });
        assert_eq!(repository_name(&valid), Some("Octo-org/my.repo_2"));
        assert!(options(&valid, Some(&json!("remote")), || panic!(), api, &agent).is_err());
        for invalid in [
            "just-repo",
            "../octo/app",
            "octo/..",
            "octo/a?b",
            "octo/%2e",
        ] {
            let input = json!({ "repository": invalid });
            assert_eq!(
                options(&input, None, || panic!(), api, &agent),
                Err("Invalid GitHub repository.".to_owned())
            );
        }
        assert_eq!(
            options(&valid, None, || Ok(None), api, &agent),
            Err(DISCONNECTED.to_owned())
        );
    }

    #[test]
    fn decodes_a_synthetic_windows_password() {
        let bytes: Vec<u8> = TOKEN.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_credential(&bytes).as_deref(), Some(TOKEN));
        assert_eq!(decode_credential(&[b'a', 0, b'\n']), None);
        assert_eq!(decode_credential(&[b'\n', 0]), None);
    }
}
