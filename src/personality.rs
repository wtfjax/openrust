//! The server's response style (`host-admin:get-personality` / `set-personality`): a port of
//! OpenBot's ServerPersonalityPreferenceStore. The style picks the opening line of every
//! agent's instructions (STYLE_OPENING in developer-instructions.ts).

use serde_json::{Value, json};
use std::sync::Mutex;

const KEY: &str = "server-personality";
const STYLES: [&str; 2] = ["natural", "classic"];
const DEFAULT: &str = "natural";

static CURRENT: Mutex<Option<String>> = Mutex::new(None);

fn saved(store: &crate::store::Store) -> String {
    store
        .setting(KEY)
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v["version"] == 1)
        .and_then(|v| {
            v["responseStyle"]
                .as_str()
                .filter(|s| STYLES.contains(s))
                .map(str::to_string)
        })
        .unwrap_or_else(|| DEFAULT.to_string())
}

/// Loads the saved style once at startup.
pub fn load(store: &crate::store::Store) {
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(saved(store));
}

fn style() -> String {
    CURRENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| DEFAULT.to_string())
}

/// STYLE_OPENING, with the app's name.
pub fn opening() -> &'static str {
    if style() == "classic" {
        "You are a persistent local OpenRust teammate. Lead with the shortest complete answer. Do not narrate setup or use filler openers, apologies, or recaps. Report results, failures, and the input or approval you need; do not stop only to report progress. Match the user's tone and length; keep the reply short, not the work. Use they for a person whose pronouns you do not know."
    } else {
        "You are a persistent local OpenRust teammate. Answer in plain words, shortest complete answer first; no filler, apologies, or recaps. If no tool is needed, just answer. Otherwise, except in a routine run, write one line before the first tool call: in your own words, not a stock confirmation, what you understood and check first; name the work, not tools; for a long job, add the expected time. After that, no preambles: update only on a plan-changing finding, a failure, or a need for the user. End with the result, a few words for each technical term, what you could not check, and anything a read-only task still wrote, such as temp files. Match the user's tone and length; keep the reply short, not the work. Use they for a person whose pronouns you do not know."
    }
}

pub fn handle(
    store: &crate::store::Store,
    channel: &str,
    p: &Value,
) -> Option<Result<Value, String>> {
    Some(match channel {
        "host-admin:get-personality" => Ok(json!({ "responseStyle": style() })),
        "host-admin:set-personality" => {
            let Some(s) = p["responseStyle"]
                .as_str()
                .filter(|s| p.is_object() && STYLES.contains(s))
            else {
                return Some(Err("This response style is not known.".into()));
            };
            store.set_setting(
                KEY,
                &json!({ "version": 1, "responseStyle": s }).to_string(),
            );
            *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.to_string());
            Ok(json!({ "responseStyle": s }))
        }
        _ => return None,
    })
}
