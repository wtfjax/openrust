//! Usage limits and backup models: UsageLimitGate (usage-limit-gate.ts) holds an agent's queue
//! while its model is at its usage limit and releases it when the limit resets; AgentService
//! `#usageLimitMove` / `#followUsageLimit` / `#appendModelSwitchMarker` move a held agent to its
//! first ready backup model and back to its own model once the limit ended.
//!
//! OpenRust runs each provider's CLI with the account it is signed in with, so every limit has the
//! default account (OpenBot's `accountId` null). Provider failures other than usage limits
//! (refused sign-ins, spent balances) are not tracked here.

use crate::ob::Ob;
use crate::store::{Agent, Store, now_ms};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

const USAGE_LIMIT_RECHECK_MS: f64 = 15.0 * 60_000.0;
const RESET_GRACE_MS: f64 = 30_000.0;
const MAX_TIMER_MS: f64 = 2_147_483_647.0;
const RETURN_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// INPUT_LIMITS.agents.
const AGENT_LIMIT: usize = 100;
/// turn-lifecycle.ts TEXT_RESET_MARGIN_MS.
const TEXT_RESET_MARGIN_MS: f64 = 60_000.0;

/// error.provider.usageLimitReached.
pub const USAGE_LIMIT_TEXT: &str = "The account reached its usage limit.";

const HANDOFF_START: &str = "Continue this OpenBot conversation.";
const HANDOFF_END: &str = "--- end previous transcript ---";
const CURRENT_MESSAGE_SEPARATOR: &str = "\n\n--- current message ---\n";

struct Limit {
    id: u64,
    provider: String,
    model: String,
    resets_at: Option<f64>,
    reset_from_usage: bool,
    read_blind: bool,
    unannounced: bool,
    timer: Option<u64>,
}

struct ReturnHold {
    id: u64,
    spent: bool,
    resets_at: Option<f64>,
}

#[derive(Default)]
struct Gate {
    limits: HashMap<String, Limit>,
    announced: HashSet<String>,
    tries: HashMap<String, String>,
    read_released: HashMap<String, f64>,
    seen: HashSet<String>,
    holds: HashMap<String, ReturnHold>,
    next: u64,
}

impl Gate {
    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
}

static GATE: LazyLock<Mutex<Gate>> = LazyLock::new(Default::default);
static OB: OnceLock<Arc<Ob>> = OnceLock::new();
static DETECTED: OnceLock<crate::detect::Shared> = OnceLock::new();

fn gate() -> MutexGuard<'static, Gate> {
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn init(ob: Arc<Ob>, detected: crate::detect::Shared) {
    let _ = OB.set(ob);
    let _ = DETECTED.set(detected);
}

/// Adds the column that carries a stopped task's progress to its requeued message.
pub fn migrate(conn: &rusqlite::Connection) {
    if conn.prepare("SELECT resume FROM queue LIMIT 0").is_err() {
        let _ = conn.execute_batch("ALTER TABLE queue ADD COLUMN resume TEXT;");
    }
}

fn now() -> f64 {
    now_ms() as f64
}

/// limitKey: provider, account (always the default one here) and model.
fn key(provider: &str, model: &str) -> String {
    format!("{provider}\u{0}\u{0}{model}")
}

fn account_prefix(provider: &str) -> String {
    format!("{provider}\u{0}\u{0}")
}

fn agent_key(a: &Agent) -> String {
    key(&a.provider, &a.model)
}

fn agent(id: &str) -> Option<Agent> {
    OB.get()?.store.agent(id)
}

fn agents() -> Vec<Agent> {
    OB.get().map(|ob| ob.store.agents()).unwrap_or_default()
}

fn notify() {
    if let Some(ob) = OB.get() {
        ob.rt.notify();
    }
}

fn emit_snapshot() {
    if let Some(ob) = OB.get() {
        crate::turn_state::emit(ob);
    }
}

fn after(delay_ms: f64, f: impl FnOnce() + Send + 'static) {
    let delay = Duration::from_millis(delay_ms.clamp(0.0, MAX_TIMER_MS) as u64);
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        f();
    });
}

/// The provider's usage for one model (ProviderRuntime.usage), given up after `timeout`.
fn read_usage(provider: &str, model: &str, timeout: Option<Duration>) -> Option<Value> {
    let (provider, model) = (provider.to_string(), model.to_string());
    let store = OB.get().map(|ob| ob.store.clone());
    let Some(timeout) = timeout else {
        return crate::usage::read_usage(store.as_deref(), &provider, &model);
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(crate::usage::read_usage(
            store.as_deref(),
            &provider,
            &model,
        ));
    });
    rx.recv_timeout(timeout).ok().flatten()
}

fn has_readings(usage: &Value) -> bool {
    usage["limits"].as_array().is_some_and(|l| {
        l.iter()
            .any(|r| !r["primary"].is_null() || !r["secondary"].is_null())
    })
}

/// spentWindowReset: the latest reset among the spent windows still to come.
pub fn spent_window_reset(usage: &Value) -> Option<f64> {
    let now = now() / 1000.0;
    let mut latest: Option<f64> = None;
    for limit in usage["limits"].as_array().into_iter().flatten() {
        for window in [&limit["primary"], &limit["secondary"]] {
            let used = window["usedPercent"].as_f64();
            let resets = window["resetsAt"].as_f64();
            let (Some(used), Some(resets)) = (used, resets) else {
                continue;
            };
            if used < 100.0 || resets <= now {
                continue;
            }
            latest = Some(latest.map_or(resets, |l| l.max(resets)));
        }
    }
    latest
}

// ---- the gate -------------------------------------------------------------------------------

/// mayDrain: an agent whose model is at its limit starts no turn.
pub fn may_drain(a: &Agent) -> bool {
    crate::provider_admin::explicit_account(a).is_some()
        || !gate().limits.contains_key(&agent_key(a))
}

/// retry: a message the user sends to a held agent gets one try.
pub fn retry(agent_id: &str) {
    let Some(a) = agent(agent_id) else { return };
    let k = agent_key(&a);
    let mut g = gate();
    if g.limits.contains_key(&k) {
        g.tries.insert(agent_id.to_string(), k);
    }
}

pub fn may_try(a: &Agent) -> bool {
    gate().tries.get(&a.id) == Some(&agent_key(a))
}

pub fn try_started(a: &Agent) {
    let k = agent_key(a);
    let mut g = gate();
    if g.tries.get(&a.id).is_none_or(|t| *t == k) {
        g.tries.remove(&a.id);
    }
}

pub fn is_limited(provider: &str, model: &str) -> bool {
    let k = key(provider, model);
    let g = gate();
    g.limits.contains_key(&k) || g.holds.get(&k).is_some_and(|h| h.spent)
}

fn return_pending(provider: &str, model: &str) -> bool {
    gate()
        .holds
        .get(&key(provider, model))
        .is_some_and(|h| !h.spent)
}

/// returnConfirmed: the first return to a model reads its usage before the agent moves back.
fn return_confirmed(provider: &str, model: &str) -> bool {
    let k = key(provider, model);
    let mut g = gate();
    if g.seen.contains(&k) {
        return true;
    }
    if !g.holds.contains_key(&k) {
        let id = g.id();
        g.holds.insert(
            k.clone(),
            ReturnHold {
                id,
                spent: false,
                resets_at: None,
            },
        );
        drop(g);
        let (p, m) = (provider.to_string(), model.to_string());
        std::thread::spawn(move || confirm_return(&k, &p, &m, id));
    }
    false
}

fn confirm_return(k: &str, provider: &str, model: &str, id: u64) {
    let usage = read_usage(provider, model, Some(RETURN_READ_TIMEOUT));
    let mut g = gate();
    let Some(hold) = g.holds.get_mut(k).filter(|h| h.id == id) else {
        return;
    };
    let resets_at = match &usage {
        Some(u) if has_readings(u) => spent_window_reset(u),
        _ => hold.resets_at,
    };
    if let Some(resets_at) = resets_at.filter(|r| r * 1000.0 + RESET_GRACE_MS > now()) {
        let waited = !hold.spent;
        hold.spent = true;
        hold.resets_at = Some(resets_at);
        drop(g);
        let until = resets_at * 1000.0 - now() + RESET_GRACE_MS;
        let (k2, p, m) = (k.to_string(), provider.to_string(), model.to_string());
        after(until.min(USAGE_LIMIT_RECHECK_MS), move || {
            confirm_return(&k2, &p, &m, id)
        });
        if waited {
            wake_returning(provider, model);
        }
        return;
    }
    forget_return_hold(&mut g, k);
    drop(g);
    released(provider, model);
}

fn forget_return_hold(g: &mut Gate, k: &str) -> bool {
    g.seen.insert(k.to_string());
    g.holds.remove(k).is_some()
}

/// reached: the turn's model hit its usage limit; `resets_at` in seconds when the provider named it.
pub fn reached(agent_id: &str, resets_at: Option<f64>, model: Option<&str>) {
    let Some(a) = agent(agent_id) else { return };
    let provider = a.provider.clone();
    let model = model.map(String::from).unwrap_or_else(|| a.model.clone());
    let k = key(&provider, &model);
    let now = now();
    let future = |v: Option<f64>| v.filter(|v| v * 1000.0 > now);
    let mut g = gate();
    let dropped = forget_return_hold(&mut g, &k);
    if !g.limits.contains_key(&k) {
        let id = g.id();
        g.limits.insert(
            k.clone(),
            Limit {
                id,
                provider: provider.clone(),
                model: model.clone(),
                resets_at: None,
                reset_from_usage: false,
                read_blind: false,
                unannounced: false,
                timer: None,
            },
        );
    }
    let read_released = g.read_released.remove(&k);
    let limit = g.limits.get_mut(&k).expect("inserted above");
    let named = future(resets_at);
    limit.resets_at = named.or(future(limit.resets_at));
    if named.is_some() {
        limit.reset_from_usage = false;
    }
    if named.is_some() && read_released.is_some_and(|r| r * 1000.0 > now) {
        limit.read_blind = true;
    } else if limit.resets_at.is_none() {
        limit.read_blind = false;
    }
    let (id, known) = (limit.id, limit.resets_at);
    arm(&mut g, &k);
    drop(g);
    if dropped {
        wake_returning(&provider, &model);
    }
    held(&held_agents(&provider, &model));
    emit_snapshot();
    if known.is_some() {
        announce(agent_id, &k);
        return;
    }
    let agent_id = agent_id.to_string();
    std::thread::spawn(move || {
        read_reset(&k, id);
        if gate().limits.get(&k).is_some_and(|l| l.id == id) {
            announce(&agent_id, &k);
        }
    });
}

/// completed: a finished turn on the model ends its limit.
pub fn completed(agent_id: &str, model: Option<&str>) {
    let Some(a) = agent(agent_id) else { return };
    let model = model.map(String::from).unwrap_or_else(|| a.model.clone());
    let k = key(&a.provider, &model);
    let mut g = gate();
    g.read_released.remove(&k);
    let dropped = forget_return_hold(&mut g, &k);
    let limited = g.limits.contains_key(&k);
    drop(g);
    if dropped {
        released(&a.provider, &model);
    }
    if limited {
        release(&k, false);
    }
    let mut g = gate();
    if !g.limits.values().any(|l| l.provider == a.provider) {
        g.announced.remove(&a.provider);
    }
}

/// accountReset: the user reset the account's usage.
pub fn account_reset(provider: &str) {
    let account = account_prefix(provider);
    let mut g = gate();
    g.read_released.retain(|k, _| !k.starts_with(&account));
    let holds: Vec<String> = g
        .holds
        .keys()
        .filter(|k| k.starts_with(&account))
        .cloned()
        .collect();
    let mut freed = Vec::new();
    for k in holds {
        if forget_return_hold(&mut g, &k) {
            freed.push(k[account.len()..].to_string());
        }
    }
    let limits: Vec<String> = g
        .limits
        .iter()
        .filter(|(_, l)| l.provider == provider)
        .map(|(k, _)| k.clone())
        .collect();
    drop(g);
    for model in freed {
        released(provider, &model);
    }
    for k in limits {
        release(&k, true);
    }
}

/// limitedAgents, kept to the agents that wait for the limit (no backup takes over).
pub fn limited_agents() -> Vec<Value> {
    let all = agents();
    let found: Vec<(String, Option<f64>)> = {
        let g = gate();
        all.iter()
            .filter_map(|a| {
                g.limits
                    .get(&agent_key(a))
                    .map(|l| (a.id.clone(), l.resets_at))
            })
            .collect()
    };
    found
        .into_iter()
        .filter(|(id, _)| {
            all.iter()
                .find(|a| a.id == *id)
                .is_some_and(|a| !may_fail_over(a))
        })
        .map(|(id, resets_at)| json!({ "agentId": id, "resetsAt": resets_at }))
        .collect()
}

pub fn limited_models() -> Vec<Value> {
    gate()
        .limits
        .values()
        .take(AGENT_LIMIT)
        .map(|l| json!({ "provider": l.provider, "model": l.model }))
        .collect()
}

/// announceHeld: a held queue tells the user once its limit is known.
pub fn announce_held(a: &Agent) {
    let k = agent_key(a);
    if gate().limits.get(&k).is_some_and(|l| l.unannounced) {
        announce(&a.id, &k);
    }
}

fn announce(agent_id: &str, k: &str) {
    let (provider, model, resets_at) = {
        let g = gate();
        let Some(l) = g.limits.get(k) else { return };
        if g.announced.contains(&l.provider) {
            return;
        }
        (l.provider.clone(), l.model.clone(), l.resets_at)
    };
    let waiting: Vec<Agent> = held_agents(&provider, &model)
        .into_iter()
        .filter(waits_at_limit)
        .collect();
    let shown = waiting
        .iter()
        .find(|a| a.id == agent_id)
        .or(waiting.first())
        .map(|a| a.id.clone());
    let mut g = gate();
    if g.announced.contains(&provider) {
        return;
    }
    if let Some(l) = g.limits.get_mut(k) {
        l.unannounced = shown.is_none();
    }
    let Some(shown) = shown else { return };
    g.announced.insert(provider.clone());
    drop(g);
    if let Some(ob) = OB.get() {
        ob.event(json!({
            "type": "usage-limit-reached",
            "agentId": shown,
            "provider": provider,
            "resetsAt": resets_at,
            "agentCount": waiting.len(),
        }));
    }
}

fn arm(g: &mut Gate, k: &str) {
    let timer = g.id();
    let Some(limit) = g.limits.get_mut(k) else {
        return;
    };
    let until = match limit.resets_at {
        None => USAGE_LIMIT_RECHECK_MS,
        Some(r) => r * 1000.0 - now() + RESET_GRACE_MS,
    };
    let delay = if limit.read_blind {
        until
    } else {
        until.min(USAGE_LIMIT_RECHECK_MS)
    };
    limit.timer = Some(timer);
    let (k, id) = (k.to_string(), limit.id);
    after(delay, move || fire(&k, id, timer));
}

fn fire(k: &str, id: u64, timer: u64) {
    let (known, named) = {
        let mut g = gate();
        let Some(limit) = g
            .limits
            .get_mut(k)
            .filter(|l| l.id == id && l.timer == Some(timer))
        else {
            return;
        };
        limit.timer = None;
        if limit
            .resets_at
            .is_some_and(|r| r * 1000.0 + RESET_GRACE_MS <= now())
        {
            drop(g);
            release(k, true);
            return;
        }
        if limit.read_blind {
            arm(&mut g, k);
            return;
        }
        let known = limit.resets_at;
        (known, if limit.reset_from_usage { None } else { known })
    };
    let read = read_reset(k, id);
    let mut g = gate();
    let Some(limit) = g.limits.get(k).filter(|l| l.id == id) else {
        return;
    };
    if limit.timer.is_some() || matches!(read, Read::Reset) {
        return;
    }
    if matches!(read, Read::Released) || known.is_none() {
        if let Some(named) = named {
            g.read_released.insert(k.to_string(), named);
        }
        drop(g);
        release(k, false);
    } else {
        arm(&mut g, k);
    }
}

/// What readReset learned: a reset time, no spent window (released), or no reading at all.
enum Read {
    Reset,
    Released,
    Unread,
}

fn read_reset(k: &str, id: u64) -> Read {
    let (provider, model, named) = {
        let g = gate();
        let Some(l) = g.limits.get(k).filter(|l| l.id == id) else {
            return Read::Released;
        };
        (
            l.provider.clone(),
            l.model.clone(),
            if l.reset_from_usage {
                None
            } else {
                l.resets_at
            },
        )
    };
    let usage = read_usage(&provider, &model, None);
    let mut g = gate();
    let Some(limit) = g.limits.get_mut(k).filter(|l| l.id == id) else {
        return Read::Released;
    };
    if limit.resets_at.is_some() && !limit.reset_from_usage && limit.resets_at != named {
        return Read::Reset;
    }
    let Some(usage) = usage.filter(has_readings) else {
        return Read::Unread;
    };
    let Some(resets_at) = spent_window_reset(&usage) else {
        return Read::Released;
    };
    if named.is_some() {
        arm(&mut g, k);
        return Read::Reset;
    }
    let changed = limit.resets_at != Some(resets_at);
    limit.resets_at = Some(resets_at);
    limit.reset_from_usage = true;
    arm(&mut g, k);
    drop(g);
    if changed {
        emit_snapshot();
    }
    Read::Reset
}

fn release(k: &str, reset: bool) {
    let mut g = gate();
    let Some(limit) = g.limits.remove(k) else {
        return;
    };
    g.tries.retain(|_, t| t != k);
    if reset && !g.limits.values().any(|o| o.provider == limit.provider) {
        g.announced.remove(&limit.provider);
    }
    drop(g);
    emit_snapshot();
    notify();
    released(&limit.provider, &limit.model);
}

/// The `released` hook: agents that return to the model and held agents that may move try again.
fn released(_provider: &str, _model: &str) {
    notify();
    if !limited_agents().is_empty() {
        emit_snapshot();
    }
}

fn wake_returning(_provider: &str, _model: &str) {
    notify();
}

fn held_agents(provider: &str, model: &str) -> Vec<Agent> {
    agents()
        .into_iter()
        .filter(|a| a.provider == provider && a.model == model)
        .collect()
}

/// The `held` hook: held queues drain again, and a queue that waits for the limit drops the
/// routine runs that skip a limit (`#settleHeldQueues`).
fn held(agents: &[Agent]) {
    notify();
    let Some(ob) = OB.get() else { return };
    for a in agents.iter().filter(|a| waits_at_limit(a)) {
        for item in ob.store.queue(&a.id) {
            if item.kind != crate::routines::ROUTINE_ROLE {
                continue;
            }
            let skips = crate::routines::run_by_id(&ob.store, &item.author)
                .and_then(|run| crate::routines::get(&ob.store, &a.id, &run.routine_id))
                .is_some_and(|r| r.limit_policy == "skip");
            if skips {
                ob.store.cancel_item(item.id);
                crate::routines::delivery_cancelled(ob, item.id);
            }
        }
        ob.event(json!({ "type": "queue-changed", "queue": ob.queue(&a.id) }));
    }
}

// ---- backup models --------------------------------------------------------------------------

fn meta(a: &Agent) -> Map<String, Value> {
    crate::ob::meta(a)
}

fn same_choice(c: &Value, provider: &str, model: &str) -> bool {
    c["provider"].as_str() == Some(provider)
        && c["model"].as_str() == Some(model)
        && c["providerAccountId"]
            .as_str()
            .is_none_or(|id| id == "default")
}

fn models() -> Value {
    DETECTED
        .get()
        .zip(OB.get())
        .map(|(detected, ob)| crate::status::models(&ob.store, detected))
        .unwrap_or_else(|| json!([]))
}

fn model_entry(provider: &str, model: &str) -> Option<Value> {
    models()
        .as_array()?
        .iter()
        .find(|m| m["provider"] == provider && m["id"] == model)
        .cloned()
}

/// modelChoiceReady: the provider is installed and offers the model.
fn model_choice_ready(provider: &str, model: &str) -> bool {
    model_entry(provider, model).is_some()
}

fn usage_limit_ready(provider: &str, model: &str) -> bool {
    model_choice_ready(provider, model) && !is_limited(provider, model)
}

/// workspaceOnlyUnavailable: providers that keep to the workspace only in a confined process
/// cannot on this platform (canConfineProcesses is macOS only).
fn workspace_only_unavailable(provider: &str) -> bool {
    !matches!(provider, "codex" | "claude") && !cfg!(target_os = "macos")
}

fn workspace_enforced(m: &Map<String, Value>) -> bool {
    m.get("access").and_then(Value::as_str) == Some("workspace")
}

/// `#readyBackup`.
fn ready_backup(a: &Agent) -> Option<Value> {
    let m = meta(a);
    let order = m.get("backupModels")?.get("order")?.as_array()?.clone();
    order.into_iter().find(|c| {
        let (p, md) = (
            c["provider"].as_str().unwrap_or(""),
            c["model"].as_str().unwrap_or(""),
        );
        !same_choice(c, &a.provider, &a.model)
            && usage_limit_ready(p, md)
            && !(workspace_enforced(&m) && workspace_only_unavailable(p))
    })
}

/// `#usageLimitBackup`: automatic backups, or any backup for work the agent had started.
fn usage_limit_backup(a: &Agent, started_work: bool) -> Option<Value> {
    let m = meta(a);
    let backups = m.get("backupModels").filter(|b| b.is_object())?;
    if backups["automatic"] != true && !started_work {
        return None;
    }
    ready_backup(a)
}

/// `#mayFailOver`.
pub fn may_fail_over(a: &Agent) -> bool {
    usage_limit_backup(a, false).is_some()
}

/// `#mayContinueStoppedWork` / mayContinueOnBackup: stopped work goes on on the model it returns
/// to or on any ready backup.
pub fn may_continue_on_backup(a: &Agent) -> bool {
    let m = meta(a);
    let returns = m
        .get("usageLimitReturn")
        .filter(|r| r.is_object())
        .is_some_and(|r| {
            usage_limit_ready(
                r["provider"].as_str().unwrap_or(""),
                r["model"].as_str().unwrap_or(""),
            )
        });
    returns || usage_limit_backup(a, true).is_some()
}

fn queued_continuation(a: &Agent) -> bool {
    let Some(ob) = OB.get() else { return false };
    let next = ob.store.queue(&a.id).into_iter().next();
    next.is_some_and(|item| continuation(&ob.store, item.id).is_some())
}

/// `#waitsAtLimit`.
fn waits_at_limit(a: &Agent) -> bool {
    usage_limit_backup(a, queued_continuation(a)).is_none()
}

/// The agent's reasoning effort as its summary gives it.
fn agent_effort(m: &Map<String, Value>) -> Value {
    m.get("reasoningEffort")
        .filter(|e| e.is_string())
        .cloned()
        .unwrap_or_else(|| json!("medium"))
}

/// `#moveInput`: the effort is kept when the model supports it, else the model's default.
fn effort_for(provider: &str, model: &str, effort: Value) -> Value {
    let Some(entry) = model_entry(provider, model) else {
        return effort;
    };
    let supported = entry["supportedReasoningEfforts"]
        .as_array()
        .is_some_and(|s| s.contains(&effort));
    if supported {
        effort
    } else {
        entry["defaultReasoningEffort"].clone()
    }
}

enum Move {
    Return(Value),
    Leave(Value),
}

/// `#usageLimitMove`.
fn usage_limit_move(a: &Agent) -> Option<Move> {
    let m = meta(a);
    let return_to = m.get("usageLimitReturn").filter(|r| r.is_object()).cloned();
    if return_to.is_none() && !m.get("backupModels").is_some_and(Value::is_object) {
        return None;
    }
    if let Some(r) = &return_to {
        let (p, md) = (
            r["provider"].as_str().unwrap_or(""),
            r["model"].as_str().unwrap_or(""),
        );
        if usage_limit_ready(p, md) && return_confirmed(p, md) {
            return Some(Move::Return(r.clone()));
        }
    }
    let limited = !may_drain(a);
    if limited && may_try(a) && model_choice_ready(&a.provider, &a.model) {
        return None;
    }
    if !limited {
        return None;
    }
    let ob = OB.get()?;
    if ob.store.queue(&a.id).is_empty() {
        return None;
    }
    usage_limit_backup(a, queued_continuation(a)).map(Move::Leave)
}

fn provider_name(provider: &str) -> &'static str {
    match provider {
        "codex" => "ChatGPT",
        "claude" => "Claude",
        "grok" => "Grok",
        "opencode" => "OpenCode",
        "antigravity" => "Gemini",
        "cursor" => "Cursor",
        "cline" => "Cline",
        "kimi" => "Kimi",
        "devin" => "Devin",
        "copilot" => "GitHub Copilot",
        "mistral" => "Mistral",
        "pi" => "Pi",
        "muse" => "Muse",
        "inception" => "Inception",
        "deepseek" => "DeepSeek",
        "openrouter" => "OpenRouter",
        "hermes" => "Hermes",
        _ => "Custom agent",
    }
}

/// The model's name in a switch note: with the provider when the provider changed.
fn choice_name(provider: &str, model: &str, provider_changed: bool) -> String {
    let name = model_entry(provider, model)
        .and_then(|m| m["name"].as_str().map(String::from))
        .unwrap_or_else(|| model.to_string());
    if provider_changed {
        format!("{} · {name}", provider_name(provider))
    } else {
        name
    }
}

/// `#followUsageLimit`, run before the scheduler drains an idle agent: moves it to a backup or
/// back to its own model. True when this pass must not drain the agent (it moved, or the return
/// waits for a usage read).
pub fn follow(a: &Agent) -> bool {
    if crate::provider_admin::explicit_account(a).is_some() {
        return false;
    }
    let Some(mv) = usage_limit_move(a) else {
        let m = meta(a);
        return m
            .get("usageLimitReturn")
            .filter(|r| r.is_object())
            .is_some_and(|r| {
                let provider = r["provider"].as_str().unwrap_or("");
                !OB.get()
                    .is_some_and(|ob| crate::provider_use::is_off(&ob.store, provider))
                    && return_pending(provider, r["model"].as_str().unwrap_or(""))
            });
    };
    let Some(ob) = OB.get() else { return false };
    match apply(ob, a, mv) {
        Ok(()) => {}
        Err(e) => eprintln!("[usage-limit] {}: {e}", a.id),
    }
    ob.rt.notify();
    true
}

/// `#applyAgentUpdate` for a usage-limit move.
fn apply(ob: &Ob, a: &Agent, mv: Move) -> Result<(), String> {
    let m = meta(a);
    let previous_return = m.get("usageLimitReturn").filter(|r| r.is_object()).cloned();
    let (target, returning) = match &mv {
        Move::Return(r) => (r.clone(), true),
        Move::Leave(c) => (c.clone(), false),
    };
    let provider = target["provider"].as_str().unwrap_or("").to_string();
    let model = target["model"].as_str().unwrap_or("").to_string();
    let effort = match &mv {
        // backupEffort.
        Move::Leave(c) => c
            .get("reasoningEffort")
            .filter(|e| e.is_string())
            .or_else(|| {
                previous_return
                    .as_ref()
                    .and_then(|r| r.get("reasoningEffort"))
                    .filter(|e| e.is_string())
            })
            .cloned()
            .unwrap_or_else(|| agent_effort(&m)),
        Move::Return(r) => r
            .get("reasoningEffort")
            .filter(|e| e.is_string())
            .cloned()
            .unwrap_or_else(|| agent_effort(&m)),
    };
    let mut update = json!({ "agentId": a.id, "provider": provider, "model": model });
    update["reasoningEffort"] = effort_for(&provider, &model, effort);
    if returning && target["fastMode"] == true {
        update["fastMode"] = json!(true);
        if target["ultrafast"] == true {
            update["ultrafast"] = json!(true);
        }
    } else if !returning {
        update["leaveUsageLimit"] = json!(true);
    }
    ob.update_agent(&update, returning)?;
    emit_snapshot();
    Ok(())
}

/// The part of `#applyAgentUpdate` that leaves or returns from a usage limit: sets the update's
/// `usageLimitReturn` (the model to go back to) and gives the switch note to add to the chat.
/// `leaveUsageLimit` is taken out of the update.
pub fn update_fields(a: &Agent, p: &mut Value, returning: bool) -> Option<(&'static str, String)> {
    let leave =
        p.as_object_mut().and_then(|o| o.remove("leaveUsageLimit")) == Some(Value::Bool(true));
    let m = meta(a);
    let provider = p["provider"].as_str().unwrap_or(&a.provider).to_string();
    let model = p["model"].as_str().unwrap_or(&a.model).to_string();
    let moved = provider != a.provider || model != a.model;
    let leaving = moved && leave && !may_drain(a);
    let previous_return = m.get("usageLimitReturn").filter(|r| r.is_object()).cloned();
    let return_to = leaving.then(|| {
        previous_return.clone().unwrap_or_else(|| {
            let mut r = json!({ "provider": a.provider, "model": a.model, "reasoningEffort": agent_effort(&m) });
            if m.get("fastMode") == Some(&Value::Bool(true)) {
                r["fastMode"] = json!(true);
                if m.get("ultrafast") == Some(&Value::Bool(true)) {
                    r["ultrafast"] = json!(true);
                }
            }
            r
        })
    });
    if returning
        || return_to
            .as_ref()
            .is_some_and(|r| same_choice(r, &provider, &model))
    {
        p["usageLimitReturn"] = Value::Null;
    } else if let Some(r) = return_to {
        p["usageLimitReturn"] = r;
    }
    if !moved || !(leaving || returning) {
        return None;
    }
    let name = choice_name(&provider, &model, provider != a.provider);
    let ended_error = previous_return
        .as_ref()
        .is_some_and(|r| r["cause"] == "provider-error");
    Some(if leaving {
        (
            "model-switch:usage-limit",
            format!("Usage limit reached. Switched to {name}."),
        )
    } else if ended_error {
        (
            "model-switch:provider-error-ended",
            format!("Switched back to {name} after the provider error."),
        )
    } else {
        (
            "model-switch:usage-limit-ended",
            format!("Usage limit ended. Switched back to {name}."),
        )
    })
}

// ---- stopped work ---------------------------------------------------------------------------

/// The progress a requeued message carries after its turn stopped at the limit.
pub fn continuation(store: &Store, item_id: i64) -> Option<Value> {
    let text: Option<String> = store
        .db()
        .query_row("SELECT resume FROM queue WHERE id = ?1", [item_id], |r| {
            r.get(0)
        })
        .ok()
        .flatten();
    text.and_then(|t| serde_json::from_str(&t).ok())
}

/// requeueRefused: the message goes back to the head of its queue, with the stopped work's
/// progress when the turn had acted.
pub fn requeue(store: &Store, item_id: i64, resume: Option<Value>) {
    let resume = match (resume, continuation(store, item_id)) {
        (Some(new), Some(old)) => {
            let steps = [
                old["workSteps"].as_str().unwrap_or(""),
                new["workSteps"].as_str().unwrap_or(""),
            ]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join("\n\n");
            let progress = [
                old["progress"].as_str().unwrap_or(""),
                new["progress"].as_str().unwrap_or(""),
            ]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join("\n\n");
            Some(json!({ "workSteps": tail(&steps, 6000), "progress": progress }))
        }
        (new, old) => new.or(old),
    };
    let _ = store.db().execute(
        "UPDATE queue SET state = 'pending', resume = ?2 WHERE id = ?1",
        rusqlite::params![item_id, resume.map(|r| r.to_string())],
    );
}

fn tail(s: &str, n: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    if units.len() <= n {
        return s.to_string();
    }
    String::from_utf16_lossy(&units[units.len() - n..])
}

/// The continuation block before a resumed message (delivery-content.ts).
pub fn continuation_prompt(resume: &Value, prompt: &str) -> String {
    let progress = resume["progress"].as_str().unwrap_or("");
    let steps = resume["workSteps"].as_str().unwrap_or("");
    let mut parts = vec![
        HANDOFF_START.to_string(),
        "The previous provider stopped after starting this task: it reached its usage limit or failed with an error.".into(),
        "Continue the unfinished task from the conversation and captured work steps. The request below is the original goal, not a new task. Do not repeat completed actions. Check the outcome of any interrupted action before you retry it. If the task is already complete, report the result.".into(),
    ];
    if !progress.is_empty() {
        parts.push("--- interrupted task progress ---".into());
        parts.push(tail(progress, 8000));
    }
    parts.push("--- captured work steps ---".into());
    parts.push(if steps.is_empty() {
        "Captured work steps are unavailable. Inspect the saved work before you repeat an action."
            .into()
    } else {
        steps.to_string()
    });
    parts.push("These excerpts can be incomplete. Read more history or inspect the saved work when needed.".into());
    parts.push(HANDOFF_END.into());
    format!("{}{CURRENT_MESSAGE_SEPARATOR}{prompt}", parts.join("\n\n"))
}

// ---- diagnostics (provider-diagnostics.ts) --------------------------------------------------

fn re(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).expect("valid pattern")
}

static GOOGLE_TIMED_QUOTA: LazyLock<regex::Regex> = LazyLock::new(|| {
    re(r"(?i)\b(?:individual|third-party) quota reached\b[\s\S]{0,200}?\bresets? in \d")
});
static BALANCE: LazyLock<regex::Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:credits?|balance|quota|billing)\b"));
static TRY_AGAIN: LazyLock<regex::Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:try again at|limit · resets)\b"));
static PLAN_LIMITS: LazyLock<Vec<regex::Regex>> = LazyLock::new(|| {
    [
        r"(?i)\bhit your (?:(?:session|daily|weekly|usage|plan|opus|sonnet|fable|\d+-hour) )*limit\b",
        r"(?i)\b(?:session|weekly) (?:usage )?limit\b.{0,80}\b(?:reached|resets?)\b",
        r"\b(?:GoUsageLimitError|Go usage limit exceeded)\b",
        r"(?i)\busage limit reached for \d+ ?hours?\b",
        r"(?i)\b(?:daily|weekly|monthly) limit exhausted\b",
        r"\bsubscription:free-usage-exhausted\b",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});
/// `\b(?:hit|reached) your (?:session|weekly|\d+-hour) (?!(?:spend|rate|context|tokens?|requests?)\b)[\w-]+ limit\b`,
/// with the lookahead checked on the captured word.
static NAMED_LIMIT: LazyLock<regex::Regex> = LazyLock::new(|| {
    re(r"(?i)\b(?:hit|reached) your (?:session|weekly|\d+-hour) ([\w-]+) limit\b")
});
static EXCLUDED_WORD: LazyLock<regex::Regex> =
    LazyLock::new(|| re(r"(?i)^(?:spend|rate|context|tokens?|requests?)\b"));

/// isBalanceDiagnostic.
pub fn is_balance_diagnostic(message: &str) -> bool {
    BALANCE.is_match(message)
}

/// isPlanLimitDiagnostic.
pub fn is_plan_limit_diagnostic(message: &str) -> bool {
    if GOOGLE_TIMED_QUOTA.is_match(message) {
        return true;
    }
    if is_balance_diagnostic(message) && !TRY_AGAIN.is_match(message) {
        return false;
    }
    PLAN_LIMITS.iter().any(|r| r.is_match(message)) || named_limit(message)
}

fn named_limit(message: &str) -> bool {
    // The regex crate has no lookahead: try each start, as the JS engine backtracks.
    let mut from = 0;
    while let Some(c) = NAMED_LIMIT.captures_at(message, from) {
        let whole = c.get(0).expect("match");
        if !EXCLUDED_WORD.is_match(&c[1]) {
            return true;
        }
        from = whole.start()
            + message[whole.start()..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
    }
    false
}

/// isSpentBalanceDiagnostic.
pub fn is_spent_balance_diagnostic(message: &str) -> bool {
    is_balance_diagnostic(message) && !is_plan_limit_diagnostic(message)
}

/// RESET_DELAY_UNIT: a unit is a whole run of letters (`(?![a-z])` in the original).
const RESET_DELAY_UNITS: &[&str] = &[
    "day", "days", "d", "hour", "hours", "hr", "hrs", "h", "minute", "minutes", "min", "mins", "m",
    "second", "seconds", "sec", "secs", "s",
];
static RESET_DELAY: LazyLock<regex::Regex> = LazyLock::new(|| re(r"(?i)\bresets? (?:in|after) "));
static RESET_DELAY_PART: LazyLock<regex::Regex> =
    LazyLock::new(|| re(r"(?i)^(\d+(?:\.\d+)?)\s*([a-z]+)"));
static RESET_DELAY_GAP: LazyLock<regex::Regex> = LazyLock::new(|| re(r"(?i)^,?\s*(?:and\s+)?"));
static PART: LazyLock<regex::Regex> = LazyLock::new(|| re(r"(?i)(\d+(?:\.\d+)?)\s*([a-z]+)"));

fn unit_ms(unit: &str) -> Option<f64> {
    let unit = unit.to_ascii_lowercase();
    if !RESET_DELAY_UNITS.contains(&unit.as_str()) {
        return None;
    }
    Some(match unit.as_bytes()[0] {
        b'd' => 86_400_000.0,
        b'h' => 3_600_000.0,
        b'm' => 60_000.0,
        _ => 1_000.0,
    })
}

/// The named delay after "resets in": parts like "2h 30m" or "1 hour and 5 minutes".
fn named_reset_delay(message: &str) -> Option<f64> {
    for found in RESET_DELAY.find_iter(message) {
        let mut rest = &message[found.end()..];
        let mut total = 0.0;
        let mut parts = 0;
        while let Some(c) = RESET_DELAY_PART.captures(rest) {
            let Some(unit) = unit_ms(&c[2]) else { break };
            total += c[1].parse::<f64>().unwrap_or(0.0) * unit;
            parts += 1;
            rest = &rest[c.get(0).expect("match").end()..];
            rest = &rest[RESET_DELAY_GAP.find(rest).map_or(0, |g| g.end())..];
        }
        if parts > 0 {
            return Some(total);
        }
    }
    None
}

static GOOGLE_QUOTA_RESET_DELAY: LazyLock<regex::Regex> =
    LazyLock::new(|| re(r"\bquotaResetDelay:((?:\d+(?:\.\d+)?[hms])+)(?:[^\w.]|$)"));
static GOOGLE_RETRY_DELAY: LazyLock<regex::Regex> =
    LazyLock::new(|| re(r"\bretryDelay:((?:\d+(?:\.\d+)?[hms])+)(?:[^\w.]|$)"));
static GOOGLE_RESET_STAMP: LazyLock<regex::Regex> =
    LazyLock::new(|| re(r"\bquotaResetTimeStamp:(\d{4}-\d\d-\d\dT[^\s\]]+)"));

/// durationMs over a Google duration such as "1h2m3s".
fn duration_ms(text: &str) -> f64 {
    PART.captures_iter(text)
        .map(|c| c[1].parse::<f64>().unwrap_or(0.0) * unit_ms(&c[2]).unwrap_or(0.0))
        .sum()
}

fn google_reset_delay_ms(message: &str) -> f64 {
    if let Some(c) = GOOGLE_QUOTA_RESET_DELAY.captures(message) {
        return duration_ms(&c[1]);
    }
    if let Some(stamp) = GOOGLE_RESET_STAMP
        .captures(message)
        .and_then(|c| chrono::DateTime::parse_from_rfc3339(&c[1]).ok())
    {
        return stamp.timestamp_millis() as f64 - now();
    }
    GOOGLE_RETRY_DELAY
        .captures(message)
        .map_or(0.0, |c| duration_ms(&c[1]))
}

/// providerResetDelayMs.
pub fn provider_reset_delay_ms(message: &str) -> Option<f64> {
    let delay = named_reset_delay(message).unwrap_or_else(|| google_reset_delay_ms(message));
    (delay > 0.0).then_some(delay)
}

/// The usage limit a failed turn's error names, for providers that do not report usage
/// (turn-lifecycle.ts: a plan-limit diagnostic holds the turn with the delay its text names).
pub fn limit_from_error(provider: &str, message: &str) -> Option<Option<f64>> {
    if !is_plan_limit_diagnostic(message) {
        return None;
    }
    let reports_usage = matches!(provider, "claude" | "codex");
    let delay = if reports_usage {
        None
    } else {
        provider_reset_delay_ms(message)
    };
    Some(delay.map(|d| ((now() + d + TEXT_RESET_MARGIN_MS) / 1000.0).ceil()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_limit_diagnostics() {
        assert!(is_plan_limit_diagnostic(
            "You've hit your session limit · resets 5pm"
        ));
        assert!(is_plan_limit_diagnostic(
            "You have reached your weekly Opus limit"
        ));
        assert!(!is_plan_limit_diagnostic(
            "You have reached your weekly rate limit"
        ));
        assert!(!is_plan_limit_diagnostic("Your credit balance is too low"));
        assert!(is_plan_limit_diagnostic("Usage limit reached for 5 hours"));
        assert!(is_spent_balance_diagnostic(
            "Your credit balance is too low"
        ));
    }

    #[test]
    fn reset_delays() {
        assert_eq!(
            provider_reset_delay_ms("quota reached, resets in 2h 30m"),
            Some(9_000_000.0)
        );
        assert_eq!(
            provider_reset_delay_ms("resets after 45 seconds"),
            Some(45_000.0)
        );
        assert_eq!(
            provider_reset_delay_ms("quotaResetDelay:1h2m3s]"),
            Some(3_723_000.0)
        );
        assert_eq!(provider_reset_delay_ms("no reset named"), None);
    }

    #[test]
    fn spent_windows() {
        let later = now() / 1000.0 + 3600.0;
        let usage = json!({ "limits": [
            { "primary": { "usedPercent": 100, "resetsAt": later }, "secondary": { "usedPercent": 40, "resetsAt": later + 99.0 } }
        ]});
        assert_eq!(spent_window_reset(&usage), Some(later));
        assert_eq!(spent_window_reset(&json!({ "limits": [] })), None);
    }

    #[test]
    fn continuation_block() {
        let text = continuation_prompt(
            &json!({ "progress": "", "workSteps": "› shell ls" }),
            "faça",
        );
        assert!(text.starts_with(HANDOFF_START));
        assert!(text.ends_with("--- current message ---\nfaça"));
        assert!(text.contains("› shell ls"));
    }
}
