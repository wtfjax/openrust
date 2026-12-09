use super::{DEFAULT_ACCOUNT, INVALID_ACCOUNT, MAX_ACCOUNTS, MISSING_ACCOUNT, valid_account_id};
use crate::store::Store;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::time::Duration;
use ureq::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
use url::Url;

const STORAGE_ERROR: &str = "The local provider account key could not be saved.";
const UNREADABLE: &str = "The local provider account key is missing or unreadable.";

pub(super) fn connect(
    store: &Store,
    input: &Value,
    check: impl FnOnce(&str, &str) -> Result<(), String>,
) -> Result<(), String> {
    let (provider, key) = super::super::parse_key(input)?;
    let account_id = match input.get("accountId") {
        Some(Value::Null) => None,
        Some(Value::String(id)) if valid_account_id(id) && id != DEFAULT_ACCOUNT => {
            Some(id.as_str())
        }
        _ => return Err(INVALID_ACCOUNT.into()),
    };
    if !cfg!(windows) {
        return Err("Secure provider key storage is unavailable on this computer.".into());
    }
    ensure_target_available(&store.db(), provider, account_id)?;
    check(provider, key)?;
    let encrypted = crate::secret::protect(key).ok_or(STORAGE_ERROR)?;
    save(store, provider, account_id, &encrypted)
}

fn ensure_target_available(
    db: &Connection,
    provider: &str,
    account_id: Option<&str>,
) -> Result<(), String> {
    if let Some(id) = account_id {
        if !super::exists(db, provider, id).map_err(|_| STORAGE_ERROR)? {
            return Err(MISSING_ACCOUNT.into());
        }
    } else {
        let count: i64 = db
            .query_row(
                "SELECT count(*) FROM provider_account_metadata
                 WHERE provider = ?1 AND account_id <> 'default'",
                [provider],
                |row| row.get(0),
            )
            .map_err(|_| STORAGE_ERROR)?;
        // Reserve a slot for the provider's default sign-in.
        if count >= (MAX_ACCOUNTS - 1) as i64 {
            return Err("This provider has reached its account limit.".into());
        }
    }
    Ok(())
}

fn save(
    store: &Store,
    provider: &str,
    account_id: Option<&str>,
    encrypted: &str,
) -> Result<(), String> {
    let activity = store.provider_activity();
    if account_id.is_some() && activity.contains_key(provider) {
        return Err(
            "Wait for active work on this provider before replacing its account key.".into(),
        );
    }
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| STORAGE_ERROR)?;
    ensure_target_available(&tx, provider, account_id)?;
    let new_id;
    let id = match account_id {
        Some(id) => {
            tx.execute(
                "UPDATE provider_account_metadata
                 SET state = 'connected', email = NULL, uses_api_key = 1
                 WHERE provider = ?1 AND account_id = ?2",
                params![provider, id],
            )
            .map_err(|_| STORAGE_ERROR)?;
            id
        }
        None => {
            new_id = format!("a{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
            tx.execute(
                "INSERT INTO provider_account_metadata (provider, account_id, state, uses_api_key)
                 VALUES (?1, ?2, 'connected', 1)",
                params![provider, new_id],
            )
            .map_err(|_| STORAGE_ERROR)?;
            &new_id
        }
    };
    tx.execute(
        "INSERT INTO provider_account_keys (provider, account_id, encrypted) VALUES (?1, ?2, ?3)
         ON CONFLICT(provider, account_id) DO UPDATE SET encrypted = excluded.encrypted",
        params![provider, id, encrypted],
    )
    .map_err(|_| STORAGE_ERROR)?;
    tx.commit().map_err(|_| STORAGE_ERROR.into())
}

pub(super) fn open(db: &Connection, provider: &str, account_id: &str) -> Result<String, String> {
    let encrypted: String = db
        .query_row(
            "SELECT keys.encrypted FROM provider_account_keys keys
             JOIN provider_account_metadata metadata USING (provider, account_id)
             WHERE provider = ?1 AND account_id = ?2
               AND metadata.state = 'connected' AND metadata.uses_api_key = 1",
            params![provider, account_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| UNREADABLE)?
        .ok_or(UNREADABLE)?;
    cfg!(windows)
        .then(|| crate::secret::unprotect(&encrypted))
        .flatten()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| UNREADABLE.into())
}

pub(super) fn preview_keys(db: &Connection) -> Vec<String> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let Ok(mut keys) = db.prepare("SELECT encrypted FROM provider_account_keys") else {
        return Vec::new();
    };
    keys.query_map([], |row| row.get::<_, String>(0))
        .map(|rows| {
            rows.filter_map(Result::ok)
                .filter_map(|key| crate::secret::unprotect(&key))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn check(provider: &str, key: &str) -> Result<(), String> {
    let (base, headers) = request(provider, key)?;
    probe(&base, &headers)
}

fn request(provider: &str, key: &str) -> Result<(Url, HeaderMap), String> {
    let mut headers = HeaderMap::new();
    let header = |value: &str| {
        let mut value = HeaderValue::from_str(value)
            .map_err(|_| "The provider key has an invalid HTTP header value.")?;
        value.set_sensitive(true);
        Ok::<_, String>(value)
    };
    let base = match provider {
        "codex" => {
            headers.insert(AUTHORIZATION, header(&format!("Bearer {key}"))?);
            "https://api.openai.com/v1"
        }
        "claude" => {
            headers.insert("x-api-key", header(key)?);
            headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
            "https://api.anthropic.com/v1?limit=1"
        }
        _ => return Err("Account keys are not supported for this provider in OpenRust.".into()),
    };
    Ok((Url::parse(base).expect("constant provider URL"), headers))
}

fn probe(base: &Url, headers: &HeaderMap) -> Result<(), String> {
    use crate::providers::openai::{ProbeError, get_models};
    get_models(base, headers, Duration::from_secs(15))
        .map(|_| ())
        .map_err(|error| match error {
            ProbeError::Refused => "The provider refused the account key.".into(),
            _ => "OpenRust could not verify the account key with the provider.".into(),
        })
}

pub(super) fn supports(provider: &str) -> bool {
    matches!(provider, "codex" | "claude")
}

pub(super) fn default_key_route(provider: &str) -> bool {
    let variables = crate::host_settings::provider_variables(provider);
    match provider {
        "codex" => crate::server_admin::codex_overrides(&variables).is_empty(),
        "claude" => {
            const OVERRIDES: &[&str] = &[
                "ANTHROPIC_BASE_URL",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_USE_BEDROCK",
                "CLAUDE_CODE_USE_VERTEX",
                "CLAUDE_CODE_USE_FOUNDRY",
            ];
            !OVERRIDES.iter().any(|name| {
                variables
                    .iter()
                    .any(|(key, value)| key.eq_ignore_ascii_case(name) && !value.trim().is_empty())
                    || std::env::var_os(name).is_some_and(|value| !value.is_empty())
            })
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(windows)]
    #[test]
    fn check_failure_and_failed_write_preserve_the_account_and_key() {
        let store = Store::memory();
        let input = json!({ "provider": "codex", "accountId": null, "key": "fixture-codex-key" });
        assert!(connect(&store, &input, |_, _| Err("Refused.".into())).is_err());
        assert_eq!(
            super::super::list(&store, &json!("all")).unwrap()["providers"],
            json!([])
        );
        connect(&store, &input, |provider, key| {
            assert_eq!((provider, key), ("codex", "fixture-codex-key"));
            Ok(())
        })
        .unwrap();
        let accounts = super::super::list(&store, &json!("all")).unwrap();
        let id = accounts["providers"][0]["accounts"][0]["id"]
            .as_str()
            .unwrap();
        assert!(valid_account_id(id));
        assert_eq!(
            accounts["providers"][0]["accounts"][0]["state"],
            "connected"
        );
        assert!(!accounts.to_string().contains("fixture-codex-key"));
        let encrypted: String = store
            .db()
            .query_row(
                "SELECT encrypted FROM provider_account_keys WHERE account_id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!encrypted.contains("fixture-codex-key"));
        assert_eq!(open(&store.db(), "codex", id).unwrap(), "fixture-codex-key");
        assert!(open(&store.db(), "claude", id).is_err());
        assert_eq!(preview_keys(&store.db()), ["fixture-codex-key"]);
        assert!(super::super::validate_assignment(&store.db(), "codex", id).is_ok());
        assert!(super::super::validate_assignment(&store.db(), "claude", id).is_err());
        let target = json!({ "provider": "codex", "accountId": id });
        super::super::rename(
            &store,
            &json!({
                "provider": "codex", "accountId": id, "label": "Fixture"
            }),
        )
        .unwrap();
        let replacement =
            json!({ "provider": "codex", "accountId": id, "key": "fixture-replacement-key" });
        assert!(connect(&store, &replacement, |_, _| Err("Refused.".into())).is_err());
        store
            .db()
            .execute_batch(
                "CREATE TRIGGER fixture_failure BEFORE UPDATE ON provider_account_keys
             BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END",
            )
            .unwrap();
        assert!(connect(&store, &replacement, |_, _| Ok(())).is_err());
        assert_eq!(open(&store.db(), "codex", id).unwrap(), "fixture-codex-key");
        store
            .db()
            .execute_batch("DROP TRIGGER fixture_failure")
            .unwrap();
        connect(&store, &replacement, |_, _| Ok(())).unwrap();
        assert_eq!(
            open(&store.db(), "codex", id).unwrap(),
            "fixture-replacement-key"
        );
        assert_eq!(
            super::super::list(&store, &json!("all")).unwrap()["providers"][0]["accounts"][0]["label"],
            "Fixture"
        );
        super::super::remove(&store, &target).unwrap();
        assert!(open(&store.db(), "codex", id).is_err());
        assert!(super::super::validate_assignment(&store.db(), "codex", id).is_err());
        assert!(preview_keys(&store.db()).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn validation_refuses_default_missing_and_cross_provider_accounts_before_checking() {
        let store = Store::memory();
        let id = "a0123456789abcdef";
        store
            .db()
            .execute(
                "INSERT INTO provider_account_metadata (provider, account_id, state)
             VALUES ('claude', ?1, 'signed-out')",
                [id],
            )
            .unwrap();
        for value in [
            json!({ "provider": "codex", "accountId": id, "key": "fixture-key" }),
            json!({ "provider": "codex", "accountId": "default", "key": "fixture-key" }),
            json!({ "provider": "codex", "accountId": null, "key": "invalid key" }),
            json!({ "provider": "codex", "key": "fixture-key" }),
        ] {
            assert!(
                connect(&store, &value, |_, _| panic!(
                    "invalid input reached the key check"
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn probe_checks_credentials_over_http_and_rejects_redirects() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        for (provider, expected, status, succeeded) in [
            ("codex", "authorization: Bearer fixture-key", "200 OK", true),
            (
                "claude",
                "x-api-key: fixture-key",
                "401 Unauthorized",
                false,
            ),
            (
                "codex",
                "authorization: Bearer fixture-key",
                "302 Found",
                false,
            ),
        ] {
            let (official, headers) = request(provider, "fixture-key").unwrap();
            assert_eq!(official.scheme(), "https");
            assert_eq!(
                official.host_str(),
                Some(if provider == "codex" {
                    "api.openai.com"
                } else {
                    "api.anthropic.com"
                })
            );
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base =
                Url::parse(&format!("http://{}/v1", listener.local_addr().unwrap())).unwrap();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let lines: Vec<_> = BufReader::new(&stream)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .collect();
                assert!(lines[0].starts_with("GET /v1/models "));
                assert!(lines.iter().any(|line| line.eq_ignore_ascii_case(expected)));
                let body = r#"{"data":[]}"#;
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nLocation: /unexpected\r\n\r\n{body}",
                    body.len()
                ).unwrap();
            });
            let result = probe(&base, &headers);
            server.join().unwrap();
            assert_eq!(result.is_ok(), succeeded);
            if let Err(message) = result {
                assert!(!message.contains("fixture-key"));
            }
        }
    }
}
