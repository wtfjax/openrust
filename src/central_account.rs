//! Opt-in account sign-in. The default desktop still uses its local profile.

use crate::store::{Store, now_ms};
use serde_json::{Value, json};
use std::{sync::Mutex, time::Duration};
use url::Url;

const ORIGIN: &str = "https://api.openbot.run";
const SESSION: &str = "central-account-session";
const REQUEST_CODE: &str = "auth:request-email-code";
const VERIFY_CODE: &str = "auth:verify-email-code";
const SECURE_STORAGE: &str = "OpenRust could not access secure account storage.";
const RESEND_DELAY_MS: i64 = 60_000;

pub(crate) struct Account {
    base: Url,
    http: ureq::Agent,
    flow: Mutex<Flow>,
}

#[derive(Default)]
struct Flow {
    state: Value,
    challenge: Option<Challenge>,
    // Reuse the key after an uncertain result so a retry cannot send a second email.
    request: Option<(String, String)>,
}

struct Challenge {
    email: String,
    id: String,
    expires_at: i64,
    resend_at: i64,
}

enum Failure {
    Unavailable,
    InvalidResponse,
    Service { status: u16, code: String },
}

impl Failure {
    fn issue(&self, fallback: &str) -> Value {
        let (code, message) = match self {
            Self::Unavailable => (
                "account_service_unavailable",
                "The account service is unavailable.",
            ),
            Self::InvalidResponse => (
                "invalid_account_response",
                "The account service returned an invalid response.",
            ),
            Self::Service { code, .. } => match code.as_str() {
                "invalid_email" => ("invalid_email", "Enter a valid email address."),
                "company_sign_in_required" => (
                    "company_sign_in_required",
                    "This email requires company sign-in.",
                ),
                "invalid_sign_in_code" => (
                    "invalid_sign_in_code",
                    "The sign-in code is invalid or has expired.",
                ),
                _ => (
                    fallback,
                    "The account service could not complete this request.",
                ),
            },
        };
        json!({ "code": code, "message": message })
    }

    fn transient(&self) -> bool {
        matches!(
            self,
            Self::Unavailable
                | Self::InvalidResponse
                | Self::Service {
                    status: 500..=599,
                    ..
                }
        )
    }
}

impl Challenge {
    fn state(&self, issue: Option<Value>) -> Value {
        let mut state = json!({
            "status": "code_sent", "challengeId": self.id, "email": self.email,
            "expiresAt": self.expires_at, "resendAvailableAt": self.resend_at,
        });
        if let Some(issue) = issue {
            state["issue"] = issue;
        }
        state
    }
}

pub(crate) fn handles_credentials(channel: &str) -> bool {
    matches!(channel, REQUEST_CODE | VERIFY_CODE)
}

impl Account {
    pub(crate) fn configured() -> Option<Self> {
        (cfg!(windows) && std::env::var("OPENRUST_ACCOUNT_SIGN_IN").as_deref() == Ok("1"))
            .then(|| Self::new(Url::parse(ORIGIN).expect("valid account origin")))
    }

    fn new(base: Url) -> Self {
        let http = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::NativeTls)
                    .build(),
            )
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(12)))
            .build()
            .into();
        Self {
            base,
            http,
            flow: Mutex::new(Flow::default()),
        }
    }

    pub(crate) fn handles(channel: &str) -> bool {
        handles_credentials(channel)
            || matches!(
                channel,
                "auth:get-state"
                    | "auth:retry"
                    | "auth:logout"
                    | "auth:update-name"
                    | "auth:update-avatar"
                    | "auth:update-chat-color"
            )
    }

    // coverage-partial: auth:request-email-code — login por e-mail no Windows com opção explícita, sem SSO de empresa.
    // coverage-partial: auth:verify-email-code — valida o desafio por e-mail no Windows com opção explícita.
    pub(crate) fn handle(
        &self,
        store: &Store,
        channel: &str,
        input: &Value,
        emit: impl FnOnce(Value),
    ) -> Result<Value, String> {
        let mut flow = self.flow.lock().unwrap_or_else(|error| error.into_inner());
        let state = match channel {
            "auth:get-state" if !flow.state.is_null() => return Ok(flow.state.clone()),
            "auth:retry" if flow.challenge.is_some() => return Ok(flow.state.clone()),
            "auth:get-state" | "auth:retry" => self.restore(store)?,
            REQUEST_CODE => self.begin(store, &mut flow, input)?,
            VERIFY_CODE => self.verify(store, &mut flow, input)?,
            "auth:logout" => {
                let token = stored_session(store);
                clear_session(store)?;
                flow.challenge = None;
                flow.request = None;
                if let Ok(Some(token)) = token {
                    let _ = self.send("/v1/auth/logout", Some(&Value::Null), Some(&token), None);
                }
                signed_out()
            }
            _ => {
                return Err(
                    "Editing the online account profile is unavailable in OpenRust.".into(),
                );
            }
        };
        if state != flow.state {
            flow.state = state.clone();
            emit(state.clone());
        }
        Ok(state)
    }

    fn restore(&self, store: &Store) -> Result<Value, String> {
        let Some(token) = stored_session(store)? else {
            return Ok(signed_out());
        };
        match self
            .send("/v1/me", None, Some(&token), None)
            .and_then(|value| self.decode_user(&value))
        {
            Ok(user) => Ok(json!({ "status": "signed_in", "user": user })),
            Err(Failure::Service { status: 401, .. }) => {
                clear_session(store)?;
                Ok(signed_out())
            }
            Err(failure) => Ok(failure_state(failure.issue("session_check_failed"))),
        }
    }

    fn begin(&self, store: &Store, flow: &mut Flow, input: &Value) -> Result<Value, String> {
        if stored_session(store)?.is_some() {
            return Err("Sign out before requesting a new account sign-in code.".into());
        }
        let email = text(input, 320)
            .ok_or("An email address is required.")?
            .to_lowercase();
        let now = now_ms();
        if let Some(challenge) = &flow.challenge
            && challenge.email == email
            && challenge.resend_at > now
            && challenge.expires_at > now
        {
            return Ok(challenge.state(None));
        }
        if flow
            .request
            .as_ref()
            .is_none_or(|(requested, _)| requested != &email)
        {
            flow.request = Some((email.clone(), uuid::Uuid::new_v4().to_string()));
        }
        let key = &flow.request.as_ref().expect("request key initialized").1;
        let result = self
            .send(
                "/v1/auth/email/start",
                Some(&json!({"email":email})),
                None,
                Some(key),
            )
            .and_then(|value| {
                let id = text(&value["challengeId"], 128).ok_or(Failure::InvalidResponse)?;
                let expires_at = value["expiresAt"]
                    .as_i64()
                    .filter(|expires| *expires > now_ms())
                    .ok_or(Failure::InvalidResponse)?;
                let resend_at = value["resendAt"]
                    .as_i64()
                    .unwrap_or(now_ms() + RESEND_DELAY_MS)
                    .min(expires_at);
                Ok(Challenge {
                    email,
                    id: id.into(),
                    expires_at,
                    resend_at,
                })
            });
        Ok(match result {
            Ok(challenge) => {
                flow.request = None;
                let state = challenge.state(None);
                flow.challenge = Some(challenge);
                state
            }
            Err(failure) => {
                if !failure.transient() {
                    flow.request = None;
                }
                let issue = failure.issue("email_code_request_failed");
                match &flow.challenge {
                    Some(challenge) if challenge.expires_at > now_ms() => {
                        challenge.state(Some(issue))
                    }
                    _ => {
                        flow.challenge = None;
                        failure_state(issue)
                    }
                }
            }
        })
    }

    fn verify(&self, store: &Store, flow: &mut Flow, input: &Value) -> Result<Value, String> {
        let challenge = flow
            .challenge
            .as_ref()
            .ok_or("Request a sign-in code first.")?;
        if text(&input["challengeId"], 128) != Some(challenge.id.as_str()) {
            return Err("The sign-in challenge has changed. Request a new code.".into());
        }
        if challenge.expires_at <= now_ms() {
            flow.challenge = None;
            return Ok(failure_state(
                json!({"code":"invalid_sign_in_code", "message":"The sign-in code has expired."}),
            ));
        }
        let code = text(&input["code"], 32).ok_or("A sign-in code is required.")?;
        let mut body = json!({"challengeId":challenge.id,"code":code});
        if let Some(referral) = input["referralCode"].as_str().filter(|code| {
            code.len() == 8 && code.bytes().all(|b| matches!(b, b'a'..=b'h' | b'j' | b'k' | b'm' | b'n' | b'p'..=b'z' | b'2'..=b'9'))
        }) {
            body["referralCode"] = json!(referral);
        }
        let result = self
            .send("/v1/auth/email/verify", Some(&body), None, None)
            .and_then(|value| {
                let token = token(&value["sessionToken"]).ok_or(Failure::InvalidResponse)?;
                let user = self.decode_user(&value["user"])?;
                Ok((token.to_owned(), user))
            });
        let (token, user) = match result {
            Ok(session) => session,
            Err(failure) => return Ok(challenge.state(Some(failure.issue("email_sign_in_failed")))),
        };
        if !user["email"]
            .as_str()
            .is_some_and(|email| email.to_lowercase() == challenge.email)
        {
            return Ok(
                challenge.state(Some(Failure::InvalidResponse.issue("email_sign_in_failed")))
            );
        }
        let saved = crate::secret::protect(&token)
            .ok_or(SECURE_STORAGE)
            .and_then(|sealed| {
                Store::set_setting_in(&store.db(), SESSION, &sealed).map_err(|_| SECURE_STORAGE)
            });
        if let Err(error) = saved {
            let _ = self.send("/v1/auth/logout", Some(&Value::Null), Some(&token), None);
            flow.challenge = None;
            return Ok(failure_state(
                json!({"code":"secure_storage_unavailable", "message":error}),
            ));
        }
        flow.challenge = None;
        flow.request = None;
        Ok(json!({"status":"signed_in", "user":user}))
    }

    fn decode_user(&self, user: &Value) -> Result<Value, Failure> {
        let id = text(&user["id"], 128).ok_or(Failure::InvalidResponse)?;
        let email = text(&user["email"], 320).ok_or(Failure::InvalidResponse)?;
        let name = user
            .get("name")
            .filter(|v| v.is_null() || v.is_string())
            .ok_or(Failure::InvalidResponse)?;
        let avatar = user
            .get("avatarUrl")
            .filter(|v| v.is_null() || v.is_string())
            .ok_or(Failure::InvalidResponse)?;
        let avatar = avatar
            .as_str()
            .and_then(|path| self.base.join(path).ok())
            .filter(|url| {
                url.origin() == self.base.origin()
                    && url.username().is_empty()
                    && url.password().is_none()
            });
        Ok(
            json!({"id":id, "email":email, "name":name, "avatarUrl":avatar.map(|url| url.to_string()),
                "analyticsEnabled":false, "chatColor":user["chatColor"].as_str().filter(|color| {
                    color.len() == 7 && color.starts_with('#') && color.as_bytes()[1..].iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
            }),
        )
    }

    fn send(
        &self,
        path: &str,
        body: Option<&Value>,
        bearer: Option<&str>,
        idempotency_key: Option<&str>,
    ) -> Result<Value, Failure> {
        let url = self.base.join(path).map_err(|_| Failure::InvalidResponse)?;
        let mut response = if let Some(body) = body {
            let mut request = self
                .http
                .post(url.as_str())
                .header("content-type", "application/json");
            if let Some(token) = bearer {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            if let Some(key) = idempotency_key {
                request = request.header("idempotency-key", key);
            }
            request.send(body.to_string())
        } else {
            let mut request = self.http.get(url.as_str());
            if let Some(token) = bearer {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            request.call()
        }
        .map_err(|_| Failure::Unavailable)?;
        let status = response.status().as_u16();
        if status == 204 {
            return Ok(Value::Null);
        }
        let data = serde_json::from_reader::<_, Value>(
            response.body_mut().with_config().limit(32 * 1024).reader(),
        );
        if !(200..=299).contains(&status) {
            let code = data
                .ok()
                .and_then(|data| text(&data["error"]["code"], 80).map(str::to_owned))
                .unwrap_or_default();
            return Err(Failure::Service { status, code });
        }
        data.map_err(|_| Failure::InvalidResponse)
    }
}

fn signed_out() -> Value {
    json!({"status":"signed_out"})
}

fn failure_state(issue: Value) -> Value {
    json!({"status":"error", "issue":issue})
}

fn text(value: &Value, limit: usize) -> Option<&str> {
    value.as_str().map(crate::js::trim).filter(|text| {
        !text.is_empty() && crate::js::len(text) <= limit && !text.chars().any(char::is_control)
    })
}

fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 4_096 && token.bytes().all(|b| b.is_ascii_graphic())
}

fn token(value: &Value) -> Option<&str> {
    value.as_str().filter(|token| valid_token(token))
}

fn stored_session(store: &Store) -> Result<Option<String>, String> {
    Store::setting_in(&store.db(), SESSION)
        .map_err(|_| SECURE_STORAGE.to_owned())?
        .map(|sealed| {
            crate::secret::unprotect(&sealed)
                .filter(|token| valid_token(token))
                .ok_or_else(|| SECURE_STORAGE.to_owned())
        })
        .transpose()
}

fn clear_session(store: &Store) -> Result<(), String> {
    store
        .db()
        .execute("DELETE FROM settings WHERE key = ?1", [SESSION])
        .map(|_| ())
        .map_err(|_| SECURE_STORAGE.into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    struct Request {
        line: String,
        headers: std::collections::HashMap<String, String>,
        body: Value,
    }

    fn server(
        handler: impl FnOnce(TcpListener) + Send + 'static,
    ) -> (Account, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let account = Account::new(
            Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap(),
        );
        (account, std::thread::spawn(move || handler(listener)))
    }

    fn answer(listener: &TcpListener, status: &str, body: Value, headers: &str) -> Request {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("fixture server did not receive the next request: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request = Request {
            line: String::new(),
            headers: Default::default(),
            body: Value::Null,
        };
        reader.read_line(&mut request.line).unwrap();
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.trim_end().split_once(':').unwrap();
            request
                .headers
                .insert(name.to_ascii_lowercase(), value.trim().into());
        }
        let mut bytes = vec![
            0;
            request
                .headers
                .get("content-length")
                .map_or(0, |value| value.parse().unwrap())
        ];
        reader.read_exact(&mut bytes).unwrap();
        if !bytes.is_empty() {
            request.body = serde_json::from_slice(&bytes).unwrap();
        }
        let body = if status.starts_with("204") {
            String::new()
        } else {
            body.to_string()
        };
        write!(
            stream,
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            body.len()
        )
        .unwrap();
        request
    }

    fn handle(account: &Account, store: &Store, channel: &str, input: Value) -> Value {
        account
            .handle(store, channel, &input, |state| {
                assert!(state.get("sessionToken").is_none());
                assert!(state.get("developmentCode").is_none());
            })
            .unwrap()
    }

    fn user() -> Value {
        json!({"id":"fixture-account", "email":"ana@example.test", "name":"Ana", "avatarUrl":null,
            "analyticsEnabled":true, "chatColor":"#123abc", "internal":"ignored"})
    }

    #[test]
    fn email_flow_reuses_uncertain_start_then_restores_and_revokes_the_encrypted_session() {
        const TOKEN: &str = "fixture-account-session";
        let (account, task) = server(|listener| {
            let first = answer(&listener, "503 Service Unavailable", json!({}), "");
            let second = answer(
                &listener,
                "200 OK",
                json!({"challengeId":"fixture-challenge", "expiresAt":now_ms()+90_000,
                "resendAt":now_ms()+30_000,"developmentCode":"fixture-ignored"}),
                "",
            );
            for request in [&first, &second] {
                assert_eq!(
                    request.line.trim_end(),
                    "POST /v1/auth/email/start HTTP/1.1"
                );
                assert_eq!(request.body, json!({"email":"ana@example.test"}));
                assert!(!request.headers.contains_key("authorization"));
            }
            assert_eq!(
                first.headers["idempotency-key"],
                second.headers["idempotency-key"]
            );

            let rejected = answer(
                &listener,
                "400 Bad Request",
                json!({"error":{"code":"invalid_sign_in_code","message":"untrusted"}}),
                "",
            );
            let verified = answer(
                &listener,
                "200 OK",
                json!({"sessionToken":TOKEN,"user":user()}),
                "",
            );
            assert_eq!(
                verified.line.trim_end(),
                "POST /v1/auth/email/verify HTTP/1.1"
            );
            assert_eq!(
                rejected.body,
                json!({"challengeId":"fixture-challenge","code":"111111"})
            );
            assert_eq!(
                verified.body,
                json!({"challengeId":"fixture-challenge","code":"123456","referralCode":"abcdefgh"})
            );
            assert!(!verified.headers.contains_key("authorization"));
            let restored = answer(&listener, "200 OK", user(), "");
            let logout = answer(&listener, "204 No Content", Value::Null, "");
            assert_eq!(restored.line.trim_end(), "GET /v1/me HTTP/1.1");
            assert_eq!(logout.line.trim_end(), "POST /v1/auth/logout HTTP/1.1");
            for request in [restored, logout] {
                assert_eq!(request.headers["authorization"], format!("Bearer {TOKEN}"));
            }
        });
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("account.db");
        let store = Store::open(&path).unwrap();
        let call = |channel, input| handle(&account, &store, channel, input);
        assert_eq!(call("auth:get-state", Value::Null), signed_out());
        assert_eq!(
            call(REQUEST_CODE, json!(" ANA@example.test "))["status"],
            "error"
        );
        let challenge = call(REQUEST_CODE, json!("ana@example.test"));
        assert_eq!(challenge["status"], "code_sent");
        assert_eq!(call(REQUEST_CODE, json!("ana@example.test")), challenge);
        let incorrect_challenge = json!({"challengeId":"old-challenge","code":"123456"});
        assert!(
            account
                .handle(&store, VERIFY_CODE, &incorrect_challenge, |_| panic!(
                    "unexpected change"
                ))
                .is_err()
        );
        let wrong = call(
            VERIFY_CODE,
            json!({"challengeId":"fixture-challenge","code":"111111"}),
        );
        assert_eq!(wrong["issue"]["code"], "invalid_sign_in_code");
        assert_eq!(wrong["status"], "code_sent");
        let session = call(
            VERIFY_CODE,
            json!({"challengeId":"fixture-challenge","code":"123456","referralCode":"abcdefgh"}),
        );
        assert_eq!(session["status"], "signed_in");
        assert_eq!(session["user"]["analyticsEnabled"], false);
        assert_eq!(session["user"]["chatColor"], "#123abc");
        assert!(!store.setting(SESSION).unwrap().contains(TOKEN));
        drop(store);

        let reopened = Store::open(&path).unwrap();
        let other = Account::new(account.base.clone());
        assert_eq!(
            handle(&other, &reopened, "auth:get-state", Value::Null),
            session
        );
        assert_eq!(
            handle(&other, &reopened, "auth:logout", Value::Null),
            signed_out()
        );
        assert!(reopened.setting(SESSION).is_none());
        task.join().unwrap();
    }

    #[test]
    fn restored_session_stays_private_on_redirect_and_is_removed_when_revoked() {
        let (account, task) = server(|listener| {
            let redirect = answer(
                &listener,
                "307 Temporary Redirect",
                Value::Null,
                "Location: /incorrect\r\n",
            );
            let revoked = answer(
                &listener,
                "401 Unauthorized",
                json!({"error":{"code":"unauthorized"}}),
                "",
            );
            for request in [redirect, revoked] {
                assert_eq!(request.line.trim_end(), "GET /v1/me HTTP/1.1");
                assert_eq!(
                    request.headers["authorization"],
                    "Bearer fixture-revoked-session"
                );
            }
        });
        let store = Store::memory();
        store.set_setting(
            SESSION,
            &crate::secret::protect("fixture-revoked-session").unwrap(),
        );
        let error = handle(&account, &store, "auth:get-state", Value::Null);
        assert_eq!(error["status"], "error");
        assert!(store.setting(SESSION).is_some());
        assert_eq!(
            handle(&account, &store, "auth:retry", Value::Null),
            signed_out()
        );
        assert!(store.setting(SESSION).is_none());
        task.join().unwrap();
    }
}
