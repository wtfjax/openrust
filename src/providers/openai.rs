//! OpenAI-compatible `/chat/completions` streaming (Ollama, LM Studio, custom endpoints).

use super::{Ev, ProviderDef, TurnInput, TurnResult};
use crate::proc::Cancel;
use serde_json::{Value, json};
use std::io::BufRead;
use std::time::Duration;
use ureq::http::{HeaderMap, header::ACCEPT};
use url::Url;

const MODEL_LIST_BODY_LIMIT: u64 = 1024 * 1024;

fn endpoint_client() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
}

pub fn endpoint(input_endpoint: &str, d: &ProviderDef) -> String {
    let e = input_endpoint.trim();
    let e = if e.is_empty() { d.default_endpoint } else { e };
    e.trim_end_matches('/').to_string()
}

pub fn build_messages(input: &TurnInput) -> Vec<Value> {
    let agent = input.agent;
    let system = if input.text_only {
        super::TEXT_ONLY_SYSTEM.to_string()
    } else {
        format!(
            "{}\n{}",
            super::system_preamble(agent),
            agent.instructions.trim()
        )
    };
    let mut msgs = vec![json!({ "role": "system", "content": system })];
    for m in &input.history {
        let role = match m.role.as_str() {
            "user" | "agent" | crate::tasks::REPORT_KIND => "user",
            "assistant" => "assistant",
            _ => continue,
        };
        msgs.push(json!({"role": role, "content": m.content}));
    }
    msgs.push(json!({"role": "user", "content": input.prompt}));
    msgs
}

pub fn run(
    input: &TurnInput,
    d: &ProviderDef,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
) -> TurnResult {
    let agent = input.agent;
    let base = endpoint(&agent.endpoint, d);
    let model = agent.model.trim();
    if model.is_empty() {
        return Err("Escolha um modelo nas configurações do agente.".into());
    }
    let body = json!({"model": model, "stream": true, "messages": build_messages(input)});
    let client = if input.text_only {
        let client: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(120)))
            .build()
            .into();
        Some(client)
    } else {
        None
    };
    let url = format!("{base}/chat/completions");
    let mut req = match &client {
        Some(client) => client.post(&url),
        None => ureq::post(&url),
    }
    .header("Content-Type", "application/json");
    if !agent.api_key.trim().is_empty() {
        req = req.header("Authorization", &format!("Bearer {}", agent.api_key.trim()));
    }
    let resp = req.send(body.to_string().as_bytes()).map_err(|e| {
        if input.text_only && matches!(e, ureq::Error::StatusCode(429)) {
            sink(Ev::UsageLimit(None));
        }
        format!("Falha ao chamar {base}: {e}")
    })?;
    read_stream(resp.into_body(), sink, cancel, false, input.text_only)
}

pub(crate) fn run_custom(
    input: &TurnInput,
    selection: &crate::custom_providers::Selection,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
) -> TurnResult {
    if cancel.is_cancelled() {
        return Err("Cancelado.".into());
    }
    let mut endpoint =
        url::Url::parse(&selection.base_url).map_err(|_| "The base URL is not a URL.")?;
    endpoint.set_fragment(None);
    endpoint
        .path_segments_mut()
        .map_err(|_| "The base URL is not a URL.")?
        .pop_if_empty()
        .push("chat")
        .push("completions");
    let mut body =
        json!({"model": selection.model, "stream": true, "messages": build_messages(input)});
    if let Some(max) = selection.max_output {
        body["max_tokens"] = json!(max);
    }
    if let Some(effort) = &selection.reasoning_effort {
        body["reasoning_effort"] = json!(effort);
    }
    let client: ureq::Agent = endpoint_client()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(180)))
        .build()
        .into();
    let mut request = client.post(endpoint.as_str());
    if !selection
        .credentials
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        request = request.header("Content-Type", "application/json");
    }
    if let Some(key) = &selection.credentials.api_key
        && !selection
            .credentials
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
    {
        request = request.header("Authorization", format!("Bearer {key}"));
    }
    for (name, value) in &selection.credentials.headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request
        .send(body.to_string().as_bytes())
        .map_err(|_| "The custom endpoint request failed.")?;
    if !response.status().is_success() {
        return Err(format!(
            "The custom endpoint returned HTTP {}.",
            response.status().as_u16()
        ));
    }
    // Do not propagate remote error bodies, which may include request credentials.
    let secrets = selection
        .credentials
        .api_key
        .iter()
        .chain(selection.credentials.headers.iter().map(|(_, value)| value))
        .filter(|secret| secret.len() >= 8)
        .map(String::as_str)
        .collect::<Vec<_>>();
    let redact = |text: String| {
        secrets
            .iter()
            .fold(text, |text, secret| text.replace(secret, "[redacted]"))
    };
    let mut guarded_sink = |event| {
        sink(match event {
            Ev::Text(text) => Ev::Text(redact(text)),
            Ev::Thought(text) => Ev::Thought(redact(text)),
            other => other,
        })
    };
    read_stream(
        response.into_body(),
        &mut guarded_sink,
        cancel,
        true,
        input.text_only,
    )
    .map(redact)
}

fn read_stream(
    body: ureq::Body,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
    custom: bool,
    text_only: bool,
) -> TurnResult {
    let reader = std::io::BufReader::new(body.into_reader());
    let mut text = String::new();
    let mut in_think = false;
    for line in reader.lines() {
        if cancel.is_cancelled() {
            return Err("Cancelado.".into());
        }
        let line = match line {
            Ok(line) => line,
            Err(_) if custom => return Err("The custom endpoint response was interrupted.".into()),
            Err(error) if text_only => return Err(error.to_string()),
            Err(_) => break,
        };
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if let Some(err) = v.get("error") {
            if custom {
                return Err("The custom endpoint rejected this request.".into());
            }
            return Err(err["message"]
                .as_str()
                .unwrap_or("erro do endpoint")
                .to_string());
        }
        let delta = &v["choices"][0]["delta"];
        if text_only
            && (delta["tool_calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty())
                || delta["function_call"]
                    .as_object()
                    .is_some_and(|call| !call.is_empty()))
        {
            sink(Ev::Tool(
                "Unexpected tool call during profile generation.".into(),
            ));
            return Err("Tools are unavailable during profile generation.".into());
        }
        if let Some(r) = delta["reasoning_content"]
            .as_str()
            .or(delta["reasoning"].as_str())
        {
            sink(Ev::Thought(r.to_string()));
        }
        if let Some(t) = delta["content"].as_str() {
            // Local reasoning models often inline <think>…</think>.
            let mut rest = t;
            while !rest.is_empty() {
                if in_think {
                    match rest.find("</think>") {
                        Some(i) => {
                            sink(Ev::Thought(rest[..i].to_string()));
                            rest = &rest[i + 8..];
                            in_think = false;
                        }
                        None => {
                            sink(Ev::Thought(rest.to_string()));
                            rest = "";
                        }
                    }
                } else {
                    match rest.find("<think>") {
                        Some(i) => {
                            let before = &rest[..i];
                            text.push_str(before);
                            sink(Ev::Text(before.to_string()));
                            rest = &rest[i + 7..];
                            in_think = true;
                        }
                        None => {
                            text.push_str(rest);
                            sink(Ev::Text(rest.to_string()));
                            rest = "";
                        }
                    }
                }
            }
        }
    }
    Ok(if text_only {
        text
    } else {
        text.trim_start().to_string()
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ProbeError {
    Unreachable,
    Timeout,
    Redirect,
    Refused,
    Http(u16),
    Invalid,
    TooLarge,
}

impl ProbeError {
    pub(crate) fn describe(&self, url: &Url) -> String {
        let name = url.host_str().unwrap_or("The server");
        let host = url
            .port()
            .map_or_else(|| name.to_owned(), |port| format!("{name}:{port}"));
        match self {
            Self::Unreachable => format!("OpenRust could not connect to {host}."),
            Self::Timeout => format!("{host} did not answer in time."),
            Self::Redirect => {
                format!("{host} sent a redirect. Enter the final address of the server.")
            }
            Self::Refused => {
                format!("{host} refused the request. Check the API key and the headers.")
            }
            Self::Http(status) => format!("{host} answered with HTTP {status}."),
            Self::Invalid => format!("{host} did not send an OpenAI-compatible model list."),
            Self::TooLarge => format!("The model list from {host} is too large."),
        }
    }
}

pub(crate) fn model_base_url(text: &str) -> Option<Url> {
    let url = Url::parse(text).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn model_transport_error(error: ureq::Error) -> ProbeError {
    match error {
        ureq::Error::Timeout(_) => ProbeError::Timeout,
        ureq::Error::BodyExceedsLimit(_) => ProbeError::TooLarge,
        _ => ProbeError::Unreachable,
    }
}

/// Fetches metadata from an OpenAI-compatible model list without following redirects.
pub(crate) fn get_models(
    base: &Url,
    headers: &HeaderMap,
    timeout: Duration,
) -> Result<Vec<Value>, ProbeError> {
    let mut url = base.clone();
    url.set_path(&format!("{}/models", base.path().trim_end_matches('/')));
    url.set_fragment(None);
    let agent: ureq::Agent = endpoint_client()
        .timeout_global(Some(timeout))
        .proxy(None)
        .build()
        .into();
    let mut request = agent.get(url.as_str());
    if !headers.contains_key(ACCEPT) {
        request = request.header(ACCEPT, "application/json");
    }
    for (name, value) in headers {
        request = request.header(name.clone(), value.clone());
    }
    let mut response = request.call().map_err(model_transport_error)?;
    match response.status().as_u16() {
        200..=299 => {}
        300..=399 => return Err(ProbeError::Redirect),
        401 | 403 => return Err(ProbeError::Refused),
        status => return Err(ProbeError::Http(status)),
    }
    let body = response.body_mut();
    if body
        .content_length()
        .is_some_and(|length| length > MODEL_LIST_BODY_LIMIT)
    {
        return Err(ProbeError::TooLarge);
    }
    let bytes = body
        .with_config()
        .limit(MODEL_LIST_BODY_LIMIT)
        .read_to_vec()
        .map_err(model_transport_error)?;
    let mut envelope: Value = serde_json::from_slice(&bytes).map_err(|_| ProbeError::Invalid)?;
    match envelope.get_mut("data").map(Value::take) {
        Some(Value::Array(data)) => Ok(data),
        _ => Err(ProbeError::Invalid),
    }
}

/// Lists model ids from `GET {base}/models` (fast probe for local servers).
pub fn list_models(base: &str, timeout_ms: u64) -> Option<Vec<String>> {
    let base = model_base_url(base)?;
    let models = get_models(&base, &HeaderMap::new(), Duration::from_millis(timeout_ms)).ok()?;
    Some(
        models
            .iter()
            .filter_map(|m| m["id"].as_str().map(String::from))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom_providers::{Credentials, Selection};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    #[test]
    fn custom_endpoint_sends_configured_model_and_streams_reply() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let fixture = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(8);
            let (socket, _) = loop {
                match listener.accept() {
                    Ok(socket) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("The fixture got no request: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut stream = std::io::BufReader::new(socket);
            let mut path = String::new();
            stream.read_line(&mut path).unwrap();
            assert_eq!(
                path.trim_end(),
                "POST /v1/chat/completions?fixture=1 HTTP/1.1"
            );
            let mut length = None;
            let mut identity = false;
            let mut authorization = false;
            loop {
                let mut line = String::new();
                assert!(stream.read_line(&mut line).unwrap() != 0);
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.trim_end().split_once(':').unwrap();
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => length = Some(value.trim().parse::<usize>().unwrap()),
                    "x-fixture" => identity = value.trim() == "fixture-header",
                    "authorization" => authorization = value.trim() == "Bearer fixture-key",
                    _ => {}
                }
            }
            assert!(identity && authorization);
            let mut body = vec![0; length.unwrap()];
            stream.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["model"], "one@2026");
            assert_eq!(body["max_tokens"], 512);
            assert_eq!(body["reasoning_effort"], "low");
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"local reply\"}}]}\n\ndata: [DONE]\n\n";
            write!(stream.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let agent = crate::store::Agent {
            provider: "pi".into(),
            ..Default::default()
        };
        let input = TurnInput {
            agent: &agent,
            store: None,
            prompt: "Hello".into(),
            history: vec![],
            mcp_exe: None,
            attachments: vec![],
            lane: None,
            turn_id: String::new(),
            compact: false,
            text_only: false,
        };
        let settings = Selection {
            base_url: format!("http://{address}/v1?fixture=1"),
            model: "one@2026".into(),
            max_output: Some(512),
            reasoning_effort: Some("low".into()),
            credentials: Credentials {
                api_key: Some("fixture-key".into()),
                headers: vec![("X-Fixture".into(), "fixture-header".into())],
            },
        };
        let result = run_custom(&input, &settings, &mut |_| {}, &Cancel::default());
        fixture.join().unwrap();
        assert_eq!(result.unwrap(), "local reply");
    }
}
