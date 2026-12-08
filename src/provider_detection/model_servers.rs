//! The two model-discovery calls use only documented or explicitly supplied endpoints.

// coverage-partial: provider-detection:discover-models — o catálogo depende do cache local do OpenCode. Credenciais por HTTP ficam restritas a loopback.

use crate::custom_providers::{Credentials, provider_id};
use crate::model_visibility::ModelLimits;
use crate::providers::openai::{self, ProbeError};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::time::Duration;
use ureq::http::{HeaderMap, HeaderName, HeaderValue, header::AUTHORIZATION};
use url::{Host, Url};

const DEFAULT_SERVERS: &[(&str, &str, &str)] = &[
    ("ollama", "Ollama", "http://127.0.0.1:11434/v1"),
    ("lmstudio", "LM Studio", "http://127.0.0.1:1234/v1"),
];
const SCAN_TIMEOUT: Duration = Duration::from_millis(1500);
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(8);
const CONCURRENT_PROBES: usize = 4;
const MAX_MODELS: usize = 256;
const ID_LIMIT: usize = 128;
const URL_LIMIT: usize = 2048;
const HEADER_VALUE_LIMIT: usize = 4096;
const HEADER_LIMIT: usize = 32;

struct Target {
    id: String,
    name: String,
    base: String,
    url: Url,
}

fn target(id: String, name: String, base: &str, url: Url) -> Target {
    Target {
        id,
        name,
        base: base.into(),
        url,
    }
}

fn targets(defaults: &[(&str, &str, &str)], configured: &[String]) -> Vec<Target> {
    let defaults = defaults.iter().filter_map(|&(id, name, base)| {
        let url = openai::model_base_url(base)?;
        Some(target(id.into(), name.into(), base, url))
    });
    let configured = configured.iter().filter_map(|base| {
        let base = crate::js::trim(base);
        let url = validated_url(base)?;
        let host = url.host_str()?;
        let authority = url
            .port()
            .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
        let name = authority.chars().take(80).collect();
        let port = url
            .port()
            .map_or_else(|| url.scheme().to_owned(), |port| port.to_string());
        Some(target(format!("server-{host}-{port}"), name, base, url))
    });
    let mut seen = HashSet::new();
    defaults
        .chain(configured)
        .filter(|target| seen.insert(endpoint_key(&target.url)))
        .collect()
}

fn endpoint_key(url: &Url) -> String {
    let host = match url.host_str().unwrap_or_default() {
        "localhost" | "[::1]" => "127.0.0.1",
        host => host,
    };
    let port = url.port_or_known_default().unwrap_or_default();
    format!(
        "{}://{host}:{port}{}",
        url.scheme(),
        url.path().trim_end_matches('/')
    )
}

fn validated_url(base: &str) -> Option<Url> {
    (crate::js::len(base) <= URL_LIMIT)
        .then(|| openai::model_base_url(base))
        .flatten()
}

fn assign_id(base: &str, taken: &mut HashSet<String>) -> String {
    let mut id = base
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    id.truncate(ID_LIMIT - 4);
    let stem = id.trim_end_matches('-');
    let mut candidate = stem.to_owned();
    let mut suffix = 2;
    while !taken.insert(candidate.clone()) {
        candidate = format!("{stem}-{suffix}");
        suffix += 1;
    }
    candidate
}

pub(super) fn scan(enabled: bool, configured: &[String]) -> Vec<Value> {
    if !enabled {
        return Vec::new();
    }
    scan_targets(&targets(DEFAULT_SERVERS, configured))
}

fn scan_targets(targets: &[Target]) -> Vec<Value> {
    let mut taken = HashSet::new();
    let mut found = Vec::new();
    for batch in targets.chunks(CONCURRENT_PROBES) {
        let results = std::thread::scope(|scope| {
            batch
                .iter()
                .filter_map(|target| {
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || {
                            let list = probe(&target.url, &HeaderMap::new(), SCAN_TIMEOUT).ok()?;
                            Some((target, list))
                        })
                        .ok()
                })
                .collect::<Vec<_>>()
                .into_iter()
                .filter_map(|worker| worker.join().ok().flatten())
                .collect::<Vec<_>>()
        });
        for (target, models) in results {
            found.push(json!({"id": assign_id(&target.id, &mut taken), "name": target.name, "baseUrl": target.base, "models": models}));
        }
    }
    found
}

pub(super) fn discover<F>(
    input: &Value,
    load_credentials: impl FnOnce(&str, &Url) -> Result<Credentials, String>,
    load_catalog: impl FnOnce() -> F,
) -> Result<Value, String>
where
    F: Fn(&str) -> Option<ModelLimits>,
{
    let raw = input["baseUrl"].as_str().ok_or("Base URL is required.")?;
    let base = validated_url(raw)
        .ok_or("Enter an HTTP or HTTPS address without credentials in the URL.")?;
    let saved_id = input
        .get("savedProviderId")
        .map(|value| provider_id(value, false))
        .transpose()?;
    let allow_credentials = base.scheme() == "https" || loopback(&base);
    let headers = discovery_headers(input, allow_credentials, || {
        saved_id.map_or_else(
            || Ok(Credentials::default()),
            |id| load_credentials(id, &base),
        )
    })?;
    let mut models =
        probe(&base, &headers, DISCOVER_TIMEOUT).map_err(|error| error.describe(&base))?;
    models.retain(|model| {
        model["id"]
            .as_str()
            .is_some_and(|id| !contains_credential(id, &headers))
    });
    if models
        .iter()
        .any(|model| model.get("contextWindow").is_none())
    {
        let limits = load_catalog();
        for model in &mut models {
            if model.get("contextWindow").is_none() {
                if let Some((context, output)) = model["id"].as_str().and_then(&limits) {
                    model["contextWindow"] = json!(context);
                    if let Some(output) = output {
                        model["maxOutput"] = json!(output);
                    }
                }
            }
        }
    }
    Ok(json!({"models": models}))
}

fn contains_credential(id: &str, headers: &HeaderMap) -> bool {
    headers.iter().any(|(name, value)| {
        let Ok(value) = value.to_str() else {
            return false;
        };
        let contains = |secret: &str| id == secret || (secret.len() >= 8 && id.contains(secret));
        contains(value)
            || (*name == AUTHORIZATION
                && value
                    .split_once(' ')
                    .is_some_and(|(_, secret)| contains(secret)))
    })
}

fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain("localhost")) => true,
        _ => false,
    }
}

fn discovery_headers(
    input: &Value,
    allow_credentials: bool,
    load_saved: impl FnOnce() -> Result<Credentials, String>,
) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    let mut missing = Vec::new();
    if let Some(entries) = input.get("headers") {
        let entries = entries
            .as_array()
            .filter(|entries| entries.len() <= HEADER_LIMIT)
            .ok_or("Invalid detection headers.")?;
        let mut seen = HashSet::new();
        for entry in entries {
            let name = entry["name"]
                .as_str()
                .filter(|name| name.len() <= ID_LIMIT)
                .and_then(|name| HeaderName::from_bytes(name.as_bytes()).ok())
                .ok_or("Invalid detection header name.")?;
            if matches!(
                name.as_str(),
                "host"
                    | "connection"
                    | "proxy-connection"
                    | "proxy-authorization"
                    | "content-length"
                    | "transfer-encoding"
                    | "keep-alive"
                    | "upgrade"
                    | "te"
                    | "trailer"
                    | "expect"
            ) {
                return Err("The HTTP client manages that header.".into());
            }
            if !seen.insert(name.clone()) {
                return Err("Duplicate detection header name.".into());
            }
            let text = entry["value"]
                .as_str()
                .ok_or("Invalid detection header value.")?;
            if crate::js::len(text) > HEADER_VALUE_LIMIT || text.contains(['\r', '\n']) {
                return Err("Invalid detection header value.".into());
            }
            let text = text.trim_matches([' ', '\t']);
            if text.is_empty() {
                missing.push(name);
            } else {
                let value = header_value(text).ok_or("Invalid detection header value.")?;
                headers.insert(name, value);
            }
        }
    }
    let api_key = input
        .get("apiKey")
        .filter(|value| !value.is_null())
        .map(|value| {
            value
                .as_str()
                .map(crate::js::trim)
                .ok_or("The API key is not text.")
        })
        .transpose()?
        .filter(|key| !key.is_empty());
    let explicit_key = api_key.map(bearer).transpose()?;
    if !allow_credentials {
        if explicit_key.is_some() || !headers.is_empty() {
            return Err(
                "Use HTTPS when sending headers or an API key to a non-loopback address.".into(),
            );
        }
        return Ok(headers);
    }
    let needs_key = explicit_key.is_none() && !headers.contains_key(AUTHORIZATION);
    let saved = if needs_key || !missing.is_empty() {
        load_saved()?
    } else {
        Credentials::default()
    };
    for name in missing {
        if let Some((_, value)) = saved
            .headers
            .iter()
            .find(|(stored, value)| stored.eq_ignore_ascii_case(name.as_str()) && !value.is_empty())
        {
            headers.insert(
                name,
                header_value(value).ok_or("Invalid saved detection header value.")?,
            );
        }
    }
    if let Some(value) = explicit_key {
        headers.insert(AUTHORIZATION, value);
    } else if needs_key {
        if let Some(key) = saved.api_key.as_deref().filter(|key| !key.is_empty()) {
            headers.insert(AUTHORIZATION, bearer(key)?);
        }
    }
    Ok(headers)
}

fn bearer(key: &str) -> Result<HeaderValue, String> {
    header_value(key).ok_or("Invalid API key.")?;
    let mut value =
        HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| "Invalid API key.")?;
    value.set_sensitive(true);
    Ok(value)
}

fn header_value(text: &str) -> Option<HeaderValue> {
    if crate::js::len(text) > HEADER_VALUE_LIMIT {
        return None;
    }
    let mut value = HeaderValue::from_str(text).ok()?;
    value.set_sensitive(true);
    Some(value)
}

fn probe(base: &Url, headers: &HeaderMap, timeout: Duration) -> Result<Vec<Value>, ProbeError> {
    let raw = openai::get_models(base, headers, timeout)?;
    let mut ids = HashSet::new();
    Ok(raw
        .iter()
        .filter_map(|entry| {
            let id = crate::js::trim(entry["id"].as_str()?);
            if id.is_empty() || crate::js::len(id) > ID_LIMIT || !ids.insert(id) {
                return None;
            }
            let mut model = details(entry);
            model.insert("id".into(), json!(id));
            Some(Value::Object(model))
        })
        .take(MAX_MODELS)
        .collect())
}

fn details(entry: &Value) -> Map<String, Value> {
    let mut model = Map::new();
    let context = [
        &entry["limit"]["context"],
        &entry["context_length"],
        &entry["max_model_len"],
    ]
    .into_iter()
    .find_map(|value| integer(value, 1024.0, 100_000_000.0));
    if let Some(context) = context {
        model.insert("contextWindow".into(), json!(context));
        let output = [
            &entry["limit"]["output"],
            &entry["top_provider"]["max_completion_tokens"],
        ]
        .into_iter()
        .find_map(|value| integer(value, 256.0, 1_000_000.0));
        if let Some(output) = output.filter(|&output| output < context) {
            model.insert("maxOutput".into(), json!(output));
        }
    }

    let modalities = entry["modalities"]["input"]
        .as_array()
        .or_else(|| entry["architecture"]["input_modalities"].as_array());
    if let Some(modalities) = modalities {
        let inputs: Vec<_> = ["image", "pdf"]
            .into_iter()
            .filter(|&kind| {
                modalities
                    .iter()
                    .any(|value| value == kind || (kind == "pdf" && value == "file"))
            })
            .collect();
        model.insert("inputs".into(), json!(inputs));
    }

    let reasoning = entry["reasoning"]["supported_efforts"]
        .as_array()
        .or_else(|| entry["reasoning_efforts"].as_array());
    if let Some(reasoning) = reasoning {
        let efforts: Vec<_> = ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .filter(|&kind| reasoning.iter().any(|value| value == kind))
            .collect();
        if !efforts.is_empty() {
            model.insert("reasoningEfforts".into(), json!(efforts));
        }
    }
    model
}

fn integer(input: &Value, min: f64, max: f64) -> Option<u64> {
    let number = input.as_f64()?;
    ((min..=max).contains(&number) && number.fract() == 0.0).then_some(number as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    fn discover(input: &Value) -> Result<Value, String> {
        super::discover(input, |_, _| Ok(Credentials::default()), || |_| None)
    }

    fn serve(response: String) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let worker = thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < until =>
                    {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("loopback fixture did not receive a request: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            stream.write_all(response.as_bytes()).unwrap();
            request
        });
        (base, worker)
    }

    fn json_response(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn explicit_loopback_discovery_preserves_the_path_and_model_details() {
        let listing = json!({"data": [
            {"id": " lab-model ", "limit": {"context": 32768, "output": 4096},
              "modalities": {"input": ["text", "file", "image"]}, "reasoning_efforts": ["high", "low", "high", "unknown"]},
            {"id": "lab-model"}, {"id": " "}, {"id": 2},
            {"id": "small", "context_length": 1024, "limit": {"output": 4096}}
        ]});
        let (base, worker) = serve(json_response(&listing.to_string()));
        let result = discover(&json!({
            "baseUrl": format!("{base}/prefix/v1/?fixture=1"), "apiKey": "fixture-only", "headers": [{"name": "X-Fixture", "value": "one"}],
            "savedProviderId": "fixture-endpoint"
        })).unwrap();
        assert_eq!(
            result,
            json!({"models": [
                {"id": "lab-model", "contextWindow": 32768, "maxOutput": 4096, "inputs": ["image", "pdf"], "reasoningEfforts": ["low", "high"]},
                {"id": "small", "contextWindow": 1024}
            ]})
        );
        let request = worker.join().unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /prefix/v1/models?fixture=1 http/1.1\r\n"));
        assert!(request.contains("authorization: bearer fixture-only\r\n"));
        assert!(request.contains("x-fixture: one\r\n"));
    }

    #[test]
    fn scan_probes_only_unique_configured_targets_and_uses_no_credentials() {
        let (base, worker) = serve(json_response(r#"{"data":[{"id":"scan-fixture"}]}"#));
        let preferred = format!("{base}/v1/");
        let configured = vec![preferred.clone(), preferred.trim_end_matches('/').into()];
        let rows = scan_targets(&targets(&[], &configured));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["baseUrl"], preferred);
        assert_eq!(rows[0]["models"], json!([{"id":"scan-fixture"}]));
        let request = worker.join().unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /v1/models http/1.1\r\n"));
        assert!(!request.contains("authorization:"));
        assert!(scan(false, &configured).is_empty());
        assert_eq!(
            targets(DEFAULT_SERVERS, &["http://localhost:11434/v1/".into()]).len(),
            2
        );
    }

    #[test]
    fn loopback_redirect_does_not_connect_to_the_second_server() {
        let redirect = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        redirect.set_nonblocking(true).unwrap();
        let (base, worker) = serve(format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{}/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            redirect.local_addr().unwrap()
        ));
        let base = openai::model_base_url(&base).unwrap();
        let headers = discovery_headers(&json!({"apiKey": "redirect-fixture-key"}), true, || {
            panic!("an explicit key does not need saved credentials")
        })
        .unwrap();
        assert_eq!(
            probe(&base, &headers, SCAN_TIMEOUT),
            Err(ProbeError::Redirect)
        );
        assert!(
            worker
                .join()
                .unwrap()
                .to_ascii_lowercase()
                .contains("authorization: bearer redirect-fixture-key\r\n")
        );
        assert_eq!(
            redirect.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn loopback_rejects_large_and_non_object_envelopes() {
        let (base, worker) =
            serve("HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\nConnection: close\r\n\r\n".into());
        assert_eq!(
            probe(
                &openai::model_base_url(&base).unwrap(),
                &HeaderMap::new(),
                SCAN_TIMEOUT
            ),
            Err(ProbeError::TooLarge)
        );
        worker.join().unwrap();
        let (base, worker) = serve(json_response("42"));
        assert_eq!(
            probe(
                &openai::model_base_url(&base).unwrap(),
                &HeaderMap::new(),
                SCAN_TIMEOUT
            ),
            Err(ProbeError::Invalid)
        );
        worker.join().unwrap();
    }

    #[test]
    fn blocks_protocol_overrides_and_plaintext_credentials_before_connecting() {
        for input in [
            json!({"headers": [{"name": "Host", "value": "fixture.invalid"}]}),
            json!({"headers": [{"name": "X-Fixture", "value": "one\r\ntwo"}]}),
        ] {
            assert!(
                discovery_headers(&input, true, || panic!(
                    "invalid input must not load credentials"
                ))
                .is_err()
            );
        }
        let result =
            discover(&json!({"baseUrl": "http://fixture.invalid/v1", "apiKey": "fixture-only"}));
        assert!(result.unwrap_err().contains("Use HTTPS"));
    }

    #[cfg(windows)]
    #[test]
    fn saved_credentials_are_restored_for_the_registered_loopback_origin() {
        let store = crate::store::Store::memory();
        let (matching, worker) = serve(json_response(&json!({"data": [
            {"id": "fixture-without-limits"}, {"id": "fixture-server-limit", "limit": {"context": 16384}},
            {"id": "reflected-saved-fixture-key"}, {"id": "reflected-saved-fixture-header"}
        ]}).to_string()));
        crate::custom_providers::tests::save(&store, &json!({
            "id": "fixture", "name": "Fixture", "baseUrl": format!("{matching}/v1"),
            "apiKey": "saved-fixture-key", "models": [{"id":"fixture", "name":"Fixture"}],
            "headers": [{"name":"X-Retain", "value":"saved-fixture-header"},
                {"name":"X-Override", "value":"other-fixture"}, {"name":"X-Unrequested", "value":"not-sent-fixture"}]
        })).unwrap();
        let perform = |base: &str| {
            super::discover(
                &json!({
                    "baseUrl": format!("{base}/v1"), "savedProviderId": "fixture", "apiKey": null,
                    "headers": [{"name":"x-retain", "value":""}, {"name":"x-override", "value":"form-fixture"}]
                }),
                |id, endpoint| crate::custom_providers::discovery_credentials(&store, id, endpoint),
                || |_| Some((32768, Some(4096))),
            )
        };

        assert_eq!(
            perform(&matching).unwrap(),
            json!({"models": [
                {"id":"fixture-without-limits", "contextWindow":32768, "maxOutput":4096},
                {"id":"fixture-server-limit", "contextWindow":16384}
            ]})
        );
        let request = worker.join().unwrap().to_ascii_lowercase();
        assert!(request.contains("authorization: bearer saved-fixture-key\r\n"));
        assert!(request.contains("x-retain: saved-fixture-header\r\n"));
        assert!(request.contains("x-override: form-fixture\r\n"));
        assert!(!request.contains("x-unrequested:"));
        let (different, other_worker) =
            serve(json_response(r#"{"data":[{"id":"different-fixture"}]}"#));
        perform(&different).unwrap();
        let other = other_worker.join().unwrap().to_ascii_lowercase();
        assert!(!other.contains("authorization:"));
        assert!(!other.contains("x-retain:"));
        assert!(other.contains("x-override: form-fixture\r\n"));
    }
}
