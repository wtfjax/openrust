//! Preferences and other channels the interface reads at startup, answered
//! from OpenBot's own default values (generated from OpenBot's code into
//! ui/defaults.json by ui/gen-defaults.ts) and saved in SQLite when changed.

use crate::ipc::Backend;
use serde_json::{Value, json};
use std::sync::OnceLock;

fn defaults() -> &'static serde_json::Map<String, Value> {
    static D: OnceLock<serde_json::Map<String, Value>> = OnceLock::new();
    D.get_or_init(|| serde_json::from_str(include_str!("../ui/defaults.json")).unwrap_or_default())
}

/// Setter channel -> (getter channel, change event, whether the input replaces the value).
const SETTERS: &[(&str, &str, Option<&str>, bool)] = &[
    ("app:set-analytics-preference", "app:get-analytics-preference", Some("app:analytics-preference"), false),
    ("app:set-appearance-preference", "app:get-appearance-preference", Some("app:appearance-preference"), false),
    ("app:set-behavior-preference", "app:get-behavior-preference", None, false),
    ("app:set-external-link-preference", "app:get-external-link-preference", None, true),
    ("app:set-interface-size-preference", "app:get-interface-size-preference", Some("app:interface-size-preference"), false),
    ("app:set-language-preference", "app:get-language-preference", Some("app:language-preference"), false),
    ("app:set-logo-color-preference", "app:get-logo-color-preference", Some("app:logo-color-preference"), false),
    ("app:set-remote-session-reuse", "app:get-remote-session-reuse", None, false),
    ("dynamic-island:set-preference", "dynamic-island:get-preference", Some("dynamic-island:preference"), false),
    ("notifications:set-preference", "notifications:get-preference", None, true),
    ("update:set-preference", "update:get-preference", Some("update:preference-event"), false),
];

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
    if let Some(saved) = b.store.setting(&key(channel)).and_then(|s| serde_json::from_str(&s).ok()) {
        return Some(saved);
    }
    defaults().get(channel).cloned()
}

pub fn handle(b: &Backend, channel: &str, p: &Value) -> Option<Result<Value, String>> {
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
        return Some(Ok(value));
    }
    let value = defaults().get(channel)?;
    // Per-agent answers are templates with the agent id left as __AGENT__.
    let agent = p.as_str().unwrap_or("");
    let value = if value.to_string().contains("__AGENT__") {
        serde_json::from_str(&value.to_string().replace("__AGENT__", &json_escape(agent))).unwrap_or(Value::Null)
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
    let saved = store.setting(&k).and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let Some(mut behavior) = saved else {
        return defaults()["app:get-behavior-preference"]["useGpu"].as_bool().unwrap_or(false);
    };
    let gpu = behavior["useGpu"].as_bool().unwrap_or(false);
    if behavior["useGpuAtStart"].as_bool() != Some(gpu) {
        behavior["useGpuAtStart"] = json!(gpu);
        store.set_setting(&k, &behavior.to_string());
    }
    gpu
}
