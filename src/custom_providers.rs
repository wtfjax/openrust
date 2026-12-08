//! Local custom endpoints and their OpenAI-compatible model choices.

use crate::{ipc::Backend, store::Store};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use url::Url;

const PREFIX: &str = "custom-provider:";
const DEFAULT_HARNESS: &str = "opencode";
const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const NO_SECURE_STORAGE: &str = "This computer has no secure storage, so an API key or a header cannot be saved. Remove them, or use an endpoint that needs no credentials.";
const UNREADABLE: &str = "This computer cannot read the saved API key and headers. Enter the API key and the headers again, so that none of them is lost.";
const NEW_ORIGIN: &str = "The address has a new host or port. Enter the API key and the headers again, so the saved ones do not go to it.";
const NOT_SAVED: &str = "This endpoint is not saved. Refresh the list and try again.";

// coverage-partial: custom-providers:save — endpoint HTTP local; configuração gerenciada dos CLIs OpenCode e Pi ainda falta.
// coverage-partial: custom-providers:update — endpoint HTTP local; migração automática de agentes e reinício de CLI ainda faltam.
// coverage-partial: custom-providers:delete — remoção local de endpoint sem modelos em uso; migração automática de agentes ainda falta.
// coverage-partial: provider-admin:save-custom-provider — endpoint HTTP local; administração remota e configuração gerenciada de CLI ainda faltam.
// coverage-partial: provider-admin:update-custom-provider — endpoint HTTP local; administração remota e migração automática de agentes ainda faltam.
// coverage-partial: provider-admin:delete-custom-provider — remoção local de endpoint sem uso; administração remota e migração automática ainda faltam.

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_efforts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inputs: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
struct Endpoint {
    id: String,
    name: String,
    base_url: String,
    models: Vec<Model>,
    harness: String,
    credentials: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Credentials {
    pub api_key: Option<String>,
    pub headers: Vec<(String, String)>,
}

pub(crate) struct Selection {
    pub base_url: String,
    pub model: String,
    pub max_output: Option<u64>,
    pub reasoning_effort: Option<String>,
    pub credentials: Credentials,
}

enum Action {
    List,
    Save,
    Update,
    Delete,
}

fn action(channel: &str) -> Option<Action> {
    Some(match channel {
        "custom-providers:list" | "provider-admin:list-custom-providers" => Action::List,
        "custom-providers:save" | "provider-admin:save-custom-provider" => Action::Save,
        "custom-providers:update" | "provider-admin:update-custom-provider" => Action::Update,
        "custom-providers:delete" | "provider-admin:delete-custom-provider" => Action::Delete,
        _ => return None,
    })
}

pub fn contains_secret(channel: &str) -> bool {
    matches!(action(channel), Some(Action::Save | Action::Update))
        || channel == "provider-detection:discover-models"
}

fn bounded(value: &Value, maximum: usize, label: &str) -> Result<String, String> {
    let text = value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("{label} is required."))?;
    if text.encode_utf16().count() > maximum {
        return Err(format!("{label} is too long."));
    }
    Ok(text.to_owned())
}

pub(crate) fn provider_id(value: &Value, creating: bool) -> Result<&str, String> {
    let known = [
        "codex",
        "claude",
        "grok",
        "opencode",
        "antigravity",
        "cursor",
        "cline",
        "pi",
        "muse",
        "inception",
        "deepseek",
        "openrouter",
        "hermes",
        "acp",
        "kimi",
        "devin",
        "copilot",
        "mistral",
    ];
    value
        .as_str()
        .filter(|id| {
            let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
            id.len() <= 128
                && id.bytes().next().is_some_and(valid)
                && id.bytes().all(|b| valid(b) || matches!(b, b'_' | b'-'))
                && !(if creating { &known[..] } else { &known[..4] }).contains(id)
        })
        .ok_or_else(|| "A provider ID must be lowercase letters, digits, `-` or `_`.".into())
}

fn parse_url(input: &str) -> Result<Url, String> {
    let url = Url::parse(input).map_err(|_| "The base URL is not a URL.")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("The base URL must start with http:// or https://.".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "The base URL must hold no username or password. Put the credential in a header."
                .into(),
        );
    }
    Ok(url)
}

fn same_origin(saved: &str, requested: &Url) -> bool {
    parse_url(saved).is_ok_and(|saved| saved.origin() == requested.origin())
}

fn qualified(id: &str, harness: &str, model: &str) -> String {
    let plain = format!("{id}/{model}");
    if harness == "pi" {
        if crate::model_visibility::is_model_id(&json!(plain)) && !model.starts_with("b64:") {
            return plain;
        }
        return format!("{id}/b64:{}", URL_SAFE_NO_PAD.encode(model));
    }
    if crate::model_visibility::is_model_id(&json!(plain)) {
        return plain;
    }
    let mut result = format!("{id}/");
    for ch in model.chars() {
        if "!#$%&()*+;<>?@^{|}~=".contains(ch) {
            result.push_str(&format!("={:02X}", ch as u32));
        } else {
            result.push(ch);
        }
    }
    result
}

fn numeric_field(
    model: &Value,
    field: &str,
    min: u64,
    max: u64,
    label: &str,
) -> Result<Option<u64>, String> {
    model
        .get(field)
        .map(|value| {
            value
                .as_u64()
                .filter(|number| (min..=max).contains(number))
                .ok_or_else(|| {
                    format!(
                        "A model's {label} must be a whole number of tokens from {min} to {max}."
                    )
                })
        })
        .transpose()
}

fn ordered_field(
    model: &Value,
    field: &str,
    allowed: &[&str],
    label: &str,
) -> Result<Option<Vec<String>>, String> {
    model
        .get(field)
        .map(|value| {
            let invalid = || format!("A model's {label} are not valid.");
            let items = value.as_array().ok_or_else(invalid)?;
            let mut previous = None;
            items
                .iter()
                .map(|value| {
                    let item = value.as_str().ok_or_else(invalid)?;
                    let index = allowed
                        .iter()
                        .position(|candidate| *candidate == item)
                        .filter(|index| previous.is_none_or(|previous| *index > previous))
                        .ok_or_else(invalid)?;
                    previous = Some(index);
                    Ok(item.to_owned())
                })
                .collect()
        })
        .transpose()
}

fn parse_models(id: &str, value: &Value) -> Result<Vec<Model>, String> {
    let values = value
        .as_array()
        .filter(|values| !values.is_empty())
        .ok_or("At least one model is required.")?;
    if values.len() > 64 {
        return Err("There are too many models.".into());
    }
    let mut seen = HashSet::new();
    values
        .iter()
        .map(|model| {
            if !model.is_object() {
                return Err("Every model needs an ID and a name.".into());
            }
            let model_id = bounded(&model["id"], 128, "Model ID")?;
            let listed = qualified(id, DEFAULT_HARNESS, &model_id);
            if !crate::model_visibility::is_model_id(&json!(listed)) {
                return Err("A model ID has an unusable character.".into());
            }
            if !seen.insert(listed) {
                return Err("Two models have the same ID.".into());
            }
            Ok(Model {
                id: model_id,
                name: bounded(&model["name"], 160, "Model name")?,
                context_window: numeric_field(
                    model,
                    "contextWindow",
                    1_024,
                    100_000_000,
                    "context window",
                )?,
                max_output: numeric_field(model, "maxOutput", 256, 1_000_000, "max output")?,
                reasoning_efforts: ordered_field(
                    model,
                    "reasoningEfforts",
                    EFFORTS,
                    "reasoning efforts",
                )?,
                inputs: ordered_field(model, "inputs", &["image", "pdf"], "input kinds")?,
            })
        })
        .collect()
}

fn parse_key(value: Option<&Value>, update: bool) -> Result<Option<String>, String> {
    let Some(value) = value.filter(|value| update || !value.is_null()) else {
        return Ok(None);
    };
    let key = value.as_str().ok_or("The API key is not text.")?.trim();
    if key.encode_utf16().count() > 4_096 {
        return Err("The API key is too long.".into());
    }
    if key.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(
            "The provider key contains a space or a character that a key cannot contain.".into(),
        );
    }
    Ok((!key.is_empty()).then(|| key.to_owned()))
}

type HeaderInput = (String, Option<String>);

fn parse_headers(value: &Value, update: bool) -> Result<Vec<HeaderInput>, String> {
    let headers = value.as_array().ok_or("The headers are not a list.")?;
    if headers.len() > 32 {
        return Err("There are too many headers.".into());
    }
    let mut seen = HashSet::new();
    headers
        .iter()
        .map(|header| {
            if !header.is_object() {
                return Err("Every header needs a name and a value.".into());
            }
            let name = header["name"]
                .as_str()
                .filter(|name| ureq::http::HeaderName::from_bytes(name.as_bytes()).is_ok())
                .ok_or("A header name has a character HTTP does not allow.")?;
            if name.len() > 128 {
                return Err("A header name is too long.".into());
            }
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host"
                    | "connection"
                    | "content-length"
                    | "transfer-encoding"
                    | "upgrade"
                    | "proxy-authorization"
            ) {
                return Err("This header is managed by the HTTP client.".into());
            }
            if !seen.insert(lower) {
                return Err("Two headers have the same name.".into());
            }
            let value = header
                .get("value")
                .ok_or("A header value is missing or too long.")?;
            if update && value.is_null() {
                return Ok((name.into(), None));
            }
            let value = value
                .as_str()
                .filter(|value| {
                    value.encode_utf16().count() <= 4_096
                        && ureq::http::HeaderValue::from_bytes(value.as_bytes()).is_ok()
                })
                .ok_or("A header value is missing or too long.")?;
            Ok((name.into(), Some(value.into())))
        })
        .collect()
}

fn open_credentials(sealed: Option<&str>) -> Result<Credentials, String> {
    let Some(sealed) = sealed else {
        return Ok(Credentials::default());
    };
    if !cfg!(windows) {
        return Err(UNREADABLE.into());
    }
    let plain = crate::secret::unprotect(sealed).ok_or(UNREADABLE)?;
    serde_json::from_str(&plain).map_err(|_| UNREADABLE.into())
}

fn seal(credentials: &Credentials) -> Result<Option<String>, String> {
    if credentials.api_key.is_none() && credentials.headers.is_empty() {
        return Ok(None);
    }
    if !cfg!(windows) {
        return Err(NO_SECURE_STORAGE.into());
    }
    let plain = serde_json::to_string(credentials).map_err(|_| NO_SECURE_STORAGE)?;
    crate::secret::protect(&plain)
        .map(Some)
        .ok_or_else(|| NO_SECURE_STORAGE.into())
}

fn updated_credentials(
    current: Option<&Endpoint>,
    base_url: &Url,
    key: Option<String>,
    input_headers: Option<Vec<HeaderInput>>,
) -> Result<Option<String>, String> {
    let original = current.and_then(|current| current.credentials.as_deref());
    let same_origin = current.is_none_or(|current| same_origin(&current.base_url, base_url));
    if key.is_none() && input_headers.is_none() {
        if !same_origin && original.is_some() {
            return Err(NEW_ORIGIN.into());
        }
        return Ok(original.map(str::to_owned));
    }
    let retain_header = input_headers
        .as_ref()
        .is_some_and(|headers| headers.iter().any(|(_, value)| value.is_none()));
    let saved = if key.is_none() || input_headers.is_none() || retain_header {
        open_credentials(original)?
    } else {
        Credentials::default()
    };
    let kept_secret = key.is_none() && saved.api_key.is_some()
        || input_headers.is_none() && !saved.headers.is_empty()
        || retain_header;
    if !same_origin && kept_secret {
        return Err(NEW_ORIGIN.into());
    }
    let headers = match input_headers {
        None => saved.headers,
        Some(headers) => headers
            .into_iter()
            .map(|(name, value)| {
                let value = value
                    .or_else(|| {
                        saved
                            .headers
                            .iter()
                            .find(|(old, _)| *old == name)
                            .map(|(_, value)| value.clone())
                    })
                    .ok_or_else(|| format!("The header {name} needs a value."))?;
                Ok::<_, String>((name, value))
            })
            .collect::<Result<_, _>>()?,
    };
    seal(&Credentials {
        api_key: key.or(saved.api_key),
        headers,
    })
}

fn query(db: &Connection, id: &str) -> Result<Option<Endpoint>, String> {
    let value: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            [format!("{PREFIX}{id}")],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| "The saved endpoint could not be read.")?;
    value
        .map(|value| {
            serde_json::from_str(&value).map_err(|_| "The saved endpoint could not be read.".into())
        })
        .transpose()
}

pub(crate) fn discovery_credentials(
    store: &Store,
    id: &str,
    requested: &Url,
) -> Result<Credentials, String> {
    let endpoint = query(&store.db(), id)?;
    let Some(endpoint) = endpoint.filter(|endpoint| same_origin(&endpoint.base_url, requested))
    else {
        return Ok(Credentials::default());
    };
    open_credentials(endpoint.credentials.as_deref())
}

fn list(db: &Connection) -> Result<Vec<Endpoint>, String> {
    let error = |_| "The saved endpoints could not be read.".to_owned();
    let mut statement = db
        .prepare("SELECT value FROM settings WHERE key GLOB 'custom-provider:*' ORDER BY rowid")
        .map_err(error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(error)?;
    rows.map(|row| {
        serde_json::from_str(&row.map_err(error)?)
            .map_err(|_| "The saved endpoint could not be read.".into())
    })
    .collect()
}

fn summaries(db: &Connection) -> Result<Value, String> {
    let providers = list(db)?
        .into_iter()
        .map(|endpoint| {
            let credentials = open_credentials(endpoint.credentials.as_deref()).unwrap_or_default();
            json!({"id": endpoint.id, "name": endpoint.name, "baseUrl": endpoint.base_url,
               "models": endpoint.models, "harness": endpoint.harness,
               "hasApiKey": credentials.api_key.is_some(),
               "headerNames": credentials.headers.iter().map(|(name, _)| name).collect::<Vec<_>>()})
        })
        .collect::<Vec<_>>();
    Ok(json!(providers))
}

fn protect_active_model(
    db: &Connection,
    current: &Endpoint,
    retained: &[Model],
    harness: &str,
) -> Result<(), String> {
    let mut check = db
        .prepare("SELECT EXISTS(SELECT 1 FROM agents WHERE provider=?1 AND model=?2)")
        .map_err(|_| "The endpoint's model usage could not be checked.")?;
    for model in &current.models {
        if harness == current.harness && retained.iter().any(|next| next.id == model.id) {
            continue;
        }
        let id = qualified(&current.id, &current.harness, &model.id);
        let used: bool = check
            .query_row(params![current.harness, id], |row| row.get(0))
            .map_err(|_| "The endpoint's model usage could not be checked.")?;
        if used {
            return Err("Choose another model for the agents using this endpoint before removing their model.".into());
        }
    }
    Ok(())
}

fn change(store: &Store, action: Action, input: &Value) -> Result<Value, String> {
    if matches!(action, Action::List) {
        return summaries(&store.db());
    }
    if !input.is_object() {
        return Err("Invalid endpoint.".into());
    }
    let id = provider_id(&input["id"], matches!(action, Action::Save))?;
    let mut db = store.db();
    let transaction = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "The endpoint could not be saved.")?;
    let existing = query(&transaction, id)?;
    let key = format!("{PREFIX}{id}");
    if matches!(action, Action::Delete) {
        if let Some(current) = &existing {
            protect_active_model(&transaction, current, &[], &current.harness)?;
        }
        transaction
            .execute("DELETE FROM settings WHERE key=?1", [key])
            .map_err(|_| "The endpoint could not be removed.")?;
    } else {
        let updating = matches!(action, Action::Update);
        match (updating, existing.is_some()) {
            (false, true) => return Err("An endpoint with this provider ID is already saved. Remove it first, or use another ID.".into()),
            (true, false) => return Err(NOT_SAVED.into()),
            _ => {}
        }
        let name = bounded(&input["name"], 80, "Display name")?;
        let base_url = bounded(&input["baseUrl"], 2_048, "Base URL")?;
        let url = parse_url(&base_url)?;
        let models = parse_models(id, &input["models"])?;
        let harness = match input.get("harness") {
            None => existing
                .as_ref()
                .map_or(DEFAULT_HARNESS, |entry| entry.harness.as_str()),
            Some(value) => value
                .as_str()
                .filter(|harness| matches!(*harness, "opencode" | "pi"))
                .ok_or("Invalid harness.")?,
        };
        if let Some(current) = &existing {
            protect_active_model(&transaction, current, &models, harness)?;
        }
        // Pi may need a longer encoded public model ID than the OpenCode form.
        if models.iter().any(|model| {
            !crate::model_visibility::is_model_id(&json!(qualified(id, harness, &model.id)))
        }) {
            return Err("A model ID has an unusable character.".into());
        }
        let credentials = updated_credentials(
            existing.as_ref(),
            &url,
            parse_key(input.get("apiKey"), updating)?,
            input
                .get("headers")
                .map(|headers| parse_headers(headers, updating))
                .transpose()?,
        )?;
        let endpoint = Endpoint {
            id: id.into(),
            name,
            base_url,
            models,
            harness: harness.into(),
            credentials,
        };
        let stored =
            serde_json::to_string(&endpoint).map_err(|_| "The endpoint could not be saved.")?;
        Store::set_setting_in(&transaction, &key, &stored)
            .map_err(|_| "The endpoint could not be saved.")?;
    }
    let providers = summaries(&transaction)?;
    transaction
        .commit()
        .map_err(|_| "The endpoint change could not be saved.")?;
    // The native HTTP runner reads the saved configuration for each turn and has no persistent CLI to restart.
    Ok(json!({"providers": providers, "restart": "not-running"}))
}

pub fn handle(
    b: &Backend,
    channel: &str,
    scope: &Value,
    payload: &Value,
) -> Option<Result<Value, String>> {
    let action = action(channel)?;
    let scoped = channel.starts_with("provider-admin:");
    if scoped && scope["serverId"] != crate::ob::LOCAL_SERVER {
        return Some(Err(
            "Providers can only be changed on the computer that runs the agents.".into(),
        ));
    }
    let mutating = !matches!(action, Action::List);
    let result = change(&b.store, action, payload);
    if mutating && result.is_ok() {
        b.ob.event(
            json!({"type":"status", "status":crate::provider_admin::status(&b.store, &b.detected)}),
        );
    }
    Some(result)
}

pub(crate) fn selection(
    store: &Store,
    agent: &crate::store::Agent,
) -> Result<Option<Selection>, String> {
    if !matches!(agent.provider.as_str(), "opencode" | "pi") {
        return Ok(None);
    }
    let Some((id, _)) = agent.model.split_once('/') else {
        return Ok(None);
    };
    let Some(endpoint) = query(&store.db(), id)? else {
        return Ok(None);
    };
    if endpoint.harness != agent.provider {
        return Err("The selected model belongs to a different custom endpoint harness.".into());
    }
    let model = endpoint
        .models
        .into_iter()
        .find(|model| qualified(&endpoint.id, &endpoint.harness, &model.id) == agent.model)
        .ok_or("The selected custom endpoint model is no longer available.")?;
    let meta = serde_json::from_str::<Value>(&agent.meta).unwrap_or_default();
    let reasoning_effort = meta["reasoningEffort"]
        .as_str()
        .filter(|picked| {
            model
                .reasoning_efforts
                .as_ref()
                .is_some_and(|efforts| efforts.iter().any(|allowed| allowed == picked))
        })
        .map(str::to_owned);
    Ok(Some(Selection {
        base_url: endpoint.base_url,
        model: model.id,
        max_output: model.max_output,
        reasoning_effort,
        credentials: open_credentials(endpoint.credentials.as_deref())?,
    }))
}

pub(crate) fn model_choices(store: &Store) -> Vec<Value> {
    list(&store.db()).unwrap_or_default().into_iter().flat_map(|endpoint| {
        endpoint.models.into_iter().map(move |model| {
            let efforts = model.reasoning_efforts.unwrap_or_default();
            let default_effort = if efforts.iter().any(|effort| effort == "medium") { "medium" }
                else { efforts.first().map_or("medium", String::as_str) };
            let combined = format!("{}/{}", endpoint.name, model.name);
            let name: String = combined.chars().scan(0, |length, ch| {
                *length += ch.len_utf16();
                (*length <= 160).then_some(ch)
            }).collect();
            json!({"provider": endpoint.harness, "id": qualified(&endpoint.id, &endpoint.harness, &model.id),
                   "name": name, "description": "Endpoint OpenAI-compatible", "defaultReasoningEffort": default_effort,
                   "supportedReasoningEfforts": efforts, "reasoningEffortConfigurable": !efforts.is_empty(),
                   "workspaceOnlyUnavailable": true, "inputs": []})
        })
    }).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn save(store: &Store, input: &Value) -> Result<Value, String> {
        change(store, Action::Save, input)
    }

    #[test]
    fn discovery_checks_the_origin_before_opening_saved_credentials() {
        let store = Store::memory();
        let db = store.db();
        Store::set_setting_in(
            &db,
            "custom-provider:fixture",
            &json!({
                "id": "fixture", "name": "Fixture", "base_url": "http://localhost:18100/v1",
                "models": [], "harness": "opencode", "credentials": "invalid-fixture-ciphertext"
            })
            .to_string(),
        )
        .unwrap();
        drop(db);
        for address in [
            "http://localhost:18101/v1",
            "https://localhost:18100/v1",
            "http://127.0.0.1:18100/v1",
        ] {
            let credentials =
                discovery_credentials(&store, "fixture", &Url::parse(address).unwrap()).unwrap();
            assert!(credentials.api_key.is_none() && credentials.headers.is_empty());
        }
        let same = Url::parse("http://localhost:18100/other").unwrap();
        assert!(discovery_credentials(&store, "fixture", &same).is_err());
    }

    pub(super) fn input(url: &str) -> Value {
        json!({"id":"fixture", "name":"Fixture", "baseUrl":url,
            "models":[{"id":"one@2026", "name":"First", "maxOutput":256}]})
    }

    #[test]
    fn saves_selects_edits_and_removes_a_local_endpoint() {
        let store = Store::memory();
        let mut p = input("http://localhost:18100/v1");
        let result = change(&store, Action::Save, &p).unwrap();
        assert_eq!(result["providers"][0]["harness"], "opencode");
        assert_eq!(model_choices(&store)[0]["id"], "fixture/one=402026");
        assert_eq!(
            change(&store, Action::Save, &p).unwrap_err(),
            "An endpoint with this provider ID is already saved. Remove it first, or use another ID."
        );
        let agent = crate::store::Agent {
            id: "owner".into(),
            name: "Owner".into(),
            provider: "opencode".into(),
            model: "fixture/one=402026".into(),
            ..Default::default()
        };
        let chosen = selection(&store, &agent).unwrap().unwrap();
        assert_eq!(chosen.model, "one@2026");
        assert_eq!(chosen.max_output, Some(256));
        store.insert_agent(&agent).unwrap();
        assert!(change(&store, Action::Delete, &p).is_err());
        p["name"] = json!("Renamed");
        assert_eq!(
            change(&store, Action::Update, &p).unwrap()["providers"][0]["name"],
            "Renamed"
        );
        store.delete_agent(&agent.id);
        assert_eq!(
            change(&store, Action::Delete, &p).unwrap()["providers"],
            json!([])
        );
        assert_eq!(
            change(&store, Action::List, &Value::Null).unwrap(),
            json!([])
        );
    }

    #[cfg(windows)]
    #[test]
    fn keeps_secrets_sealed_and_requires_reentry_for_a_new_origin() {
        let store = Store::memory();
        let mut p = input("http://localhost:18100/v1");
        p["apiKey"] = json!("fixture-key-with-no-external-access");
        p["headers"] =
            json!([{"name":"X-Fixture", "value":"fixture-header-with-no-external-access"}]);
        let saved = change(&store, Action::Save, &p).unwrap().to_string();
        assert!(!saved.contains("fixture-key-with"));
        assert!(!saved.contains("fixture-header-with"));
        assert!(
            !store
                .setting("custom-provider:fixture")
                .unwrap()
                .contains("with-no-external-access")
        );

        let mut edit = input("http://localhost:18100/new-v1");
        edit["headers"] = json!([{"name":"X-Fixture", "value":null}]);
        assert_eq!(
            change(&store, Action::Update, &edit).unwrap()["providers"][0]["hasApiKey"],
            true
        );
        edit["baseUrl"] = json!("http://localhost:18101/v1");
        assert_eq!(
            change(&store, Action::Update, &edit).unwrap_err(),
            NEW_ORIGIN
        );
        assert_eq!(
            change(&store, Action::List, &Value::Null).unwrap()[0]["baseUrl"],
            "http://localhost:18100/new-v1"
        );
        edit["apiKey"] = json!("replacement-fixture-key");
        edit["headers"] = json!([]);
        assert_eq!(
            change(&store, Action::Update, &edit).unwrap()["providers"][0]["headerNames"],
            json!([])
        );
    }

    #[test]
    fn rejects_unsafe_urls_duplicate_headers_and_invalid_models() {
        let store = Store::memory();
        assert!(
            change(
                &store,
                Action::Save,
                &input("http://username:password@localhost/v1")
            )
            .is_err()
        );
        assert!(change(&store, Action::Save, &input("file:///C:/fixture")).is_err());
        let mut p = input("http://localhost/v1");
        p["headers"] =
            json!([{"name":"X-Fixture", "value":"one"}, {"name":"x-fixture", "value":"two"}]);
        assert_eq!(
            change(&store, Action::Save, &p).unwrap_err(),
            "Two headers have the same name."
        );
        p["headers"] = json!([]);
        p["models"][0]["id"] = json!("spaces not allowed");
        assert_eq!(
            change(&store, Action::Save, &p).unwrap_err(),
            "A model ID has an unusable character."
        );
        assert!(store.setting("custom-provider:fixture").is_none());
    }
}
