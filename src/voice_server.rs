//! OpenAI-compatible voice servers configured by the local desktop user.

mod audio;

use crate::{ipc::Backend, js, secret, store::Store};
use regex::Regex;
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{io::Read, sync::LazyLock, time::Duration};
use url::Url;

const SETTINGS: &str = "voice_server";
const STORE_ERROR: &str = "The voice server settings could not be saved or read.";
const ROUTE_OFF: &str = "This voice route has no configured server.";
const DISCOVERY_LIMIT: usize = 1024 * 1024;
const SPEECH_BODY_LIMIT: usize = 32 * 1024 * 1024;
const MAX_NAME: usize = 256;
const MAX_ENTRIES: usize = 500;
const STATUS_EVENT: &str = "voice:server-settings";
const SET: &str = "voice:set-server";
const PROBE: &str = "voice:probe-server";
// coverage-partial: voice:transcribe — usa servidor de voz configurado; faltam os modelos locais e os provedores nativos.
const TRANSCRIBE: &str = "voice:transcribe";
// coverage-partial: voice:speak — usa servidor de voz configurado; faltam os modelos locais e os provedores nativos.
const SPEAK: &str = "voice:speak";
// coverage-partial: voice:prepare-model — prepara o ditado pela rota configurada; faltam os modelos locais.
const PREPARE: &str = "voice:prepare-model";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Routes {
    dictation: bool,
    speech: bool,
    transcription_model: Option<String>,
    speech_model: Option<String>,
    voice: Option<String>,
}

impl Routes {
    fn parse(input: &Value) -> Option<Self> {
        let field = |key| match input.get(key)? {
            Value::Null => Some(None),
            Value::String(name) if !name.is_empty() && js::len(name) <= MAX_NAME => {
                Some(Some(name.clone()))
            }
            _ => None,
        };
        let routes = Self {
            dictation: input["dictation"].as_bool()?,
            speech: input["speech"].as_bool()?,
            transcription_model: field("transcriptionModel")?,
            speech_model: field("speechModel")?,
            voice: field("voice")?,
        };
        ((!routes.dictation || routes.transcription_model.is_some())
            && (!routes.speech || (routes.speech_model.is_some() && routes.voice.is_some())))
        .then_some(routes)
    }
}

#[derive(Deserialize, Serialize)]
struct Saved {
    address: String,
    routes: Routes,
    encrypted_key: Option<String>,
}

impl Saved {
    fn public(&self) -> Value {
        json!({
            "address": self.address,
            "hasApiKey": self.encrypted_key.is_some(),
            "routes": self.routes,
        })
    }

    fn key(&self) -> Result<Option<String>, String> {
        self.encrypted_key
            .as_deref()
            .map(|key| {
                secret::unprotect(key)
                    .ok_or_else(|| "The saved voice server API key could not be read.".into())
            })
            .transpose()
    }
}

struct Target {
    address: String,
    url: Url,
    key: Option<String>,
}

fn address(input: &str) -> Result<Url, String> {
    let url = Url::parse(input).map_err(|_| "The voice server address is invalid.")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("The voice server address must use HTTP or HTTPS without credentials.".into());
    }
    Ok(url)
}

impl Target {
    fn parse(input: &Value) -> Result<Self, String> {
        let text = input["address"]
            .as_str()
            .map(js::trim)
            .filter(|text| !text.is_empty() && js::len(text) <= 2048)
            .ok_or("A voice server address is required.")?;
        let key = match &input["apiKey"] {
            Value::Null => None,
            Value::String(key) => {
                let key = js::trim(key);
                if key.len() > 4096 || !key.bytes().all(|byte| (b'!'..=b'~').contains(&byte)) {
                    return Err(
                        "The voice server API key has an invalid length or characters.".into(),
                    );
                }
                (!key.is_empty()).then(|| key.to_owned())
            }
            _ => return Err("The API key is not text.".into()),
        };
        Ok(Self {
            address: text.into(),
            url: address(text)?,
            key,
        })
    }

    fn with_saved_key(mut self, previous: Option<&Saved>) -> Result<Self, String> {
        if self.key.is_none()
            && let Some(previous) = previous
            && address(&previous.address)?.origin() == self.url.origin()
        {
            self.key = previous.key()?;
        }
        Ok(self)
    }

    fn from_saved(saved: &Saved) -> Result<Self, String> {
        Ok(Self {
            address: saved.address.clone(),
            url: address(&saved.address)?,
            key: saved.key()?,
        })
    }
}

fn load(db: &Connection) -> Result<Option<Saved>, String> {
    Store::setting_in(db, SETTINGS)
        .map_err(|_| STORE_ERROR)?
        .map(|raw| serde_json::from_str(&raw).map_err(|_| STORE_ERROR.into()))
        .transpose()
}

fn save(store: &Store, input: &Value) -> Result<Value, String> {
    let input = input.get("server").ok_or("A voice server is required.")?;
    let configuration = if input.is_null() {
        None
    } else {
        let routes = Routes::parse(&input["routes"]).ok_or("A voice server needs valid routes.")?;
        Some((Target::parse(input)?, routes))
    };
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| STORE_ERROR)?;
    let result = if let Some((target, routes)) = configuration {
        let previous = load(&tx)?;
        let target = target.with_saved_key(previous.as_ref())?;
        let encrypted_key = target
            .key
            .as_deref()
            .map(|key| {
                #[cfg(not(windows))]
                {
                    let _ = key;
                    Err("Voice server API key storage is unavailable on this platform.")
                }
                #[cfg(windows)]
                secret::protect(key).ok_or("The voice server API key could not be protected.")
            })
            .transpose()?;
        let saved = Saved {
            address: target.address,
            routes,
            encrypted_key,
        };
        let raw = serde_json::to_string(&saved).map_err(|_| STORE_ERROR)?;
        Store::set_setting_in(&tx, SETTINGS, &raw).map_err(|_| STORE_ERROR)?;
        saved.public()
    } else {
        tx.execute("DELETE FROM settings WHERE key = ?1", [SETTINGS])
            .map_err(|_| STORE_ERROR)?;
        Value::Null
    };
    tx.commit().map_err(|_| STORE_ERROR)?;
    Ok(result)
}

struct Failure {
    field: &'static str,
    message: String,
}

impl Failure {
    fn address(message: impl Into<String>) -> Self {
        Self {
            field: "address",
            message: message.into(),
        }
    }

    fn probe(self) -> Value {
        json!({"ok": false, "field": self.field, "message": self.message})
    }
}

struct RequestBody<'a> {
    content_type: &'a str,
    bytes: &'a [u8],
}

fn exchange(
    target: &Target,
    path: &str,
    data: Option<RequestBody<'_>>,
    seconds: u64,
    limit: usize,
) -> Result<Vec<u8>, Failure> {
    let client: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(seconds)))
        .build()
        .into();
    let mut url = target.url.clone();
    let joined = format!("{}/{}", url.path().trim_end_matches('/'), path);
    url.set_path(&joined);
    url.set_fragment(None);
    let authorization = target.key.as_ref().map(|key| format!("Bearer {key}"));
    let response = if let Some(body) = data {
        let mut request = client
            .post(url.as_str())
            .header("Accept", "*/*")
            .header("Content-Type", body.content_type);
        if let Some(header) = authorization {
            request = request.header("Authorization", header);
        }
        request.send(body.bytes)
    } else {
        let mut request = client.get(url.as_str()).header("Accept", "*/*");
        if let Some(header) = authorization {
            request = request.header("Authorization", header);
        }
        request.call()
    };
    let response = response.map_err(|_| Failure::address("The voice server did not respond."))?;
    let status = response.status();
    // The body is read only after the status is checked, so server error text
    // and reflected credentials cannot reach the renderer.
    if status.is_redirection() {
        return Err(Failure::address("The voice server redirected the request."));
    }
    if matches!(status.as_u16(), 401 | 403) {
        return Err(Failure {
            field: "apiKey",
            message: "The voice server refused the API key.".into(),
        });
    }
    if !status.is_success() {
        return Err(Failure::address(format!(
            "The voice server returned HTTP {}.",
            status.as_u16()
        )));
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::address("The voice server response could not be read."))?;
    if bytes.len() > limit {
        return Err(Failure::address("The voice server response is too large."));
    }
    Ok(bytes)
}

fn request_json(
    target: &Target,
    path: &str,
    data: Option<RequestBody<'_>>,
    seconds: u64,
) -> Result<Value, Failure> {
    let bytes = exchange(target, path, data, seconds, DISCOVERY_LIMIT)?;
    serde_json::from_slice(&bytes)
        .map_err(|_| Failure::address("The voice server returned an invalid answer."))
}

fn add_name(names: &mut Vec<String>, value: &str) {
    let name = js::trim(value);
    if !name.is_empty()
        && js::len(name) <= MAX_NAME
        && names.len() < MAX_ENTRIES
        && !names.iter().any(|entry| entry == name)
    {
        names.push(name.into());
    }
}

fn model_lists(body: &Value) -> Result<(Vec<String>, Vec<String>), Failure> {
    static REALTIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|/)gpt-(?:[^/]*[-_.])?(?:realtime|live)(?:[-_.]|$)").unwrap()
    });
    const DICTATION: &[&str] = &[
        "whisper",
        "transcri",
        "stt",
        "asr",
        "parakeet",
        "scribe",
        "canary",
        "sensevoice",
        "speech-to-text",
    ];
    const SPEECH: &[&str] = &[
        "tts",
        "kokoro",
        "piper",
        "orpheus",
        "xtts",
        "kitten",
        "chatterbox",
        "melo",
        "zonos",
        "supertonic",
        "text-to-speech",
    ];
    let models = body["data"]
        .as_array()
        .ok_or_else(|| Failure::address("The voice server did not return a model list."))?;
    let mut dictation = Vec::new();
    let mut speech = Vec::new();
    for entry in models {
        let Some(id) = entry["id"].as_str() else {
            continue;
        };
        let name = js::trim(id).to_ascii_lowercase();
        let includes = |terms: &[&str]| terms.iter().any(|part| name.contains(part));
        let target = match entry["task"].as_str() {
            Some("automatic-speech-recognition") => &mut dictation,
            Some("text-to-speech") => &mut speech,
            _ if REALTIME.is_match(&name) => continue,
            _ if includes(DICTATION) => &mut dictation,
            _ if includes(SPEECH) => &mut speech,
            _ => continue,
        };
        add_name(target, id);
    }
    Ok((dictation, speech))
}

fn voice_names(body: &Value) -> Vec<String> {
    let list = body
        .as_array()
        .or_else(|| body["voices"].as_array())
        .or_else(|| body["data"].as_array());
    let mut voices = Vec::new();
    for entry in list.into_iter().flatten() {
        if let Some(name) = entry.as_str().or_else(|| {
            ["voice_id", "id", "name"]
                .into_iter()
                .find_map(|field| entry[field].as_str())
        }) {
            add_name(&mut voices, name);
        }
    }
    voices
}

fn probe_models(target: &Target) -> Result<Value, Failure> {
    let (transcription, speech) = model_lists(&request_json(target, "models", None, 8)?)?;
    let voices = if speech.is_empty() {
        Vec::new()
    } else {
        ["audio/voices", "audio/speech/voices"]
            .iter()
            .find_map(|path| {
                let voices = voice_names(&request_json(target, path, None, 8).ok()?);
                (!voices.is_empty()).then_some(voices)
            })
            .unwrap_or_else(|| {
                [
                    "alloy", "ash", "coral", "echo", "fable", "nova", "onyx", "sage", "shimmer",
                ]
                .into_iter()
                .map(String::from)
                .collect()
            })
    };
    Ok(
        json!({"ok": true, "models": {"transcription": transcription, "speech": speech, "voices": voices}}),
    )
}

fn probe(store: &Store, input: &Value) -> Result<Value, String> {
    let target = Target::parse(input)?.with_saved_key(load(&store.db())?.as_ref())?;
    Ok(probe_models(&target).unwrap_or_else(Failure::probe))
}

fn transcribe(
    store: &Store,
    input: &Value,
    settings: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    let wav = audio::transcription_wav(input)?;
    let saved = load(&store.db())?.ok_or(ROUTE_OFF)?;
    let model = saved
        .routes
        .transcription_model
        .as_deref()
        .filter(|_| saved.routes.dictation)
        .ok_or(ROUTE_OFF)?;
    let settings = settings()?;
    let language = settings["language"]
        .as_str()
        .filter(|language| *language != "automatic");
    let (content_type, body) = audio::transcription_form(&wav, model, language);
    let response = request_json(
        &Target::from_saved(&saved)?,
        "audio/transcriptions",
        Some(RequestBody {
            content_type: &content_type,
            bytes: &body,
        }),
        120_u64.max(wav.len() as u64 / 32_000),
    )
    .map_err(|failure| failure.message)?;
    let text = response["text"]
        .as_str()
        .ok_or("The voice server returned an invalid transcript.")?;
    Ok(json!({"text": js::trim(text)}))
}

fn speak(store: &Store, input: &Value) -> Result<Value, String> {
    let text = audio::speech_text(input)?;
    let saved = load(&store.db())?.ok_or(ROUTE_OFF)?;
    let (model, voice) = saved
        .routes
        .speech_model
        .as_deref()
        .zip(saved.routes.voice.as_deref())
        .filter(|_| saved.routes.speech)
        .ok_or(ROUTE_OFF)?;
    let bytes = serde_json::to_vec(&json!({
        "model": model, "input": text, "voice": voice, "response_format": "wav",
    }))
    .map_err(|_| "The speech request could not be encoded.")?;
    let wav = exchange(
        &Target::from_saved(&saved)?,
        "audio/speech",
        Some(RequestBody {
            content_type: "application/json",
            bytes: &bytes,
        }),
        120,
        SPEECH_BODY_LIMIT,
    )
    .map_err(|failure| failure.message)?;
    audio::speech_pcm(&wav).ok_or_else(|| "The voice server returned an invalid WAV file.".into())
}

fn prepare(
    store: &Store,
    settings: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    let saved = load(&store.db())?;
    saved
        .filter(|saved| saved.routes.dictation)
        .ok_or(ROUTE_OFF)?;
    let settings = settings()?;
    Ok(json!({
        "modelId": settings["modelId"],
        "phase": "ready",
        "progress": 100,
        "message": null,
    }))
}

pub(crate) fn requires_main(channel: &str) -> bool {
    matches!(channel, SET | PROBE)
}

pub(crate) fn contains_private_input(channel: &str) -> bool {
    matches!(channel, SET | PROBE | SPEAK | TRANSCRIBE)
}

pub(crate) fn handle(
    backend: &Backend,
    channel: &str,
    input: &Value,
) -> Option<Result<Value, String>> {
    let store = &backend.store;
    Some(match channel {
        "voice:get-server" => {
            load(&store.db()).map(|saved| saved.map_or(Value::Null, |saved| saved.public()))
        }
        SET => save(store, input)
            .inspect(|settings| backend.ob.emit_channel(STATUS_EVENT, settings.clone())),
        PROBE => probe(store, input),
        TRANSCRIBE => transcribe(store, input, || crate::voice_preferences::dictation(store)),
        SPEAK => speak(store, input),
        PREPARE => prepare(store, || crate::voice_preferences::dictation(store)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
