//! Account usage for the usage rings: a port of OpenBot's `ProviderRuntime.usage`
//! (provider-runtime.ts), `UsageReadGate` (usage-read-gate.ts),
//! `normalizeAccountUsage` (account-usage.ts) and the Claude and Codex readers
//! (claude-client.ts `claudeRateLimits`, codex `account/rateLimits/read`).
//!
//! OpenRust keeps no provider process running between turns, so every read
//! starts the CLI just for the reading and stops it, like OpenBot's
//! "released" provider path. Nothing is sent anywhere but the provider's own CLI.

use crate::ob::Ob;
use crate::store::Store;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const READ_INTERVAL_MS: i64 = 4 * 60_000;
const RETRY_MS: i64 = 5 * 60_000;
const RETRY_MAX_MS: i64 = 60 * 60_000;
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const CLAUDE_WEEK_MINS: f64 = 10_080.0;

/// Providers whose usage OpenRust can read, in OpenBot's picker order.
const READERS: &[&str] = &["claude", "codex"];

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---- read gate ---------------------------------------------------------------

#[derive(Default)]
struct Gate {
    next_read_at: i64,
    read_at: i64,
    failures: u32,
}

impl Gate {
    fn due(&self, stale: bool) -> bool {
        now_ms() >= self.next_read_at || (self.failures == 0 && stale)
    }
    fn succeeded(&mut self, started_at: i64) {
        self.failures = 0;
        self.read_at = started_at;
        self.next_read_at = now_ms() + READ_INTERVAL_MS;
    }
    fn failed(&mut self) {
        self.failures += 1;
        let backoff = RETRY_MS.saturating_mul(1 << (self.failures - 1).min(20));
        self.next_read_at = now_ms() + backoff.min(RETRY_MAX_MS);
    }
}

/// Per-provider state (OpenBot's #usageGates, #lastUsage, #usageUnreported,
/// #usageReadFailed). The mutex is held for the whole read, like the gate's lock.
#[derive(Default)]
struct ProviderState {
    gate: Gate,
    last: Option<Value>,
    unreported: bool,
    read_failed: bool,
}

/// Scoped reads paced per provider and model (#pacedReleasedUsage).
struct Paced {
    gate: Gate,
    usage: Value,
}

#[derive(Default)]
struct State {
    providers: HashMap<&'static str, Arc<Mutex<ProviderState>>>,
    paced: HashMap<String, Arc<Mutex<Paced>>>,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(State::default()))
}

fn provider_state(id: &'static str) -> Arc<Mutex<ProviderState>> {
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.providers.entry(id).or_default().clone()
}

fn paced_state(provider: &str, model: &str) -> Arc<Mutex<Paced>> {
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.paced
        .entry(format!("{provider}\n{model}"))
        .or_insert_with(|| {
            Arc::new(Mutex::new(Paced {
                gate: Gate::default(),
                usage: json!({ "limits": [] }),
            }))
        })
        .clone()
}

pub fn credential_changed(provider: &str) {
    let prefix = format!("{provider}\n");
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.providers.remove(provider);
    s.paced.retain(|key, _| !key.starts_with(&prefix));
    if provider == "codex" {
        *reset_credits().lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

// ---- normalization -------------------------------------------------------------

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

fn window_json(w: &Value) -> Value {
    let Some(used) = finite(&w["usedPercent"]) else {
        return Value::Null;
    };
    json!({
        "usedPercent": used.clamp(0.0, 100.0),
        "windowDurationMins": finite(&w["windowDurationMins"]),
        "resetsAt": finite(&w["resetsAt"]),
    })
}

fn limit_json(id: &str, limit: &Value) -> Value {
    let mut out = json!({
        "id": limit["limitId"].as_str().unwrap_or(id),
        "primary": window_json(&limit["primary"]),
        "secondary": window_json(&limit["secondary"]),
    });
    if let Some(credits) = limit.get("credits") {
        // decodeRateLimitCredits: a malformed record counts as no credits.
        let available = credits["hasCredits"]
            .as_bool()
            .zip(credits["unlimited"].as_bool())
            .map(|(h, u)| h || u);
        out["creditsAvailable"] = json!(available.unwrap_or(false));
    }
    out
}

/// normalizeAccountUsage: `rate_limits` is `{ rateLimits, rateLimitsByLimitId }`.
fn normalize(rate_limits: &Value, model: Option<&str>) -> Value {
    let entries: Vec<(String, &Value)> = rate_limits["rateLimitsByLimitId"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, v)| v.is_object())
                .map(|(k, v)| (k.clone(), v))
                .collect()
        })
        .unwrap_or_default();
    let fallback = rate_limits["rateLimits"].is_object().then(|| {
        (
            rate_limits["rateLimits"]["limitId"]
                .as_str()
                .unwrap_or("codex")
                .to_string(),
            &rate_limits["rateLimits"],
        )
    });
    let selected: Vec<(String, &Value)> = match model {
        Some(model) => {
            let wanted = model.trim().to_lowercase();
            let specific: Vec<_> = entries
                .iter()
                .filter(|(_, l)| {
                    ["limitName", "normalModelSlug"].iter().any(|k| {
                        l[*k]
                            .as_str()
                            .is_some_and(|c| c.trim().to_lowercase() == wanted)
                    })
                })
                .cloned()
                .collect();
            if !specific.is_empty() {
                specific
            } else if let Some(f) = fallback {
                vec![f]
            } else {
                entries
                    .into_iter()
                    .filter(|(id, l)| id == "codex" || l["limitId"] == "codex")
                    .collect()
            }
        }
        None => match fallback {
            Some(f) => vec![f],
            None => entries,
        },
    };
    json!({ "limits": selected.iter().map(|(id, l)| limit_json(id, l)).collect::<Vec<_>>() })
}

fn has_windows(limit: &Value) -> bool {
    !limit["primary"].is_null() || !limit["secondary"].is_null()
}

fn windows(limit: &Value) -> [&Value; 3] {
    [&limit["primary"], &limit["secondary"], &limit["tertiary"]]
}

/// usageWindowHasReset
fn has_reset(limit: &Value) -> bool {
    let now = now_ms() as f64 / 1000.0;
    windows(limit)
        .iter()
        .any(|w| finite(&w["resetsAt"]).is_some_and(|r| r <= now))
}

/// usageWindowResetSince
fn reset_since(limit: &Value, since_ms: i64) -> bool {
    let now = now_ms() as f64 / 1000.0;
    let since = since_ms as f64 / 1000.0;
    windows(limit)
        .iter()
        .any(|w| finite(&w["resetsAt"]).is_some_and(|r| r > since && r <= now))
}

// ---- Claude --------------------------------------------------------------------

fn claude_window(v: &Value, mins: f64) -> Option<Value> {
    if !v.is_object() {
        return None;
    }
    let used = finite(&v["utilization"]).or_else(|| finite(&v["percent"]))?;
    let reset = [&v["resets_at"], &v["resetsAt"]]
        .into_iter()
        .find_map(|r| r.as_str().map(str::trim).filter(|s| !s.is_empty()));
    let resets_at = reset
        .and_then(|r| chrono::DateTime::parse_from_rfc3339(r).ok())
        .map(|d| d.timestamp_millis() as f64 / 1000.0);
    Some(json!({ "usedPercent": used, "windowDurationMins": mins, "resetsAt": resets_at }))
}

/// bindingWindow (protocol.ts)
fn binding<'a>(weekly: &'a Value, monthly: &'a Value) -> &'a Value {
    let used = |w: &Value| finite(&w["usedPercent"]).unwrap_or(0.0);
    let reset = |w: &Value| finite(&w["resetsAt"]).unwrap_or(f64::INFINITY);
    if used(weekly) >= 100.0 && used(monthly) >= 100.0 {
        return if reset(monthly) >= reset(weekly) {
            monthly
        } else {
            weekly
        };
    }
    if used(monthly) > used(weekly) {
        monthly
    } else {
        weekly
    }
}

/// claudeBlockingWindow
fn claude_blocking(candidates: Vec<Value>) -> Option<Value> {
    let now = now_ms() as f64 / 1000.0;
    let running: Vec<&Value> = candidates
        .iter()
        .filter(|w| finite(&w["resetsAt"]).is_some_and(|r| r > now))
        .collect();
    let pool: Vec<&Value> = if running.is_empty() {
        candidates.iter().collect()
    } else {
        running
    };
    let mut chosen: Option<&Value> = None;
    for w in pool {
        chosen = Some(match chosen {
            Some(c) => binding(c, w),
            None => w,
        });
    }
    chosen.cloned()
}

/// claudeRateLimits: the `get_usage` control response → `{ rateLimits, rateLimitsByLimitId }`.
fn claude_rate_limits(value: &Value, model: Option<&str>) -> Value {
    let none = json!({ "rateLimits": null, "rateLimitsByLimitId": null });
    if value["rate_limits_available"] != true || !value["rate_limits"].is_object() {
        return none;
    }
    let limits = &value["rate_limits"];
    let primary = claude_window(&limits["five_hour"], 300.0);
    let keys: &[&str] = if model.unwrap_or("").to_lowercase().contains("sonnet") {
        &["seven_day_sonnet", "seven_day"]
    } else {
        &["seven_day"]
    };
    let secondary = claude_blocking(
        keys.iter()
            .filter_map(|k| claude_window(&limits[*k], CLAUDE_WEEK_MINS))
            .collect(),
    );
    if primary.is_none() && secondary.is_none() {
        return none;
    }
    json!({
        "rateLimits": { "limitId": "claude", "primary": primary, "secondary": secondary },
        "rateLimitsByLimitId": null,
    })
}

/// A started CLI whose stdout lines arrive on a channel; stopped when dropped.
struct Probe {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    lines: mpsc::Receiver<Value>,
    deadline: Instant,
}

impl Probe {
    fn start(provider: &str, args: &[&str]) -> Result<Probe, String> {
        let exe = crate::providers::resolve_exe(crate::providers::def(provider))?;
        let mut cmd = crate::proc::piped(crate::proc::command(&exe));
        cmd.args(args).current_dir(std::env::temp_dir());
        cmd.stderr(std::process::Stdio::null());
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        Ok(Probe {
            child,
            stdin,
            lines,
            deadline: Instant::now() + READ_TIMEOUT,
        })
    }

    fn send(&mut self, v: Value) -> Result<(), String> {
        let stdin = self.stdin.as_mut().ok_or("closed")?;
        writeln!(stdin, "{v}")
            .and_then(|_| stdin.flush())
            .map_err(|e| e.to_string())
    }

    /// Next line that matches, or an error at the deadline or when the CLI exits.
    fn wait(&self, mut matches: impl FnMut(&Value) -> bool) -> Result<Value, String> {
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(v) if matches(&v) => return Ok(v),
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => return Err("Usage read timed out.".into()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("The provider stopped before reporting usage.".into());
                }
            }
        }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.stdin.take();
        crate::proc::kill_tree(self.child.id());
        let _ = self.child.wait();
    }
}

fn control_response<'a>(v: &'a Value, id: &str) -> Option<&'a Value> {
    (v["type"] == "control_response" && v["response"]["request_id"] == id).then(|| &v["response"])
}

fn read_claude(model: Option<&str>) -> Result<Value, String> {
    let mut p = Probe::start(
        "claude",
        &[
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
    )?;
    p.send(json!({ "type": "control_request", "request_id": "i1", "request": { "subtype": "initialize" } }))?;
    p.send(json!({ "type": "control_request", "request_id": "u1", "request": { "subtype": "get_usage", "skip_behaviors": true } }))?;
    let reply = p.wait(|v| control_response(v, "u1").is_some())?;
    let response = &reply["response"];
    if response["subtype"] == "error" {
        return Err(response["error"]
            .as_str()
            .unwrap_or("Usage read failed.")
            .to_string());
    }
    Ok(normalize(
        &claude_rate_limits(&response["response"], model),
        model,
    ))
}

/// Codex reset credits from the last read (#ownResetCredits): `None` = unknown.
fn reset_credits() -> &'static Mutex<Option<i64>> {
    static C: OnceLock<Mutex<Option<i64>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// One Codex app-server session: optionally consumes a reset credit first
/// (#consumeUsageReset), then reads the limits. `usage: None` = the account
/// does not report usage (an API key account).
struct CodexRead {
    usage: Option<Value>,
    outcome: Option<String>,
}

fn codex_session(model: Option<&str>, consume: bool) -> Result<CodexRead, String> {
    let mut p = Probe::start("codex", &["app-server"])?;
    p.send(json!({ "id": 1, "method": "initialize", "params": { "clientInfo": { "name": "openrust", "version": env!("CARGO_PKG_VERSION") } } }))?;
    p.wait(|v| v["id"] == 1)?;
    p.send(json!({ "method": "initialized" }))?;
    p.send(json!({ "id": 2, "method": "account/read", "params": {} }))?;
    let account = p.wait(|v| v["id"] == 2)?;
    if account["result"]["account"]["type"] == "apiKey" {
        *reset_credits().lock().unwrap_or_else(|e| e.into_inner()) = None;
        return Ok(CodexRead {
            usage: None,
            outcome: None,
        });
    }
    let mut outcome = None;
    if consume {
        let key = uuid::Uuid::new_v4().to_string();
        p.send(json!({ "id": 4, "method": "account/rateLimitResetCredit/consume", "params": { "idempotencyKey": key } }))?;
        let reply = p.wait(|v| v["id"] == 4)?;
        if let Some(err) = reply.get("error") {
            return Err(err["message"]
                .as_str()
                .unwrap_or("Usage reset failed.")
                .to_string());
        }
        let o = reply["result"]["outcome"].as_str().unwrap_or("");
        if !["reset", "nothingToReset", "noCredit", "alreadyRedeemed"].contains(&o) {
            return Err("Invalid rate limit reset outcome.".into());
        }
        outcome = Some(o.to_string());
    }
    p.send(json!({ "id": 3, "method": "account/rateLimits/read" }))?;
    let reply = p.wait(|v| v["id"] == 3)?;
    if let Some(err) = reply.get("error") {
        return Err(err["message"]
            .as_str()
            .unwrap_or("Usage read failed.")
            .to_string());
    }
    let result = &reply["result"];
    if let Some(credits) = result.get("rateLimitResetCredits") {
        *reset_credits().lock().unwrap_or_else(|e| e.into_inner()) =
            credits["availableCount"].as_i64();
    }
    Ok(CodexRead {
        usage: Some(normalize(result, model)),
        outcome,
    })
}

fn read_codex(model: Option<&str>) -> Result<Option<Value>, String> {
    codex_session(model, false).map(|r| r.usage)
}

/// Reads one provider; `Ok(None)` when it does not report usage.
fn read(provider: &str, model: Option<&str>) -> Result<Option<Value>, String> {
    match provider {
        "claude" => read_claude(model).map(Some),
        "codex" => read_codex(model),
        _ => Ok(None),
    }
}

/// defaultUsageModel (provider-accounts.ts)
fn default_model(provider: &str) -> Option<&'static str> {
    (provider == "claude").then_some("claude-haiku-5-5")
}

/// accountUsageCoversModel (agent-providers.ts)
fn covers_model(provider: &str, model: &str) -> bool {
    match provider {
        "opencode" => model.to_lowercase().starts_with("opencode-go/"),
        "antigravity" => {
            let m = model.to_lowercase();
            !(m.starts_with("claude") || m.starts_with("gpt"))
        }
        _ => true,
    }
}

// ---- orchestration -------------------------------------------------------------

fn read_failed_limit(provider: &str) -> Value {
    json!({ "id": provider, "primary": null, "secondary": null, "readFailed": true })
}

fn kept_reading(provider: &str, s: &ProviderState) -> Option<Value> {
    if s.unreported {
        return None;
    }
    s.last
        .clone()
        .or_else(|| s.read_failed.then(|| read_failed_limit(provider)))
}

/// readDefault: one provider through its gate.
fn read_default(provider: &'static str) -> Option<Value> {
    let cell = provider_state(provider);
    let mut s = cell.lock().unwrap_or_else(|e| e.into_inner());
    let stale = s
        .last
        .as_ref()
        .is_some_and(|kept| reset_since(kept, s.gate.read_at));
    if !s.gate.due(stale) {
        return kept_reading(provider, &s);
    }
    let started = now_ms();
    match read(provider, default_model(provider)) {
        Ok(usage) => {
            s.gate.succeeded(started);
            let first = usage.as_ref().and_then(|u| u["limits"].get(0).cloned());
            match first {
                Some(limit) if has_windows(&limit) => {
                    let mut limit = limit;
                    limit["id"] = json!(provider);
                    s.unreported = false;
                    s.read_failed = false;
                    s.last = Some(limit.clone());
                    Some(limit)
                }
                // An empty reading keeps the last one until its window resets.
                _ if s.last.as_ref().is_some_and(|last| !has_reset(last)) => s.last.clone(),
                _ => {
                    s.unreported = true;
                    s.read_failed = false;
                    None
                }
            }
        }
        Err(e) => {
            s.gate.failed();
            eprintln!("[usage] {provider}: {e}");
            s.read_failed = true;
            kept_reading(provider, &s)
        }
    }
}

fn available(detected: &crate::detect::Shared) -> Vec<&'static str> {
    let found = detected.snapshot().unwrap_or_default();
    READERS
        .iter()
        .copied()
        .filter(|id| found.iter().any(|d| d.id == *id && d.available))
        .collect()
}

/// `agent:get-usage` (AgentService.getUsage → ProviderRuntime.usage).
pub fn get_usage(
    ob: &Arc<Ob>,
    detected: &crate::detect::Shared,
    agent_id: Option<&str>,
) -> Result<Value, String> {
    if let Some(id) = agent_id {
        let agent = ob.store.agent(id).ok_or("Agent not found.")?;
        return scoped(Some(&ob.store), &agent.provider, &agent.model);
    }
    let providers = available(detected);
    let collected: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let handles: Vec<_> = providers
        .into_iter()
        .filter(|provider| crate::provider_admin::launch_key(Some(&ob.store), provider).is_none())
        .map(|provider| {
            let collected = collected.clone();
            let ob = ob.clone();
            std::thread::spawn(move || {
                let Some(limit) = read_default(provider) else {
                    return;
                };
                let mut all = collected.lock().unwrap_or_else(|e| e.into_inner());
                all.retain(|l| l["id"] != provider);
                all.push(limit);
                ob.event(json!({ "type": "usage-changed", "usage": { "limits": all.clone() } }));
            })
        })
        .collect();
    for h in handles {
        let _ = h.join();
    }
    let limits = collected.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(json!({ "limits": limits }))
}

/// ProviderRuntime.usage for one provider and model, as the usage-limit gate reads it.
pub fn read_usage(store: Option<&Store>, provider: &str, model: &str) -> Option<Value> {
    scoped(store, provider, model).ok()
}

/// The scoped read for one agent's provider and model (#pacedReleasedUsage).
fn scoped(store: Option<&Store>, provider: &str, model: &str) -> Result<Value, String> {
    if !covers_model(provider, model)
        || !READERS.contains(&provider)
        || crate::provider_admin::launch_key(store, provider).is_some()
    {
        return Ok(json!({ "limits": [] }));
    }
    let id: &'static str = READERS
        .iter()
        .copied()
        .find(|p| *p == provider)
        .unwrap_or("claude");
    if provider_state(id)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unreported
    {
        return Ok(json!({ "limits": [] }));
    }
    let model = (!model.trim().is_empty() && model != "default").then_some(model);
    let cell = paced_state(provider, model.unwrap_or(""));
    let mut paced = cell.lock().unwrap_or_else(|e| e.into_inner());
    if !paced.gate.due(false) {
        return Ok(paced.usage.clone());
    }
    let started = now_ms();
    match read(provider, model) {
        Ok(usage) => {
            paced.gate.succeeded(started);
            paced.usage = usage.unwrap_or_else(|| json!({ "limits": [] }));
            Ok(paced.usage.clone())
        }
        Err(e) => {
            paced.gate.failed();
            Err(e)
        }
    }
}

// ---- usage resets (Codex) --------------------------------------------------------

/// Keeps a default-model reading as the provider's last one (#keepUsage) and
/// returns it with the provider id.
fn keep(provider: &'static str, usage: &Value) -> Option<Value> {
    let mut limit = usage["limits"].get(0).cloned().filter(has_windows)?;
    limit["id"] = json!(provider);
    let cell = provider_state(provider);
    let mut s = cell.lock().unwrap_or_else(|e| e.into_inner());
    s.unreported = false;
    s.read_failed = false;
    s.last = Some(limit.clone());
    s.gate.succeeded(now_ms());
    Some(limit)
}

/// `app:provider-usage-resets` (ProviderRuntime.usageResets).
pub fn usage_resets(store: &Store, detected: &crate::detect::Shared, provider: &str) -> Value {
    if provider != "codex"
        || !available(detected).contains(&"codex")
        || crate::provider_admin::launch_key(Some(store), provider).is_some()
    {
        return json!([]);
    }
    match codex_session(None, false) {
        Ok(read) => {
            if let Some(usage) = &read.usage {
                keep("codex", usage);
            }
        }
        Err(e) => eprintln!("[usage] codex: {e}"),
    }
    match *reset_credits().lock().unwrap_or_else(|e| e.into_inner()) {
        Some(available) => {
            json!([{ "provider": "codex", "accountId": "default", "available": available }])
        }
        None => json!([]),
    }
}

/// `app:reset-provider-usage` (ProviderRuntime.resetUsage).
pub fn reset_usage(ob: &Ob, p: &Value) -> Result<Value, String> {
    let provider = p["provider"].as_str().unwrap_or("");
    if provider != "codex" {
        return Err(format!(
            "{} cannot reset usage limits.",
            crate::providers::label(provider)
        ));
    }
    if p["accountId"].as_str().unwrap_or("default") != "default" {
        return Err(format!(
            "This {} account is not on this computer. Refresh and try again.",
            crate::providers::label(provider)
        ));
    }
    if crate::provider_admin::launch_key(Some(&ob.store), provider).is_some() {
        return Err(format!(
            "Sign in to this {} account again before you reset its usage.",
            crate::providers::label(provider)
        ));
    }
    let read = codex_session(None, true)?;
    if let Some(limit) = read.usage.as_ref().and_then(|u| keep("codex", u)) {
        ob.event(json!({ "type": "usage-changed", "usage": { "limits": [limit] } }));
    }
    let outcome = read.outcome.unwrap_or_else(|| "nothingToReset".into());
    if outcome == "reset" || outcome == "nothingToReset" {
        crate::usage_limits::account_reset(provider);
    }
    Ok(json!(outcome))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_windows_follow_openbot() {
        let future = chrono::Utc::now() + chrono::Duration::days(2);
        let v = json!({
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": { "utilization": 51, "resets_at": future.to_rfc3339() },
                "seven_day": { "utilization": 39, "resets_at": future.to_rfc3339() },
                "seven_day_sonnet": { "utilization": 70, "resets_at": future.to_rfc3339() },
            }
        });
        let haiku = normalize(
            &claude_rate_limits(&v, Some("claude-haiku-5-5")),
            Some("claude-haiku-5-5"),
        );
        assert_eq!(haiku["limits"][0]["id"], "claude");
        assert_eq!(haiku["limits"][0]["primary"]["usedPercent"], 51.0);
        assert_eq!(haiku["limits"][0]["primary"]["windowDurationMins"], 300.0);
        assert_eq!(haiku["limits"][0]["secondary"]["usedPercent"], 39.0);
        let sonnet = normalize(&claude_rate_limits(&v, Some("claude-sonnet-5-5")), None);
        assert_eq!(sonnet["limits"][0]["secondary"]["usedPercent"], 70.0);
        assert!(
            normalize(&claude_rate_limits(&json!({}), None), None)["limits"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn codex_limits_and_credits() {
        let r = json!({
            "rateLimits": { "limitId": "codex", "primary": { "usedPercent": 120, "windowDurationMins": 300, "resetsAt": 1796638622 },
                "secondary": { "usedPercent": 17, "windowDurationMins": 10080, "resetsAt": 1797136774 },
                "credits": { "hasCredits": false, "unlimited": true } },
            "rateLimitsByLimitId": { "codex": { "limitId": "codex" }, "gpt-x": { "limitId": "x", "limitName": "GPT-X", "primary": { "usedPercent": 5 } } }
        });
        let u = normalize(&r, None);
        assert_eq!(u["limits"][0]["primary"]["usedPercent"], 100.0);
        assert_eq!(u["limits"][0]["creditsAvailable"], true);
        let m = normalize(&r, Some("gpt-x"));
        assert_eq!(m["limits"][0]["id"], "x");
        assert!(m["limits"][0].get("creditsAvailable").is_none());
    }

    #[test]
    fn gate_backs_off() {
        let mut g = Gate::default();
        assert!(g.due(false));
        g.failed();
        assert!(!g.due(false) && g.failures == 1);
        g.failed();
        assert!(g.next_read_at - now_ms() > RETRY_MS);
        g.succeeded(now_ms());
        assert!(!g.due(false) && g.failures == 0);
    }
}
