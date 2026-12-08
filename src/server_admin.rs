//! More server settings, ported from OpenBot: provider variables (ProviderEnvironmentControl in
//! provider-environment-store.ts), media approval credits (MediaApprovalCreditsPreferenceStore),
//! machine alerts (MachineAlertPreferenceStore), and the team-only agent access and audit log
//! (host-admin-handlers.ts), which answer as OpenBot does on a computer without a team.

use crate::store::Store;
use serde_json::{Value, json};
use std::sync::Mutex;

const ENVIRONMENT: &str = "provider-environment";
const MEDIA_CREDITS: &str = "media-approval-credits";
const MACHINE_ALERTS: &str = "machine-alerts";

/// PROVIDER_ENVIRONMENT_PROVIDERS and PROVIDER_ENVIRONMENT_LIMITS.
const ENV_PROVIDERS: [&str; 3] = ["claude", "codex", "antigravity"];
const ENV_VARIABLES: usize = 32;
const ENV_NAME: usize = 128;
const ENV_VALUE: usize = 8_192;
const COMMON_RESERVED: [&str; 4] = ["PATH", "HOME", "NODE_OPTIONS", "OPENBOT_AGENT_PROCESS"];
/// CODEX_ADDRESS_VARIABLE, CODEX_VARIABLE_PROVIDER.
const CODEX_ADDRESS: &str = "OPENAI_BASE_URL";
const CODEX_PROVIDER: &str = "openbot_environment";

const MEDIA_CREDITS_MAX: i64 = 100_000;
static MEDIA_CREDITS_WRITES: Mutex<()> = Mutex::new(());
const ALERT_LEVEL_MIN: i64 = 50;
const ALERT_LEVEL_MAX: i64 = 99;

/// error.team.agentAccessUnsupported: roles exist only on a team server.
const ACCESS_UNSUPPORTED: &str = "Roles are not supported by this connection.";
/// error.team.machineAlertMemberInvalid.
const ALERT_MEMBER_INVALID: &str = "Only an owner or admin of this server can get machine alerts.";

fn saved(store: &Store, key: &str) -> Option<Value> {
    store
        .setting(key)
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object() && v["version"] == 1)
}

fn save(store: &Store, key: &str, value: &Value) {
    let mut v = value.clone();
    if let Some(o) = v.as_object_mut() {
        o.insert("version".into(), json!(1));
    }
    store.set_setting(key, &v.to_string());
}

/// A safe integer from `min` to `max`.
fn integer_in(v: &Value, min: i64, max: i64) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n >= min as f64 && n <= max as f64).then_some(n as i64)
}

// ---- provider variables ---------------------------------------------------------------------

/// PROVIDER_ENVIRONMENT_NAME_PATTERN: /^[A-Za-z_][A-Za-z0-9_]*$/.
fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn reserved(provider: &str) -> Vec<&'static str> {
    let mut names = COMMON_RESERVED.to_vec();
    names.extend_from_slice(match provider {
        "claude" => &["CLAUDE_CONFIG_DIR"][..],
        "codex" => &["CODEX_HOME"][..],
        _ => &["GEMINI_HOME", "WSL_DISTRO_NAME"][..],
    });
    names
}

/// providerEnvironmentSecret: where a sensitive value is kept, encrypted for this Windows user.
fn secret_key(provider: &str, name: &str) -> String {
    format!("openbot:provider-env:{provider}:{name}")
}

fn secret(store: &Store, provider: &str, name: &str) -> Option<String> {
    store
        .setting(&secret_key(provider, name))
        .and_then(|s| crate::secret::unprotect(&s))
}

/// decodeVariable over the saved list of one provider.
fn stored(store: &Store, provider: &str) -> Vec<Value> {
    saved(store, ENVIRONMENT)
        .and_then(|v| v["providers"][provider].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|v| {
            v["name"].as_str().is_some_and(valid_name)
                && match v["sensitive"].as_bool() {
                    Some(true) => true,
                    Some(false) => v["value"].is_string(),
                    None => false,
                }
        })
        .map(|v| {
            if v["sensitive"] == true {
                json!({ "name": v["name"], "sensitive": true })
            } else {
                json!({ "name": v["name"], "sensitive": false, "value": v["value"] })
            }
        })
        .collect()
}

fn environment(store: &Store, provider: &str) -> Value {
    let variables: Vec<Value> = stored(store, provider)
        .iter()
        .map(|v| {
            let name = v["name"].as_str().unwrap_or("");
            if v["sensitive"] == true {
                json!({ "name": name, "value": "", "sensitive": true, "stored": secret(store, provider, name).is_some() })
            } else {
                json!({ "name": name, "value": v["value"], "sensitive": false, "stored": false })
            }
        })
        .collect();
    json!({ "provider": provider, "variables": variables })
}

/// resolve: the variables a provider's process starts with.
pub fn resolve(store: &Store, provider: &str) -> Vec<(String, String)> {
    stored(store, provider)
        .iter()
        .filter_map(|v| {
            let name = v["name"].as_str()?.to_string();
            let value = if v["sensitive"] == true {
                secret(store, provider, &name)?
            } else {
                v["value"].as_str().unwrap_or("").to_string()
            };
            Some((name, value))
        })
        .collect()
}

/// codexVariableOverrides: OPENAI_BASE_URL sends Codex to that address.
pub fn codex_overrides(variables: &[(String, String)]) -> Vec<String> {
    let Some((_, address)) = variables.iter().find(|(n, _)| n == CODEX_ADDRESS) else {
        return vec![];
    };
    let base = address.trim().trim_end_matches('/');
    let host = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"));
    if !host.is_some_and(|h| {
        h.chars()
            .next()
            .is_some_and(|c| c != '/' && !c.is_whitespace())
    }) || base.chars().any(char::is_whitespace)
    {
        return vec![];
    }
    let p = CODEX_PROVIDER;
    let mut out = vec![
        format!("model_provider={p}"),
        format!("model_providers.{p}.name=OpenBot"),
        format!("model_providers.{p}.base_url={base}"),
        format!("model_providers.{p}.wire_api=responses"),
    ];
    if variables.iter().any(|(n, _)| n == "OPENAI_API_KEY") {
        out.push(format!("model_providers.{p}.env_key=OPENAI_API_KEY"));
    }
    out
}

fn parse_provider(v: &Value) -> Result<&str, String> {
    v.as_str()
        .filter(|p| ENV_PROVIDERS.contains(p))
        .ok_or_else(|| "A provider with variables is required.".to_string())
}

/// parseProviderEnvironmentUpdate, then checked and set.
fn set_environment(store: &Store, p: &Value) -> Result<Value, String> {
    const INVALID: &str = "Invalid provider variables.";
    let list = p["variables"]
        .as_array()
        .filter(|l| p.is_object() && l.len() <= ENV_VARIABLES)
        .ok_or(INVALID)?;
    let provider = parse_provider(&p["provider"])?;
    let mut input = Vec::new();
    for item in list {
        let name = item["name"]
            .as_str()
            .filter(|n| crate::js::len(n) <= ENV_NAME);
        let sensitive = item["sensitive"].as_bool();
        let value = match &item["value"] {
            Value::Null if item.get("value").is_some() => None,
            Value::String(s) if crate::js::len(s) <= ENV_VALUE => Some(s.clone()),
            _ => return Err(INVALID.into()),
        };
        let (Some(name), Some(sensitive)) = (name, sensitive) else {
            return Err(INVALID.into());
        };
        input.push((name.to_string(), sensitive, value));
    }
    // checked
    let previous = stored(store, provider);
    let names: Vec<String> = input
        .iter()
        .map(|(n, _, _)| crate::js::trim(n).to_string())
        .collect();
    let reserved = reserved(provider);
    let mut next = Vec::new();
    for ((_, sensitive, value), name) in input.iter().zip(&names) {
        if !valid_name(name) || crate::js::len(name) > ENV_NAME {
            return Err(format!(
                "{name} is not a valid variable name. Use letters, digits and _, and do not start with a digit."
            ));
        }
        if reserved.contains(&name.as_str()) {
            return Err(format!(
                "OpenRust sets {name} for this provider. Remove this variable."
            ));
        }
        if names.iter().filter(|other| *other == name).count() > 1 {
            return Err(format!("{name} is in the list more than one time."));
        }
        if value
            .as_ref()
            .is_some_and(|v| crate::js::len(v) > ENV_VALUE)
        {
            return Err(format!("The value of {name} is too long."));
        }
        if value.is_none() {
            let kept = *sensitive
                && previous
                    .iter()
                    .any(|v| v["name"] == name.as_str() && v["sensitive"] == true)
                && secret(store, provider, name).is_some();
            if !kept {
                return Err(format!("Enter a value for {name}."));
            }
        }
        next.push((name.clone(), *sensitive, value.clone()));
    }
    for (name, sensitive, value) in &next {
        if let (true, Some(value)) = (sensitive, value) {
            let sealed =
                crate::secret::protect(value).ok_or("The sensitive values could not be saved.")?;
            store.set_setting(&secret_key(provider, name), &sealed);
        }
    }
    let list: Vec<Value> = next
        .iter()
        .map(|(name, sensitive, value)| {
            if *sensitive {
                json!({ "name": name, "sensitive": true })
            } else {
                json!({ "name": name, "sensitive": false, "value": value.clone().unwrap_or_default() })
            }
        })
        .collect();
    let mut providers = saved(store, ENVIRONMENT)
        .and_then(|v| v["providers"].as_object().cloned())
        .unwrap_or_default();
    providers.insert(provider.to_string(), Value::Array(list));
    save(store, ENVIRONMENT, &json!({ "providers": providers }));
    for old in &previous {
        let name = old["name"].as_str().unwrap_or("");
        let kept = next.iter().any(|(n, s, _)| *s && n == name);
        if old["sensitive"] == true && !kept {
            store.delete_setting(&secret_key(provider, name));
        }
    }
    Ok(environment(store, provider))
}

// ---- media approval credits -----------------------------------------------------------------

/// isCreditMediaModelId: /^[a-z0-9][a-z0-9.-]{0,79}$/.
fn is_model_id(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        let mut chars = s.chars();
        s.len() <= 80
            && chars
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
    })
}

fn is_default_model(v: &Value) -> bool {
    v.is_null() || is_model_id(v)
}

/// parseMediaApprovalCreditsSetting: a missing flag is on, a missing model is none.
fn parse_credits_setting(v: &Value) -> Option<Value> {
    let credits = integer_in(&v["credits"], 0, MEDIA_CREDITS_MAX)?;
    let flag = |key: &str| match v.get(key) {
        None | Some(Value::Null) if v.get(key).is_none() => Some(true),
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    };
    let model = |key: &str| match v.get(key) {
        None => Some(Value::Null),
        Some(m) if is_default_model(m) => Some(m.clone()),
        _ => None,
    };
    Some(json!({
        "agents": flag("agents")?,
        "askWhenBlocked": flag("askWhenBlocked")?,
        "credits": credits,
        "imageModel": model("imageModel")?,
        "videoModel": model("videoModel")?,
    }))
}

fn media_credits(store: &Store) -> Value {
    saved(store, MEDIA_CREDITS)
        .and_then(|v| parse_credits_setting(&v))
        .unwrap_or_else(|| {
            json!({ "agents": true, "askWhenBlocked": true, "credits": 50, "imageModel": null, "videoModel": null })
        })
}

/// parseMediaApprovalCreditsUpdate, merged over the saved setting.
fn set_media_credits(store: &Store, p: &Value) -> Result<Value, String> {
    const INVALID: &str = "Invalid media approval credits.";
    let o = p.as_object().ok_or(INVALID)?;
    let _guard = MEDIA_CREDITS_WRITES
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut next = media_credits(store);
    for (key, valid) in [
        ("agents", Value::is_boolean as fn(&Value) -> bool),
        ("askWhenBlocked", Value::is_boolean),
        ("credits", |v: &Value| {
            integer_in(v, 0, MEDIA_CREDITS_MAX).is_some()
        }),
        ("imageModel", is_default_model),
        ("videoModel", is_default_model),
    ] {
        if let Some(v) = o.get(key) {
            if !valid(v) {
                return Err(INVALID.into());
            }
            next[key] = v.clone();
        }
    }
    save(store, MEDIA_CREDITS, &next);
    Ok(next)
}

// ---- machine alerts -------------------------------------------------------------------------

/// decodeMachineAlertSettings.
fn parse_alerts(v: &Value) -> Option<Value> {
    let level = |key: &str| integer_in(&v[key], ALERT_LEVEL_MIN, ALERT_LEVEL_MAX);
    let member = match &v["responsibleMemberId"] {
        Value::Null if v.get("responsibleMemberId").is_some() => Value::Null,
        Value::String(s) if !s.is_empty() && crate::js::len(s) <= 128 => json!(s),
        _ => return None,
    };
    Some(json!({
        "diskPercent": level("diskPercent")?,
        "memoryPercent": level("memoryPercent")?,
        "cpuPercent": level("cpuPercent")?,
        "responsibleMemberId": member,
    }))
}

fn alerts(store: &Store) -> Value {
    saved(store, MACHINE_ALERTS)
        .and_then(|v| parse_alerts(&v))
        .unwrap_or_else(|| {
            json!({ "diskPercent": 90, "memoryPercent": 90, "cpuPercent": 95, "responsibleMemberId": null })
        })
}

/// setMachineAlerts: without a team there is no member who could get the alerts.
fn set_alerts(store: &Store, p: &Value) -> Result<Value, String> {
    let settings = parse_alerts(p).ok_or("Invalid machine alert settings.")?;
    if !settings["responsibleMemberId"].is_null() {
        return Err(ALERT_MEMBER_INVALID.into());
    }
    save(store, MACHINE_ALERTS, &settings);
    Ok(settings)
}

pub fn handle(store: &Store, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "host-admin:get-provider-environment" => {
            parse_provider(p).map(|provider| environment(store, provider))
        }
        "host-admin:set-provider-environment" => set_environment(store, p),
        "host-admin:get-media-approval-credits" => Ok(media_credits(store)),
        "host-admin:set-media-approval-credits" => set_media_credits(store, p),
        // CreditAsks for the machine's own person (setMuted(null, …) / mutedFor(null)): muting the
        // credits ask turns off askWhenBlocked.
        "agent:read-credits-ask-muted" => {
            Ok(json!({ "muted": media_credits(store)["askWhenBlocked"] != true }))
        }
        "agent:set-credits-ask-muted" => match p["muted"].as_bool() {
            Some(muted) => {
                set_media_credits(store, &json!({ "askWhenBlocked": !muted })).map(|_| Value::Null)
            }
            None => Err("Invalid credits ask setting.".into()),
        },
        "host-admin:get-machine-alerts" => Ok(alerts(store)),
        "host-admin:set-machine-alerts" => set_alerts(store, p),
        // localAccessServerId: OpenRust has no team server.
        "host-admin:get-agent-access" | "host-admin:set-agent-access" => {
            Err(ACCESS_UNSUPPORTED.into())
        }
        // localServerId: without a team there is no audit log.
        "host-admin:get-audit-log" => Ok(json!({ "entries": [] })),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_variables() {
        let s = Store::memory();
        let set = |v: Value| set_environment(&s, &v);
        assert_eq!(
            set(
                json!({ "provider": "claude", "variables": [{ "name": "PATH", "value": "x", "sensitive": false }] })
            ),
            Err("OpenRust sets PATH for this provider. Remove this variable.".into())
        );
        assert_eq!(
            set(json!({ "provider": "claude", "variables": [{ "name": "1A", "value": "x", "sensitive": false }] })),
            Err("1A is not a valid variable name. Use letters, digits and _, and do not start with a digit.".into())
        );
        assert_eq!(
            set(json!({ "provider": "codex", "variables": [
                { "name": "A", "value": "1", "sensitive": false },
                { "name": " A ", "value": "2", "sensitive": false }] })),
            Err("A is in the list more than one time.".into())
        );
        assert_eq!(
            set(
                json!({ "provider": "codex", "variables": [{ "name": "KEY", "value": null, "sensitive": true }] })
            ),
            Err("Enter a value for KEY.".into())
        );
        assert_eq!(
            set(json!({ "provider": "gemini", "variables": [] })),
            Err("A provider with variables is required.".into())
        );
        let saved = set(json!({ "provider": "codex", "variables": [
            { "name": "OPENAI_BASE_URL", "value": "https://example.test/v1/", "sensitive": false },
            { "name": "OPENAI_API_KEY", "value": "sk-test", "sensitive": true }] }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(saved["variables"][1]["value"], "");
        assert_eq!(saved["variables"][1]["stored"], true);
        // Keeping a stored sensitive value without sending it again.
        set(json!({ "provider": "codex", "variables": [
            { "name": "OPENAI_BASE_URL", "value": "https://example.test/v1/", "sensitive": false },
            { "name": "OPENAI_API_KEY", "value": null, "sensitive": true }] }))
        .unwrap_or_else(|e| panic!("{e}"));
        let env = resolve(&s, "codex");
        assert_eq!(env[1], ("OPENAI_API_KEY".into(), "sk-test".into()));
        assert_eq!(
            codex_overrides(&env)[2],
            "model_providers.openbot_environment.base_url=https://example.test/v1"
        );
        assert_eq!(codex_overrides(&env).len(), 5);
        set(json!({ "provider": "codex", "variables": [] })).unwrap_or_else(|e| panic!("{e}"));
        assert!(s.setting(&secret_key("codex", "OPENAI_API_KEY")).is_none());
        assert!(codex_overrides(&[("OPENAI_BASE_URL".into(), "ftp://x".into())]).is_empty());
    }

    #[test]
    fn credits_and_alerts() {
        let s = Store::memory();
        assert_eq!(media_credits(&s)["credits"], 50);
        assert_eq!(
            set_media_credits(&s, &json!({ "credits": 100_001 })),
            Err("Invalid media approval credits.".into())
        );
        assert_eq!(
            set_media_credits(&s, &json!({ "imageModel": "Bad Model" })),
            Err("Invalid media approval credits.".into())
        );
        let next = set_media_credits(&s, &json!({ "credits": 10, "imageModel": "flux-1.1" }))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(next["credits"], 10);
        assert_eq!(media_credits(&s)["imageModel"], "flux-1.1");
        assert_eq!(media_credits(&s)["agents"], true);

        assert_eq!(alerts(&s)["cpuPercent"], 95);
        let ok = json!({ "diskPercent": 80, "memoryPercent": 85, "cpuPercent": 99, "responsibleMemberId": null });
        assert_eq!(set_alerts(&s, &ok), Ok(ok.clone()));
        assert_eq!(alerts(&s), ok);
        let mut low = ok.clone();
        low["diskPercent"] = json!(49);
        assert_eq!(
            set_alerts(&s, &low),
            Err("Invalid machine alert settings.".into())
        );
        let mut member = ok;
        member["responsibleMemberId"] = json!("m1");
        assert_eq!(set_alerts(&s, &member), Err(ALERT_MEMBER_INVALID.into()));
    }

    #[test]
    fn credit_ask_muting_updates_the_local_media_preference() {
        let s = Store::memory();
        let read = || handle(&s, "agent:read-credits-ask-muted", &Value::Null);
        let set = |muted| {
            handle(
                &s,
                "agent:set-credits-ask-muted",
                &json!({ "muted": muted }),
            )
        };

        assert_eq!(read(), Some(Ok(json!({ "muted": false }))));
        assert_eq!(set(json!(true)), Some(Ok(Value::Null)));
        assert_eq!(media_credits(&s)["askWhenBlocked"], false);
        assert_eq!(read(), Some(Ok(json!({ "muted": true }))));
        assert_eq!(
            set(json!("false")),
            Some(Err("Invalid credits ask setting.".into()))
        );
        assert_eq!(read(), Some(Ok(json!({ "muted": true }))));

        set_media_credits(&s, &json!({ "askWhenBlocked": true, "credits": 30 })).unwrap();
        assert_eq!(read(), Some(Ok(json!({ "muted": false }))));
        assert_eq!(media_credits(&s)["credits"], 30);
    }
}
