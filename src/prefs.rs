//! Preferences and other channels the interface reads at startup, answered
//! from OpenBot's own default values (generated from OpenBot's code into
//! ui/defaults.json by ui/gen-defaults.ts) and saved in SQLite when changed.

use crate::ipc::Backend;
use crate::store::Store;
use serde_json::{Map, Value, json};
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

const BEHAVIOR_PREFERENCE: &str = "app:get-behavior-preference";
const KEEP_AWAKE: &str = "keepAwake";
const KEEP_AWAKE_ON_BATTERY: &str = "keepAwakeOnBattery";
const BAD_BEHAVIOR_PREFERENCE: &str = "The app behavior setting is required.";

fn parse_behavior_change(input: &Value) -> Result<Map<String, Value>, String> {
    let input = input.as_object().ok_or(BAD_BEHAVIOR_PREFERENCE)?;
    let mut change = Map::new();
    for name in [
        "launchAtLogin",
        "keepRunningInBackground",
        "useGpu",
        "quitGuard",
        KEEP_AWAKE,
        KEEP_AWAKE_ON_BATTERY,
    ] {
        let Some(value) = input.get(name) else {
            continue;
        };
        let valid = if name == "quitGuard" {
            crate::app_quit::valid_guard(value)
        } else {
            value.is_boolean()
        };
        if !valid {
            return Err(BAD_BEHAVIOR_PREFERENCE.into());
        }
        change.insert(name.to_owned(), value.clone());
    }
    if change.is_empty() {
        return Err(BAD_BEHAVIOR_PREFERENCE.into());
    }
    Ok(change)
}

fn behavior_in(db: &rusqlite::Connection) -> Map<String, Value> {
    let mut behavior = defaults()
        .get(BEHAVIOR_PREFERENCE)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(Value::Object(saved)) = current_db(db, BEHAVIOR_PREFERENCE) {
        behavior.extend(saved);
    }
    behavior
}

fn save_behavior_preference(
    store: &Store,
    mut change: Map<String, Value>,
    apply_power: impl FnOnce(&Value),
) -> Result<Value, String> {
    if !cfg!(target_os = "macos") {
        change.remove("quitGuard");
    }
    if !cfg!(windows) {
        change.remove(KEEP_AWAKE);
        change.remove(KEEP_AWAKE_ON_BATTERY);
    }
    let db = store.db();
    let changed = !change.is_empty();
    let mut behavior = behavior_in(&db);
    behavior.extend(change);
    let value = Value::Object(behavior);
    if changed {
        Store::set_setting_in(&db, &key(BEHAVIOR_PREFERENCE), &value.to_string())
            .map_err(|error| error.to_string())?;
        apply_power(&value);
    }
    Ok(value)
}

fn expose_power_switches(value: &mut Value, supported: bool) {
    for name in [KEEP_AWAKE, KEEP_AWAKE_ON_BATTERY] {
        value[name] = if supported {
            json!(value[name] == true)
        } else {
            Value::Null
        };
    }
}

fn behavior_reply(mut value: Value) -> Value {
    value["launchAtLogin"] = json!(crate::tray::login::enabled());
    crate::app_quit::expose_guard(&mut value);
    expose_power_switches(&mut value, cfg!(windows));
    value
}

fn set_behavior_preference(b: &Backend, input: &Value) -> Result<Value, String> {
    let mut change = parse_behavior_change(input)?;
    if let Some(launch) = change
        .remove("launchAtLogin")
        .and_then(|value| value.as_bool())
    {
        crate::tray::login::set(launch)?;
    }
    #[cfg(windows)]
    let apply_power = |value: &Value| b.sync_keep_awake(power_preference(value));
    #[cfg(not(windows))]
    let apply_power = |_: &Value| {};
    let value = save_behavior_preference(&b.store, change, apply_power)?;
    crate::tray::sync(b);
    Ok(behavior_reply(value))
}

#[cfg(windows)]
fn power_preference(value: &Value) -> crate::keep_awake::Preference {
    crate::keep_awake::Preference {
        enabled: value[KEEP_AWAKE] == true,
        on_battery: value[KEEP_AWAKE_ON_BATTERY] == true,
    }
}

#[cfg(windows)]
pub(crate) fn keep_awake_at_start(store: &Store) -> crate::keep_awake::Preference {
    power_preference(&Value::Object(behavior_in(&store.db())))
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

pub(crate) fn save_setup(b: &Backend, input: &Value) -> Result<Value, String> {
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
        BEHAVIOR_PREFERENCE => {
            let behavior = behavior_in(&b.store.db());
            return Some(Ok(behavior_reply(Value::Object(behavior))));
        }
        "app:set-behavior-preference" => return Some(set_behavior_preference(b, p)),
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
        let mut value = current(b, getter).unwrap_or_else(|| json!({}));
        match (replace, &mut value, p) {
            (false, Value::Object(cur), Value::Object(change)) => {
                for (k, v) in change {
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
mod behavior_tests {
    use super::*;

    #[test]
    fn behavior_changes_require_at_least_one_valid_contract_field() {
        for input in [
            Value::Null,
            json!([]),
            json!({"keepAwake": "true"}),
            json!({"keepAwakeOnBattery": null, "keepRunningInBackground": true}),
            json!({"keepAwake": true, "quitGuard": "invalid"}),
            json!({"useGpuAtStart": true}),
        ] {
            assert_eq!(
                parse_behavior_change(&input),
                Err(BAD_BEHAVIOR_PREFERENCE.into())
            );
        }
        assert_eq!(
            parse_behavior_change(&json!({"keepAwakeOnBattery": false, "ignored": true})),
            Ok(Map::from_iter([(
                KEEP_AWAKE_ON_BATTERY.to_owned(),
                json!(false)
            )]))
        );
    }

    #[test]
    fn legacy_and_unsupported_power_preferences_have_explicit_defaults() {
        let mut legacy = json!({"keepAwakeOnBattery": "true"});
        expose_power_switches(&mut legacy, true);
        assert_eq!(
            legacy,
            json!({"keepAwake": false, "keepAwakeOnBattery": false})
        );
        legacy["keepAwake"] = json!(true);
        expose_power_switches(&mut legacy, false);
        assert_eq!(
            legacy,
            json!({"keepAwake": null, "keepAwakeOnBattery": null})
        );
    }

    #[cfg(windows)]
    #[test]
    fn power_updates_merge_with_saved_behavior_and_apply_the_persisted_preferences() {
        let store = Store::memory();
        save_in(
            &store,
            BEHAVIOR_PREFERENCE,
            &json!({
                "keepRunningInBackground": true, "quitGuard": "always", "useGpu": true,
            }),
        );
        assert_eq!(keep_awake_at_start(&store), Default::default());

        let mut applied = Vec::new();
        for change in [
            json!({"keepAwakeOnBattery": true, "quitGuard": "never"}),
            json!({"keepAwake": true}),
            json!({"keepAwake": false}),
        ] {
            let change = parse_behavior_change(&change).unwrap();
            let saved = save_behavior_preference(&store, change, |value| {
                applied.push(power_preference(value));
            })
            .unwrap();
            assert_eq!(current_in(&store, BEHAVIOR_PREFERENCE), Some(saved.clone()));
            assert_eq!(saved["keepRunningInBackground"], true);
            assert_eq!(saved["quitGuard"], "always");
            assert_eq!(saved["useGpu"], true);
        }
        assert_eq!(
            applied
                .iter()
                .map(|p| (p.enabled, p.on_battery))
                .collect::<Vec<_>>(),
            [(false, true), (true, true), (false, true)]
        );
        assert_eq!(keep_awake_at_start(&store), applied[2]);
    }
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
