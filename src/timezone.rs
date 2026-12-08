//! The server timezone, ported from OpenBot's ServerTimezonePreferenceStore
//! (src/main/server-timezone-preference-store.ts): the timezone that workflow schedules use when
//! a trigger has none. Without a choice it is the computer's timezone.

use crate::store::Store;
use serde_json::{Value, json};

const KEY: &str = "server-timezone";
const INVALID: &str = "This timezone is not known.";

fn valid(name: &str) -> bool {
    crate::schedule::timezone(name).is_ok()
}

pub fn system() -> String {
    iana_time_zone::get_timezone()
        .ok()
        .filter(|tz| valid(tz))
        .unwrap_or_else(|| "UTC".into())
}

fn chosen(store: &Store) -> Option<String> {
    let saved: Value = serde_json::from_str(&store.setting(KEY)?).ok()?;
    let tz = saved["timezone"]
        .as_str()
        .filter(|tz| saved["version"] == 1 && valid(tz))?;
    Some(tz.to_string())
}

/// `effective()`: the chosen timezone, else the computer's.
pub fn effective(store: &Store) -> String {
    chosen(store).unwrap_or_else(system)
}

fn settings(store: &Store) -> Value {
    json!({ "timezone": chosen(store), "systemTimezone": system() })
}

pub fn handle(store: &Store, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "host-admin:get-timezone" => Ok(settings(store)),
        "host-admin:set-timezone" => (|| {
            let timezone = match p {
                Value::Null => None,
                Value::String(s) if s.encode_utf16().count() <= 128 && valid(s) => Some(s.clone()),
                _ => return Err(INVALID.to_string()),
            };
            store.set_setting(
                KEY,
                &json!({ "version": 1, "timezone": timezone }).to_string(),
            );
            Ok(settings(store))
        })(),
        _ => return None,
    })
}
