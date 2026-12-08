//! App-level OpenBot channels answered by the Rust shell (app info, updates,
//! links, timing). Agent channels live in `ob.rs`.

use crate::ipc::Backend;
use serde_json::{Value, json};

pub fn handle(b: &Backend, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "app:get-info" => Ok(json!({
            "name": "OpenRust",
            "version": env!("CARGO_PKG_VERSION"),
            "platform": platform(),
            "variant": "production",
            "dynamicIslandUnavailable": true,
        })),
        // OpenRust has no auto-updater: report "idle" so no update banner shows.
        "update:get-status" | "update:check" => Ok(json!({
            "phase": "idle",
            "currentVersion": env!("CARGO_PKG_VERSION"),
            "availableVersion": Value::Null,
            "progress": Value::Null,
            "checkedAt": Value::Null,
            "message": Value::Null,
            "errorCode": Value::Null,
        })),
        "app:open-url" => open_url(p.as_str().unwrap_or("")),
        "app:open-external" => open_url(p["url"].as_str().or(p.as_str()).unwrap_or("")),
        "app:report-renderer-timing" => {
            if p["workspaceReady"] == true {
                b.renderer_ready();
            }
            Ok(Value::Null)
        }
        "app:list-external-link-browsers" => Ok(browsers()),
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

        // OpenBot's cloud services (accounts, credits, hosted and team servers,
        // remote desktop) are not part of OpenRust: answer with the real
        // "off" state instead of sample data.
        // OpenRust is local-only: the "account" is this computer's user, with no
        // cloud sign-in (OpenBot's interface needs one to open the workspace).
        "auth:get-state" | "auth:retry" | "auth:logout" => Ok(local_account()),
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
        "remote-desktop:list" | "custom-agents:list" | "agent:list-installed-skills" => {
            Ok(json!([]))
        }
        "servers:take-pending-invite" => Ok(Value::Null),
        "host:get-status" => Ok(json!({
            "phase": "unconfigured", "configured": false, "enabledOnLaunch": false,
            "serverId": Value::Null, "serverName": Value::Null, "logoUrl": Value::Null, "appearance": Value::Null,
            "apiUrl": Value::Null, "apiOnline": false, "remoteDesktopReady": false,
            "remoteDesktopScreenRecordingDenied": false, "remoteDesktopNeedsX11Session": false,
            "remoteDesktopUnattended": false, "remoteDesktopActiveSessions": 0, "remoteDesktopMaxSessions": 0,
            "message": Value::Null,
        })),
        "app:provider-usage-resets" => Ok(crate::usage::usage_resets(
            &b.store,
            &b.detected,
            p.as_str().unwrap_or(""),
        )),
        "app:reset-provider-usage" => crate::usage::reset_usage(&b.ob, p),
        // OpenRust has no extra provider accounts (OpenBot's ProviderAccounts).
        "provider-admin:account-usage" => Ok(json!({ "limits": [] })),
        // No Slack, Telegram or WhatsApp connection exists yet: OpenBot's
        // overview with no connections.
        // coverage-partial: messaging:get-slack-overview — estado vazio, sem integração local.
        // coverage-partial: messaging:get-telegram-overview — estado vazio, sem integração local.
        // coverage-partial: messaging:get-whatsapp-overview — estado vazio, sem integração local.
        "messaging:get-slack-overview" | "messaging:get-telegram-overview" => {
            Ok(json!({ "connections": [] }))
        }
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
        "storage:get-dashboard" => Ok(Value::Null),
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

fn local_account() -> Value {
    let name = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "Você".into());
    json!({
        "status": "signed_in",
        "user": { "id": "local", "email": "", "name": name, "avatarUrl": Value::Null, "analyticsEnabled": false },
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

pub(crate) fn open_url(url: &str) -> Result<Value, String> {
    if !(url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:")) {
        return Err("Endereço não permitido.".into());
    }
    #[cfg(windows)]
    let r = {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        crate::proc::no_window(&mut c);
        c.spawn()
    };
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    r.map(|_| Value::Null).map_err(|e| e.to_string())
}

/// Every model the installed providers offer, before the picker hides any.
fn all_models(b: &crate::ipc::Backend) -> Vec<Value> {
    match crate::status::models(&b.detected) {
        Value::Array(models) => models,
        _ => vec![],
    }
}
