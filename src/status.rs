//! `agent:get-status` and `agent:list-models` from real detection of the
//! agent CLIs installed on this machine (no sample data).

use crate::detect::{Detected, Shared};
use crate::store::Store;
use serde_json::{Value, json};

/// OpenBot provider ids OpenRust can run, in OpenBot's order.
pub(crate) const RUNNABLE: &[&str] = &[
    "codex",
    "claude",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "hermes",
    "acp",
    "kimi",
    "devin",
    "copilot",
    "mistral",
];

/// Model catalog OpenBot ships for the main CLIs (packages/contracts and its
/// model list). Every installed provider also gets "default", which lets the
/// CLI pick its own configured model.
const MODELS: &[(&str, &str, &str, &str, &[&str])] = &[
    (
        "codex",
        "gpt-6-luna",
        "GPT-6 Luna",
        "medium",
        &["low", "medium", "high"],
    ),
    (
        "codex",
        "gpt-5.6-luna",
        "GPT-5.6 Luna",
        "medium",
        &["low", "medium", "high"],
    ),
    (
        "codex",
        "gpt-5.6-terra",
        "GPT-5.6 Terra",
        "medium",
        &["medium", "high"],
    ),
    (
        "codex",
        "gpt-5.6-sol",
        "GPT-5.6 Sol",
        "high",
        &["medium", "high", "xhigh"],
    ),
    (
        "claude",
        "claude-opus-5-5",
        "Claude Opus 5.5",
        "high",
        &["low", "medium", "high"],
    ),
    (
        "claude",
        "claude-sonnet-5-5",
        "Claude Sonnet 5.5",
        "high",
        &["low", "medium", "high"],
    ),
    (
        "claude",
        "claude-haiku-5-5",
        "Claude Haiku 5.5",
        "medium",
        &["medium"],
    ),
    (
        "claude",
        "claude-fable-5-2",
        "Claude Fable 5.2",
        "high",
        &["low", "medium", "high"],
    ),
    (
        "antigravity",
        "gemini-3.1-pro",
        "Gemini 3.1 Pro",
        "high",
        &["low", "high"],
    ),
];

/// "2.1.322 (Claude Code)" -> "2.1.322" (the interface adds the name itself).
fn version_number(d: &Detected) -> Option<String> {
    let v = d.version.as_deref()?;
    let token = v
        .split_whitespace()
        .find(|t| t.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or(v);
    Some(token.trim_start_matches('v').to_string())
}

fn find<'a>(list: &'a [Detected], id: &str) -> Option<&'a Detected> {
    list.iter().find(|d| d.id == id)
}

pub fn status(store: &Store, shared: &Shared) -> Value {
    let (scanned, list) = shared.effective_snapshot();
    let off = crate::provider_use::off_providers(store);
    let providers: Vec<Value> = RUNNABLE
        .iter()
        .map(|id| {
            if off.contains(*id) {
                return json!({ "id": id, "state": "not-started", "version": null, "message": null, "off": true });
            }
            let d = find(&list, id);
            let def = crate::providers::def(id);
            let (state, message) = match d {
                Some(d) if d.available => ("available", Value::Null),
                Some(d) if d.error.is_some() => ("not-installed", json!(d.error)),
                None if !scanned => ("checking", Value::Null),
                _ => (
                    "not-installed",
                    json!(format!("Instale com: {}", def.install_hint)),
                ),
            };
            let mut status = json!({
                "id": id,
                "displayName": def.label,
                "state": state,
                "version": d.and_then(version_number),
                "message": message,
                "email": Value::Null,
                "cliSource": if d.is_some_and(|d| d.managed) { "managed" } else { "system" },
            });
            if let Some(version) = d.and_then(|d| d.other_cli_version.clone()) {
                status["otherCliVersion"] = json!(version);
            }
            status
        })
        .collect();
    let any = list
        .iter()
        .any(|d| d.available && RUNNABLE.contains(&d.id) && d.id != "acp" && !off.contains(d.id));
    let installed_off = list.iter().any(|d| d.available && off.contains(d.id));
    let cli = ["claude", "codex"]
        .into_iter()
        .filter(|id| !off.contains(*id))
        .find_map(|id| find(&list, id))
        .and_then(version_number);
    json!({
        "phase": if !scanned { "starting" } else if any { "ready" } else { "blocked" },
        "cliVersion": cli,
        "auth": { "kind": "unknown" },
        "providers": providers,
        "capabilities": { "chat": if any || !scanned { "ready" } else if installed_off { "unavailable" } else { "setup-required" }, "browser": "unavailable", "computerUse": "unavailable" },
        "message": if scanned && !any && !installed_off { json!("Nenhum agente de IA instalado (Claude Code, Codex, Gemini CLI…).") } else { Value::Null },
        "fullAccess": true,
    })
}

pub fn models(store: &Store, shared: &Shared) -> Value {
    let (_, list) = shared.effective_snapshot();
    let off = crate::provider_use::off_providers(store);
    let mut out = Vec::new();
    for id in RUNNABLE {
        if off.contains(*id) || !find(&list, id).is_some_and(|d| d.available) {
            continue;
        }
        out.push(json!({
            "provider": id,
            "id": "default",
            "name": "Padrão do CLI",
            "description": format!("Usa o modelo configurado no {}.", crate::providers::label(id)),
            "defaultReasoningEffort": "medium",
            "supportedReasoningEfforts": ["medium"],
            "reasoningEffortConfigurable": false,
        }));
        for (p, mid, name, effort, efforts) in MODELS {
            if p == id {
                out.push(json!({
                    "provider": p, "id": mid, "name": name, "description": "",
                    "defaultReasoningEffort": effort, "supportedReasoningEfforts": efforts,
                }));
            }
        }
    }
    Value::Array(out)
}

pub fn models_with_custom(shared: &Shared, store: &crate::store::Store) -> Value {
    let mut result = models(store, shared);
    if let Some(models) = result.as_array_mut() {
        models.extend(enabled_custom_models(store));
        models.extend(crate::custom_agents::model_choices(store));
    }
    result
}

pub(crate) fn enabled_custom_models(store: &Store) -> Vec<Value> {
    let off = crate::provider_use::off_providers(store);
    crate::custom_providers::model_choices(store)
        .into_iter()
        .filter(|model| {
            model["provider"]
                .as_str()
                .is_some_and(|id| !off.contains(id))
        })
        .collect()
}
