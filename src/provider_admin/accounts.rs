use crate::{js, store::Store};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

mod keys;

const MAX_ACCOUNTS: usize = 100;
const LABEL_LIMIT: usize = 60;
const DEFAULT_ACCOUNT: &str = "default";
const INVALID_ACCOUNT: &str = "Invalid provider account.";
const MISSING_ACCOUNT: &str = "The provider account was not found.";
const RELOAD_PARTS: &[&str] = &["accounts", "models", "pools", "poolStrategies", "liveVoice"];
const ACCOUNT_STATES: &[&str] = &["connected", "connecting", "checking", "signed-out", "error"];

pub(super) fn connect(store: &Store, input: &Value) -> Result<(), String> {
    keys::connect(store, input, |provider, key| {
        if !keys::supports(provider) {
            return Err("Account keys are not supported for this provider in OpenRust.".into());
        }
        if !keys::default_key_route(provider) {
            return Err(
                "Turn off the provider's custom connection settings before adding an account key."
                    .into(),
            );
        }
        if crate::provider_use::is_off(store, provider) {
            return Err("Turn on the provider before adding an account key.".into());
        }
        keys::check(provider, key)
    })
}

pub(super) fn launch_key(
    store: Option<&Store>,
    provider: &str,
    id: &str,
) -> Result<String, String> {
    ensure_runtime_supported(provider, id)?;
    if !keys::default_key_route(provider) {
        return Err("This account key requires the provider's default connection settings.".into());
    }
    let store = store.ok_or("The local provider account store is unavailable.")?;
    keys::open(&store.db(), provider, id)
}

fn ensure_runtime_supported(provider: &str, id: &str) -> Result<(), String> {
    if !valid_account_id(id) || id == DEFAULT_ACCOUNT {
        return Err(INVALID_ACCOUNT.into());
    }
    if provider != "codex" {
        return Err("Additional account keys can run turns only with Codex in OpenRust.".into());
    }
    Ok(())
}

pub(super) fn validate_assignment(db: &Connection, provider: &str, id: &str) -> Result<(), String> {
    ensure_runtime_supported(provider, id)?;
    let connected = db
        .query_row(
            "SELECT EXISTS(
            SELECT 1 FROM provider_account_metadata AS metadata
            JOIN provider_account_keys USING (provider, account_id)
            WHERE metadata.provider = ?1 AND metadata.account_id = ?2
              AND metadata.state = 'connected' AND metadata.uses_api_key = 1
         )",
            params![provider, id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(|_| "Could not read local provider accounts.")?;
    if !connected {
        return Err("Choose a connected provider account with a saved key.".into());
    }
    Ok(())
}

pub(super) fn preview_keys(store: &Store) -> Vec<String> {
    keys::preview_keys(&store.db())
}

fn exists(db: &Connection, provider: &str, id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM provider_account_metadata
         WHERE provider = ?1 AND account_id = ?2)",
        params![provider, id],
        |row| row.get(0),
    )
}

pub(super) fn reference(input: &Value) -> Result<(&str, &str), String> {
    let provider = super::provider_id(&input["provider"])?;
    let id = input["accountId"]
        .as_str()
        .filter(|id| valid_account_id(id))
        .ok_or(INVALID_ACCOUNT)?;
    Ok((provider, id))
}

pub(super) fn list(store: &Store, reload: &Value) -> Result<Value, String> {
    if !valid_reload(reload) {
        return Err("Provider account parts are not valid.".into());
    }
    snapshot(&store.db()).map_err(|_| "Could not read local provider accounts.".into())
}

pub(super) fn rename(store: &Store, input: &Value) -> Result<(), String> {
    let (provider, id) = reference(input)?;
    let label = match input.get("label") {
        Some(Value::Null) => None,
        Some(Value::String(label)) => {
            let label = js::trim(label);
            if js::len(label) > LABEL_LIMIT {
                return Err(INVALID_ACCOUNT.into());
            }
            (!label.is_empty()).then_some(label)
        }
        _ => return Err(INVALID_ACCOUNT.into()),
    };
    let updated = store
        .db()
        .execute(
            "UPDATE provider_account_metadata SET label = ?3
             WHERE provider = ?1 AND account_id = ?2",
            params![provider, id, label],
        )
        .map_err(|_| "Could not rename the local provider account.")?;
    if updated == 0 {
        return Err(MISSING_ACCOUNT.into());
    }
    Ok(())
}

pub(super) fn remove(store: &Store, input: &Value) -> Result<(), String> {
    const REMOVE_ERROR: &str = "Could not remove the local provider account.";
    let (provider, id) = reference(input)?;
    if id == DEFAULT_ACCOUNT {
        return Err("The default provider account cannot be removed.".into());
    }
    let activity = store.provider_activity();
    if activity.contains_key(provider) {
        return Err("Wait for active work on this provider before removing an account.".into());
    }
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| REMOVE_ERROR)?;
    if !exists(&tx, provider, id).map_err(|_| REMOVE_ERROR)? {
        return Err(MISSING_ACCOUNT.into());
    }
    let assigned: bool = tx
        .query_row(
            "WITH profiles AS (
                 SELECT provider, CASE WHEN json_valid(meta) THEN meta ELSE '{}' END AS fields
                 FROM agents
             )
             SELECT EXISTS(
                 SELECT 1 FROM profiles
                 WHERE (provider = ?1 AND json_extract(fields, '$.providerAccountId') = ?2)
                    OR (json_extract(fields, '$.usageLimitReturn.provider') = ?1
                        AND json_extract(fields, '$.usageLimitReturn.providerAccountId') = ?2)
                    OR EXISTS(
                        SELECT 1 FROM json_each(fields, '$.backupModels.order') AS choice
                        WHERE CASE WHEN choice.type = 'object' THEN
                            json_extract(choice.value, '$.provider') = ?1
                            AND json_extract(choice.value, '$.providerAccountId') = ?2
                        END
                    )
             )",
            params![provider, id],
            |row| row.get(0),
        )
        .map_err(|_| REMOVE_ERROR)?;
    if assigned {
        return Err(
            "Choose a different account for the agents using this one before removing it.".into(),
        );
    }
    if let Some((mut left_out, strategy)) = read_pool(&tx, provider).map_err(|_| REMOVE_ERROR)? {
        left_out.retain(|item| item != id);
        save_pool(&tx, provider, &left_out, strategy.as_deref()).map_err(|_| REMOVE_ERROR)?;
    }
    tx.execute(
        "DELETE FROM provider_account_keys WHERE provider = ?1 AND account_id = ?2",
        params![provider, id],
    )
    .map_err(|_| REMOVE_ERROR)?;
    tx.execute(
        "DELETE FROM provider_account_metadata WHERE provider = ?1 AND account_id = ?2",
        params![provider, id],
    )
    .map_err(|_| REMOVE_ERROR)?;
    tx.commit().map_err(|_| REMOVE_ERROR.into())
}

pub(super) fn set_pool(store: &Store, input: &Value) -> Result<(), String> {
    const INVALID: &str = "Invalid provider account pool.";
    const SAVE_ERROR: &str = "Could not save the local provider account pool.";
    let provider = super::provider_id(&input["provider"])?;
    if !matches!(provider, "codex" | "claude" | "antigravity") {
        return Err("Account pools are not available for this provider in OpenRust.".into());
    }
    let enabled = input["enabled"].as_bool().ok_or(INVALID)?;
    if enabled && provider == "antigravity" {
        return Err("Account pools are unavailable for Antigravity.".into());
    }
    let requested = input["leftOut"]
        .as_array()
        .filter(|ids| ids.len() <= MAX_ACCOUNTS)
        .ok_or(INVALID)?;
    let strategy = match input.get("strategy").and_then(Value::as_str) {
        Some(strategy @ ("fillFirst" | "spread")) => Some(strategy),
        None if input.get("strategy").is_none() => None,
        _ => return Err(INVALID.into()),
    };
    let mut seen = HashSet::new();
    let requested: Vec<_> = requested
        .iter()
        .map(|id| id.as_str().filter(|id| valid_account_id(id)).ok_or(INVALID))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|id| seen.insert(*id))
        .collect();
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| SAVE_ERROR)?;
    if enabled {
        let mut known = Vec::new();
        for id in requested {
            if id == DEFAULT_ACCOUNT || exists(&tx, provider, id).map_err(|_| SAVE_ERROR)? {
                known.push(id);
            }
        }
        let previous_strategy = read_pool(&tx, provider)
            .map_err(|_| SAVE_ERROR)?
            .and_then(|(_, strategy)| strategy);
        save_pool(
            &tx,
            provider,
            &known,
            strategy.or(previous_strategy.as_deref()),
        )
        .map_err(|_| SAVE_ERROR)?;
    } else {
        tx.execute(
            "DELETE FROM provider_account_pools WHERE provider = ?1",
            [provider],
        )
        .map_err(|_| SAVE_ERROR)?;
    }
    tx.commit().map_err(|_| SAVE_ERROR.into())
}

fn read_pool(
    db: &Connection,
    provider: &str,
) -> rusqlite::Result<Option<(Vec<String>, Option<String>)>> {
    db.query_row(
        "SELECT left_out, strategy FROM provider_account_pools WHERE provider = ?1",
        [provider],
        |row| {
            let encoded: String = row.get(0)?;
            let left_out = serde_json::from_str(&encoded).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            Ok((left_out, row.get(1)?))
        },
    )
    .optional()
}

fn save_pool(
    db: &Connection,
    provider: &str,
    ids: &[impl AsRef<str>],
    strategy: Option<&str>,
) -> rusqlite::Result<()> {
    let left_out = json!(ids.iter().map(AsRef::as_ref).collect::<Vec<_>>());
    db.execute(
        "INSERT INTO provider_account_pools (provider, left_out, strategy) VALUES (?1, ?2, ?3)
         ON CONFLICT(provider) DO UPDATE SET left_out = excluded.left_out, strategy = excluded.strategy",
        params![provider, left_out.to_string(), strategy.filter(|strategy| *strategy == "spread")],
    )?;
    Ok(())
}

pub(super) fn pools(db: &Connection) -> rusqlite::Result<BTreeMap<&'static str, Value>> {
    let mut pools = BTreeMap::new();
    for provider in ["codex", "claude"] {
        if let Some((left_out, strategy)) = read_pool(db, provider)? {
            let mut pool = json!({ "leftOut": left_out, "inUse": null });
            if let Some(strategy) = strategy {
                pool["strategy"] = json!(strategy);
            }
            pools.insert(provider, pool);
        }
    }
    Ok(pools)
}

pub(super) fn default_usage(mut usage: Value) -> Value {
    if let Some(limits) = usage["limits"].as_array_mut() {
        for limit in limits {
            limit["accountId"] = json!(DEFAULT_ACCOUNT);
        }
    }
    usage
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
    id == DEFAULT_ACCOUNT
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
    let pools: Vec<_> = pools(db)?
        .into_iter()
        .map(|(provider, pool)| json!({ "provider": provider, "pool": pool }))
        .collect();
    let mut result = json!({ "providers": providers, "agents": agents });
    if !pools.is_empty() {
        result["pools"] = json!(pools);
    }
    Ok(result)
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

    #[test]
    fn pool_filters_unknown_and_duplicate_ids_and_preserves_strategy() {
        let store = Store::memory();
        let id = "a0123456789abcdef";
        store
            .db()
            .execute(
                "INSERT INTO provider_account_metadata (provider, account_id, state)
             VALUES ('codex', ?1, 'signed-out')",
                [id],
            )
            .unwrap();
        set_pool(
            &store,
            &json!({
                "provider": "codex", "enabled": true,
                "leftOut": ["default", id, id, "a0000000000000000"], "strategy": "spread"
            }),
        )
        .unwrap();
        set_pool(
            &store,
            &json!({
                "provider": "codex", "enabled": true, "leftOut": [id]
            }),
        )
        .unwrap();
        assert_eq!(
            list(&store, &json!("all")).unwrap()["pools"],
            json!([{ "provider": "codex", "pool": {
                "leftOut": [id], "strategy": "spread", "inUse": null
            }}])
        );
        for invalid in [
            json!({ "provider": "codex", "enabled": true, "leftOut": [], "strategy": null }),
            json!({ "provider": "codex", "enabled": true, "leftOut": ["invalid"] }),
            json!({ "provider": "antigravity", "enabled": true, "leftOut": [] }),
        ] {
            assert!(set_pool(&store, &invalid).is_err());
        }
        set_pool(
            &store,
            &json!({
                "provider": "codex", "enabled": true, "leftOut": [], "strategy": "fillFirst"
            }),
        )
        .unwrap();
        let snapshot = list(&store, &json!("all")).unwrap();
        assert!(snapshot["pools"][0]["pool"].get("strategy").is_none());
        set_pool(
            &store,
            &json!({
                "provider": "codex", "enabled": false, "leftOut": []
            }),
        )
        .unwrap();
        assert!(list(&store, &json!("all")).unwrap().get("pools").is_none());
    }

    #[test]
    fn removal_protects_assignments_and_deletes_only_the_selected_account() {
        let store = Store::memory();
        let id = "a0123456789abcdef";
        store
            .db()
            .execute(
                "INSERT INTO provider_account_metadata (provider, account_id, state)
             VALUES ('codex', ?1, 'connected'), ('claude', ?1, 'connected')",
                [id],
            )
            .unwrap();
        store
            .db()
            .execute(
                "INSERT INTO provider_account_keys (provider, account_id, encrypted)
             VALUES ('codex', ?1, 'fixture-ciphertext'), ('claude', ?1, 'another-ciphertext')",
                [id],
            )
            .unwrap();
        store.set_setting("provider-key:codex", "legacy-ciphertext");
        set_pool(&store, &json!({
            "provider": "codex", "enabled": true, "leftOut": [id, "default"], "strategy": "spread"
        })).unwrap();
        agent(&store, "broken-json", "codex", "{");
        agent(
            &store,
            "different-provider",
            "claude",
            &json!({ "providerAccountId": id }).to_string(),
        );
        agent(
            &store,
            "direct",
            "codex",
            &json!({ "providerAccountId": id }).to_string(),
        );
        let target = json!({ "provider": "codex", "accountId": id });
        assert!(remove(&store, &target).is_err());
        store
            .db()
            .execute("DELETE FROM agents WHERE id = 'direct'", [])
            .unwrap();
        agent(&store, "backup", "claude", &json!({
                "backupModels": { "order": ["bad-legacy-value", { "provider": "codex", "providerAccountId": id }] }
        }).to_string());
        assert!(remove(&store, &target).is_err());
        store
            .db()
            .execute("DELETE FROM agents WHERE id = 'backup'", [])
            .unwrap();
        remove(&store, &target).unwrap();
        assert!(!exists(&store.db(), "codex", id).unwrap());
        assert!(exists(&store.db(), "claude", id).unwrap());
        let keys: u32 = store
            .db()
            .query_row(
                "SELECT count(*) FROM provider_account_keys WHERE provider = 'codex'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(keys, 0);
        assert_eq!(
            store.setting("provider-key:codex").as_deref(),
            Some("legacy-ciphertext")
        );
        let snapshot = list(&store, &json!("all")).unwrap();
        assert_eq!(snapshot["pools"][0]["pool"]["leftOut"], json!(["default"]));
        assert_eq!(snapshot["pools"][0]["pool"]["strategy"], "spread");
        assert!(remove(&store, &target).is_err());
        assert!(
            remove(
                &store,
                &json!({ "provider": "codex", "accountId": "default" })
            )
            .is_err()
        );
    }

    #[test]
    fn usage_labels_default_accounts_without_creating_usage_rows() {
        assert_eq!(
            default_usage(json!({ "limits": [] })),
            json!({ "limits": [] })
        );
        assert_eq!(
            default_usage(json!({ "limits": [{ "id": "claude", "primary": null }] })),
            json!({ "limits": [{ "id": "claude", "primary": null, "accountId": "default" }] })
        );
    }
}
