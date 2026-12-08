//! Server settings from Configurações do servidor, ported from OpenBot's preference stores:
//! HostTurnLimitsPreferenceStore, HostAgentLimitPreferenceStore, MemoryReviewPreferenceStore,
//! SkillLearningPreferenceStore, BrowsingMemoryPreferenceStore, RemoteChatContentPreferenceStore,
//! PromptCacheTtlPreferenceStore, ClaudeUserSetupPreferenceStore,
//! CacheExpiryCompactionPreferenceStore, ClaudeCompactWindowPreferenceStore and
//! ContextCompactionSizesPreferenceStore, with the parsers and errors of host-admin-handlers.ts.
//!
//! The turn limit caps the turns the whole server runs at once (TurnSlots); the agent task limit
//! is the default for agents without their own; the agent limit caps how many agents exist.

use crate::ob::Ob;
use crate::store::Store;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock};

const TURN_LIMITS: &str = "host-turn-limits";
const AGENT_LIMIT: &str = "host-agent-limit";
const MEMORY_REVIEW: &str = "memory-review";
const SKILL_LEARNING: &str = "skill-learning";
const BROWSING_MEMORY: &str = "browsing-memory";
const REMOTE_CHAT_CONTENT: &str = "remote-chat-content";
const PROMPT_CACHE_TTL: &str = "prompt-cache-ttl";
const CLAUDE_USER_SETUP: &str = "claude-user-setup";
const CACHE_EXPIRY_COMPACTION: &str = "cache-expiry-compaction";
const CLAUDE_COMPACT_WINDOW: &str = "claude-compact-window";
const COMPACTION_SIZES: &str = "context-compaction-sizes";

/// HOST_TURN_LIMIT_MAX, HOST_AGENT_TASK_LIMIT_MAX, AGENT_TASK_LIMIT_DEFAULT.
const TURN_LIMIT_MAX: i64 = 128;
const AGENT_TASK_LIMIT_MAX: i64 = 64;
pub const AGENT_TASK_LIMIT_DEFAULT: i64 = 4;
/// HOST_AGENT_LIMIT_DEFAULT, HOST_AGENT_LIMIT_MAX (INPUT_LIMITS.hostAgents).
pub const AGENT_LIMIT_DEFAULT: i64 = 100;
pub const AGENT_LIMIT_MAX: i64 = 500;
const MEMORY_REVIEW_INTERVALS: [i64; 4] = [0, 10, 20, 40];
const MEMORY_REVIEW_DEFAULT: i64 = 20;
const SKILL_LEARNING_MODES: [&str; 3] = ["automatic", "ask", "off"];
const PROMPT_CACHE_TTLS: [&str; 2] = ["5m", "1h"];
/// CLAUDE_COMPACT_WINDOW_MIN_TOKENS / MAX_TOKENS, DEFAULT_CLAUDE_COMPACT_WINDOW,
/// DEFAULT_CONTEXT_COMPACTION_SIZE.
const COMPACT_MIN: i64 = 100_000;
const COMPACT_MAX: i64 = 1_000_000;
const CLAUDE_COMPACT_DEFAULT: i64 = 200_000;
const COMPACTION_SIZE_DEFAULT: i64 = 200_000;
/// CONTEXT_COMPACTION_SIZE_PROVIDERS.
const COMPACTION_PROVIDERS: [&str; 8] = [
    "claude",
    "codex",
    "opencode",
    "antigravity",
    "pi",
    "inception",
    "deepseek",
    "openrouter",
];

const TURN_LIMIT_INVALID: &str = "Invalid turn limit.";
const AGENT_LIMIT_INVALID: &str = "Invalid agent limit.";
const MEMORY_REVIEW_REQUIRED: &str = "Memory review interval is required.";
const SKILL_LEARNING_REQUIRED: &str = "Skill learning mode is required.";
const BROWSING_MEMORY_REQUIRED: &str = "Browsing memory setting is required.";
/// error.team.remoteChatContentRequired.
const REMOTE_CHAT_CONTENT_REQUIRED: &str = "The remote content setting must be on or off.";
const PROMPT_CACHE_REQUIRED: &str = "Prompt cache time is required.";
const CLAUDE_USER_SETUP_INVALID: &str = "Invalid Claude setup setting.";
const CACHE_EXPIRY_INVALID: &str = "Invalid cache expiry compaction setting.";
const COMPACTION_SIZE_INVALID: &str = "Invalid context compaction size.";

/// integerInRange: a safe integer from `min` to `max`.
fn integer_in(v: &Value, min: i64, max: i64) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n >= min as f64 && n <= max as f64).then_some(n as i64)
}

fn is_turn_limit(v: &Value) -> bool {
    v == "unlimited" || integer_in(v, 1, TURN_LIMIT_MAX).is_some()
}

fn is_agent_task_limit(v: &Value) -> bool {
    integer_in(v, 1, AGENT_TASK_LIMIT_MAX).is_some()
}

/// isClaudeCompactWindowTokens: null or 100k to 1M.
fn is_compact_tokens(v: &Value) -> bool {
    v.is_null() || integer_in(v, COMPACT_MIN, COMPACT_MAX).is_some()
}

/// The saved preference, when it is version 1 (PreferenceStore's decode).
fn saved(store: &Store, key: &str) -> Option<Value> {
    saved_in(&store.db(), key).ok().flatten()
}

fn saved_in(db: &rusqlite::Connection, key: &str) -> rusqlite::Result<Option<Value>> {
    Ok(Store::setting_in(db, key)?
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object() && v["version"] == 1))
}

fn save(store: &Store, key: &str, mut value: Value) {
    if let Some(o) = value.as_object_mut() {
        o.insert("version".into(), json!(1));
    }
    store.set_setting(key, &value.to_string());
}

fn saved_bool(store: &Store, key: &str, default: bool) -> bool {
    saved(store, key)
        .and_then(|v| v["enabled"].as_bool())
        .unwrap_or(default)
}

// ---- turn limits ---------------------------------------------------------------------------

/// The turn limits the scheduler reads without the database: (turnLimit, agentTaskLimit).
static LIMITS: Mutex<Option<(Value, Value)>> = Mutex::new(None);

fn read_limits(store: &Store) -> (Value, Value) {
    let v = saved(store, TURN_LIMITS).unwrap_or(Value::Null);
    let turn = Some(v["turnLimit"].clone())
        .filter(is_turn_limit)
        .unwrap_or(Value::Null);
    let tasks = Some(v["agentTaskLimit"].clone())
        .filter(is_agent_task_limit)
        .unwrap_or(Value::Null);
    (turn, tasks)
}

fn limits() -> (Value, Value) {
    LIMITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or((Value::Null, Value::Null))
}

/// The app's database, for the settings that providers read when a turn starts.
static STORE: OnceLock<Arc<Store>> = OnceLock::new();

/// Loads the saved limits once at startup.
pub fn load(store: &Arc<Store>) {
    *LIMITS.lock().unwrap_or_else(|e| e.into_inner()) = Some(read_limits(store));
    let _ = STORE.set(store.clone());
}

/// MemoryHold.turnLimit: how many turns the server runs at once, or None for no limit. OpenRust
/// has no host memory sampler, so without a choice there is no limit.
pub fn turn_limit() -> Option<usize> {
    limits().0.as_u64().map(|n| n as usize)
}

/// HostTurnLimitsPreferenceStore.agentTaskLimit: the default task limit of agents.
pub fn agent_task_limit() -> i64 {
    limits().1.as_i64().unwrap_or(AGENT_TASK_LIMIT_DEFAULT)
}

fn turn_limits() -> Value {
    let (turn, tasks) = limits();
    json!({
        "turnLimit": turn,
        "agentTaskLimit": tasks,
        "automaticTurnLimit": null,
        "defaultAgentTaskLimit": AGENT_TASK_LIMIT_DEFAULT,
    })
}

/// parseHostTurnLimitsInput.
fn parse_turn_limits(p: &Value) -> Result<(Value, Value), String> {
    if !p.is_object() {
        return Err(TURN_LIMIT_INVALID.into());
    }
    let turn = p.get("turnLimit").cloned().unwrap_or(Value::Null);
    let tasks = p.get("agentTaskLimit").cloned().unwrap_or(Value::Null);
    if (!turn.is_null() && !is_turn_limit(&turn))
        || (!tasks.is_null() && !is_agent_task_limit(&tasks))
    {
        return Err(TURN_LIMIT_INVALID.into());
    }
    let whole = |v: Value| v.as_f64().map(|n| json!(n as i64)).unwrap_or(v);
    Ok((whole(turn), whole(tasks)))
}

/// set, then AgentService.turnLimitsChanged: every lane may start again.
fn set_turn_limits(ob: &Ob, p: &Value) -> Result<Value, String> {
    let (turn, tasks) = parse_turn_limits(p)?;
    save(
        &ob.store,
        TURN_LIMITS,
        json!({ "turnLimit": turn, "agentTaskLimit": tasks }),
    );
    *LIMITS.lock().unwrap_or_else(|e| e.into_inner()) = Some((turn, tasks));
    ob.rt.changed();
    ob.event(json!({ "type": "host-turn-limits-changed" }));
    Ok(turn_limits())
}

// ---- agent limit ---------------------------------------------------------------------------

fn saved_agent_limit(store: &Store) -> Option<i64> {
    saved(store, AGENT_LIMIT).and_then(|v| integer_in(&v["limit"], 1, AGENT_LIMIT_MAX))
}

/// HostAgentLimitPreferenceStore.agentLimit.
pub fn agent_limit(store: &Store) -> i64 {
    saved_agent_limit(store).unwrap_or(AGENT_LIMIT_DEFAULT)
}

pub(crate) fn agent_limit_in(db: &rusqlite::Connection) -> rusqlite::Result<i64> {
    Ok(saved_in(db, AGENT_LIMIT)?
        .and_then(|v| integer_in(&v["limit"], 1, AGENT_LIMIT_MAX))
        .unwrap_or(AGENT_LIMIT_DEFAULT))
}

fn agent_limit_snapshot(store: &Store) -> Value {
    json!({
        "limit": saved_agent_limit(store),
        "defaultLimit": AGENT_LIMIT_DEFAULT,
        "agentCount": store.agents().len(),
    })
}

/// parseHostAgentLimitInput.
fn set_agent_limit(store: &Store, p: &Value) -> Result<Value, String> {
    let limit = match p.get("limit") {
        Some(Value::Null) => None,
        Some(v) => Some(integer_in(v, 1, AGENT_LIMIT_MAX).ok_or(AGENT_LIMIT_INVALID)?),
        None => return Err(AGENT_LIMIT_INVALID.into()),
    };
    save(store, AGENT_LIMIT, json!({ "limit": limit }));
    Ok(agent_limit_snapshot(store))
}

// ---- memory review, skill learning, browsing memory, remote chat content --------------------

/// MemoryReviewPreferenceStore.get().interval.
pub fn memory_review_interval(store: &Store) -> i64 {
    saved(store, MEMORY_REVIEW)
        .and_then(|v| v["interval"].as_i64())
        .filter(|n| MEMORY_REVIEW_INTERVALS.contains(n))
        .unwrap_or(MEMORY_REVIEW_DEFAULT)
}

fn memory_review(interval: i64) -> Value {
    json!({ "interval": interval, "choices": MEMORY_REVIEW_INTERVALS })
}

/// parseMemoryReviewCount, then parseMemoryReviewPreference.
fn set_memory_review(store: &Store, p: &Value) -> Result<Value, String> {
    let interval = integer_in(p, 0, (1i64 << 53) - 1)
        .filter(|n| MEMORY_REVIEW_INTERVALS.contains(n))
        .ok_or(MEMORY_REVIEW_REQUIRED)?;
    save(store, MEMORY_REVIEW, json!({ "interval": interval }));
    Ok(memory_review(interval))
}

/// SkillLearningPreferenceStore.get().mode.
pub fn skill_learning_mode(store: &Store) -> String {
    saved(store, SKILL_LEARNING)
        .and_then(|v| v["mode"].as_str().map(str::to_string))
        .filter(|m| SKILL_LEARNING_MODES.contains(&m.as_str()))
        .unwrap_or_else(|| SKILL_LEARNING_MODES[0].to_string())
}

fn skill_learning(mode: &str) -> Value {
    json!({ "mode": mode, "choices": SKILL_LEARNING_MODES })
}

/// parseSkillLearningText, then isSkillLearningMode.
fn set_skill_learning(store: &Store, p: &Value) -> Result<Value, String> {
    let mode = p
        .as_str()
        .filter(|m| SKILL_LEARNING_MODES.contains(m))
        .ok_or(SKILL_LEARNING_REQUIRED)?;
    save(store, SKILL_LEARNING, json!({ "mode": mode }));
    Ok(skill_learning(mode))
}

/// BrowsingMemoryPreferenceStore.get().enabled: off until the person turns it on.
pub fn browsing_memory(store: &Store) -> bool {
    saved_bool(store, BROWSING_MEMORY, false)
}

/// RemoteChatContentPreferenceStore.get().enabled: on by default.
pub fn remote_chat_content(store: &Store) -> bool {
    saved_bool(store, REMOTE_CHAT_CONTENT, true)
}

/// A setting that is on or off, saved as `{ version: 1, enabled }`.
fn set_enabled(store: &Store, key: &str, p: &Value, error: &str) -> Result<Value, String> {
    let enabled = p.as_bool().ok_or(error)?;
    save(store, key, json!({ "enabled": enabled }));
    Ok(json!({ "enabled": enabled }))
}

// ---- prompt cache, Claude setup, cache expiry compaction -----------------------------------

/// PromptCacheTtlPreferenceStore.get().ttl.
pub fn prompt_cache_ttl(store: &Store) -> String {
    saved(store, PROMPT_CACHE_TTL)
        .and_then(|v| v["ttl"].as_str().map(str::to_string))
        .filter(|t| PROMPT_CACHE_TTLS.contains(&t.as_str()))
        .unwrap_or_else(|| PROMPT_CACHE_TTLS[0].to_string())
}

/// parsePromptCacheTtl.
fn set_prompt_cache_ttl(store: &Store, p: &Value) -> Result<Value, String> {
    let ttl = p
        .as_str()
        .filter(|t| PROMPT_CACHE_TTLS.contains(t))
        .ok_or(PROMPT_CACHE_REQUIRED)?;
    save(store, PROMPT_CACHE_TTL, json!({ "ttl": ttl }));
    Ok(json!({ "ttl": ttl }))
}

/// ClaudeUserSetupPreferenceStore: Claude Code reads the person's own setup. Off by default.
pub fn claude_user_setup(store: &Store) -> bool {
    saved_bool(store, CLAUDE_USER_SETUP, false)
}

/// CacheExpiryCompactionPreferenceStore: on by default.
pub fn cache_expiry_compaction(store: &Store) -> bool {
    saved_bool(store, CACHE_EXPIRY_COMPACTION, true)
}

/// claudeSettingSources: Claude Code reads the person's own setup only when the server allows it,
/// and the workspace's settings unless the agent works only in its workspace.
pub fn claude_setting_sources(workspace_only: bool) -> String {
    let user = STORE.get().is_some_and(|s| claude_user_setup(s));
    let mut sources: Vec<&str> = if user { vec!["user"] } else { vec![] };
    if !workspace_only {
        sources.extend(["project", "local"]);
    }
    sources.join(",")
}

/// The variables the server sets for a provider (Configurações do servidor > Provedores).
pub fn provider_variables(provider: &str) -> Vec<(String, String)> {
    STORE
        .get()
        .map(|s| crate::server_admin::resolve(s, provider))
        .unwrap_or_default()
}

/// claudeAgentEnvironment: the hour-long prompt cache and the size at which Claude compacts.
pub fn claude_environment() -> Vec<(&'static str, String)> {
    let Some(store) = STORE.get() else {
        return vec![];
    };
    let mut env = vec![];
    if prompt_cache_ttl(store) == "1h" {
        env.push(("ENABLE_PROMPT_CACHING_1H", "1".to_string()));
    }
    if let Some(tokens) = claude_compact_window(store) {
        env.push(("CLAUDE_CODE_AUTO_COMPACT_WINDOW", tokens.to_string()));
    }
    env
}

// ---- context compaction sizes ---------------------------------------------------------------

/// ClaudeCompactWindowPreferenceStore.get().tokens.
fn claude_compact_window(store: &Store) -> Option<i64> {
    match saved(store, CLAUDE_COMPACT_WINDOW) {
        Some(v) if is_compact_tokens(&v["tokens"]) => v["tokens"].as_i64(),
        _ => Some(CLAUDE_COMPACT_DEFAULT),
    }
}

/// decodeSavedSizes: the sizes saved for the other providers.
fn saved_sizes(store: &Store) -> serde_json::Map<String, Value> {
    let Some(v) = saved(store, COMPACTION_SIZES) else {
        return serde_json::Map::new();
    };
    v["sizes"]
        .as_object()
        .map(|sizes| {
            sizes
                .iter()
                .filter(|(p, t)| {
                    *p != "claude"
                        && COMPACTION_PROVIDERS.contains(&p.as_str())
                        && is_compact_tokens(t)
                })
                .map(|(p, t)| (p.clone(), t.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// ContextCompactionSizesControl.size: the size at which the provider's context compacts.
pub fn compaction_size(store: &Store, provider: &str) -> Option<i64> {
    if provider == "claude" {
        return claude_compact_window(store);
    }
    if !COMPACTION_PROVIDERS.contains(&provider) {
        return None;
    }
    match saved_sizes(store).get(provider) {
        None => Some(COMPACTION_SIZE_DEFAULT),
        Some(t) => t.as_i64(),
    }
}

fn compaction_sizes(store: &Store) -> Value {
    let sizes: Vec<Value> = COMPACTION_PROVIDERS
        .iter()
        .map(|p| json!({ "provider": p, "tokens": compaction_size(store, p) }))
        .collect();
    json!({ "sizes": sizes })
}

/// decodeContextCompactionSizeUpdate, then ContextCompactionSizesControl.set.
fn set_compaction_size(store: &Store, p: &Value) -> Result<Value, String> {
    let provider = p["provider"]
        .as_str()
        .filter(|v| p.is_object() && COMPACTION_PROVIDERS.contains(v))
        .ok_or(COMPACTION_SIZE_INVALID)?;
    let tokens = p.get("tokens").cloned().unwrap_or(Value::Bool(false));
    if !is_compact_tokens(&tokens) {
        return Err(COMPACTION_SIZE_INVALID.into());
    }
    let tokens = tokens
        .as_f64()
        .map(|n| json!(n as i64))
        .unwrap_or(Value::Null);
    if provider == "claude" {
        save(store, CLAUDE_COMPACT_WINDOW, json!({ "tokens": tokens }));
    } else {
        let mut sizes = saved_sizes(store);
        sizes.insert(provider.to_string(), tokens);
        save(store, COMPACTION_SIZES, json!({ "sizes": sizes }));
    }
    Ok(compaction_sizes(store))
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    let store = &*ob.store;
    Some(match channel {
        "host-admin:get-turn-limits" => Ok(turn_limits()),
        "host-admin:set-turn-limits" => set_turn_limits(ob, p),
        "host-admin:get-agent-limit" => Ok(agent_limit_snapshot(store)),
        "host-admin:set-agent-limit" => set_agent_limit(store, p),
        "host-admin:get-memory-review" => Ok(memory_review(memory_review_interval(store))),
        "host-admin:set-memory-review" => set_memory_review(store, p),
        "host-admin:get-skill-learning" => Ok(skill_learning(&skill_learning_mode(store))),
        "host-admin:set-skill-learning" => set_skill_learning(store, p),
        "host-admin:get-browsing-memory" => Ok(json!({ "enabled": browsing_memory(store) })),
        "host-admin:set-browsing-memory" => {
            set_enabled(store, BROWSING_MEMORY, p, BROWSING_MEMORY_REQUIRED)
        }
        "host-admin:remote-chat-content" => Ok(json!({ "enabled": remote_chat_content(store) })),
        "host-admin:set-remote-chat-content" => {
            set_enabled(store, REMOTE_CHAT_CONTENT, p, REMOTE_CHAT_CONTENT_REQUIRED)
        }
        "host-admin:get-prompt-cache-ttl" => Ok(json!({ "ttl": prompt_cache_ttl(store) })),
        "host-admin:set-prompt-cache-ttl" => set_prompt_cache_ttl(store, p),
        "host-admin:get-claude-user-setup" => Ok(json!({ "enabled": claude_user_setup(store) })),
        "host-admin:set-claude-user-setup" => {
            set_enabled(store, CLAUDE_USER_SETUP, p, CLAUDE_USER_SETUP_INVALID)
        }
        "host-admin:get-cache-expiry-compaction" => {
            Ok(json!({ "enabled": cache_expiry_compaction(store) }))
        }
        "host-admin:set-cache-expiry-compaction" => {
            set_enabled(store, CACHE_EXPIRY_COMPACTION, p, CACHE_EXPIRY_INVALID)
        }
        "host-admin:get-context-compaction-sizes" => Ok(compaction_sizes(store)),
        "host-admin:set-context-compaction-size" => set_compaction_size(store, p),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::memory()
    }

    #[test]
    fn turn_limits_parse() {
        assert_eq!(
            parse_turn_limits(&json!({ "turnLimit": "unlimited", "agentTaskLimit": 8 })),
            Ok((json!("unlimited"), json!(8)))
        );
        assert_eq!(
            parse_turn_limits(&json!({})),
            Ok((Value::Null, Value::Null))
        );
        for bad in [
            json!(null),
            json!({ "turnLimit": 0 }),
            json!({ "turnLimit": 129 }),
            json!({ "turnLimit": 2.5 }),
            json!({ "agentTaskLimit": 65 }),
            json!({ "turnLimit": "none" }),
        ] {
            assert_eq!(
                parse_turn_limits(&bad),
                Err(TURN_LIMIT_INVALID.to_string()),
                "{bad}"
            );
        }
    }

    #[test]
    fn settings_round_trip() {
        let s = store();
        assert_eq!(agent_limit(&s), 100);
        assert_eq!(
            set_agent_limit(&s, &json!({ "limit": 3 })).map(|v| v["limit"].clone()),
            Ok(json!(3))
        );
        assert_eq!(agent_limit(&s), 3);
        assert_eq!(
            set_agent_limit(&s, &json!({ "limit": 501 })),
            Err(AGENT_LIMIT_INVALID.to_string())
        );
        assert_eq!(
            set_agent_limit(&s, &json!({})),
            Err(AGENT_LIMIT_INVALID.to_string())
        );
        set_agent_limit(&s, &json!({ "limit": null })).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(agent_limit(&s), 100);

        assert_eq!(memory_review_interval(&s), 20);
        assert_eq!(
            set_memory_review(&s, &json!(15)),
            Err(MEMORY_REVIEW_REQUIRED.to_string())
        );
        assert_eq!(set_memory_review(&s, &json!(40)), Ok(memory_review(40)));
        assert_eq!(memory_review_interval(&s), 40);

        assert_eq!(skill_learning_mode(&s), "automatic");
        assert_eq!(
            set_skill_learning(&s, &json!("never")),
            Err(SKILL_LEARNING_REQUIRED.to_string())
        );
        set_skill_learning(&s, &json!("ask")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(skill_learning_mode(&s), "ask");

        assert!(!browsing_memory(&s) && remote_chat_content(&s) && cache_expiry_compaction(&s));
        assert_eq!(
            set_enabled(
                &s,
                REMOTE_CHAT_CONTENT,
                &json!("no"),
                REMOTE_CHAT_CONTENT_REQUIRED
            ),
            Err(REMOTE_CHAT_CONTENT_REQUIRED.to_string())
        );
        set_enabled(
            &s,
            REMOTE_CHAT_CONTENT,
            &json!(false),
            REMOTE_CHAT_CONTENT_REQUIRED,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(!remote_chat_content(&s));

        assert_eq!(prompt_cache_ttl(&s), "5m");
        assert_eq!(
            set_prompt_cache_ttl(&s, &json!("2h")),
            Err(PROMPT_CACHE_REQUIRED.to_string())
        );
        set_prompt_cache_ttl(&s, &json!("1h")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(prompt_cache_ttl(&s), "1h");
    }

    #[test]
    fn compaction_sizes_by_provider() {
        let s = store();
        assert_eq!(compaction_size(&s, "claude"), Some(200_000));
        assert_eq!(compaction_size(&s, "codex"), Some(200_000));
        assert_eq!(compaction_size(&s, "gemini"), None);
        let after = set_compaction_size(&s, &json!({ "provider": "codex", "tokens": null }))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            after["sizes"][1],
            json!({ "provider": "codex", "tokens": null })
        );
        set_compaction_size(&s, &json!({ "provider": "claude", "tokens": 400_000 }))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(compaction_size(&s, "claude"), Some(400_000));
        assert_eq!(compaction_size(&s, "pi"), Some(200_000));
        for bad in [
            json!({ "provider": "codex", "tokens": 99_999 }),
            json!({ "provider": "codex" }),
            json!({ "provider": "gemini", "tokens": null }),
            json!("codex"),
        ] {
            assert_eq!(
                set_compaction_size(&s, &bad),
                Err(COMPACTION_SIZE_INVALID.to_string()),
                "{bad}"
            );
        }
    }
}
