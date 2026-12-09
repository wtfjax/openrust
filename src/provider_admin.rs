//! Local provider credentials. Keys are scoped to this OpenRust store and are
//! passed to the provider process only when it launches.
// coverage-partial: provider-admin:set-api-key — credencial local para Claude, Codex e Antigravity; instalação de CLI e login gerenciado ainda faltam.
// coverage-partial: provider-admin:clear-api-key — remove a credencial do OpenRust; a conta global da CLI permanece intacta.
// coverage-partial: provider-admin:accounts — contas, vínculos e preferências de pools locais; faltam modelos por conta, Live Voice e administração remota.
// coverage-partial: provider-admin:rename-account — altera o nome de uma conta registrada no servidor local.
// coverage-partial: app:rename-provider-account — altera apenas metadados de contas registradas no OpenRust.
// coverage-partial: provider-admin:connect-account-key — cadastro local de chaves de Claude e Codex; seleção em turnos apenas no Codex.
// coverage-partial: app:connect-provider-account-key — cadastro local de chaves oficiais de Claude e Codex; faltam outros provedores.
// coverage-partial: provider-admin:remove-account — remove conta adicional local e sua chave; preserva contas em uso e não gerencia sessões externas.
// coverage-partial: app:remove-provider-account — remove conta adicional local e sua chave; preserva contas em uso e não gerencia sessões externas.
// coverage-partial: provider-admin:set-account-pool — grava estratégia e exclusões locais para Claude e Codex, sem roteamento automático.
// coverage-partial: app:set-provider-account-pool — grava preferências locais para Claude e Codex, sem roteamento automático.
// coverage-partial: provider-admin:account-usage — retorna as leituras das contas padrão locais; faltam contas de assinatura adicionais e servidores remotos.
// coverage-partial: provider-admin:account-sign-in-status — indica que não há tentativa local de login em andamento; o login gerenciado ainda falta.
// coverage-partial: provider-admin:account-code-login-status — indica que não há tentativa local de login em andamento; o login por código ainda falta.
// coverage-partial: provider-admin:host-default-provider — consulta do servidor local; falta a administração de servidores remotos.
// coverage-partial: provider-admin:set-host-default-provider — preferência do servidor local; falta a administração de servidores remotos.
// coverage-partial: provider-admin:provider-use — consulta quais provedores estão desligados no servidor local.
// coverage-partial: provider-admin:set-provider-use — altera o uso de provedores nativos do servidor local.
// coverage-partial: app:set-provider-api-key — usa o mesmo armazenamento local de chaves do servidor.
// coverage-partial: app:clear-provider-api-key — remove a credencial do OpenRust; a conta global da CLI permanece intacta.

use crate::{ipc::Backend, store::Store};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

mod accounts;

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
const KEY_REQUIRED: &str = "A provider key is required.";
const UNREADABLE: &str = "The provider credential file is unreadable.";
const LOCAL_DEFAULT_ONLY: &str = "The default provider is only available on the local server.";
const LOCAL_USE_ONLY: &str = "Provider use is only available on the local server.";
const LOCAL_ACCOUNTS_ONLY: &str = "Provider accounts are only available on the local server.";

fn provider_id(value: &Value) -> Result<&str, String> {
    value
        .as_str()
        .filter(|provider| PROVIDERS.contains(provider))
        .ok_or_else(|| "Unknown provider.".into())
}

fn parse_key(value: &Value) -> Result<(&str, &str), String> {
    if !value.is_object() {
        return Err(KEY_REQUIRED.into());
    }
    let provider = provider_id(&value["provider"])?;
    let key = value["key"].as_str().ok_or(KEY_REQUIRED)?;
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err(KEY_REQUIRED.into());
    }
    if key.encode_utf16().count() > 512 {
        return Err("The provider key is too long.".into());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(
            "The provider key contains a space or a character that a key cannot contain.".into(),
        );
    }
    Ok((provider, trimmed))
}

fn setting_name(provider: &str) -> String {
    format!("provider-key:{provider}")
}

fn read(store: &Store, provider: &str) -> Result<Option<String>, String> {
    let encrypted: Option<String> = store
        .db()
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            [setting_name(provider)],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| UNREADABLE.to_owned())?;
    encrypted
        .map(|record| {
            let value: Value = serde_json::from_str(&record).map_err(|_| UNREADABLE.to_owned())?;
            if value["version"] != 1 || !cfg!(windows) {
                return Err(UNREADABLE.into());
            }
            value["encrypted"]
                .as_str()
                .and_then(crate::secret::unprotect)
                .filter(|key| !key.is_empty())
                .ok_or_else(|| UNREADABLE.into())
        })
        .transpose()
}

fn write(store: &Store, provider: &str, key: Option<&str>) -> Result<(), String> {
    let name = setting_name(provider);
    let Some(key) = key else {
        return store
            .db()
            .execute("DELETE FROM settings WHERE key=?1", [name])
            .map(|_| ())
            .map_err(|_| "The provider key could not be removed.".into());
    };
    if !cfg!(windows) {
        return Err("Secure provider key storage is unavailable on this computer.".into());
    }
    let encrypted = crate::secret::protect(key)
        .ok_or("Secure provider key storage is unavailable on this computer.")?;
    let record = json!({ "version": 1, "encrypted": encrypted });
    store
        .db()
        .execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![name, record.to_string()],
        )
        .map(|_| ())
        .map_err(|_| "The provider key could not be saved.".into())
}

fn key_state(store: &Store, provider: &str) -> Value {
    let status = match read(store, provider) {
        Ok(Some(_)) => "saved",
        Ok(None) => "missing",
        Err(_) => "unreadable",
    };
    json!({ "provider": provider, "status": status })
}

/// Server-configured credentials take precedence over a saved key, as in the upstream drivers.
pub fn launch_key(store: Option<&Store>, provider: &str) -> Option<String> {
    let variables = crate::host_settings::provider_variables(provider);
    let overridden = match provider {
        "claude" => variables.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
                || name.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
        }),
        "antigravity" => variables.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case("GEMINI_API_KEY")
                || name.eq_ignore_ascii_case("AGY_LLM_GATEWAY_URL")
        }),
        "codex" => !crate::server_admin::codex_overrides(&variables).is_empty(),
        _ => return None,
    };
    if overridden {
        return None;
    }
    read(store?, provider).ok().flatten()
}

pub(crate) fn explicit_account(agent: &crate::store::Agent) -> Option<String> {
    let meta = crate::ob::meta(agent);
    account_selection(meta.get("providerAccountId")).map(str::to_owned)
}

fn account_selection(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|id| *id != "default")
}

pub(crate) fn validate_account_assignment(
    db: &rusqlite::Connection,
    provider: &str,
    id: &str,
) -> Result<(), String> {
    accounts::validate_assignment(db, provider, id)
}

pub(crate) fn account_mutation_channel(channel: &str) -> bool {
    matches!(
        channel,
        "provider-admin:connect-account-key"
            | "app:connect-provider-account-key"
            | "provider-admin:rename-account"
            | "app:rename-provider-account"
            | "provider-admin:remove-account"
            | "app:remove-provider-account"
            | "provider-admin:set-account-pool"
            | "app:set-provider-account-pool"
    )
}

pub(crate) fn agent_launch_key(
    store: Option<&Store>,
    provider: &str,
    account: Option<&str>,
) -> Result<Option<String>, String> {
    match account {
        Some(id) => accounts::launch_key(store, provider, id).map(Some),
        None => Ok(launch_key(store, provider)),
    }
}

/// Only local credentials already held by the provider settings. No account request is made.
pub(crate) fn notification_preview_keys(store: &Store) -> Vec<String> {
    let mut values: Vec<_> = ["claude", "codex", "antigravity"]
        .into_iter()
        .filter_map(|provider| read(store, provider).ok().flatten())
        .collect();
    values.extend(accounts::preview_keys(store));
    for provider in crate::providers::PROVIDERS {
        values.extend(
            crate::host_settings::provider_variables(provider.id)
                .into_iter()
                .filter(|(name, _)| crate::notification_redaction::is_secret_name(name))
                .map(|(_, value)| value),
        );
    }
    values
}

pub fn status(store: &Store, detected: &crate::detect::Shared) -> Value {
    let mut status = crate::status::status(store, detected);
    let models = crate::status::enabled_custom_models(store);
    let acp_available = crate::custom_agents::available(store);
    if let Some(rows) = status["providers"].as_array_mut() {
        for row in rows.iter_mut() {
            if row["state"] == "available"
                && row["id"]
                    .as_str()
                    .is_some_and(|id| launch_key(Some(store), id).is_some())
            {
                row["apiKeyInUse"] = json!(true);
            }
        }
        for provider in ["opencode", "pi", "acp"] {
            let available = if provider == "acp" {
                acp_available
            } else {
                models.iter().any(|model| model["provider"] == provider)
            };
            if !available {
                continue;
            }
            if let Some(row) = rows.iter_mut().find(|row| row["id"] == provider) {
                if row["state"] != "available" {
                    row["state"] = json!("available");
                    row["message"] = Value::Null;
                }
            } else {
                rows.push(json!({
                    "id": provider, "displayName": if provider == "pi" { "Pi" } else { crate::providers::label(provider) }, "state": "available",
                    "version": null, "message": null, "email": null,
                }));
            }
        }
    }
    if (!models.is_empty() || acp_available) && status["phase"] == "blocked" {
        status["phase"] = json!("ready");
        status["capabilities"]["chat"] = json!("ready");
        status["message"] = Value::Null;
    }
    if let Some(rows) = status["providers"].as_array_mut() {
        let db = store.db();
        let mut accounts = accounts::records(&db).unwrap_or_default();
        let mut pools = accounts::pools(&db).unwrap_or_default();
        for row in rows {
            if row["state"] == "available"
                && let Some(provider) = row["id"].as_str()
            {
                let records = accounts.remove(provider);
                let pool = pools.remove(provider);
                if let Some(records) = records {
                    row["accounts"] = Value::Array(records);
                }
                if let Some(pool) = pool {
                    row["accountPool"] = pool;
                }
            }
        }
    }
    status
}

fn accounts_changed(b: &Backend, parts: &[&str]) -> Value {
    let status = status(&b.store, &b.detected);
    b.ob.event(json!({ "type": "status", "status": status }));
    b.ob.event(json!({ "type": "provider-accounts-changed", "parts": parts }));
    status
}

fn change(b: &Backend, provider: &str, key: Option<&str>) -> Result<Value, String> {
    if key.is_some() && !matches!(provider, "claude" | "codex" | "antigravity") {
        return Err("API key sign-in is not available for this provider in OpenRust.".into());
    }
    let running = b.ob.rt.running();
    if running.iter().any(|lane| {
        crate::tasks::lane_agent(&b.store, lane)
            .is_some_and(|(agent, _)| agent.provider == provider)
    }) {
        return Err(format!(
            "The {} CLI is working on a turn. Wait for it to finish, then try again.",
            crate::providers::label(provider),
        ));
    }
    write(&b.store, provider, key)?;
    crate::usage::credential_changed(provider);
    crate::usage_limits::account_reset(provider);
    let status = status(&b.store, &b.detected);
    b.ob.event(json!({ "type": "status", "status": status }));
    Ok(status)
}

/// Explicitly suppress the payload and error from the IPC logger for these channels.
pub fn contains_secret(channel: &str) -> bool {
    matches!(
        channel,
        "provider-admin:set-api-key"
            | "app:set-provider-api-key"
            | "provider-admin:connect-account-key"
            | "app:connect-provider-account-key"
    )
}

fn refresh(b: &Backend, p: &Value) -> Result<Value, String> {
    if !p.is_null() && (!p.is_object() || !p["automatic"].is_boolean()) {
        return Err("Invalid provider refresh.".into());
    }
    b.detected.refresh();
    let status = status(&b.store, &b.detected);
    b.ob.event(json!({ "type": "status", "status": status }));
    Ok(status)
}

fn require_local_host(scope: &Value, error: &str) -> Result<(), String> {
    if scope["serverId"].as_str() != Some(crate::ob::LOCAL_SERVER) {
        return Err(error.into());
    }
    Ok(())
}

fn account_mutation(
    b: &Backend,
    channel: &str,
    scope: &Value,
    payload: &Value,
    action: fn(&Store, &Value) -> Result<(), String>,
    parts: &[&str],
) -> Result<Value, String> {
    let scoped = channel.starts_with("provider-admin:");
    if scoped || scope.get("serverId").is_some() {
        require_local_host(scope, LOCAL_ACCOUNTS_ONLY)?;
    }
    action(&b.store, if scoped { &scope["payload"] } else { payload })?;
    let status = accounts_changed(b, parts);
    Ok(if scoped { Value::Null } else { status })
}

fn default_provider_snapshot(state: Value) -> Value {
    let provider = provider_id(&state["preferredProvider"]).ok();
    let model = state
        .get("preferredModel")
        .filter(|model| provider.is_some() && crate::model_visibility::is_model_id(model));
    json!({ "preferredProvider": provider, "preferredModel": model })
}

fn off_provider_ids(status: Value) -> Value {
    Value::Array(
        status["providers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|provider| provider["off"] == true)
            .map(|provider| provider["id"].clone())
            .collect(),
    )
}

pub fn handle(
    b: &Backend,
    channel: &str,
    scope: &Value,
    p: &Value,
) -> Option<Result<Value, String>> {
    if let Some(result) = crate::custom_providers::handle(b, channel, scope, p) {
        return Some(result);
    }
    let local = || -> Result<(), String> {
        if scope
            .get("serverId")
            .and_then(Value::as_str)
            .is_some_and(|id| id != crate::ob::LOCAL_SERVER)
        {
            return Err(
                "Providers can only be changed on the computer that runs the agents.".into(),
            );
        }
        Ok(())
    };
    let result = match channel {
        "provider-admin:accounts" => require_local_host(scope, LOCAL_ACCOUNTS_ONLY)
            .and_then(|()| accounts::list(&b.store, &scope["payload"])),
        "provider-admin:rename-account" | "app:rename-provider-account" => {
            account_mutation(b, channel, scope, p, accounts::rename, &["accounts"])
        }
        "provider-admin:connect-account-key" | "app:connect-provider-account-key" => {
            account_mutation(b, channel, scope, p, accounts::connect, &["accounts"])
        }
        "provider-admin:remove-account" | "app:remove-provider-account" => account_mutation(
            b,
            channel,
            scope,
            p,
            accounts::remove,
            &["accounts", "pools"],
        ),
        "provider-admin:set-account-pool" | "app:set-provider-account-pool" => account_mutation(
            b,
            channel,
            scope,
            p,
            accounts::set_pool,
            &["pools", "poolStrategies"],
        ),
        "provider-admin:account-usage" => require_local_host(scope, LOCAL_ACCOUNTS_ONLY)
            .and_then(|()| crate::usage::get_usage(&b.ob, &b.detected, None))
            .map(accounts::default_usage),
        "provider-admin:account-sign-in-status" => require_local_host(scope, LOCAL_ACCOUNTS_ONLY)
            .and_then(|()| provider_id(&scope["payload"]))
            .map(|_| {
                json!({
                    "tabId": null,
                    "result": { "error": "No local account sign-in is active." }
                })
            }),
        "provider-admin:account-code-login-status" => require_local_host(
            scope,
            LOCAL_ACCOUNTS_ONLY,
        )
        .and_then(|()| accounts::reference(&scope["payload"]))
        .map(|_| json!({ "result": { "error": "No local account code sign-in is active." } })),
        "provider-admin:host-default-provider" => require_local_host(scope, LOCAL_DEFAULT_ONLY)
            .map(|()| default_provider_snapshot(crate::prefs::setup_state(&b.store))),
        "provider-admin:set-host-default-provider" => require_local_host(scope, LOCAL_DEFAULT_ONLY)
            .and_then(|()| {
                crate::prefs::save_setup(b, &scope["payload"]).map(default_provider_snapshot)
            }),
        "provider-admin:provider-use" => require_local_host(scope, LOCAL_USE_ONLY)
            .map(|()| off_provider_ids(crate::status::status(&b.store, &b.detected))),
        "provider-admin:set-provider-use" => {
            require_local_host(scope, LOCAL_USE_ONLY).and_then(|()| {
                crate::provider_use::set_local(b, &scope["payload"], scope.get("serverId"))
                    .map(off_provider_ids)
            })
        }
        "app:refresh-agent-providers" => refresh(b, p),
        "app:choose-installed-cli" => match scope.get("serverId") {
            Some(id) if id.as_str() != Some(crate::ob::LOCAL_SERVER) => {
                Err("The provider CLI picker is only available on the local server.".into())
            }
            _ => crate::installed_cli::choose(b, p),
        },
        "provider-admin:get-api-key-state" | "app:get-provider-api-key-state" => provider_id(p)
            .and_then(|provider| {
                local()?;
                Ok(key_state(&b.store, provider))
            }),
        "provider-admin:set-api-key" | "app:set-provider-api-key" => {
            parse_key(p).and_then(|(provider, key)| {
                local()?;
                change(b, provider, Some(key))
            })
        }
        "provider-admin:clear-api-key" | "app:clear-provider-api-key" => {
            provider_id(p).and_then(|provider| {
                local()?;
                change(b, provider, None)
            })
        }
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_provider_and_key_without_echoing_input() {
        let key = json!({ "provider": "claude", "key": " local-test-input " });
        assert_eq!(parse_key(&key).unwrap(), ("claude", "local-test-input"));
        let empty = json!({ "provider": "claude", "key": "  " });
        assert_eq!(parse_key(&empty).unwrap_err(), KEY_REQUIRED);
        assert_eq!(
            provider_id(&json!("unknown")).unwrap_err(),
            "Unknown provider."
        );
        let large = json!({ "provider": "claude", "key": "a".repeat(513) });
        assert_eq!(
            parse_key(&large).unwrap_err(),
            "The provider key is too long."
        );
        let broken = json!({ "provider": "claude", "key": "a\nb" });
        assert!(parse_key(&broken).is_err());
    }

    #[test]
    fn distinguishes_missing_and_unreadable_keys() {
        let store = Store::memory();
        assert_eq!(key_state(&store, "codex")["status"], "missing");
        store.set_setting(&setting_name("codex"), "unreadable");
        assert_eq!(key_state(&store, "codex")["status"], "unreadable");
        write(&store, "codex", None).unwrap();
        assert_eq!(key_state(&store, "codex")["status"], "missing");
    }

    #[test]
    fn account_admin_requires_the_local_server_and_redacts_key_payloads() {
        assert!(
            require_local_host(
                &json!({ "serverId": crate::ob::LOCAL_SERVER }),
                LOCAL_ACCOUNTS_ONLY
            )
            .is_ok()
        );
        for remote in [
            Value::Null,
            json!({}),
            json!({ "serverId": false }),
            json!({ "serverId": "fixture-remote" }),
        ] {
            assert!(require_local_host(&remote, LOCAL_ACCOUNTS_ONLY).is_err());
        }
        assert!(contains_secret("provider-admin:connect-account-key"));
        assert!(contains_secret("app:connect-provider-account-key"));
    }

    #[cfg(windows)]
    #[test]
    fn saves_only_ciphertext_and_isolates_providers() {
        let store = Store::memory();
        let key = "local-test-input";
        write(&store, "claude", Some(key)).unwrap();
        assert_eq!(read(&store, "claude").unwrap().as_deref(), Some(key));
        assert!(
            !store
                .setting(&setting_name("claude"))
                .unwrap()
                .contains(key)
        );
        assert_eq!(key_state(&store, "claude")["status"], "saved");
        assert_eq!(key_state(&store, "codex")["status"], "missing");
        write(&store, "claude", None).unwrap();
        assert_eq!(read(&store, "claude").unwrap(), None);
    }
}
