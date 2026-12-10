//! Opt-in account sign-in. The default desktop still uses its local profile.

use crate::store::{Store, now_ms};
pub(crate) use extension::{SNOOZE_CLEARED, UNSNOOZE};
use rusqlite::OptionalExtension;
pub(crate) use team_directory::{
    handle as handle_team_directory, handles as handles_team_directory,
};

mod extension;
mod team_directory;
use serde_json::{Value, json};
use std::{sync::Mutex, time::Duration};
use url::Url;

const ORIGIN: &str = "https://api.openbot.run";
const SESSION: &str = "central-account-session";
const ACCOUNT_ID: &str = "central-account-id";
const REQUEST_CODE: &str = "auth:request-email-code";
const VERIFY_CODE: &str = "auth:verify-email-code";
const LIST_SESSIONS: &str = "auth:list-account-sessions";
const REVOKE_SESSION: &str = "auth:revoke-account-session";
const LIST_DEVICES: &str = "auth:list-mobile-connected-devices";
const REVOKE_DEVICE: &str = "auth:revoke-mobile-connected-device";
const DEVICES_PATH: &str = "/v1/mobile-auth/devices";
const ACCOUNT_REQUIRED: &str = "Sign in to your online account first.";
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

pub(crate) fn requires_online_account(channel: &str) -> bool {
    extension::requires_account(channel)
        || matches!(
            channel,
            REQUEST_CODE
                | VERIFY_CODE
                | LIST_SESSIONS
                | REVOKE_SESSION
                | LIST_DEVICES
                | REVOKE_DEVICE
        )
}

pub(crate) fn service_origin() -> Url {
    Url::parse(ORIGIN).expect("valid account origin")
}

impl Account {
    pub(crate) fn enabled() -> bool {
        cfg!(windows) && std::env::var("OPENRUST_ACCOUNT_SIGN_IN").as_deref() == Ok("1")
    }

    pub(crate) fn configured() -> Option<Self> {
        Self::enabled().then(|| Self::new(service_origin()))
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
        requires_online_account(channel)
            || channel == extension::LIST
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

    pub(crate) fn with_session<T>(
        &self,
        store: &Store,
        run: impl FnOnce(&str, &Value) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut flow = self.flow.lock().unwrap_or_else(|error| error.into_inner());
        if flow.state.is_null() {
            flow.state = self.restore(store)?;
        }
        if flow.state["status"] != "signed_in" {
            return Err("Sign in to your OpenBot account first.".into());
        }
        let token = stored_session(store)?.ok_or("Sign in to your OpenBot account first.")?;
        run(&token, &flow.state["user"])
    }

    pub(crate) fn register_team_host(&self, token: &str, input: &Value) -> Result<Value, String> {
        self.send("/v2/remote/hosts/register", Some(input), Some(token), None)
            .map_err(|_| "The account service could not register the team server.".into())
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
        let operation = match channel {
            LIST_SESSIONS | REVOKE_SESSION | LIST_DEVICES | REVOKE_DEVICE => {
                Some(self.manage_sessions(store, channel, input))
            }
            _ if channel == extension::LIST || extension::requires_account(channel) => {
                Some(self.manage_extension_requests(store, channel, input))
            }
            _ => None,
        };
        if let Some(result) = operation {
            if matches!(
                &result,
                Err(OperationFailure::Request(Failure::Service {
                    status: 401,
                    ..
                }))
            ) {
                clear_session(store)?;
                let state = signed_out();
                if flow.state != state {
                    *flow = Flow {
                        state: state.clone(),
                        ..Default::default()
                    };
                    emit(state);
                }
            }
            return result.map_err(OperationFailure::message);
        }
        let state = match channel {
            "auth:get-state" if !flow.state.is_null() => return Ok(flow.state.clone()),
            "auth:retry" if flow.challenge.is_some() => return Ok(flow.state.clone()),
            "auth:get-state" | "auth:retry" => self.restore(store)?,
            REQUEST_CODE => self.begin(store, &mut flow, input)?,
            VERIFY_CODE => self.verify(store, &mut flow, input)?,
            "auth:logout" => {
                let token = stored_session(store);
                let host_credential = clear_session(store)?;
                flow.challenge = None;
                flow.request = None;
                if let Ok(Some(token)) = token {
                    if let Some((host_id, machine_token)) = host_credential {
                        let _ = self.send(
                            &format!("/v2/remote/hosts/{host_id}/revoke-credential"),
                            Some(&json!({ "machineToken": machine_token })),
                            Some(&token),
                            None,
                        );
                    }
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

    fn manage_sessions(
        &self,
        store: &Store,
        channel: &str,
        input: &Value,
    ) -> Result<Value, OperationFailure> {
        let mut url = self.base.join(DEVICES_PATH).expect("valid devices path");
        let revoke = matches!(channel, REVOKE_SESSION | REVOKE_DEVICE);
        if revoke {
            let session = session_argument(input, "sessionId")?;
            if matches!(session, "." | "..") {
                return Err(OperationFailure::Input("sessionId is invalid.".into()));
            }
            url.path_segments_mut()
                .expect("account origin supports path segments")
                .push(session);
        }
        if matches!(channel, LIST_SESSIONS | REVOKE_SESSION) {
            url.query_pairs_mut().append_pair("includeDesktop", "true");
        }
        if channel == LIST_DEVICES {
            let host = session_argument(input, "serverId")?;
            let local_id;
            let host = if host == crate::ob::LOCAL_SERVER {
                let Some(id) = crate::team_host::account_host_id(&store.db())
                    .map_err(OperationFailure::Input)?
                else {
                    return Ok(json!([]));
                };
                local_id = id.to_string();
                &local_id
            } else {
                host
            };
            url.query_pairs_mut().append_pair("host", host);
        }
        let bearer = stored_session(store)
            .map_err(OperationFailure::Input)?
            .ok_or_else(|| OperationFailure::Input(ACCOUNT_REQUIRED.into()))?;
        let request = if revoke {
            self.http
                .delete(url.as_str())
                .header("authorization", format!("Bearer {bearer}"))
                .call()
        } else {
            self.http
                .get(url.as_str())
                .header("authorization", format!("Bearer {bearer}"))
                .call()
        };
        let response = request.map_err(|_| OperationFailure::Request(Failure::Unavailable))?;
        let data =
            read_response(response, 1024 * 1024, revoke).map_err(OperationFailure::Request)?;
        if revoke {
            return Ok(Value::Null);
        }
        let (field, decode): (&str, fn(&Value) -> Option<Value>) = if channel == LIST_SESSIONS {
            ("sessions", decode_account_session)
        } else {
            ("devices", decode_mobile_device)
        };
        data[field]
            .as_array()
            .and_then(|rows| rows.iter().map(decode).collect::<Option<Vec<_>>>())
            .map(Value::Array)
            .ok_or(OperationFailure::Request(Failure::InvalidResponse))
    }

    fn restore(&self, store: &Store) -> Result<Value, String> {
        let Some(token) = stored_session(store)? else {
            return Ok(signed_out());
        };
        match self
            .send("/v1/me", None, Some(&token), None)
            .and_then(|value| self.decode_user(&value))
        {
            Ok(user) => {
                Store::set_setting_in(&store.db(), ACCOUNT_ID, user_id(&user)?)
                    .map_err(|_| SECURE_STORAGE)?;
                Ok(json!({ "status": "signed_in", "user": user }))
            }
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
        let saved = save_session(store, &token, user_id(&user)?);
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
        let response = if let Some(body) = body {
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
        read_response(response, 32 * 1024, false)
    }
}

fn read_response(
    mut response: ureq::http::Response<ureq::Body>,
    limit: u64,
    ignore_success_body: bool,
) -> Result<Value, Failure> {
    let status = response.status().as_u16();
    let success = (200..=299).contains(&status);
    if status == 204 || (success && ignore_success_body) {
        return Ok(Value::Null);
    }
    let data = serde_json::from_reader::<_, Value>(
        response.body_mut().with_config().limit(limit).reader(),
    );
    if !success {
        let code = data
            .ok()
            .and_then(|data| text(&data["error"]["code"], 80).map(str::to_owned))
            .unwrap_or_default();
        return Err(Failure::Service { status, code });
    }
    data.map_err(|_| Failure::InvalidResponse)
}

enum OperationFailure {
    Input(String),
    Request(Failure),
}

impl OperationFailure {
    fn message(self) -> String {
        match self {
            Self::Input(message) => message,
            Self::Request(Failure::Service { status: 401, .. }) => ACCOUNT_REQUIRED.into(),
            Self::Request(failure) => failure.issue("account_operation_failed")["message"]
                .as_str()
                .unwrap_or("The account service could not complete this request.")
                .into(),
        }
    }
}

fn session_argument<'a>(input: &'a Value, field: &str) -> Result<&'a str, OperationFailure> {
    input
        .as_str()
        .filter(|value| !crate::js::trim(value).is_empty())
        .filter(|value| crate::js::len(value) <= 128)
        .ok_or_else(|| OperationFailure::Input(format!("{field} must be a nonempty identifier.")))
}

fn decode_account_session(row: &Value) -> Option<Value> {
    let id = row["sessionId"].as_str()?;
    let uuid = uuid::Uuid::try_parse(id).ok()?;
    if !uuid.hyphenated().to_string().eq_ignore_ascii_case(id) {
        return None;
    }
    let kind = row["kind"]
        .as_str()
        .filter(|kind| matches!(*kind, "desktop" | "mobile"))?;
    let mut session = json!({
        "sessionId": id,
        "name": row["name"].as_str()?,
        "kind": kind,
        "current": row["current"].as_bool()?,
        "connectedAt": row["connectedAt"].as_number()?,
        "lastActiveAt": row["lastActiveAt"].as_number()?,
    });
    if let Some(hosted) = row.get("hostedServer") {
        session["hostedServer"] = json!(hosted.as_bool()?);
    }
    Some(session)
}

fn decode_mobile_device(row: &Value) -> Option<Value> {
    let platform = row["platform"]
        .as_str()
        .filter(|platform| matches!(*platform, "ios" | "android" | "unknown"))?;
    let via = if row["via"] == "link" { "link" } else { "code" };
    Some(json!({
        "sessionId": row["sessionId"].as_str()?,
        "name": row["name"].as_str()?,
        "platform": platform,
        "connectedAt": row["connectedAt"].as_number()?,
        "lastActiveAt": row["lastActiveAt"].as_number()?,
        "via": via,
    }))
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

pub(crate) fn valid_token(token: &str) -> bool {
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

pub(crate) fn active_id(db: &rusqlite::Connection) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT value FROM settings WHERE key = ?1 AND EXISTS (SELECT 1 FROM settings WHERE key = ?2)",
        [ACCOUNT_ID, SESSION],
        |row| row.get(0),
    )
    .optional()
}

fn user_id(user: &Value) -> Result<&str, &'static str> {
    user["id"].as_str().ok_or(SECURE_STORAGE)
}

fn save_session(store: &Store, token: &str, account_id: &str) -> Result<(), &'static str> {
    let sealed = crate::secret::protect(token).ok_or(SECURE_STORAGE)?;
    let save = || -> rusqlite::Result<()> {
        let mut db = store.db();
        let tx = db.transaction()?;
        Store::set_setting_in(&tx, SESSION, &sealed)?;
        Store::set_setting_in(&tx, ACCOUNT_ID, account_id)?;
        tx.commit()
    };
    save().map_err(|_| SECURE_STORAGE)
}

fn clear_session(store: &Store) -> Result<Option<(uuid::Uuid, String)>, String> {
    let mut db = store.db();
    let tx = db.transaction().map_err(|_| SECURE_STORAGE)?;
    let credential = match active_id(&tx).map_err(|_| SECURE_STORAGE)? {
        Some(account) => crate::team_host::take_credential(&tx, &account)?,
        None => None,
    };
    tx.execute(
        "DELETE FROM settings WHERE key IN (?1, ?2)",
        [SESSION, ACCOUNT_ID],
    )
    .map_err(|_| SECURE_STORAGE)?;
    tx.commit().map_err(|_| SECURE_STORAGE)?;
    Ok(credential)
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
        answer_with(listener, status, |_| body, headers)
    }

    fn answer_with(
        listener: &TcpListener,
        status: &str,
        body: impl FnOnce(&Request) -> Value,
        headers: &str,
    ) -> Request {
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
        // Winsock can give an accepted socket the listener's nonblocking mode.
        stream.set_nonblocking(false).unwrap();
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
            body(&request).to_string()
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

    fn register_directory_fixture(store: &Store) -> (String, String) {
        save_session(store, "fixture-directory-session", "fixture-account").unwrap();
        let result = crate::team_host::apply(
            store,
            &user(),
            &json!({"serverName":"Fixture Team"}),
            true,
            |input| {
                Ok(json!({
                    "hostId": input["hostId"], "name": input["name"],
                    "membershipId": input["ownerMembershipId"],
                    "machineToken": "fixture-private-machine-token", "authEpoch": 1,
                }))
            },
        )
        .unwrap();
        let directory = crate::team_host::registered_directory_host(&store.db(), "fixture-account")
            .unwrap()
            .unwrap();
        assert!(
            crate::team_host::registered_directory_host(&store.db(), "other-account")
                .unwrap()
                .is_none()
        );
        assert_eq!(result["serverId"], directory.id.to_string());
        (directory.id.to_string(), directory.public_key)
    }

    fn assert_directory_request(request: Request, line: &str) -> Value {
        assert_eq!(request.line.trim_end(), line);
        assert_eq!(
            request.headers["authorization"],
            "Bearer fixture-directory-session"
        );
        request.body
    }

    #[test]
    fn team_invites_list_scope_revoke_and_roll_back_failed_email() {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team.db");
        let (host_id, key) = register_directory_fixture(&Store::open(&path).unwrap());
        let fingerprint = URL_SAFE_NO_PAD.encode(Sha256::digest(key.as_bytes()));
        let expected_id = host_id.clone();
        let (account, task) = server(move |listener| {
            let list_path = format!("/v2/remote/hosts/{expected_id}/invites");
            let token = "fixture_invite_token_abcdefghijklmnopqrstuvwxyz";
            let create = |id| json!({"inviteId":id,"token":token,"expiresAt":8_640_000_000_000_000_i64,"useCount":0});
            assert_directory_request(
                answer(&listener, "200 OK", user(), ""),
                "GET /v1/me HTTP/1.1",
            );
            let created = assert_directory_request(
                answer(&listener, "201 Created", create("fixture-share"), ""),
                &format!("POST {list_path} HTTP/1.1"),
            );
            assert_eq!(created, json!({"role":"member","permanent":true}));
            let listed = json!({"invites":[
                {"inviteId":"fixture-share","email":null,"role":"member","expiresAt":8_640_000_000_000_000_i64,"usedAt":null,"revokedAt":null,"useCount":2},
                {"inviteId":"fixture-old","email":null,"role":"admin","expiresAt":1_900_000_000_000_i64,"usedAt":null,"revokedAt":1_800_000_000_000_i64}
            ]});
            for _ in 0..3 {
                assert_directory_request(
                    answer(&listener, "200 OK", listed.clone(), ""),
                    &format!("GET {list_path} HTTP/1.1"),
                );
            }
            assert_directory_request(
                answer(&listener, "204 No Content", Value::Null, ""),
                "DELETE /v2/remote/invites/fixture-share HTTP/1.1",
            );
            for (id, delivered) in [
                ("fixture-email-fail", false),
                ("fixture-email-success", true),
            ] {
                let created = assert_directory_request(
                    answer(&listener, "201 Created", create(id), ""),
                    &format!("POST {list_path} HTTP/1.1"),
                );
                assert_eq!(
                    created,
                    json!({"role":"admin","email":"guest@example.test"})
                );
                let (status, payload) = if delivered {
                    ("204 No Content", Value::Null)
                } else {
                    (
                        "503 Service Unavailable",
                        json!({"error":{"code":"mail_unavailable"}}),
                    )
                };
                let emailed = assert_directory_request(
                    answer(&listener, status, payload, ""),
                    "POST /v1/team-invitations/email HTTP/1.1",
                );
                assert_eq!(emailed["email"], "guest@example.test");
                assert_eq!(emailed["role"], "admin");
                assert_eq!(emailed["serverName"], "Fixture Team");
                let url = Url::parse(emailed["inviteUrl"].as_str().unwrap()).unwrap();
                assert_eq!(url.origin().ascii_serialization(), "https://openbot.run");
                let query = url
                    .query_pairs()
                    .collect::<std::collections::HashMap<_, _>>();
                assert_eq!(query["server"], expected_id);
                assert_eq!(query["invite"], token);
                if !delivered {
                    assert_directory_request(
                        answer(&listener, "204 No Content", Value::Null, ""),
                        "DELETE /v2/remote/invites/fixture-email-fail HTTP/1.1",
                    );
                }
            }
        });
        let store = Store::open(&path).unwrap();
        let call = |channel, input| {
            handle_team_directory(&store, Some(&account), channel, &input).unwrap()
        };
        let created = call(
            "host:create-invite",
            json!({"role":"member","permanent":true}),
        )
        .unwrap();
        assert_eq!(created["expiresAt"], "+275760-09-13T00:00:00.000Z");
        assert_eq!(created["permanent"], true);
        let link = Url::parse(created["inviteUrl"].as_str().unwrap()).unwrap();
        let query = link
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(query["api"], "https://api.openbot.run");
        assert_eq!(query["server"], host_id);
        assert_eq!(query["fingerprint"], fingerprint);
        let list = call("host:list-invites", Value::Null).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["useCount"], 2);
        assert!(list[0].get("inviteUrl").is_none());
        assert!(call("host:revoke-invite", json!("../fixture-share")).is_err());
        assert!(call("host:revoke-invite", json!("invite-from-other-team")).is_err());
        assert_eq!(
            call("host:revoke-invite", json!("fixture-share")).unwrap(),
            Value::Null
        );
        let email = json!({"role":"admin","email":" guest@example.test "});
        assert!(call("host:create-invite", email.clone()).is_err());
        assert_eq!(
            call("host:create-invite", email).unwrap()["email"],
            "guest@example.test"
        );
        task.join().unwrap();
    }

    #[test]
    fn team_member_updates_follow_the_authoritative_directory() {
        let store = Store::memory();
        let (host_id, _) = register_directory_fixture(&store);
        let (account, task) = server(move |listener| {
            let list = format!("/v2/remote/hosts/{host_id}/members/");
            let members = |role, status| {
                json!({"members":[
                    {"membershipId":"fixture-member","email":"guest@example.test","name":null,
                        "avatarUrl":"/v1/avatar","chatColor":"#123abc","role":role,"status":status,"createdAt":0},
                    {"membershipId":"fixture-owner","email":"owner@example.test","name":"Owner",
                        "avatarUrl":null,"role":"owner","status":"active","createdAt":0},
                ]})
            };
            assert_directory_request(
                answer(&listener, "200 OK", user(), ""),
                "GET /v1/me HTTP/1.1",
            );
            let respond_members = |response| {
                assert_directory_request(
                    answer(&listener, "200 OK", response, ""),
                    &format!("GET {list} HTTP/1.1"),
                );
            };
            for _ in 0..3 {
                respond_members(members("member", "revoked"));
            }
            let patch = assert_directory_request(
                answer(&listener, "204 No Content", Value::Null, ""),
                &format!("PATCH {list}fixture-member HTTP/1.1"),
            );
            assert_eq!(patch, json!({"role":"admin","reactivate":true}));
            respond_members(members("admin", "active"));
            respond_members(members("admin", "active"));
            assert_directory_request(
                answer(&listener, "204 No Content", Value::Null, ""),
                &format!("DELETE {list}fixture-member HTTP/1.1"),
            );
            respond_members(members("admin", "revoked"));
            assert_directory_request(
                answer(&listener, "204 No Content", Value::Null, ""),
                &format!("DELETE {list}fixture-member HTTP/1.1"),
            );
        });
        let call = |channel, input| {
            handle_team_directory(&store, Some(&account), channel, &input).unwrap()
        };
        let listed = call("host:list-members", Value::Null).unwrap();
        assert_eq!(listed[0]["id"], "fixture-member");
        assert_eq!(listed[0]["chatColor"], "#123abc");
        assert_eq!(listed[0]["disabled"], true);
        assert!(
            listed[0]["avatarUrl"]
                .as_str()
                .unwrap()
                .starts_with("http://127.0.0.1:")
        );
        assert!(
            call(
                "host:update-member",
                json!({"memberId":"fixture-owner","role":"admin"})
            )
            .is_err()
        );
        let updated = call(
            "host:update-member",
            json!({"memberId":"fixture-member","role":"admin","disabled":false}),
        )
        .unwrap();
        assert_eq!(updated["role"], "admin");
        assert_eq!(updated["disabled"], false);
        assert!(updated.get("chatColor").is_none());
        let disabled = call(
            "host:update-member",
            json!({"memberId":"fixture-member","disabled":true}),
        )
        .unwrap();
        assert_eq!(disabled["disabled"], true);
        assert_eq!(
            call("host:remove-member", json!("fixture-member")).unwrap(),
            Value::Null
        );
        task.join().unwrap();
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
    fn manages_account_sessions_and_host_devices_on_the_authenticated_routes() {
        const SESSION_ID: &str = "c662ce21-eefb-4998-8a1c-0bdfe120dcda";
        let expected_session = json!({
            "sessionId":SESSION_ID, "name":"Desktop", "kind":"desktop", "current":false,
            "connectedAt":8, "lastActiveAt":10, "hostedServer":true
        });
        let expected_device = json!({
            "sessionId":"phone-key", "name":"Phone", "platform":"android",
            "connectedAt":12, "lastActiveAt":13, "via":"code"
        });
        let session = expected_session.clone();
        let device = expected_device.clone();
        let (account, task) = server(move |listener| {
            let mut session = session;
            session["secretField"] = json!("unused");
            let mut device = device;
            device.as_object_mut().unwrap().remove("via");
            let list = answer(&listener, "200 OK", json!({"sessions":[session]}), "");
            let devices = answer(&listener, "200 OK", json!({"devices":[device]}), "");
            let revoke = answer(&listener, "204 No Content", Value::Null, "");
            let revoke_mobile = answer(&listener, "200 OK", Value::Null, "");
            for (request, line) in [
                (
                    list,
                    "GET /v1/mobile-auth/devices?includeDesktop=true HTTP/1.1",
                ),
                (
                    devices,
                    "GET /v1/mobile-auth/devices?host=team%2B%26+host HTTP/1.1",
                ),
                (
                    revoke,
                    "DELETE /v1/mobile-auth/devices/c662ce21-eefb-4998-8a1c-0bdfe120dcda?includeDesktop=true HTTP/1.1",
                ),
                (
                    revoke_mobile,
                    "DELETE /v1/mobile-auth/devices/phone%2Fsecondary%3F HTTP/1.1",
                ),
            ] {
                assert_eq!(request.line.trim_end(), line);
                assert_eq!(
                    request.headers["authorization"],
                    "Bearer fixture-manage-sessions"
                );
                assert!(request.body.is_null());
            }
        });
        let store = Store::memory();
        assert_eq!(
            account
                .handle(&store, LIST_SESSIONS, &Value::Null, |_| {})
                .unwrap_err(),
            ACCOUNT_REQUIRED
        );
        assert_eq!(
            handle(&account, &store, LIST_DEVICES, json!("local")),
            json!([])
        );
        store.set_setting(
            SESSION,
            &crate::secret::protect("fixture-manage-sessions").unwrap(),
        );
        let call = |channel, input| {
            account.handle(&store, channel, &input, |_| {
                panic!("session management did not change sign-in state")
            })
        };
        assert_eq!(
            call(LIST_SESSIONS, Value::Null).unwrap(),
            json!([expected_session])
        );
        assert_eq!(
            call(LIST_DEVICES, json!("team+& host")).unwrap(),
            json!([expected_device])
        );
        assert!(call(REVOKE_SESSION, json!("..")).is_err());
        assert_eq!(
            call(REVOKE_SESSION, json!(SESSION_ID)).unwrap(),
            Value::Null
        );
        assert_eq!(
            call(REVOKE_DEVICE, json!("phone/secondary?")).unwrap(),
            Value::Null
        );
        task.join().unwrap();
    }

    #[test]
    fn rejects_malformed_session_rows_and_clears_a_rejected_account_credential() {
        let (account, task) = server(|listener| {
            let restore = answer(&listener, "200 OK", user(), "");
            let invalid = answer(
                &listener,
                "200 OK",
                json!({"sessions":[{"sessionId":"invalid"}]}),
                "",
            );
            let revoked = answer(&listener, "401 Unauthorized", json!({}), "");
            assert_eq!(restore.line.trim_end(), "GET /v1/me HTTP/1.1");
            for request in [invalid, revoked] {
                assert_eq!(
                    request.line.trim_end(),
                    "GET /v1/mobile-auth/devices?includeDesktop=true HTTP/1.1"
                );
            }
        });
        let store = Store::memory();
        store.set_setting(
            SESSION,
            &crate::secret::protect("fixture-revoked-session").unwrap(),
        );
        assert_eq!(
            handle(&account, &store, "auth:get-state", Value::Null)["status"],
            "signed_in"
        );
        assert_eq!(
            account
                .handle(&store, LIST_SESSIONS, &Value::Null, |_| panic!(
                    "should remain signed in"
                ))
                .unwrap_err(),
            "The account service returned an invalid response."
        );
        let mut updates = Vec::new();
        assert_eq!(
            account
                .handle(&store, LIST_SESSIONS, &Value::Null, |state| updates
                    .push(state))
                .unwrap_err(),
            ACCOUNT_REQUIRED
        );
        assert_eq!(updates, vec![signed_out()]);
        assert!(store.setting(SESSION).is_none());
        assert_eq!(
            handle(&account, &store, "auth:get-state", Value::Null),
            signed_out()
        );
        task.join().unwrap();
    }

    #[test]
    fn extension_requests_require_an_account_and_only_forward_valid_choices() {
        const ID: &str = "ada63bf1-e9ec-4baa-9eb7-020e8d1d4e36";
        const ANSWER: &str = "auth:answer-extension-sign-in-request";
        const DENY: &str = "auth:deny-extension-sign-in-request";
        let expected_row =
            json!({"id":ID,"choices":[25,48,99],"platform":"unknown","createdAt":8,"expiresAt":42});
        let mut remote_row = expected_row.clone();
        remote_row["platform"] = json!("future");
        remote_row["unused"] = json!("omitted");
        let (account, task) = server(move |listener| {
            let listed = answer(
                &listener,
                "200 OK",
                json!({"requests":[remote_row,{"id":"bad"}],"snoozedUntil":null}),
                "",
            );
            let approved = answer(
                &listener,
                "200 OK",
                json!({"status":"approved","code":"omitted"}),
                "",
            );
            let denied = answer(&listener, "200 OK", json!({"snoozedUntil":99}), "");
            let unsnoozed = answer(&listener, "204 No Content", Value::Null, "");
            for (request, method, path, body) in [
                (
                    listed,
                    "GET",
                    "/v1/extension-sign-in/requests/".to_owned(),
                    Value::Null,
                ),
                (
                    approved,
                    "POST",
                    format!("/v1/extension-sign-in/requests/{ID}/answer"),
                    json!({"number":48}),
                ),
                (
                    denied,
                    "POST",
                    format!("/v1/extension-sign-in/requests/{ID}/deny"),
                    json!({"snooze":"1h"}),
                ),
                (
                    unsnoozed,
                    "DELETE",
                    "/v1/extension-sign-in/snooze".to_owned(),
                    Value::Null,
                ),
            ] {
                assert_eq!(request.line.trim_end(), format!("{method} {path} HTTP/1.1"));
                assert_eq!(
                    request.headers["authorization"],
                    "Bearer fixture-extension-session"
                );
                assert_eq!(request.body, body);
            }
        });
        let store = Store::memory();
        let call = |channel, input| {
            account.handle(&store, channel, &input, |_| {
                panic!("unexpected sign-in state")
            })
        };
        assert!(call(ANSWER, json!({"id":ID, "number":48})).is_err());
        store.set_setting(
            SESSION,
            &crate::secret::protect("fixture-extension-session").unwrap(),
        );
        assert!(call(ANSWER, json!({"id":ID, "number":7})).is_err());
        assert!(call(DENY, json!({"id":ID, "snooze":"3h"})).is_err());
        assert!(call(DENY, json!({"id":"../invalid", "snooze":"1h"})).is_err());
        assert_eq!(
            call(extension::LIST, Value::Null).unwrap(),
            json!({"requests":[expected_row],"snoozedUntil":null})
        );
        assert_eq!(
            call(ANSWER, json!({"id":ID, "number":48})).unwrap(),
            json!({"status":"approved"})
        );
        assert_eq!(
            call(DENY, json!({"id":ID, "snooze":"1h"})).unwrap(),
            json!({"snoozedUntil":99})
        );
        assert_eq!(call(UNSNOOZE, Value::Null).unwrap(), Value::Null);
        task.join().unwrap();
    }

    #[test]
    fn registered_host_credential_is_reused_and_revoked_before_logout() {
        let (account, task) = server(|listener| {
            let profile = answer(
                &listener,
                "200 OK",
                json!({"id":"fixture-owner","email":"owner@example.test","name":null,"avatarUrl":null}),
                "",
            );
            assert_eq!(profile.line.trim_end(), "GET /v1/me HTTP/1.1");
            assert_eq!(
                profile.headers["authorization"],
                "Bearer fixture-account-token"
            );

            let registered = answer_with(
                &listener,
                "200 OK",
                |request| {
                    json!({
                        "hostId":request.body["hostId"], "membershipId":request.body["ownerMembershipId"],
                        "name":request.body["name"], "authEpoch":1, "machineToken":"fixture-machine-token",
                    })
                },
                "",
            );
            assert_eq!(
                registered.line.trim_end(),
                "POST /v2/remote/hosts/register HTTP/1.1"
            );
            assert_eq!(
                registered.headers["authorization"],
                "Bearer fixture-account-token"
            );
            assert_eq!(registered.body["rotateCredential"], true);
            let host_id = registered.body["hostId"].as_str().unwrap();
            let devices = answer(
                &listener,
                "200 OK",
                json!({
                    "devices":[{"sessionId":"test-mobile", "name":"Fixture Phone", "platform":"ios",
                        "connectedAt":20, "lastActiveAt":25, "via":"link"}]
                }),
                "",
            );
            assert_eq!(
                devices.line.trim_end(),
                format!("GET /v1/mobile-auth/devices?host={host_id} HTTP/1.1")
            );
            assert_eq!(
                devices.headers["authorization"],
                "Bearer fixture-account-token"
            );
            let revoked = answer(&listener, "204 No Content", Value::Null, "");
            assert_eq!(
                revoked.line.trim_end(),
                format!("POST /v2/remote/hosts/{host_id}/revoke-credential HTTP/1.1")
            );
            assert_eq!(
                revoked.headers["authorization"],
                "Bearer fixture-account-token"
            );
            assert_eq!(revoked.body["machineToken"], "fixture-machine-token");
            let logged_out = answer(&listener, "204 No Content", Value::Null, "");
            assert_eq!(logged_out.line.trim_end(), "POST /v1/auth/logout HTTP/1.1");
        });
        let store = Store::memory();
        save_session(&store, "fixture-account-token", "fixture-owner").unwrap();
        let status = account
            .with_session(&store, |token, user| {
                crate::team_host::apply(
                    &store,
                    user,
                    &json!({"serverName":"Test host"}),
                    true,
                    |input| account.register_team_host(token, input),
                )
            })
            .unwrap();
        assert_eq!(status["phase"], "idle");
        {
            let db = store.db();
            let credentials = crate::team_host::relay_credentials(&db).unwrap();
            assert_eq!(credentials.host_id, status["serverId"]);
            assert_eq!(credentials.machine_token, "fixture-machine-token");
            assert_eq!(credentials.auth_epoch, 1);
            assert_eq!(credentials.auth_origin, service_origin());
        }
        assert_eq!(
            handle(&account, &store, LIST_DEVICES, json!("local")),
            json!([{"sessionId":"test-mobile", "name":"Fixture Phone", "platform":"ios",
                "connectedAt":20, "lastActiveAt":25, "via":"link"}])
        );
        assert_eq!(
            handle(&account, &store, "auth:logout", Value::Null),
            signed_out()
        );
        assert!(active_id(&store.db()).unwrap().is_none());
        assert!(crate::team_host::relay_credentials(&store.db()).is_none());
        assert!(
            crate::team_host::take_credential(&store.db(), "fixture-owner")
                .unwrap()
                .is_none()
        );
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
