//! App-level OpenBot channels answered by the Rust shell (app info, updates,
//! links, timing). Agent channels live in `ob.rs`.

use crate::ipc::Backend;
use serde_json::{Value, json};

pub fn handle(
    b: &Backend,
    channel: &str,
    p: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    if crate::central_account::Account::handles(channel) {
        if let Some(account) = &b.central_account {
            if server.is_some() {
                return Some(Err("Account sign-in is only available locally.".into()));
            }
            let result = account.handle(&b.store, channel, p, |state| {
                if matches!(state["status"].as_str(), Some("signed_in" | "signed_out")) {
                    let status = crate::host_identity::status(&b.store);
                    b.ob.emit_channel(
                        "servers:event",
                        crate::sidebar::servers_with_status(&b.ob, &status),
                    );
                    b.ob.emit_channel("host:event", status);
                }
                b.ob.emit_channel("auth:event", state);
            });
            if channel == crate::central_account::UNSNOOZE && result.is_ok() {
                b.ob.emit_channel(crate::central_account::SNOOZE_CLEARED, Value::Null);
            }
            return Some(result);
        }
        if crate::central_account::requires_online_account(channel) {
            return Some(Err("Online account sign-in is disabled in OpenRust.".into()));
        }
    }
    if let Some(result) = crate::local_profile::handle(&b.store, channel, p, |channel, state| {
        b.ob.emit_channel(channel, state)
    }) {
        return Some(result);
    }
    let local = |id: &Value| id.as_str() == Some(crate::ob::LOCAL_SERVER);
    let runtime_scope_allowed = match channel {
        "provider-admin:get-runtimes"
        | "provider-admin:check-runtime-updates"
        | "provider-admin:download-runtime"
        | "provider-admin:cancel-runtime" => server.is_some_and(local),
        "app:update-provider-cli" => server.is_none_or(local),
        _ if channel.starts_with("provider-runtimes:") => server.is_none_or(local),
        _ => true,
    };
    if !runtime_scope_allowed {
        return Some(Err(
            "Provider runtime inspection is only available locally.".into(),
        ));
    }
    if let Some(result) = crate::voice_server::handle(b, channel, p) {
        return Some(result);
    }
    Some(match channel {
        "app:get-info" => Ok(app_info()),
        "voice:get-settings" => crate::voice_preferences::dictation(&b.store),
        "voice:set-settings" => crate::voice_preferences::set_dictation(p),
        "voice:get-speech-settings" => crate::voice_preferences::speech(),
        // coverage-partial: voice:set-speech-settings — grava a preferência local; falta atualizar o estado dos modelos de fala.
        "voice:set-speech-settings" => crate::voice_preferences::set_speech(p),
        // coverage-partial: update:get-status — estado da consulta de versões, sem fluxo de instalação.
        // coverage-partial: update:check — consulta a versão estável publicada no GitHub, sem instalador integrado.
        // coverage-partial: update:event — emite mudanças da consulta, sem eventos de instalação.
        "update:get-status" => Ok(b.updates.status()),
        "update:check" => Ok(b
            .updates
            .check(|status| b.ob.emit_channel("update:event", status))),
        // coverage-partial: update:download — devolve o estado atual enquanto falta uma fonte confiável para baixar a atualização.
        "update:download" => Ok(b.updates.download()),
        // coverage-partial: update:install — informa que não há atualização preparada enquanto falta uma fonte confiável.
        "update:install" => Err(crate::updates::NO_UPDATE_READY.into()),
        // coverage-partial: update:restart-when-idle — reabre o OpenRust em repouso, sem instalar versões publicadas.
        "update:restart-when-idle" => b
            .updates
            .schedule_relaunch(p, |status| b.ob.emit_channel("update:event", status)),
        "update:cancel-idle-restart" => b
            .updates
            .cancel_relaunch(|status| b.ob.emit_channel("update:event", status)),
        // coverage-partial: update:restart-now — adianta apenas a reabertura do app já agendada.
        "update:restart-now" => crate::idle_restart::attempt(b, true),
        // coverage-partial: update:cancel-scheduled-restart — preserva o estado quando não há instalação agendada.
        "update:cancel-scheduled-restart" => Ok(b.updates.status()),
        "app:open-url" => crate::external_links::open(b, p.as_str().unwrap_or("")),
        "app:open-external" => {
            crate::external_links::open(b, p["url"].as_str().or(p.as_str()).unwrap_or(""))
        }
        "app:report-renderer-timing" => {
            if p["workspaceReady"] == true {
                b.renderer_ready();
            }
            Ok(Value::Null)
        }
        "app:list-external-link-browsers" => Ok(browsers()),
        "app:choose-external-link-app" => Ok(crate::external_links::choose(b)),
        // coverage-partial: app:set-provider-on — preferência local para provedores nativos, sem inicialização de clientes gerenciados.
        "app:set-provider-on" => crate::provider_use::set_local(b, p, server),
        // coverage-partial: provider-runtimes:get-status — catálogo e estado da instalação isolada do Codex.
        // coverage-partial: provider-admin:get-runtimes — consulta de runtimes apenas no servidor local.
        "provider-runtimes:get-status" | "provider-admin:get-runtimes" => {
            b.provider_runtimes.status()
        }
        // coverage-partial: provider-runtimes:measure-download — mede cópias com recibo verificável e o cache fixado do Codex.
        "provider-runtimes:measure-download" => crate::provider_runtimes::measure(b, p),
        // coverage-partial: provider-runtimes:check-for-updates — confere apenas os metadados do Codex.
        // coverage-partial: provider-runtimes:event — publica mudanças do catálogo e da instalação do Codex.
        // coverage-partial: provider-admin:check-runtime-updates — no servidor local, confere apenas os metadados do Codex.
        "provider-runtimes:check-for-updates" | "provider-admin:check-runtime-updates" => b
            .provider_runtimes
            .check(|snapshot| b.ob.emit_channel("provider-runtimes:event", snapshot)),
        // coverage-partial: provider-runtimes:download — instala o Codex verificado em um diretório isolado no Windows x64.
        // coverage-partial: provider-admin:download-runtime — prepara a instalação isolada do Codex no servidor local Windows x64.
        "provider-runtimes:download" | "provider-admin:download-runtime" => {
            crate::provider_runtimes::download(b, p)
        }
        // coverage-partial: app:update-provider-cli — aguarda a instalação isolada do Codex fixado no Windows x64 e devolve AgentStatus.
        "app:update-provider-cli" => crate::provider_runtimes::update_provider_cli(b, p),
        // coverage-partial: provider-runtimes:cancel — cancela a transferência ou a preparação da instalação do Codex no Windows x64.
        // coverage-partial: provider-admin:cancel-runtime — cancela a operação local do Codex no Windows x64.
        "provider-runtimes:cancel" | "provider-admin:cancel-runtime" => {
            b.provider_runtimes.cancel(p)
        }
        // coverage-partial: provider-runtimes:remove-download — remove cópias expiradas com recibo verificável e o cache fixado do Codex.
        "provider-runtimes:remove-download" => crate::provider_runtimes::remove(b, p),
        "agent:get-status" => Ok(crate::provider_admin::status(&b.store, &b.detected)),
        "agent:list-models" => Ok(Value::Array(crate::model_visibility::picker(
            &b.store,
            all_models(b),
            crate::store::now_ms() as f64,
        ))),
        "host-admin:get-model-visibility" | "host-admin:set-model-visibility" => {
            let result = crate::model_visibility::handle(&b.store, &all_models(b), channel, p)?;
            if channel.starts_with("host-admin:set") && result.is_ok() {
                // notifyProviderSettingsChanged: the pickers read the models again.
                b.ob.event(json!({
                    "type": "status",
                    "status": crate::provider_admin::status(&b.store, &b.detected),
                }));
            }
            result
        }

        // OpenBot's other cloud services (credits, hosted and team servers,
        // remote desktop) are not part of OpenRust: answer with the real
        // "off" state instead of sample data.
        "auth:list-owner-transfers" => Ok(json!([])),
        "auth:list-extension-sign-in-requests" => {
            Ok(json!({ "requests": [], "snoozedUntil": Value::Null }))
        }
        "credits:get-state" => Ok(json!({
            "available": false, "currency": "eur", "currencies": [], "balance": 0, "servers": [],
        })),
        "credits:get-activity" => Ok(json!({ "entries": [] })),
        "credits:get-catalog" => Ok(json!({ "models": [] })),
        "hosted-servers:list" => {
            Ok(json!({ "available": false, "servers": [], "maxServers": Value::Null }))
        }
        "remote-desktop:list" | "agent:list-installed-skills" => Ok(json!([])),
        "servers:take-pending-invite" => Ok(Value::Null),
        "app:provider-usage-resets" => Ok(crate::usage::usage_resets(
            &b.store,
            &b.detected,
            p.as_str().unwrap_or(""),
        )),
        "app:reset-provider-usage" => crate::usage::reset_usage(&b.ob, p),
        // Slack and WhatsApp still have no local connections.
        // coverage-partial: messaging:get-slack-overview — estado vazio, sem integração local.
        // coverage-partial: messaging:get-whatsapp-overview — estado vazio, sem integração local.
        "messaging:get-slack-overview" => Ok(json!({ "connections": [] })),
        "messaging:get-whatsapp-overview" => Ok(json!({ "connections": [], "accounts": [] })),
        // OpenBot's NEAR wallet goes through OpenBot's own relay with an OpenBot account
        // (near-intents-gateway.ts); OpenRust never contacts it, so the wallet is signed out.
        "near-wallet:status" => Ok(json!({
            "state": "signed-out", "account": null, "balances": [], "depositAssets": [], "allAgents": true,
            "agentIds": [], "rules": [], "payments": [], "signing": null, "ownerBackup": null, "error": null,
        })),
        "agent:get-usage" => {
            crate::usage::get_usage(&b.ob, &b.detected, p.as_str().filter(|s| !s.is_empty()))
        }
        // coverage-partial: agent:get-analytics — atividade do chat principal local; sem registros históricos de tokens, custos ou modelos.
        "agent:get-analytics" => {
            crate::agent_analytics::get(&b.store, p, server, crate::agent_analytics::Kind::Agent)
        }
        // coverage-partial: host:get-analytics — atividade dos chats principais locais; faltam tokens, custos, modelos, fluxos, habilidades e servidores remotos.
        "host:get-analytics" => {
            crate::agent_analytics::get(&b.store, p, server, crate::agent_analytics::Kind::Host)
        }
        _ => return None,
    })
}

/// Installed browsers and the default one, from the Windows registry
/// (StartMenuInternet + the https UserChoice).
fn browsers() -> Value {
    #[cfg(windows)]
    {
        let default_prog = reg(
            r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
            Some("ProgId"),
        );
        let mut list = Vec::new();
        let mut default = Value::Null;
        for root in [
            r"HKCU\SOFTWARE\Clients\StartMenuInternet",
            r"HKLM\SOFTWARE\Clients\StartMenuInternet",
        ] {
            for key in reg_subkeys(root) {
                let Some(name) = reg(&key, None) else {
                    continue;
                };
                let Some(cmd) = reg(&format!(r"{key}\shell\open\command"), None) else {
                    continue;
                };
                let path = cmd
                    .trim()
                    .trim_start_matches('"')
                    .split('"')
                    .next()
                    .unwrap_or("")
                    .to_string();
                if path.is_empty() || list.iter().any(|b: &Value| b["path"] == path.as_str()) {
                    continue;
                }
                let entry = json!({ "name": name, "path": path });
                let prog = reg(
                    &format!(r"{key}\Capabilities\URLAssociations"),
                    Some("https"),
                );
                if prog.is_some() && prog == default_prog {
                    default = entry.clone();
                }
                list.push(entry);
            }
        }
        list.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        json!({ "defaultBrowser": default, "browsers": list })
    }
    #[cfg(not(windows))]
    json!({ "defaultBrowser": Value::Null, "browsers": [] })
}

#[cfg(windows)]
fn reg_output(args: &[&str]) -> String {
    let mut c = std::process::Command::new("reg");
    c.args(args);
    crate::proc::no_window(&mut c);
    c.output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// One registry value (`None` = the key's default value).
#[cfg(windows)]
fn reg(key: &str, value: Option<&str>) -> Option<String> {
    let out = match value {
        Some(v) => reg_output(&["query", key, "/v", v]),
        None => reg_output(&["query", key, "/ve"]),
    };
    out.lines()
        .find_map(|l| {
            l.split_once("REG_SZ")
                .or_else(|| l.split_once("REG_EXPAND_SZ"))
        })
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

#[cfg(windows)]
fn reg_subkeys(key: &str) -> Vec<String> {
    // `reg` prints full root names (HKEY_LOCAL_MACHINE\...): compare the path after the root.
    let rest = key
        .split_once('\\')
        .map(|(_, r)| r.to_ascii_uppercase())
        .unwrap_or_default();
    reg_output(&["query", key])
        .lines()
        .map(str::trim)
        .filter(|l| {
            let path = l
                .split_once('\\')
                .map(|(_, r)| r.to_ascii_uppercase())
                .unwrap_or_default();
            path.starts_with(&rest) && path.len() > rest.len()
        })
        .map(str::to_string)
        .collect()
}

pub(crate) fn app_info() -> Value {
    json!({
        "name": "OpenRust",
        "version": env!("CARGO_PKG_VERSION"),
        "platform": platform(),
        "variant": "production",
        "dynamicIslandUnavailable": !cfg!(windows),
    })
}

fn platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

/// Every model the installed providers offer, before the picker hides any.
fn all_models(b: &crate::ipc::Backend) -> Vec<Value> {
    match crate::status::models_with_custom(&b.detected, &b.store) {
        Value::Array(models) => models,
        _ => vec![],
    }
}
