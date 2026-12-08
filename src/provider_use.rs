//! Local provider switches. Assigned or active providers cannot be switched off.

use crate::{ipc::Backend, store::Store};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use std::collections::HashSet;

const PREFIX: &str = "provider-off:";
const READ_ERROR: &str = "The provider preference could not be read.";
const SAVE_ERROR: &str = "The provider preference could not be saved.";

pub(crate) fn key(provider: &str) -> String {
    format!("{PREFIX}{provider}")
}

fn read_off(db: &Connection, provider: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1 AND value='1')",
        [key(provider)],
        |row| row.get(0),
    )
}

pub fn is_off(store: &Store, provider: &str) -> bool {
    read_off(&store.db(), provider).unwrap_or(false)
}

pub fn off_providers(store: &Store) -> HashSet<String> {
    let db = store.db();
    let Ok(mut statement) = db.prepare("SELECT key FROM settings WHERE key LIKE ?1 AND value='1'")
    else {
        return HashSet::new();
    };
    statement
        .query_map([format!("{PREFIX}%")], |row| row.get::<_, String>(0))
        .map(|rows| {
            rows.filter_map(Result::ok)
                .filter_map(|key| key.strip_prefix(PREFIX).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn off_message(provider: &str) -> String {
    format!(
        "{} is off in OpenRust. Turn it on in provider settings first.",
        crate::providers::label(provider)
    )
}

pub(crate) fn assignment_error(provider: &str) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
        Some(off_message(provider)),
    )
}

pub(crate) struct Active<'a> {
    store: &'a Store,
    provider: &'a str,
}

pub(crate) fn acquire<'a>(store: &'a Store, provider: &'a str) -> Result<Active<'a>, String> {
    let mut active = store.provider_activity();
    if read_off(&store.db(), provider).map_err(|_| READ_ERROR)? {
        return Err(off_message(provider));
    }
    *active.entry(provider.to_owned()).or_default() += 1;
    Ok(Active { store, provider })
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        let mut active = self.store.provider_activity();
        if let Some(count) = active.get_mut(self.provider) {
            *count -= 1;
            if *count == 0 {
                active.remove(self.provider);
            }
        }
    }
}

fn parse(p: &Value) -> Result<(&str, bool), String> {
    let on = p["on"].as_bool().ok_or("Invalid provider switch.")?;
    let provider = p["provider"].as_str().ok_or("Unknown provider.")?;
    if provider == "acp" {
        return Err("Custom agents do not have a built-in provider switch.".into());
    }
    if !crate::status::RUNNABLE.contains(&provider) {
        return Err("This provider is unavailable in OpenRust.".into());
    }
    Ok((provider, on))
}

fn set(
    store: &Store,
    provider: &str,
    on: bool,
    checking: bool,
    has_turn: bool,
) -> Result<bool, String> {
    let active = store.provider_activity();
    let mut db = store.db();
    let transaction = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| SAVE_ERROR)?;
    let enabled = !read_off(&transaction, provider).map_err(|_| READ_ERROR)?;
    if enabled == on {
        return Ok(false);
    }
    if on {
        transaction
            .execute("DELETE FROM settings WHERE key=?1", [key(provider)])
            .map_err(|_| SAVE_ERROR)?;
    } else {
        let assigned: bool = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM agents WHERE provider=?1)",
                [provider],
                |row| row.get(0),
            )
            .map_err(|_| READ_ERROR)?;
        if assigned || has_turn || active.contains_key(provider) {
            return Err(format!(
                "{} is still in use. Change the models of any agents using it and wait for active work to finish.",
                crate::providers::label(provider),
            ));
        }
        if checking {
            return Err("Wait for the provider check to finish, then try again.".into());
        }
        Store::set_setting_in(&transaction, &key(provider), "1").map_err(|_| SAVE_ERROR)?;
    }
    transaction.commit().map_err(|_| SAVE_ERROR)?;
    Ok(true)
}

pub fn set_local(
    backend: &Backend,
    input: &Value,
    server: Option<&Value>,
) -> Result<Value, String> {
    if server.is_some_and(|id| id.as_str() != Some(crate::ob::LOCAL_SERVER)) {
        return Err("This provider switch is only available on the local server.".into());
    }
    let (provider, on) = parse(input)?;
    let changed = set(
        &backend.store,
        provider,
        on,
        backend.detected.is_checking(),
        backend.ob.rt.has_provider_turn(provider),
    )?;
    let status = crate::provider_admin::status(&backend.store, &backend.detected);
    if changed {
        backend
            .ob
            .event(json!({ "type": "status", "status": status }));
        backend.ob.rt.notify();
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::{Detected, Detector};
    use crate::store::Agent;

    #[test]
    fn requires_a_boolean_and_a_supported_builtin() {
        assert_eq!(
            parse(&json!({"provider":"codex","on":false})).unwrap(),
            ("codex", false)
        );
        for input in [
            json!({"provider":"codex","on":"false"}),
            json!({"provider":"acp","on":false}),
            json!({"provider":"unknown","on":false}),
        ] {
            assert!(parse(&input).is_err());
        }
    }

    #[test]
    fn retains_an_assigned_agent_and_rejects_work_on_a_disabled_provider() {
        let store = Store::memory();
        let mut agent = Agent {
            id: "a".into(),
            name: "Fixture".into(),
            provider: "codex".into(),
            model: "example".into(),
            ..Default::default()
        };
        store.insert_agent(&agent).unwrap();
        assert!(set(&store, "codex", false, false, false).is_err());
        assert_eq!(store.agent("a").unwrap().provider, "codex");
        assert!(acquire(&store, "codex").is_ok());

        agent.provider = "claude".into();
        store.update_agent(&agent).unwrap();
        assert!(set(&store, "codex", false, false, false).unwrap());
        assert!(acquire(&store, "codex").is_err());
        agent.provider = "codex".into();
        assert!(store.update_agent(&agent).is_err());
        agent.id = "b".into();
        assert!(store.insert_agent(&agent).is_err());
        assert_eq!(store.agent("a").unwrap().provider, "claude");
        assert!(store.agent("b").is_none());
    }

    #[test]
    fn waits_for_checks_and_all_active_uses_before_disabling() {
        let store = Store::memory();
        assert!(set(&store, "codex", false, true, false).is_err());
        assert!(set(&store, "codex", false, false, true).is_err());
        let one = acquire(&store, "codex").unwrap();
        let two = acquire(&store, "codex").unwrap();
        drop(one);
        assert!(set(&store, "codex", false, false, false).is_err());
        drop(two);
        assert!(set(&store, "codex", false, false, false).unwrap());
        assert!(!set(&store, "codex", false, true, false).unwrap());
    }

    #[test]
    fn hides_disabled_models_and_restores_them_from_local_detection() {
        let store = std::sync::Arc::new(Store::memory());
        let detection = Detector::with_snapshot(
            store.clone(),
            vec![Detected {
                id: "codex",
                available: true,
                version: Some("codex 1.2.3".into()),
                ..Default::default()
            }],
        );
        assert!(set(&store, "codex", false, false, false).unwrap());
        let status = crate::status::status(&store, &detection);
        assert_eq!(status["phase"], "blocked");
        assert_eq!(status["cliVersion"], Value::Null);
        assert_eq!(status["capabilities"]["chat"], "unavailable");
        assert_eq!(status["providers"][0]["state"], "not-started");
        assert_eq!(status["providers"][0]["off"], true);
        assert_eq!(crate::status::models(&store, &detection), json!([]));

        assert!(set(&store, "codex", true, false, false).unwrap());
        let status = crate::status::status(&store, &detection);
        assert_eq!(status["providers"][0]["state"], "available");
        assert_eq!(status["cliVersion"], "1.2.3");
        assert_eq!(status["capabilities"]["chat"], "ready");
        assert_eq!(
            crate::status::models(&store, &detection)[0]["provider"],
            "codex"
        );
        assert!(!set(&store, "codex", true, false, false).unwrap());
    }
}
