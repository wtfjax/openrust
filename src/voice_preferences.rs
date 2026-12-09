//! Local voice settings in OpenBot's v1 preference-file format.

use serde_json::{Value, json};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

const PARAKEET: &str = "parakeet-tdt-0.6b-v3";
const WHISPER: &str = "whisper-turbo";
const AUTOMATIC: &str = "automatic";
const SPEEDS: &[f64] = &[0.75, 1.0, 1.25, 1.5, 2.0];
const PAUSES: &[f64] = &[1500.0, 2000.0, 3000.0, 5000.0];
const VOICE_MODELS: &[&str] = &[
    PARAKEET,
    "parakeet-unified-en-0.6b",
    "bark-3.0-plus",
    WHISPER,
    "cohere-transcribe-03-2026",
    "parakeet-ultra",
    "qwen3-asr-0.6b",
    "sense-voice-small",
    "zipformer-thai",
    "elevenlabs-scribe-v2-realtime",
    "groq-whisper-large-v3-turbo",
    "groq-whisper-large-v3",
];
const WHISPER_LANGUAGES: &[&str] = &[
    "af", "am", "ar", "az", "be", "bg", "bn", "bs", "ca", "cs", "cy", "da", "de", "el", "en", "es",
    "et", "eu", "fa", "fi", "fr", "gl", "gu", "he", "hi", "hr", "hu", "hy", "id", "is", "it", "ja",
    "jw", "ka", "kk", "km", "kn", "ko", "lo", "lt", "lv", "mk", "ml", "mn", "mr", "ms", "mt", "my",
    "ne", "nl", "no", "pa", "pl", "pt", "ro", "ru", "si", "sk", "sl", "sq", "sr", "su", "sv", "sw",
    "ta", "te", "th", "tr", "uk", "ur", "uz", "vi", "yue", "zh",
];
const PARAKEET_LANGUAGES: &[&str] = &[
    "bg", "cs", "da", "de", "el", "en", "es", "et", "fi", "fr", "hr", "hu", "it", "lt", "lv", "mt",
    "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "uk",
];
const SPEECH_MODELS: &[&str] = &[
    "supertonic-3",
    "elevenlabs-flash-v2.5",
    "elevenlabs-multilingual-v2",
    "elevenlabs-v4-turbo",
    "elevenlabs-v4",
    "elevenlabs-v3",
    "xai-tts",
];
const SPEECH_VOICES: &[&str] = &["F1", "F2", "F3", "F4", "F5", "M1", "M2", "M3", "M4", "M5"];
const ELEVENLABS_VOICES: &[&str] = &["alice", "chris", "eric", "george", "jessica", "sarah"];
const XAI_VOICES: &[&str] = &["eve", "ara", "leo", "rex", "sal"];
const CODEX_VOICES: &[&str] = &[
    "juniper", "maple", "spruce", "ember", "vale", "breeze", "arbor", "sol", "cove", "aube",
    "bubbie", "haetsal", "hanul", "himari", "leher", "miko", "neer", "porto", "rindo", "rio",
    "rivage", "selva", "sonna", "tinta", "viola",
];

pub(crate) fn valid_speech_voice(input: &Value) -> bool {
    choice(input, SPEECH_VOICES).is_some()
}

fn read_v1(path: &Path) -> Result<Value, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Value::Null),
        Err(_) => return Err("Local voice preferences could not be read.".into()),
    };
    let value: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    Ok(if value["version"].as_f64() == Some(1.0) {
        value
    } else {
        Value::Null
    })
}

fn choice<'a>(value: &'a Value, allowed: &[&str]) -> Option<&'a str> {
    value.as_str().filter(|item| allowed.contains(item))
}

fn number(value: &Value, allowed: &[f64]) -> Option<f64> {
    value.as_f64().filter(|number| allowed.contains(number))
}

fn dictation_language(input: &Value) -> Option<&str> {
    if input.as_str() == Some(AUTOMATIC) {
        Some(AUTOMATIC)
    } else {
        choice(input, WHISPER_LANGUAGES)
    }
}

fn default_dictation_model(locale: &str) -> &'static str {
    let locale = locale.to_ascii_lowercase();
    let code = locale.split(['-', '_', '.']).next().unwrap_or_default();
    let language = match code {
        "nb" | "nn" => "no",
        "iw" => "he",
        "jv" => "jw",
        other => other,
    };
    if WHISPER_LANGUAGES.contains(&language) && !PARAKEET_LANGUAGES.contains(&language) {
        WHISPER
    } else {
        PARAKEET
    }
}

fn preferred_languages(value: &Value) -> Option<&[Value]> {
    let languages = value.as_array()?;
    if !(1..=8).contains(&languages.len()) {
        return None;
    }
    languages
        .iter()
        .enumerate()
        .all(|(index, language)| {
            choice(language, WHISPER_LANGUAGES).is_some() && !languages[..index].contains(language)
        })
        .then_some(languages.as_slice())
}

fn read_dictation(path: &Path, locale: impl FnOnce() -> String) -> Result<Value, String> {
    let value = read_v1(path)?;
    let language = dictation_language(&value["language"]);
    let (model, language, preferred, saved) =
        match (choice(&value["modelId"], VOICE_MODELS), language) {
            (Some(model), Some(language)) => (
                model,
                language,
                preferred_languages(&value["preferredLanguages"]),
                true,
            ),
            _ => (default_dictation_model(&locale()), AUTOMATIC, None, false),
        };
    Ok(
        json!({"modelId": model, "language": language, "preferredLanguages": preferred, "saved": saved}),
    )
}

fn read_speech(path: &Path) -> Result<Value, String> {
    let saved = read_v1(path)?;
    let saved = match (
        saved["readReplies"].as_bool(),
        choice(&saved["voice"], SPEECH_VOICES),
    ) {
        (Some(_), Some(_)) => saved,
        _ => Value::Null,
    };
    Ok(speech_settings(&saved))
}

fn speech_settings(saved: &Value) -> Value {
    let voice = |key, allowed, default| choice(&saved[key], allowed).unwrap_or(default);
    json!({
        "readReplies": saved["readReplies"] == true,
        "modelId": voice("modelId", SPEECH_MODELS, "supertonic-3"),
        "voice": voice("voice", SPEECH_VOICES, "F1"),
        "elevenLabsVoice": voice("elevenLabsVoice", ELEVENLABS_VOICES, "alice"),
        "xaiVoice": voice("xaiVoice", XAI_VOICES, "eve"),
        "speed": number(&saved["speed"], SPEEDS).unwrap_or(1.0),
        "codexLive": saved["codexLive"] == true,
        "codexLiveVoice": choice(&saved["codexLiveVoice"], CODEX_VOICES),
        "turnPauseMs": number(&saved["turnPauseMs"], PAUSES).unwrap_or(1500.0) as u32,
    })
}

fn write_v1(path: &Path, value: &Value) -> Result<(), String> {
    let error = |_| "Local voice preferences could not be saved.".to_owned();
    let parent = path
        .parent()
        .ok_or("The voice preference path is invalid.")?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(error)?;
    serde_json::to_writer(&mut file, value)
        .map_err(|_| "Local voice preferences could not be saved.".to_owned())?;
    file.flush().map_err(error)?;
    file.as_file().sync_all().map_err(error)?;
    file.persist(path).map_err(|failure| error(failure.error))?;
    Ok(())
}

fn save_dictation(path: &Path, input: &Value) -> Result<Value, String> {
    let invalid = "Voice settings need a known model and language.";
    let model = choice(&input["modelId"], VOICE_MODELS).ok_or(invalid)?;
    let language = dictation_language(&input["language"]).ok_or(invalid)?;
    let preferred = &input["preferredLanguages"];
    let mut saved = json!({"version": 1, "modelId": model, "language": language});
    if !preferred.is_null() {
        let languages = preferred_languages(preferred)
            .ok_or("Voice settings need known, distinct preferred languages.")?;
        saved["preferredLanguages"] = json!(languages);
    }
    write_v1(path, &saved)?;
    Ok(
        json!({"modelId": model, "language": language, "preferredLanguages": preferred, "saved": true}),
    )
}

fn save_speech(path: &Path, input: &Value) -> Result<Value, String> {
    if !input["readReplies"].is_boolean()
        || choice(&input["modelId"], SPEECH_MODELS).is_none()
        || choice(&input["voice"], SPEECH_VOICES).is_none()
        || choice(&input["elevenLabsVoice"], ELEVENLABS_VOICES).is_none()
        || choice(&input["xaiVoice"], XAI_VOICES).is_none()
        || number(&input["speed"], SPEEDS).is_none()
        || !input["codexLive"].is_boolean()
        || !input
            .get("codexLiveVoice")
            .is_some_and(|voice| voice.is_null() || choice(voice, CODEX_VOICES).is_some())
        || number(&input["turnPauseMs"], PAUSES).is_none()
    {
        return Err("Speech settings need a known model, voice, speed and pause.".into());
    }
    let settings = speech_settings(input);
    let mut saved = settings.clone();
    saved["version"] = json!(1);
    write_v1(path, &saved)?;
    Ok(settings)
}

#[cfg(windows)]
fn system_language() -> String {
    use std::ptr::null_mut;
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

    let mut count = 0;
    let mut length = 0;
    // SAFETY: With a null language buffer and zero length, the API reports its required capacity.
    let sized = unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, null_mut(), &mut length)
    };
    if sized == 0 || length == 0 {
        return String::new();
    }

    let mut languages = vec![0; length as usize];
    // SAFETY: The language buffer has room for the requested number of UTF-16 code units.
    let loaded = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            languages.as_mut_ptr(),
            &mut length,
        )
    };
    if loaded == 0 {
        return String::new();
    }

    let first = languages
        .split(|unit| *unit == 0)
        .next()
        .unwrap_or_default();
    String::from_utf16_lossy(first)
}

#[cfg(not(windows))]
fn system_language() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

pub(crate) fn dictation(store: &crate::store::Store) -> Result<Value, String> {
    read_dictation(&preference_path("voice-preference.json"), || {
        crate::prefs::current_in(store, "app:get-language-preference")
            .and_then(|value| value["language"].as_str().map(str::to_owned))
            .filter(|language| language != "system")
            .unwrap_or_else(system_language)
    })
}

pub(crate) fn speech() -> Result<Value, String> {
    read_speech(&preference_path("speech-preference.json"))
}

pub(crate) fn set_dictation(input: &Value) -> Result<Value, String> {
    save_dictation(&preference_path("voice-preference.json"), input)
}

pub(crate) fn set_speech(input: &Value) -> Result<Value, String> {
    save_speech(&preference_path("speech-preference.json"), input)
}

fn preference_path(name: &str) -> PathBuf {
    crate::paths::root().join(".openrust").join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_defaults_follow_locale_until_a_valid_preference_exists() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("voice-preference.json");
        for (locale, model) in [
            ("pt-BR", PARAKEET),
            ("ja-JP", WHISPER),
            ("nb_NO", WHISPER),
            ("invalid", PARAKEET),
        ] {
            assert_eq!(
                read_dictation(&path, || locale.to_owned()).unwrap(),
                json!({
                    "modelId": model, "language": AUTOMATIC, "preferredLanguages": null, "saved": false,
                })
            );
        }
        assert!(!path.exists());
        std::fs::write(&path, r#"{"version":1,"modelId":"bark-3.0-plus","language":"en","preferredLanguages":["ja","pt"],"ignored":"discard"}"#).unwrap();
        assert_eq!(
            read_dictation(&path, || panic!("saved preferences take priority")).unwrap(),
            json!({
                "modelId": "bark-3.0-plus", "language": "en", "preferredLanguages": ["ja", "pt"], "saved": true,
            })
        );
        std::fs::write(&path, r#"{"version":1,"modelId":"whisper-turbo","language":"en","preferredLanguages":["ja","ja"]}"#).unwrap();
        let result = read_dictation(&path, String::new).unwrap();
        assert_eq!(result["saved"], true);
        assert!(result["preferredLanguages"].is_null());
    }

    #[test]
    fn speech_preserves_legacy_preferences_and_returns_only_contract_fields() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("speech-preference.json");
        let defaults = read_speech(&path).unwrap();
        assert!(!path.exists());
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(read_speech(&path).unwrap(), defaults);
        std::fs::write(&path, r#"{"version":1,"readReplies":true,"voice":"M3","turnPauseMs":5000,"codexLiveVoice":"rio","ignored":"discard"}"#).unwrap();
        let previous = read_speech(&path).unwrap();
        assert_eq!(
            previous,
            json!({
                "readReplies": true, "modelId": "supertonic-3", "voice": "M3", "elevenLabsVoice": "alice",
                "xaiVoice": "eve", "speed": 1.0, "codexLive": false, "codexLiveVoice": "rio", "turnPauseMs": 5000,
            })
        );
        std::fs::write(&path, r#"{"version":2,"readReplies":true,"voice":"M3"}"#).unwrap();
        assert_eq!(read_speech(&path).unwrap(), defaults);
        assert!(read_speech(root.path()).is_err());
    }

    #[test]
    fn updates_replace_preferences_and_invalid_updates_preserve_the_previous_value() {
        let root = tempfile::tempdir().unwrap();
        let dictation = root.path().join("voice.json");
        let saved = save_dictation(
            &dictation,
            &json!({"modelId": WHISPER, "language": "pt", "preferredLanguages": ["pt", "en"]}),
        )
        .unwrap();
        assert_eq!(read_dictation(&dictation, String::new).unwrap(), saved);
        assert!(
            save_dictation(
                &dictation,
                &json!({
                    "modelId": WHISPER, "language": "pt", "preferredLanguages": ["pt", "pt"]
                })
            )
            .is_err()
        );
        assert_eq!(read_dictation(&dictation, String::new).unwrap(), saved);
        save_dictation(
            &dictation,
            &json!({"modelId": PARAKEET, "language": AUTOMATIC}),
        )
        .unwrap();
        assert!(read_dictation(&dictation, String::new).unwrap()["preferredLanguages"].is_null());

        let speech = root.path().join("speech.json");
        let mut value = read_speech(&speech).unwrap();
        value["readReplies"] = json!(true);
        value["speed"] = json!(1.5);
        let saved = save_speech(&speech, &value).unwrap();
        assert_eq!(read_speech(&speech).unwrap(), saved);
        value["speed"] = json!(2.5);
        assert!(save_speech(&speech, &value).is_err());
        assert_eq!(read_speech(&speech).unwrap(), saved);
    }
}
