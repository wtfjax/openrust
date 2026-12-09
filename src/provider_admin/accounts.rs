use crate::{js, store::Store};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

const MAX_ACCOUNTS: usize = 100;
const LABEL_LIMIT: usize = 60;
const RELOAD_PARTS: &[&str] = &["accounts", "models", "pools", "poolStrategies", "liveVoice"];
const ACCOUNT_STATES: &[&str] = &["connected", "connecting", "checking", "signed-out", "error"];

pub(super) fn list(store: &Store, reload: &Value) -> Result<Value, String> {
    if !valid_reload(reload) {
        return Err("Provider account parts are not valid.".into());
    }
    snapshot(&store.db()).map_err(|_| "Could not read local provider accounts.".into())
}

pub(super) fn rename(store: &Store, input: &Value) -> Result<(), String> {
    const INVALID: &str = "Invalid provider account.";
    let fields = input.as_object().ok_or(INVALID)?;
    let label = match fields.get("label") {
        Some(Value::Null) => None,
        Some(Value::String(label)) => {
            let label = js::trim(label);
            if js::len(label) > LABEL_LIMIT {
                return Err(INVALID.into());
            }
            (!label.is_empty()).then_some(label)
        }
        _ => return Err(INVALID.into()),
    };
    let id = fields
        .get("accountId")
        .and_then(Value::as_str)
        .filter(|id| valid_account_id(id))
        .ok_or(INVALID)?;
    let provider = super::provider_id(&input["provider"])?;
    let updated = store
        .db()
        .execute(
            "UPDATE provider_account_metadata SET label = ?3
             WHERE provider = ?1 AND account_id = ?2",
            params![provider, id, label],
        )
        .map_err(|_| "Could not rename the local provider account.")?;
    if updated == 0 {
        return Err("The provider account was not found.".into());
    }
    Ok(())
}

fn valid_reload(value: &Value) -> bool {
    if value == "all" {
        return true;
    }
    let mut seen = HashSet::new();
    value.as_array().is_some_and(|parts| {
        parts.len() <= 32
            && parts.iter().all(|part| {
                part.as_str()
                    .is_some_and(|name| RELOAD_PARTS.contains(&name) && seen.insert(name))
            })
    })
}

fn valid_account_id(id: &str) -> bool {
    id == "default"
        || id.strip_prefix('a').is_some_and(|hex| {
            hex.len() == 16
                && hex
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn display_text(value: Option<String>, max: usize) -> Option<String> {
    value.and_then(|text| {
        let text = js::trim(&text);
        (!text.is_empty() && js::len(text) <= max).then(|| text.to_owned())
    })
}

pub(super) fn records(db: &Connection) -> rusqlite::Result<BTreeMap<String, Vec<Value>>> {
    let mut providers = BTreeMap::<String, Vec<Value>>::new();
    let mut records = db.prepare(
        "SELECT provider, account_id, state, label, email, uses_api_key
         FROM provider_account_metadata ORDER BY provider, account_id <> 'default', account_id",
    )?;
    let mut rows = records.query([])?;
    while let Some(row) = rows.next()? {
        let provider: String = row.get(0)?;
        let id: String = row.get(1)?;
        let state: String = row.get(2)?;
        if !super::PROVIDERS.contains(&provider.as_str())
            || !valid_account_id(&id)
            || !ACCOUNT_STATES.contains(&state.as_str())
        {
            continue;
        }
        let accounts = providers.entry(provider).or_default();
        if accounts.len() == MAX_ACCOUNTS {
            continue;
        }
        let label = display_text(row.get(3)?, LABEL_LIMIT);
        let email = display_text(row.get(4)?, 254);
        let mut account =
            json!({ "id": id, "state": state, "label": label, "email": email, "message": null });
        if let Some(uses_api_key) = row.get::<_, Option<bool>>(5)? {
            account["usesApiKey"] = json!(uses_api_key);
        }
        accounts.push(account);
    }
    Ok(providers)
}

fn snapshot(db: &Connection) -> rusqlite::Result<Value> {
    let providers = records(db)?;
    let mut assignments = db.prepare(
        "SELECT id, provider, account_id FROM (
            SELECT id, provider, position, created_at,
                   CASE WHEN json_valid(meta) THEN json_extract(meta, '$.providerAccountId') END AS account_id
            FROM agents
         ) WHERE typeof(account_id) = 'text' ORDER BY position, created_at, id",
    )?;
    let mut rows = assignments.query([])?;
    let mut agents = Vec::new();
    while let Some(row) = rows.next()? {
        let agent: String = row.get(0)?;
        let provider: String = row.get(1)?;
        let account: String = row.get(2)?;
        if !agent.is_empty()
            && js::len(&agent) <= 128
            && providers
                .get(&provider)
                .is_some_and(|accounts| accounts.iter().any(|row| row["id"] == account))
        {
            agents.push(json!({ "agentId": agent, "accountId": account }));
        }
    }
    let providers: Vec<_> = providers
        .into_iter()
        .map(|(provider, accounts)| json!({ "provider": provider, "accounts": accounts }))
        .collect();
    Ok(json!({ "providers": providers, "agents": agents }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(store: &Store, id: &str, provider: &str, meta: &str) {
        store
            .db()
            .execute(
                "INSERT INTO agents (id, name, provider, workspace, created_at, meta)
                 VALUES (?1, ?1, ?2, '', 0, ?3)",
                params![id, provider, meta],
            )
            .unwrap();
    }

    #[test]
    fn does_not_infer_accounts_or_assignments_from_credentials_or_fallbacks() {
        let store = Store::memory();
        store.set_setting("provider-key:codex", "unreadable-fixture-credential");
        agent(
            &store,
            "unassigned",
            "codex",
            r#"{"fallback":{"order":[{"provider":"codex","providerAccountId":"default"}]}}"#,
        );
        assert_eq!(
            list(&store, &json!("all")).unwrap(),
            json!({ "providers": [], "agents": [] })
        );
        assert_eq!(
            store.setting("provider-key:codex").as_deref(),
            Some("unreadable-fixture-credential")
        );
    }

    #[test]
    fn normalizes_saved_records_and_matches_assignments_to_the_same_provider() {
        let store = Store::memory();
        store
            .db()
            .execute_batch(
                "INSERT INTO provider_account_metadata
                   (provider, account_id, state, label, email, uses_api_key) VALUES
                   ('codex', 'default', 'signed-out', NULL, NULL, NULL),
                   ('codex', 'a0123456789abcdef', 'connected', ' Fixture ', ' local@example.test ', 1),
                   ('claude', 'a0123456789abcdef', 'error', NULL, NULL, 0),
                   ('codex', 'aABCDEF0123456789', 'connected', NULL, NULL, NULL),
                   ('codex', 'a0000000000000000', 'unknown-state', NULL, NULL, NULL),
                   ('unknown-provider', 'default', 'connected', NULL, NULL, NULL);",
            )
            .unwrap();
        agent(
            &store,
            "assigned",
            "codex",
            r#"{"providerAccountId":"a0123456789abcdef"}"#,
        );
        agent(
            &store,
            "wrong-provider",
            "opencode",
            r#"{"providerAccountId":"a0123456789abcdef"}"#,
        );
        agent(&store, "malformed", "codex", "{");
        assert_eq!(
            list(&store, &json!(["accounts", "models"])).unwrap(),
            json!({
                "providers": [
                    { "provider": "claude", "accounts": [
                        { "id": "a0123456789abcdef", "state": "error", "label": null,
                          "email": null, "message": null, "usesApiKey": false }
                    ] },
                    { "provider": "codex", "accounts": [
                        { "id": "default", "state": "signed-out", "label": null,
                          "email": null, "message": null },
                        { "id": "a0123456789abcdef", "state": "connected", "label": "Fixture",
                          "email": "local@example.test", "message": null, "usesApiKey": true }
                    ] }
                ],
                "agents": [{ "agentId": "assigned", "accountId": "a0123456789abcdef" }]
            })
        );
    }

    #[test]
    fn respects_account_and_utf16_field_limits() {
        let store = Store::memory();
        {
            let db = store.db();
            let mut insert = db
                .prepare(
                    "INSERT INTO provider_account_metadata (provider, account_id, state, label)
                     VALUES ('codex', ?1, 'signed-out', ?2)",
                )
                .unwrap();
            for index in 0..=MAX_ACCOUNTS {
                insert
                    .execute(params![format!("a{index:016x}"), "💡".repeat(31)])
                    .unwrap();
            }
        }
        agent(
            &store,
            "outside-limit",
            "codex",
            &json!({ "providerAccountId": format!("a{MAX_ACCOUNTS:016x}") }).to_string(),
        );
        let snapshot = list(&store, &json!([])).unwrap();
        let accounts = snapshot["providers"][0]["accounts"].as_array().unwrap();
        assert_eq!(accounts.len(), MAX_ACCOUNTS);
        assert!(accounts.iter().all(|account| account["label"].is_null()));
        assert_eq!(snapshot["agents"], json!([]));
    }

    #[test]
    fn rejects_reload_parts_outside_the_pinned_contract() {
        for value in [
            Value::Null,
            json!("accounts"),
            json!(["accounts", "accounts"]),
            json!(["unknown"]),
            json!([false]),
        ] {
            assert!(!valid_reload(&value));
        }
        assert!(valid_reload(&json!([
            "models",
            "pools",
            "poolStrategies",
            "liveVoice"
        ])));
    }

    #[test]
    fn renaming_and_clearing_only_change_the_selected_label() {
        let store = Store::memory();
        store
            .db()
            .execute_batch(
                "INSERT INTO provider_account_metadata
                   (provider, account_id, state, label, email, uses_api_key) VALUES
                   ('codex', 'default', 'connected', 'Original', 'fixture@example.test', 1),
                   ('claude', 'default', 'signed-out', 'Other provider', NULL, 0);",
            )
            .unwrap();
        store.set_setting("provider-key:codex", "fixture-credential");
        agent(
            &store,
            "assigned",
            "codex",
            r#"{"providerAccountId":"default"}"#,
        );
        let before = list(&store, &json!("all")).unwrap();
        for (label, expected) in [
            (json!("  New label  "), json!("New label")),
            (json!("  "), Value::Null),
            (json!("Renamed again"), json!("Renamed again")),
            (Value::Null, Value::Null),
        ] {
            rename(
                &store,
                &json!({ "provider": "codex", "accountId": "default", "label": label }),
            )
            .unwrap();
            let mut snapshot = list(&store, &json!("all")).unwrap();
            let actual = &mut snapshot["providers"][1]["accounts"][0]["label"];
            assert_eq!(*actual, expected);
            *actual = json!("Original");
            assert_eq!(snapshot, before);
        }
        assert_eq!(
            store.setting("provider-key:codex").as_deref(),
            Some("fixture-credential")
        );
    }

    #[test]
    fn rejects_invalid_renames_and_does_not_create_missing_accounts() {
        let store = Store::memory();
        store
            .db()
            .execute(
                "INSERT INTO provider_account_metadata (provider, account_id, state, label)
                 VALUES ('codex', 'a0123456789abcdef', 'connected', 'Original')",
                [],
            )
            .unwrap();
        let before = list(&store, &json!("all")).unwrap();
        for invalid in [
            Value::Null,
            json!({ "provider": "codex", "accountId": "a0123456789abcdef" }),
            json!({ "provider": "codex", "accountId": "a0123456789abcdef", "label": false }),
            json!({ "provider": "codex", "accountId": "a0123456789abcdef", "label": "💡".repeat(31) }),
            json!({ "provider": "codex", "accountId": "a0123456789abcdeF", "label": "Name" }),
            json!({ "provider": "unknown", "accountId": "a0123456789abcdef", "label": "Name" }),
        ] {
            assert!(rename(&store, &invalid).is_err());
        }
        for missing in [
            json!({ "provider": "codex", "accountId": "default", "label": "Missing" }),
            json!({ "provider": "claude", "accountId": "a0123456789abcdef", "label": "Wrong provider" }),
        ] {
            assert_eq!(
                rename(&store, &missing).unwrap_err(),
                "The provider account was not found."
            );
        }
        assert_eq!(list(&store, &json!("all")).unwrap(), before);
    }
}
