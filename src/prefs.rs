//! Preferences and other channels the interface reads at startup, answered
//! from OpenBot's own default values (generated from OpenBot's code into
//! ui/defaults.json by ui/gen-defaults.ts) and saved in SQLite when changed.

use crate::ipc::Backend;
use crate::store::Store;
use serde_json::{Value, json};
use std::sync::OnceLock;

fn defaults() -> &'static serde_json::Map<String, Value> {
    static D: OnceLock<serde_json::Map<String, Value>> = OnceLock::new();
    D.get_or_init(|| serde_json::from_str(include_str!("../ui/defaults.json")).unwrap_or_default())
}

/// Setter channel -> (getter channel, change event, whether the input replaces the value).
const SETTERS: &[(&str, &str, Option<&str>, bool)] = &[
    (
        "app:set-analytics-preference",
        "app:get-analytics-preference",
        Some("app:analytics-preference"),
        false,
    ),
    (
        "app:set-appearance-preference",
        "app:get-appearance-preference",
        Some("app:appearance-preference"),
        false,
    ),
    (
        "app:set-behavior-preference",
        "app:get-behavior-preference",
        None,
        false,
    ),
    (
        "app:set-interface-size-preference",
        "app:get-interface-size-preference",
        Some("app:interface-size-preference"),
        false,
    ),
    (
        "app:set-language-preference",
        "app:get-language-preference",
        Some("app:language-preference"),
        false,
    ),
    (
        "app:set-logo-color-preference",
        "app:get-logo-color-preference",
        Some("app:logo-color-preference"),
        false,
    ),
    (
        "app:set-remote-session-reuse",
        "app:get-remote-session-reuse",
        None,
        false,
    ),
    (
        "dynamic-island:set-preference",
        "dynamic-island:get-preference",
        Some("dynamic-island:preference"),
        false,
    ),
    (
        "update:set-preference",
        "update:get-preference",
        Some("update:preference-event"),
        false,
    ),
    ("crm:set-settings", "crm:settings", None, true),
    ("email:set-settings", "email:settings", None, true),
];

/// Defaults written in OpenBot's contracts (DEFAULT_CRM_SETTINGS, DEFAULT_EMAIL_SETTINGS).
fn contract_default(channel: &str) -> Option<Value> {
    match channel {
        "crm:settings" | "email:settings" => Some(json!({ "enabled": false })),
        _ => None,
    }
}

fn default_value(channel: &str) -> Option<Value> {
    defaults()
        .get(channel)
        .cloned()
        .or_else(|| contract_default(channel))
}

/// Channels that take no action in OpenRust (OpenBot's cloud, built-in
/// browser and pending deep links are not part of it).
const NO_OP: &[&str] = &[
    "agent-dock:publish-presentation",
    "agent-templates:take-pending-link",
    "marketplace:take-pending-listing",
    "plugins:take-pending-listing",
    "browser:set-visible",
    "browser:picture-in-picture-close",
];

fn key(channel: &str) -> String {
    format!("value:{channel}")
}

/// Current value of a startup channel: the saved one, else OpenBot's default.
pub fn current(b: &Backend, channel: &str) -> Option<Value> {
    current_in(&b.store, channel)
}

pub fn current_in(store: &crate::store::Store, channel: &str) -> Option<Value> {
    current_db(&store.db(), channel)
}

pub(crate) fn current_db(db: &rusqlite::Connection, channel: &str) -> Option<Value> {
    if let Some(saved) = crate::store::Store::setting_in(db, &key(channel))
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
    {
        return Some(saved);
    }
    default_value(channel)
}

/// Saves the value a startup channel answers from now on.
pub fn save_in(store: &crate::store::Store, channel: &str, value: &Value) {
    store.set_setting(&key(channel), &value.to_string());
}

const NOTIFICATION_PREFERENCE: &str = "notifications:get-preference";
const BAD_NOTIFICATION_PREFERENCE: &str = "Notification preference is required.";

pub(crate) fn notification_preference(store: &Store) -> Value {
    let stored = current_in(store, NOTIFICATION_PREFERENCE).unwrap_or(Value::Null);
    // Older values can lack messagePreview. Upstream keeps previews on unless disabled.
    let desktop = stored["desktopNotifications"].as_bool();
    json!({
        "desktopNotifications": desktop.unwrap_or(true),
        "messagePreview": desktop.is_none() || stored["messagePreview"] != false,
    })
}

fn set_notification_preference(store: &Store, input: &Value) -> Result<Value, String> {
    let desktop_notifications = input["desktopNotifications"]
        .as_bool()
        .ok_or(BAD_NOTIFICATION_PREFERENCE)?;
    let message_preview = input["messagePreview"]
        .as_bool()
        .ok_or(BAD_NOTIFICATION_PREFERENCE)?;
    let preference = json!({
        "desktopNotifications": desktop_notifications,
        "messagePreview": message_preview,
    });
    Store::set_setting_in(
        &store.db(),
        &key(NOTIFICATION_PREFERENCE),
        &preference.to_string(),
    )
    .map_err(|error| error.to_string())?;
    Ok(preference)
}

const SETUP_STATE: &str = "app:get-setup-state";

pub(crate) fn persisted_setup(db: &rusqlite::Connection) -> rusqlite::Result<Value> {
    use rusqlite::OptionalExtension;
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            [key(SETUP_STATE)],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null))
}

pub fn setup_state(store: &crate::store::Store) -> Value {
    current_in(store, SETUP_STATE).unwrap_or(Value::Null)
}

fn parse_setup(input: &Value) -> Result<Value, String> {
    // The upstream onboarding API accepts only the named providers in AGENT_PROVIDERS.
    const PROVIDERS: &[&str] = &[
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
    let input = input.as_object().ok_or("Setup input is required.")?;
    let provider = input
        .get("preferredProvider")
        .and_then(Value::as_str)
        .filter(|id| PROVIDERS.contains(id))
        .ok_or("Unknown provider.")?;
    let model = input
        .get("preferredModel")
        .filter(|model| model.is_null() || crate::model_visibility::is_model_id(model))
        .ok_or("Unknown model.")?;
    Ok(json!({"completed": true, "preferredProvider": provider, "preferredModel": model}))
}

fn save_setup(b: &Backend, input: &Value) -> Result<Value, String> {
    let state = parse_setup(input)?;
    // The OpenRust runtime is initialized during startup, independently of this preference.
    crate::store::Store::set_setting_in(&b.store.db(), &key(SETUP_STATE), &state.to_string())
        .map_err(|error| error.to_string())?;
    b.ob.emit_channel("app:setup-state", state.clone());
    Ok(state)
}

pub fn handle(b: &Backend, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    if let Some(result) = crate::desktop_notifications::handle(b, channel) {
        return Some(result);
    }
    match channel {
        NOTIFICATION_PREFERENCE => return Some(Ok(notification_preference(&b.store))),
        "notifications:set-preference" => return Some(set_notification_preference(&b.store, p)),
        "notifications:open-settings" => {
            return Some(crate::external_links::open_notification_settings().map(|()| Value::Null));
        }
        "app:save-setup" => return Some(save_setup(b, p)),
        "app:get-analytics-default" => return Some(Ok(json!({"enabled": false}))),
        "app:set-external-link-preference" => {
            return Some(crate::external_links::preference(p).and_then(|value| {
                crate::store::Store::set_setting_in(
                    &b.store.db(),
                    &key("app:get-external-link-preference"),
                    &value.to_string(),
                )
                .map_err(|error| error.to_string())?;
                Ok(value)
            }));
        }
        _ => {}
    }
    if NO_OP.contains(&channel) {
        return Some(Ok(Value::Null));
    }
    if let Some(&(_, getter, event, replace)) = SETTERS.iter().find(|s| s.0 == channel) {
        // "Launch at login" lives in the system, not in the saved value.
        if channel == "app:set-behavior-preference" {
            if p.get("quitGuard")
                .is_some_and(|guard| !crate::app_quit::valid_guard(guard))
            {
                return Some(Err("Invalid quit guard.".into()));
            }
            if let Some(on) = p["launchAtLogin"].as_bool() {
                if let Err(e) = crate::tray::login::set(on) {
                    return Some(Err(e));
                }
            }
        }
        let mut value = current(b, getter).unwrap_or_else(|| json!({}));
        match (replace, &mut value, p) {
            (false, Value::Object(cur), Value::Object(change)) => {
                for (k, v) in change {
                    if channel == "app:set-behavior-preference"
                        && k == "quitGuard"
                        && !cfg!(target_os = "macos")
                    {
                        continue;
                    }
                    cur.insert(k.clone(), v.clone());
                }
            }
            _ => value = p.clone(),
        }
        b.store.set_setting(&key(getter), &value.to_string());
        if let Some(event) = event {
            b.ob.emit_channel(event, value.clone());
        }
        if channel == "app:set-appearance-preference" {
            if let Some(app) = b.app.get() {
                frame_theme(app, &value);
            }
        }
        if channel == "app:set-behavior-preference" {
            crate::tray::sync(b);
            value["launchAtLogin"] = json!(crate::tray::login::enabled());
            crate::app_quit::expose_guard(&mut value);
        }
        return Some(Ok(value));
    }
    let value = &default_value(channel)?;
    // Per-agent answers are templates with the agent id left as __AGENT__.
    let agent = p.as_str().unwrap_or("");
    let value = if value.to_string().contains("__AGENT__") {
        serde_json::from_str(&value.to_string().replace("__AGENT__", &json_escape(agent)))
            .unwrap_or(Value::Null)
    } else {
        current(b, channel).unwrap_or_else(|| value.clone())
    };
    let mut value = value;
    if channel == "app:get-behavior-preference" {
        value["launchAtLogin"] = json!(crate::tray::login::enabled());
        crate::app_quit::expose_guard(&mut value);
    }
    Some(Ok(value))
}

fn json_escape(s: &str) -> String {
    let quoted = Value::String(s.to_string()).to_string();
    quoted[1..quoted.len() - 1].to_string()
}

/// OpenBot's "Use GPU" setting (off by default in OpenRust, which saves the
/// ~100 MB GPU process). Read before the window is created.
/// The value chosen last time becomes the one in effect now (`useGpuAtStart`).
pub fn use_gpu_at_start(store: &crate::store::Store) -> bool {
    let k = key("app:get-behavior-preference");
    let saved = store
        .setting(&k)
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let Some(mut behavior) = saved else {
        return defaults()["app:get-behavior-preference"]["useGpu"]
            .as_bool()
            .unwrap_or(false);
    };
    let gpu = behavior["useGpu"].as_bool().unwrap_or(false);
    if behavior["useGpuAtStart"].as_bool() != Some(gpu) {
        behavior["useGpuAtStart"] = json!(gpu);
        store.set_setting(&k, &behavior.to_string());
    }
    gpu
}

/// On Windows OpenBot's native window frame follows the app's appearance
/// (window-appearance.ts): a dark app gets a dark title bar.
pub fn frame_theme(app: &tauri::AppHandle, appearance: &Value) {
    use tauri::Manager;
    let palette = appearance["palette"].as_str();
    let scheme = appearance["palettes"]
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|p| palette.is_some() && p["id"].as_str() == palette)
        })
        .and_then(|p| p["scheme"].as_str())
        .or(appearance["appearance"].as_str());
    let theme = match scheme {
        Some("dark") => Some(tauri::Theme::Dark),
        Some("light") => Some(tauri::Theme::Light),
        _ => None,
    };
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_theme(theme);
    }
}

/// Appearance in effect at startup (saved value, else OpenBot's default).
pub fn appearance_at_start(store: &crate::store::Store) -> Value {
    store
        .setting(&key("app:get-appearance-preference"))
        .and_then(|s| serde_json::from_str(&s).ok())
        .or_else(|| defaults().get("app:get-appearance-preference").cloned())
        .unwrap_or(Value::Null)
}

#[cfg(test)]
mod notification_tests {
    use super::*;

    #[test]
    fn notification_preferences_reject_invalid_updates_and_store_only_contract_fields() {
        let store = Store::memory();
        let updated = json!({"desktopNotifications":false,"messagePreview":false});
        assert_eq!(
            set_notification_preference(
                &store,
                &json!({
                    "desktopNotifications":false,"messagePreview":false,"ignored":true
                })
            )
            .unwrap(),
            updated
        );
        for input in [
            Value::Null,
            json!([]),
            json!({"desktopNotifications":false}),
            json!({"desktopNotifications":true,"messagePreview":null}),
            json!({"desktopNotifications":"true","messagePreview":true}),
        ] {
            assert_eq!(
                set_notification_preference(&store, &input),
                Err(BAD_NOTIFICATION_PREFERENCE.into())
            );
        }
        assert_eq!(notification_preference(&store), updated);
        assert_eq!(
            serde_json::from_str::<Value>(&store.setting(&key(NOTIFICATION_PREFERENCE)).unwrap())
                .unwrap(),
            updated
        );
    }

    #[test]
    fn notification_preferences_normalize_legacy_values() {
        let store = Store::memory();
        let defaults = json!({"desktopNotifications":true,"messagePreview":true});
        assert_eq!(notification_preference(&store), defaults);
        for value in [
            json!({"desktopNotifications":false}),
            json!({"desktopNotifications":false,"messagePreview":123}),
        ] {
            save_in(&store, NOTIFICATION_PREFERENCE, &value);
            assert_eq!(
                notification_preference(&store),
                json!({"desktopNotifications":false,"messagePreview":true})
            );
        }
        save_in(
            &store,
            NOTIFICATION_PREFERENCE,
            &json!({"messagePreview":false}),
        );
        assert_eq!(notification_preference(&store), defaults);
    }

    #[test]
    fn notification_preferences_survive_an_independent_sqlite_open() {
        let file = std::env::temp_dir().join(format!(
            "openrust-notification-test-{}.db",
            crate::store::new_id()
        ));
        let input = json!({"desktopNotifications":true,"messagePreview":false});
        {
            let store = Store::open(&file).unwrap();
            set_notification_preference(&store, &input).unwrap();
        }
        let reopened = Store::open(&file).unwrap();
        let saved = notification_preference(&reopened);
        drop(reopened);
        std::fs::remove_file(file).unwrap();
        assert_eq!(saved, input);
    }
}
