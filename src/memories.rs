//! Agent memories: a port of OpenBot's MemoryStore and AgentMemoryStore (memory-store.ts,
//! agent-memory-store.ts, agent-memory-selection.ts), the memory tools of AgentMemories
//! (agent-memories.ts, memory-tool-inputs.ts), the memory lines of developer-instructions.ts,
//! the agent memory limit preference and the IPC handlers in memory-handlers.ts.
//!
//! OpenBot keeps a tool's change in memory until the turn ends. Here the tools run in the
//! `openrust mcp` helper process, so a staged change waits in `openrust_memory_pending` until the
//! agent's turn ends: it is committed when the turn completes and dropped otherwise. An agent
//! runs one turn at a time, so an agent's staged rows belong to its current turn.

use crate::store::{Agent, Store};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS projection_agent_memories (
    memory_id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL,
    text TEXT NOT NULL,
    normalized_text TEXT NOT NULL,
    origin TEXT NOT NULL CHECK(origin IN ('automatic', 'manual')),
    source_turn_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_event_sequence INTEGER NOT NULL,
    site TEXT CHECK(site IS NULL OR length(site) BETWEEN 1 AND 253),
    UNIQUE(agent_id, normalized_text)
);
CREATE INDEX IF NOT EXISTS agent_memories_agent
    ON projection_agent_memories(agent_id, updated_at DESC, memory_id);
CREATE INDEX IF NOT EXISTS agent_memories_site
    ON projection_agent_memories(agent_id, site) WHERE site IS NOT NULL;
CREATE TABLE IF NOT EXISTS agent_memory_selections (
    memory_id TEXT PRIMARY KEY REFERENCES projection_agent_memories(memory_id) ON DELETE CASCADE,
    inclusion TEXT NOT NULL DEFAULT 'searchable' CHECK(inclusion IN ('essential', 'searchable')),
    user_controlled INTEGER NOT NULL DEFAULT 0 CHECK(user_controlled IN (0, 1)),
    revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0)
);
CREATE VIRTUAL TABLE IF NOT EXISTS agent_memory_search USING fts5(
    text, content='projection_agent_memories', content_rowid='rowid', tokenize='unicode61'
);
CREATE TRIGGER IF NOT EXISTS agent_memory_insert AFTER INSERT ON projection_agent_memories BEGIN
    INSERT INTO agent_memory_selections(memory_id) VALUES (new.memory_id);
    INSERT INTO agent_memory_search(rowid, text) VALUES (new.rowid, new.text);
END;
CREATE TRIGGER IF NOT EXISTS agent_memory_update AFTER UPDATE ON projection_agent_memories BEGIN
    INSERT INTO agent_memory_search(agent_memory_search, rowid, text) VALUES ('delete', old.rowid, old.text);
    INSERT INTO agent_memory_search(rowid, text) VALUES (new.rowid, new.text);
    UPDATE agent_memory_selections SET revision = revision + 1 WHERE memory_id = new.memory_id;
END;
CREATE TRIGGER IF NOT EXISTS agent_memory_delete AFTER DELETE ON projection_agent_memories BEGIN
    INSERT INTO agent_memory_search(agent_memory_search, rowid, text) VALUES ('delete', old.rowid, old.text);
END;
CREATE TABLE IF NOT EXISTS openrust_memory_pending (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id TEXT NOT NULL,
    call_id TEXT NOT NULL,
    mutation TEXT NOT NULL,
    UNIQUE(agent_id, call_id)
);
"#;

/// AGENT_MEMORY_CONTEXT_BUDGET_BYTES.
pub const BUDGET: usize = 8192;
/// INPUT_LIMITS.agentMemoryText.
const TEXT_LIMIT: usize = 500;
/// INPUT_LIMITS.identifier.
const ID_LIMIT: usize = 128;
/// AGENT_MEMORY_LIMITS and DEFAULT_AGENT_MEMORY_LIMIT.
const LIMITS: [i64; 4] = [64, 128, 256, 512];
const DEFAULT_LIMIT: i64 = 256;
const LIMIT_KEY: &str = "agent-memory-limit";
const SITE_MAX: usize = 253;
const NO_ID: &str = "00000000-0000-0000-0000-000000000000";

const GONE: &str = "This memory no longer exists.";
const TEXT_REQUIRED: &str = "Memory text is required.";
const TEXT_TOO_LONG: &str = "Memory text is too long.";
const CONFLICT: &str = "The memory changed. Reload it and try again.";
const USER_CONTROLLED: &str = "The user controls this memory selection. Keep the user's choice.";
const ESSENTIAL_BUDGET: &str = "The essential memories exceed the prompt limit. Set an entry to search when needed, then try again.";
const SEARCH_QUERY: &str = "Enter one or more search words, up to 256 characters.";
const OPERATION_FAILED: &str = "The memory operation failed. Try again.";
const MEMORY_OFF: &str = "OpenRust memory is off for you, so this tool does not work. Use a connected memory app instead, or tell the user that they can turn on OpenRust memory in your settings.";

/// The tools that work only while the agent's memory is on (AGENT_MEMORY_TOOLS).
pub const TOOLS: [&str; 5] = [
    "search_memories",
    "list_memories",
    "set_memory_inclusion",
    "remember",
    "forget_memory",
];

static STORE: OnceLock<Arc<Store>> = OnceLock::new();

/// Gives the prompt builder the app's store.
pub fn init(store: Arc<Store>) {
    let _ = STORE.set(store.clone());
    let _ = store
        .db()
        .execute("DELETE FROM openrust_memory_pending", []);
}

// ---- errors ----------------------------------------------------------------------

/// AgentMemorySelectionError (its message reaches the agent) or any other failure.
#[derive(Debug)]
pub enum MemErr {
    Selection(&'static str),
    Other(String),
}

impl MemErr {
    pub fn message(&self) -> String {
        match self {
            MemErr::Selection(m) => m.to_string(),
            MemErr::Other(m) => m.clone(),
        }
    }
}

impl From<rusqlite::Error> for MemErr {
    fn from(e: rusqlite::Error) -> Self {
        MemErr::Other(e.to_string())
    }
}

type R<T> = Result<T, MemErr>;

fn other(m: impl Into<String>) -> MemErr {
    MemErr::Other(m.into())
}

// ---- records ---------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    pub id: String,
    pub text: String,
    pub origin: String,
    pub source_turn_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub site: Option<String>,
}

impl Memory {
    /// AgentMemory: the entry with its agentId.
    pub fn json(&self, agent_id: &str) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), json!(self.id));
        m.insert("text".into(), json!(self.text));
        m.insert("origin".into(), json!(self.origin));
        m.insert("sourceTurnId".into(), json!(self.source_turn_id));
        m.insert("createdAt".into(), json!(self.created_at));
        m.insert("updatedAt".into(), json!(self.updated_at));
        if let Some(site) = &self.site {
            m.insert("site".into(), json!(site));
        }
        m.insert("agentId".into(), json!(agent_id));
        Value::Object(m)
    }

    /// The fields the essential-memory prompt carries.
    fn ctx(&self) -> Value {
        ctx(&self.id, &self.text, &self.origin, self.site.as_deref())
    }
}

fn ctx(id: &str, text: &str, origin: &str, site: Option<&str>) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(id));
    m.insert("text".into(), json!(text));
    m.insert("origin".into(), json!(origin));
    if let Some(site) = site.filter(|s| !s.is_empty()) {
        m.insert("site".into(), json!(site));
    }
    Value::Object(m)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    pub memory_id: String,
    pub inclusion: String,
    pub user_controlled: bool,
    pub revision: i64,
}

impl Selection {
    fn json(&self) -> Value {
        json!({ "memoryId": self.memory_id, "inclusion": self.inclusion, "userControlled": self.user_controlled, "revision": self.revision })
    }
}

/// A selection change: inclusion is essential, searchable or automatic.
#[derive(Clone, Debug)]
pub struct Change {
    pub memory_id: String,
    pub inclusion: String,
    pub expected_revision: i64,
}

/// serializeEssentialMemories.
pub fn serialize_essential(entries: &[Value]) -> String {
    format!(
        "<agent_memories count=\"{}\">\n{}\n</agent_memories>",
        entries.len(),
        Value::Array(entries.to_vec())
    )
}

/// essentialMemoryBytes.
fn essential_bytes(entries: &[Value]) -> usize {
    serialize_essential(entries).len()
}

fn js_len(s: &str) -> usize {
    crate::js::len(s)
}

fn now_iso() -> String {
    crate::ob::iso(crate::store::now_ms())
}

fn parse_ms(iso: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(iso)
        .ok()
        .map(|d| d.timestamp_millis())
}

/// Runs `f` in a savepoint: every write lands, or none does.
fn tx<T>(c: &Connection, f: impl FnOnce() -> R<T>) -> R<T> {
    static N: AtomicU64 = AtomicU64::new(0);
    let name = format!("memory_{}", N.fetch_add(1, Ordering::Relaxed));
    c.execute_batch(&format!("SAVEPOINT {name}"))?;
    match f() {
        Ok(v) => {
            c.execute_batch(&format!("RELEASE {name}"))?;
            Ok(v)
        }
        Err(e) => {
            let _ = c.execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}"));
            Err(e)
        }
    }
}

// ---- limit preference ------------------------------------------------------------

/// The saved agent memory limit (AgentMemoryLimitPreferenceStore).
pub fn limit(c: &Connection) -> i64 {
    c.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        [LIMIT_KEY],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    .filter(|v| v["version"] == 1)
    .and_then(|v| v["limit"].as_i64())
    .filter(|n| LIMITS.contains(n))
    .unwrap_or(DEFAULT_LIMIT)
}

fn host_limit(limit: i64) -> Value {
    json!({ "limit": limit, "choices": LIMITS })
}

// ---- memory store ----------------------------------------------------------------

const COLS: &str = "memory_id, text, origin, source_turn_id, created_at, updated_at, site";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Memory> {
    Ok(Memory {
        id: r.get(0)?,
        text: r.get(1)?,
        origin: r.get(2)?,
        source_turn_id: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
        site: r.get::<_, Option<String>>(6)?.filter(|s| !s.is_empty()),
    })
}

pub fn list(c: &Connection, agent: &str) -> R<Vec<Memory>> {
    let mut st = c.prepare_cached(&format!(
        "SELECT {COLS} FROM projection_agent_memories WHERE agent_id = ?1 ORDER BY updated_at DESC, memory_id"
    ))?;
    let rows = st
        .query_map([agent], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get(c: &Connection, agent: &str, id: &str) -> R<Option<Memory>> {
    Ok(c.query_row(
        &format!(
            "SELECT {COLS} FROM projection_agent_memories WHERE agent_id = ?1 AND memory_id = ?2"
        ),
        [agent, id],
        row,
    )
    .optional()?)
}

pub fn count(c: &Connection, agent: &str) -> R<i64> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM projection_agent_memories WHERE agent_id = ?1",
        [agent],
        |r| r.get(0),
    )?)
}

fn by_normalized(c: &Connection, agent: &str, text: &str) -> R<Option<Memory>> {
    Ok(c.query_row(
        &format!("SELECT {COLS} FROM projection_agent_memories WHERE agent_id = ?1 AND normalized_text = ?2"),
        [agent, text],
        row,
    )
    .optional()?)
}

/// validateMemoryText.
fn validate_text(value: &str) -> R<String> {
    let text = crate::js::trim(value);
    if text.is_empty() {
        return Err(other(TEXT_REQUIRED));
    }
    if js_len(text) > TEXT_LIMIT {
        return Err(other(TEXT_TOO_LONG));
    }
    Ok(text.to_string())
}

/// The input of MemoryStore.save. `site`: None is undefined, Some(None) is null.
#[derive(Clone, Debug, Default)]
struct SaveInput {
    memory_id: Option<String>,
    text: String,
    origin: &'static str,
    source_turn_id: Option<String>,
    uncapped: bool,
    site: Option<Option<String>>,
}

/// MemoryStore.save.
fn base_save(c: &Connection, agent: &str, input: SaveInput) -> R<Memory> {
    let text = validate_text(&input.text)?;
    let normalized = text.clone();
    if let Some(duplicate) = by_normalized(c, agent, &normalized)? {
        if Some(&duplicate.id) != input.memory_id.as_ref() {
            if let Some(id) = &input.memory_id {
                delete(c, agent, id, None)?;
            }
            if let Some(site) = &input.site {
                if *site != duplicate.site {
                    return save(
                        c,
                        agent,
                        SaveInput {
                            memory_id: Some(duplicate.id.clone()),
                            text: duplicate.text.clone(),
                            origin: if duplicate.origin == "manual" {
                                "manual"
                            } else {
                                "automatic"
                            },
                            source_turn_id: duplicate.source_turn_id.clone(),
                            uncapped: false,
                            site: Some(site.clone()),
                        },
                    );
                }
            }
            return Ok(duplicate);
        }
    }
    let previous = match &input.memory_id {
        Some(id) => Some(get(c, agent, id)?.ok_or_else(|| other(GONE))?),
        None => None,
    };
    if previous.is_none() && !input.uncapped {
        let limit = limit(c);
        if count(c, agent)? >= limit {
            return Err(other(format!("An agent can have up to {limit} memories.")));
        }
    }
    let now = now_iso();
    let updated_at = match &previous {
        Some(p) if now <= p.updated_at => crate::ob::iso(
            parse_ms(&p.updated_at).ok_or_else(|| other("Invalid memory time."))? + 1,
        ),
        _ => now.clone(),
    };
    let site = match input.site {
        None => previous.as_ref().and_then(|p| p.site.clone()),
        Some(site) => site,
    };
    let memory = Memory {
        id: previous
            .as_ref()
            .map(|p| p.id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        text,
        origin: input.origin.to_string(),
        source_turn_id: input.source_turn_id,
        created_at: previous
            .as_ref()
            .map(|p| p.created_at.clone())
            .unwrap_or(now),
        updated_at,
        site: site.filter(|s| !s.is_empty()),
    };
    c.execute(
        "INSERT INTO projection_agent_memories (
           memory_id, agent_id, text, normalized_text, origin, source_turn_id,
           created_at, updated_at, last_event_sequence, site
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
           (SELECT COALESCE(MAX(last_event_sequence), 0) + 1 FROM projection_agent_memories), ?9)
         ON CONFLICT(memory_id) DO UPDATE SET
           text = excluded.text,
           normalized_text = excluded.normalized_text,
           origin = excluded.origin,
           source_turn_id = excluded.source_turn_id,
           updated_at = excluded.updated_at,
           last_event_sequence = excluded.last_event_sequence,
           site = excluded.site",
        params![
            memory.id,
            agent,
            memory.text,
            normalized,
            memory.origin,
            memory.source_turn_id,
            memory.created_at,
            memory.updated_at,
            memory.site
        ],
    )?;
    Ok(memory)
}

/// AgentMemoryStore.save: merges the selection of a duplicate and keeps the essential budget.
fn save(c: &Connection, agent: &str, input: SaveInput) -> R<Memory> {
    tx(c, || {
        let trimmed = crate::js::trim(&input.text).to_string();
        let duplicate = match &input.memory_id {
            Some(id) => list(c, agent)?
                .into_iter()
                .find(|m| &m.id != id && m.text == trimmed),
            None => None,
        };
        let merge = match (&input.memory_id, &duplicate) {
            (Some(id), Some(d)) => Some(merged_selection(c, agent, id, &d.id)?),
            _ => None,
        };
        if duplicate.is_none() {
            if let Some(id) = &input.memory_id {
                if get_selection(c, agent, id)?.is_some_and(|s| s.inclusion == "essential") {
                    let essential: Vec<String> = list_selections(c, agent)?
                        .into_iter()
                        .filter(|s| s.inclusion == "essential")
                        .map(|s| s.memory_id)
                        .collect();
                    let proposed: Vec<Value> = list(c, agent)?
                        .into_iter()
                        .filter(|m| essential.contains(&m.id))
                        .map(|m| {
                            if &m.id == id {
                                ctx(&m.id, &trimmed, input.origin, m.site.as_deref())
                            } else {
                                m.ctx()
                            }
                        })
                        .collect();
                    if essential_bytes(&proposed) > BUDGET {
                        return Err(MemErr::Selection(ESSENTIAL_BUDGET));
                    }
                }
            }
        }
        let memory = base_save(c, agent, input.clone())?;
        if let Some(sel) = merge {
            c.execute(
                "UPDATE agent_memory_selections SET inclusion = ?1, user_controlled = ?2, revision = revision + 1
                 WHERE memory_id = ?3",
                params![sel.inclusion, sel.user_controlled as i64, memory.id],
            )?;
            assert_budget(c, agent)?;
        }
        Ok(memory)
    })
}

/// AgentMemoryStore.duplicate: copies each memory, and its selection, to another agent.
pub fn duplicate(c: &Connection, source: &str, target: &str) -> R<usize> {
    tx(c, || {
        let selections = list_selections(c, source)?;
        let originals = list(c, source)?;
        for memory in &originals {
            let input = SaveInput {
                memory_id: None,
                text: memory.text.clone(),
                origin: if memory.origin == "manual" {
                    "manual"
                } else {
                    "automatic"
                },
                source_turn_id: None,
                uncapped: true,
                site: Some(memory.site.clone()),
            };
            let copy = base_save(c, target, input)?;
            if let Some(sel) = selections.iter().find(|s| s.memory_id == memory.id) {
                c.execute(
                    "UPDATE agent_memory_selections SET inclusion = ?1, user_controlled = ?2 WHERE memory_id = ?3",
                    params![sel.inclusion, sel.user_controlled as i64, copy.id],
                )?;
            }
        }
        assert_budget(c, target)?;
        Ok(originals.len())
    })
}

pub fn create_manual(c: &Connection, agent: &str, text: &str) -> R<Memory> {
    save(
        c,
        agent,
        SaveInput {
            text: text.into(),
            origin: "manual",
            ..Default::default()
        },
    )
}

pub fn update_manual(c: &Connection, agent: &str, id: &str, text: &str) -> R<Memory> {
    save(
        c,
        agent,
        SaveInput {
            memory_id: Some(id.into()),
            text: text.into(),
            origin: "manual",
            ..Default::default()
        },
    )
}

/// AgentMemoryStore.saveAutomatic, as commitRemember calls it.
fn save_automatic(
    c: &Connection,
    agent: &str,
    memory_id: Option<&str>,
    text: &str,
    source_turn_id: &str,
    site: Option<&str>,
) -> R<Memory> {
    save(
        c,
        agent,
        SaveInput {
            memory_id: memory_id.map(str::to_string),
            text: text.into(),
            origin: "automatic",
            source_turn_id: Some(source_turn_id.into()),
            uncapped: false,
            site: site.map(|s| Some(s.to_string())),
        },
    )
}

/// MemoryStore.delete. `expected`: the updatedAt the caller read, if it gave one.
pub fn delete(c: &Connection, agent: &str, id: &str, expected: Option<&str>) -> R<bool> {
    let Some(current) = get(c, agent, id)? else {
        return Ok(false);
    };
    if expected.is_some_and(|e| e != current.updated_at) {
        return Ok(false);
    }
    c.execute(
        "DELETE FROM projection_agent_memories WHERE agent_id = ?1 AND memory_id = ?2",
        [agent, id],
    )?;
    Ok(true)
}

pub fn clear(c: &Connection, agent: &str) -> R<usize> {
    Ok(c.execute(
        "DELETE FROM projection_agent_memories WHERE agent_id = ?1",
        [agent],
    )?)
}

// ---- selections ------------------------------------------------------------------

pub fn list_selections(c: &Connection, agent: &str) -> R<Vec<Selection>> {
    let mut st = c.prepare_cached(
        "SELECT s.memory_id, s.inclusion, s.user_controlled, s.revision FROM agent_memory_selections s
         JOIN projection_agent_memories m ON m.memory_id = s.memory_id WHERE m.agent_id = ?1 ORDER BY s.memory_id",
    )?;
    let rows = st
        .query_map([agent], |r| {
            Ok(Selection {
                memory_id: r.get(0)?,
                inclusion: r.get(1)?,
                user_controlled: r.get::<_, i64>(2)? == 1,
                revision: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get_selection(c: &Connection, agent: &str, id: &str) -> R<Option<Selection>> {
    Ok(list_selections(c, agent)?
        .into_iter()
        .find(|s| s.memory_id == id))
}

/// The memories that go into every prompt, in list order.
pub fn essential_for(c: &Connection, agent: &str) -> R<Vec<Memory>> {
    let ids: Vec<String> = list_selections(c, agent)?
        .into_iter()
        .filter(|s| s.inclusion == "essential")
        .map(|s| s.memory_id)
        .collect();
    Ok(list(c, agent)?
        .into_iter()
        .filter(|m| ids.contains(&m.id))
        .collect())
}

fn essential_bytes_of(memories: &[Memory]) -> usize {
    essential_bytes(&memories.iter().map(Memory::ctx).collect::<Vec<_>>())
}

pub fn selection_state(c: &Connection, agent: &str) -> R<Value> {
    let selections = list_selections(c, agent)?;
    Ok(json!({
        "selections": selections.iter().map(Selection::json).collect::<Vec<_>>(),
        "usedBytes": essential_bytes_of(&essential_for(c, agent)?),
        "budgetBytes": BUDGET,
    }))
}

/// AgentMemoryStore.setInclusions; `user` is the actor ("user" or "agent").
pub fn set_inclusions(c: &Connection, agent: &str, changes: &[Change], user: bool) -> R<Value> {
    tx(c, || {
        if changes.len() > 25 {
            return Err(MemErr::Selection(CONFLICT));
        }
        let mut ids: Vec<&str> = Vec::new();
        let mut updates: Vec<Selection> = Vec::new();
        for change in changes {
            let current = get_selection(c, agent, &change.memory_id)?;
            let Some(current) = current.filter(|s| s.revision == change.expected_revision) else {
                return Err(MemErr::Selection(CONFLICT));
            };
            if ids.contains(&change.memory_id.as_str()) {
                return Err(MemErr::Selection(CONFLICT));
            }
            ids.push(&change.memory_id);
            if !user && (current.user_controlled || change.inclusion == "automatic") {
                return Err(MemErr::Selection(USER_CONTROLLED));
            }
            updates.push(Selection {
                memory_id: change.memory_id.clone(),
                inclusion: if change.inclusion == "automatic" {
                    current.inclusion.clone()
                } else {
                    change.inclusion.clone()
                },
                user_controlled: user && change.inclusion != "automatic",
                revision: current.revision + 1,
            });
        }
        let essential: Vec<String> = list_selections(c, agent)?
            .into_iter()
            .map(|s| {
                updates
                    .iter()
                    .find(|u| u.memory_id == s.memory_id)
                    .cloned()
                    .unwrap_or(s)
            })
            .filter(|s| s.inclusion == "essential")
            .map(|s| s.memory_id)
            .collect();
        let chosen: Vec<Memory> = list(c, agent)?
            .into_iter()
            .filter(|m| essential.contains(&m.id))
            .collect();
        if essential_bytes_of(&chosen) > BUDGET {
            return Err(MemErr::Selection(ESSENTIAL_BUDGET));
        }
        for s in &updates {
            c.execute(
                "UPDATE agent_memory_selections SET inclusion = ?1, user_controlled = ?2, revision = ?3 WHERE memory_id = ?4",
                params![s.inclusion, s.user_controlled as i64, s.revision, s.memory_id],
            )?;
        }
        selection_state(c, agent)
    })
}

/// initializeAgentMemorySelection: manual memories first, newest first, while they fit.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "agent import calls it, and agent import is not ported yet"
    )
)]
pub fn initialize_selection(c: &Connection, agent: &str) -> R<()> {
    tx(c, || {
        let mut st = c.prepare(
            "SELECT m.memory_id, m.text, m.origin, s.inclusion, s.user_controlled FROM projection_agent_memories m
             LEFT JOIN agent_memory_selections s USING(memory_id) WHERE m.agent_id = ?1
             ORDER BY CASE m.origin WHEN 'manual' THEN 0 ELSE 1 END, m.updated_at DESC, m.memory_id",
        )?;
        let entries = st
            .query_map([agent], |r| {
                Ok((
                    ctx(
                        &r.get::<_, String>(0)?,
                        &r.get::<_, String>(1)?,
                        &r.get::<_, String>(2)?,
                        None,
                    ),
                    r.get::<_, Option<i64>>(4)? == Some(1),
                    r.get::<_, Option<String>>(3)?.as_deref() == Some("essential"),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut selected: Vec<Value> = entries
            .iter()
            .filter(|(_, user, essential)| *user && *essential)
            .map(|(m, ..)| m.clone())
            .collect();
        for (memory, user, _) in &entries {
            if *user {
                continue;
            }
            let mut next = selected.clone();
            next.push(memory.clone());
            let essential = essential_bytes(&next) <= BUDGET;
            if essential {
                selected = next;
            }
            c.execute(
                "INSERT INTO agent_memory_selections(memory_id, inclusion) VALUES (?1, ?2)
                 ON CONFLICT(memory_id) DO UPDATE SET inclusion = excluded.inclusion, revision = revision + 1
                 WHERE user_controlled = 0",
                params![memory["id"].as_str(), if essential { "essential" } else { "searchable" }],
            )?;
        }
        assert_budget(c, agent)
    })
}

fn merged_selection(c: &Connection, agent: &str, source_id: &str, target_id: &str) -> R<Selection> {
    let (Some(source), Some(target)) = (
        get_selection(c, agent, source_id)?,
        get_selection(c, agent, target_id)?,
    ) else {
        return Err(MemErr::Selection(GONE));
    };
    if source.user_controlled && target.user_controlled && source.inclusion != target.inclusion {
        return Err(MemErr::Selection(CONFLICT));
    }
    if target.user_controlled {
        return Ok(target);
    }
    if source.user_controlled {
        return Ok(Selection {
            memory_id: target_id.into(),
            ..source
        });
    }
    let inclusion = if source.inclusion == "essential" {
        "essential".to_string()
    } else {
        target.inclusion.clone()
    };
    Ok(Selection {
        inclusion,
        ..target
    })
}

fn assert_budget(c: &Connection, agent: &str) -> R<()> {
    if essential_bytes_of(&essential_for(c, agent)?) > BUDGET {
        return Err(MemErr::Selection(ESSENTIAL_BUDGET));
    }
    Ok(())
}

/// RetrievedAgentMemory: the memory with its selection.
fn retrieved(c: &Connection, agent: &str, id: &str) -> R<Value> {
    let (Some(memory), Some(sel)) = (get(c, agent, id)?, get_selection(c, agent, id)?) else {
        return Err(MemErr::Selection(GONE));
    };
    let mut v = memory.json(agent);
    let m = v.as_object_mut().expect("memory json is an object");
    m.insert("inclusion".into(), json!(sel.inclusion));
    m.insert("userControlled".into(), json!(sel.user_controlled));
    m.insert("revision".into(), json!(sel.revision));
    Ok(v)
}

// ---- search ----------------------------------------------------------------------

/// `\p{Script=…}` for the scripts written without spaces between words (UNSPACED_SCRIPT).
fn unspaced(c: char) -> bool {
    matches!(c as u32,
        // Han
        0x2E80..=0x2E99 | 0x2E9B..=0x2EF3 | 0x2F00..=0x2FD5 | 0x3005 | 0x3007 | 0x3021..=0x3029
        | 0x3038..=0x303B | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFA6D | 0xFA70..=0xFAD9
        | 0x16FE2 | 0x16FE3 | 0x16FF0 | 0x16FF1 | 0x20000..=0x2A6DF | 0x2A700..=0x2EE5D | 0x2F800..=0x2FA1D
        | 0x30000..=0x323AF
        // Hiragana
        | 0x3041..=0x3096 | 0x309D..=0x309F | 0x1B001..=0x1B11F | 0x1B132 | 0x1B150..=0x1B152 | 0x1F200
        // Katakana
        | 0x30A1..=0x30FA | 0x30FD..=0x30FF | 0x31F0..=0x31FF | 0x32D0..=0x32FE | 0x3300..=0x3357
        | 0xFF66..=0xFF6F | 0xFF71..=0xFF9D | 0x1AFF0..=0x1AFFE | 0x1B000 | 0x1B120..=0x1B122 | 0x1B155
        | 0x1B164..=0x1B167
        // Hangul
        | 0x1100..=0x11FF | 0x302E | 0x302F | 0x3131..=0x318E | 0x3200..=0x321E | 0x3260..=0x327E
        | 0xA960..=0xA97C | 0xAC00..=0xD7A3 | 0xD7B0..=0xD7C6 | 0xD7CB..=0xD7FB | 0xFFA0..=0xFFBE
        | 0xFFC2..=0xFFC7 | 0xFFCA..=0xFFCF | 0xFFD2..=0xFFD7 | 0xFFDA..=0xFFDC
        // Thai
        | 0x0E01..=0x0E3A | 0x0E40..=0x0E5B
        // Lao
        | 0x0E81..=0x0EDF
        // Khmer
        | 0x1780..=0x17DD | 0x17E0..=0x17E9 | 0x17F0..=0x17F9 | 0x19E0..=0x19FF
        // Myanmar
        | 0x1000..=0x109F | 0xA9E0..=0xA9FE | 0xAA60..=0xAA7F | 0x116D0..=0x116E3)
}

fn word_char(c: char) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^[\p{L}\p{N}\p{M}]$").expect("valid pattern"));
    let mut buf = [0u8; 4];
    re.is_match(c.encode_utf8(&mut buf))
}

fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// unindexedTermMatcher: the term found in text that the FTS index splits differently.
fn unindexed_match(term: &str, text: &str) -> bool {
    let t: Vec<char> = term.chars().map(fold).collect();
    let s: Vec<char> = text.chars().collect();
    let folded: Vec<char> = s.iter().copied().map(fold).collect();
    let term_unspaced = term.chars().any(unspaced);
    let edge = |c: char| unspaced(c) || !word_char(c);
    if t.is_empty() || t.len() > s.len() {
        return false;
    }
    (0..=s.len() - t.len()).any(|i| {
        if folded[i..i + t.len()] != t[..] {
            return false;
        }
        if term_unspaced {
            return true;
        }
        let before = if i == 0 { None } else { Some(s[i - 1]) };
        let after = s.get(i + t.len()).copied();
        let touching_before = before.is_some_and(unspaced) && after.is_none_or(edge);
        let touching_after = before.is_none_or(edge) && after.is_some_and(unspaced);
        touching_before || touching_after
    })
}

fn terms(query: &str) -> Vec<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"[\p{L}\p{N}\p{M}]+").expect("valid pattern"));
    re.find_iter(query)
        .map(|m| m.as_str().to_string())
        .collect()
}

fn unique(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// AgentMemoryStore.search.
pub fn search(c: &Connection, agent: &str, query: &str, limit: usize) -> R<Value> {
    let terms = terms(query);
    if js_len(query) > 256 || terms.is_empty() || !(1..=10).contains(&limit) {
        return Err(MemErr::Selection(SEARCH_QUERY));
    }
    let expression = unique(terms.iter().flat_map(|term| {
        let letters: Vec<char> = term.chars().collect();
        if letters.len() < 6 {
            vec![format!("\"{term}\"")]
        } else {
            let prefix: String = letters[..letters.len().saturating_sub(3).max(4)]
                .iter()
                .collect();
            vec![format!("\"{term}\""), format!("\"{prefix}\"*")]
        }
    }))
    .join(" OR ");
    let mut st = c.prepare_cached(
        "SELECT m.memory_id FROM agent_memory_search JOIN projection_agent_memories m ON m.rowid = agent_memory_search.rowid
         WHERE agent_memory_search MATCH ?1 AND m.agent_id = ?2
         ORDER BY bm25(agent_memory_search), m.updated_at DESC, m.memory_id LIMIT ?3",
    )?;
    let indexed = st
        .query_map(params![expression, agent, (limit + 1) as i64], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let ids = if indexed.len() > limit {
        indexed
    } else {
        let unindexed = unique(terms.iter().cloned());
        let likes = unindexed
            .iter()
            .map(|_| "text LIKE ?")
            .collect::<Vec<_>>()
            .join(" OR ");
        let mut st = c.prepare(&format!(
            "SELECT memory_id, text FROM projection_agent_memories WHERE agent_id = ? AND ({likes})
             ORDER BY updated_at DESC, memory_id"
        ))?;
        let mut args: Vec<String> = vec![agent.to_string()];
        args.extend(unindexed.iter().map(|t| format!("%{t}%")));
        let more = st
            .query_map(rusqlite::params_from_iter(args.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(_, text)| unindexed.iter().any(|t| unindexed_match(t, text)))
            .map(|(id, _)| id);
        let mut all = unique(indexed.into_iter().chain(more));
        all.truncate(limit + 1);
        all
    };
    let mut memories: Vec<Value> = Vec::new();
    let mut has_more = ids.len() > limit;
    for id in ids.iter().take(limit) {
        let memory = retrieved(c, agent, id)?;
        let mut next = memories.clone();
        next.push(memory);
        if json!({ "memories": next, "hasMore": false })
            .to_string()
            .len()
            > BUDGET
        {
            has_more = true;
            break;
        }
        memories = next;
    }
    Ok(json!({ "memories": memories, "hasMore": has_more }))
}

/// AgentMemoryStore.listPage.
pub fn list_page(c: &Connection, agent: &str, after: Option<&str>) -> R<Value> {
    let mut st = c.prepare_cached(
        "SELECT memory_id FROM projection_agent_memories WHERE agent_id = ?1 AND (?2 IS NULL OR memory_id > ?2)
         ORDER BY memory_id LIMIT 26",
    )?;
    let ids = st
        .query_map(params![agent, after], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut memories: Vec<Value> = Vec::new();
    let mut has_more = ids.len() > 25;
    for id in ids.iter().take(25) {
        let memory = retrieved(c, agent, id)?;
        let mut next = memories.clone();
        next.push(memory);
        if json!({ "memories": next, "hasMore": true, "nextCursor": id })
            .to_string()
            .len()
            > BUDGET
        {
            has_more = true;
            break;
        }
        memories = next;
    }
    let cursor = if has_more {
        memories
            .last()
            .map(|m| m["id"].clone())
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    Ok(json!({ "memories": memories, "hasMore": has_more, "nextCursor": cursor }))
}

/// memoryRecallResult: drops entries until the result fits the budget.
fn recall_result(mut result: Value) -> String {
    while result.to_string().len() > BUDGET
        && result["memories"].as_array().is_some_and(|m| !m.is_empty())
    {
        if let Some(m) = result["memories"].as_array_mut() {
            m.pop();
        }
        result["hasMore"] = json!(true);
        if result.get("nextCursor").is_some() {
            result["nextCursor"] = result["memories"]
                .as_array()
                .and_then(|m| m.last())
                .map(|m| m["id"].clone())
                .unwrap_or(Value::Null);
        }
    }
    result.to_string()
}

/// normalizeMemorySite: the host name of a site, without `www.`.
pub fn normalize_site(value: &str) -> Option<String> {
    let trimmed = crate::js::trim(value);
    if trimmed.is_empty() || js_len(trimmed) > 2048 {
        return None;
    }
    let has_scheme = {
        let mut chars = trimmed.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && trimmed.find("://").is_some_and(|i| {
                trimmed[..i]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
            })
    };
    let url = if has_scheme {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let host = url::Url::parse(&url).ok()?.host_str()?.to_string();
    let mut site = host.to_lowercase();
    if site.ends_with('.') {
        site.pop();
    }
    let site = site
        .strip_prefix("www.")
        .map(str::to_string)
        .unwrap_or(site);
    (!site.is_empty() && js_len(&site) <= SITE_MAX).then_some(site)
}

// ---- tools -----------------------------------------------------------------------

fn ok(value: Value) -> (String, bool) {
    (value.to_string(), false)
}

fn fail(message: impl Into<String>) -> (String, bool) {
    (json!({ "error": message.into() }).to_string(), true)
}

/// Whether the agent's memory is on (agentMemoryEnabled).
pub fn enabled(agent: &Agent) -> bool {
    serde_json::from_str::<Value>(&agent.meta)
        .ok()
        .and_then(|m| m.get("memory").cloned())
        != Some(Value::Bool(false))
}

fn stage(c: &Connection, agent: &str, call_id: &str, mutation: Value) -> R<()> {
    c.execute(
        "INSERT OR IGNORE INTO openrust_memory_pending (agent_id, call_id, mutation) VALUES (?1, ?2, ?3)",
        params![agent, call_id, mutation.to_string()],
    )?;
    Ok(())
}

fn pending(c: &Connection, agent: &str) -> R<Vec<Value>> {
    let mut st = c.prepare_cached(
        "SELECT call_id, mutation FROM openrust_memory_pending WHERE agent_id = ?1 ORDER BY seq",
    )?;
    let rows = st
        .query_map([agent], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(call, m)| {
            let mut v = serde_json::from_str::<Value>(&m).ok()?;
            v["callId"] = json!(call);
            Some(v)
        })
        .collect())
}

/// Drops the agent's staged changes (a new turn, a cleared memory or an unfinished turn).
pub fn discard_pending(c: &Connection, agent: &str) {
    let _ = c.execute(
        "DELETE FROM openrust_memory_pending WHERE agent_id = ?1",
        [agent],
    );
}

/// #plannedContext: the memories and essential selection as this turn's staged changes leave them.
fn planned(
    c: &Connection,
    agent: &str,
    except: &str,
) -> R<(Map<String, Value>, Map<String, Value>)> {
    let mut all: Map<String, Value> = list(c, agent)?
        .iter()
        .map(|m| (m.id.clone(), m.ctx()))
        .collect();
    let mut selected: Map<String, Value> = essential_for(c, agent)?
        .iter()
        .map(|m| (m.id.clone(), m.ctx()))
        .collect();
    for p in pending(c, agent)? {
        if p["callId"] == except {
            continue;
        }
        match p["type"].as_str() {
            Some("selection") => {
                for change in p["changes"].as_array().into_iter().flatten() {
                    let id = change["memoryId"].as_str().unwrap_or_default();
                    match all.get(id) {
                        Some(memory) if change["inclusion"] == "essential" => {
                            selected.insert(id.to_string(), memory.clone());
                        }
                        _ => {
                            selected.shift_remove(id);
                        }
                    }
                }
            }
            Some("forget") => {
                let id = p["memoryId"].as_str().unwrap_or_default();
                selected.shift_remove(id);
                all.shift_remove(id);
            }
            _ => {
                let text = p["text"].as_str().unwrap_or_default();
                let memory_id = p["memoryId"].as_str();
                let dup = all
                    .iter()
                    .find(|(_, m)| m["text"] == text && m["id"].as_str() != memory_id)
                    .map(|(k, m)| (k.clone(), m.clone()));
                let call = p["callId"].as_str().unwrap_or_default();
                let key = dup
                    .as_ref()
                    .map(|(k, _)| k.clone())
                    .or_else(|| memory_id.map(str::to_string))
                    .unwrap_or_else(|| format!("pending:{call}"));
                if let (Some(_), Some(id)) = (&dup, memory_id) {
                    selected.shift_remove(id);
                    all.shift_remove(id);
                }
                let memory = dup
                    .map(|(_, m)| m)
                    .unwrap_or_else(|| ctx(memory_id.unwrap_or(NO_ID), text, "automatic", None));
                all.insert(key.clone(), memory.clone());
                if p["inclusion"] == "essential" {
                    selected.insert(key, memory);
                } else {
                    selected.shift_remove(&key);
                }
            }
        }
    }
    Ok((all, selected))
}

/// #projectedMemories: the saved texts as this turn's staged changes leave them.
fn projected(
    c: &Connection,
    agent: &str,
    except: &str,
) -> R<Vec<(String, Option<String>, Option<String>)>> {
    let mut memories: Vec<(String, Option<String>, Option<String>)> = list(c, agent)?
        .into_iter()
        .map(|m| (m.id, Some(m.text), Some(m.updated_at)))
        .collect();
    for p in pending(c, agent)? {
        if p["callId"] == except {
            continue;
        }
        match p["type"].as_str() {
            Some("selection") => {}
            Some("forget") => {
                let id = p["memoryId"].as_str();
                if let Some(i) = memories.iter().position(|m| Some(m.0.as_str()) == id) {
                    if memories[i].2.as_deref() == p["expectedUpdatedAt"].as_str() {
                        memories.remove(i);
                    }
                }
            }
            _ => {
                let text = p["text"].as_str().unwrap_or_default().to_string();
                let same = memories
                    .iter()
                    .find(|m| m.1.as_deref() == Some(text.as_str()))
                    .map(|m| m.0.clone());
                let Some(id) = p["memoryId"].as_str() else {
                    if same.is_none() {
                        memories.push((
                            format!("staged:{}", p["callId"].as_str().unwrap_or_default()),
                            Some(text),
                            None,
                        ));
                    }
                    continue;
                };
                let Some(i) = memories.iter().position(|m| m.0 == id) else {
                    continue;
                };
                let expected = p.get("expectedUpdatedAt");
                if memories[i].2.is_some()
                    && expected.is_some()
                    && memories[i].2.as_deref() != expected.and_then(Value::as_str)
                {
                    continue;
                }
                if same.as_deref().is_some_and(|s| s != id) {
                    memories.remove(i);
                } else {
                    memories[i] = (id.to_string(), Some(text), None);
                }
            }
        }
    }
    Ok(memories)
}

fn is_strict(args: &Value, keys: &[&str]) -> Result<(), String> {
    match args.as_object() {
        Some(o) => match o.keys().find(|k| !keys.contains(&k.as_str())) {
            Some(k) => Err(format!("Unrecognized key: \"{k}\"")),
            None => Ok(()),
        },
        None => Err("Invalid input: expected object".into()),
    }
}

fn int_of(v: &Value) -> Option<i64> {
    v.as_f64()
        .filter(|f| f.fract() == 0.0 && f.is_finite())
        .map(|f| f as i64)
}

/// A memory tool call from the agent (AgentMemories.handleTool and the router's memory check).
/// Returns `None` for a tool that is not a memory tool.
pub fn tool(
    c: &Connection,
    agent: &Agent,
    call_id: &str,
    name: &str,
    args: &Value,
) -> Option<(String, bool)> {
    if !TOOLS.contains(&name) {
        return None;
    }
    if !enabled(agent) {
        return Some(fail(MEMORY_OFF));
    }
    Some(match handle_tool(c, &agent.id, call_id, name, args) {
        Ok(r) => r,
        Err(MemErr::Selection(m)) => fail(m),
        Err(MemErr::Other(_)) => fail(OPERATION_FAILED),
    })
}

fn handle_tool(
    c: &Connection,
    agent: &str,
    call_id: &str,
    name: &str,
    args: &Value,
) -> R<(String, bool)> {
    match name {
        "search_memories" => {
            let query = args["query"].as_str().map(crate::js::trim);
            let limit = &args["limit"];
            let mut problems: Vec<String> = Vec::new();
            if let Err(e) = is_strict(args, &["query", "limit"]) {
                problems.push(format!("✖ {e}"));
            }
            let query_ok = query.is_some_and(|q| !q.is_empty() && js_len(q) <= 256);
            let limit_ok =
                limit.is_null() && args.get("limit").is_none() || int_of(limit).is_some();
            if !limit_ok {
                let kind = if limit.is_number() {
                    "expected int, received number"
                } else {
                    "expected number"
                };
                problems.push(format!("✖ Invalid input: {kind}\n  → at limit"));
            }
            if !query_ok && problems.is_empty() {
                return Ok(fail(SEARCH_QUERY));
            }
            if !problems.is_empty() || !query_ok {
                if !query_ok {
                    problems.insert(0, "✖ Invalid input\n  → at query".into());
                }
                return Ok(fail(format!(
                    "{}\nCorrect the arguments and retry.",
                    problems.join("\n")
                )));
            }
            let limit = int_of(limit).map(|n| n.clamp(1, 10) as usize).unwrap_or(5);
            Ok(ok_text(recall_result(search(
                c,
                agent,
                query.unwrap_or_default(),
                limit,
            )?)))
        }
        "list_memories" => {
            let after = &args["after"];
            let valid = is_strict(args, &["after"]).is_ok()
                && (after.is_null()
                    || after
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && js_len(s) <= ID_LIMIT));
            if !valid {
                return Ok(fail("after must be a memory ID or null."));
            }
            Ok(ok_text(recall_result(list_page(c, agent, after.as_str())?)))
        }
        "set_memory_inclusion" => {
            let Some(changes) = parse_tool_changes(args) else {
                return Ok(fail(
                    "Provide 1 to 25 memory selections with their current revisions.",
                ));
            };
            let (all, mut essentials) = planned(c, agent, call_id)?;
            let mut ids: Vec<&str> = Vec::new();
            for change in &changes {
                let sel = get_selection(c, agent, &change.memory_id)?;
                let memory = get(c, agent, &change.memory_id)?;
                let (Some(sel), Some(memory)) = (sel, memory) else {
                    return Ok(fail(CONFLICT));
                };
                if sel.revision != change.expected_revision
                    || ids.contains(&change.memory_id.as_str())
                {
                    return Ok(fail(CONFLICT));
                }
                if sel.user_controlled {
                    return Ok(fail(USER_CONTROLLED));
                }
                ids.push(&change.memory_id);
                if change.inclusion == "essential" {
                    let entry = all.get(&memory.id).cloned().unwrap_or_else(|| memory.ctx());
                    essentials.insert(memory.id.clone(), entry);
                } else {
                    essentials.shift_remove(&memory.id);
                }
            }
            if essential_bytes(&essentials.values().cloned().collect::<Vec<_>>()) > BUDGET {
                return Ok(fail(ESSENTIAL_BUDGET));
            }
            let changes: Vec<Value> = changes
                .iter()
                .map(|ch| json!({ "memoryId": ch.memory_id, "inclusion": ch.inclusion, "expectedRevision": ch.expected_revision }))
                .collect();
            stage(
                c,
                agent,
                call_id,
                json!({ "type": "selection", "changes": changes }),
            )?;
            Ok(ok(json!({ "status": "staged" })))
        }
        "remember" => remember(c, agent, call_id, args),
        "forget_memory" => {
            let Some(id) = args["memoryId"]
                .as_str()
                .filter(|s| !s.is_empty() && js_len(s) <= ID_LIMIT)
            else {
                return Ok(fail("memoryId is required."));
            };
            let Some(current) = get(c, agent, id)? else {
                return Ok(fail(format!(
                    "{GONE} There is nothing to delete. Call list_memories if you need your current memory IDs."
                )));
            };
            let sel = get_selection(c, agent, &current.id)?;
            if sel.as_ref().is_some_and(|s| s.user_controlled) {
                return Ok(fail(format!(
                    "{USER_CONTROLLED} You cannot delete it. If the user asked to delete it, tell them in one sentence to delete it in your Memories settings: Settings, Memories, then Delete on this memory. Do not try another memory tool."
                )));
            }
            stage(
                c,
                agent,
                call_id,
                json!({
                    "type": "forget", "memoryId": current.id, "expectedUpdatedAt": current.updated_at,
                    "expectedSelectionRevision": sel.map(|s| s.revision).unwrap_or(-1),
                }),
            )?;
            Ok(ok(json!({ "status": "staged", "memoryId": current.id })))
        }
        _ => Ok(fail(OPERATION_FAILED)),
    }
}

fn ok_text(text: String) -> (String, bool) {
    (text, false)
}

fn parse_tool_changes(args: &Value) -> Option<Vec<Change>> {
    is_strict(args, &["changes"]).ok()?;
    let list = args["changes"]
        .as_array()
        .filter(|l| (1..=25).contains(&l.len()))?;
    list.iter()
        .map(|ch| {
            is_strict(ch, &["memoryId", "inclusion", "expectedRevision"]).ok()?;
            let id = ch["memoryId"]
                .as_str()
                .filter(|s| !s.is_empty() && js_len(s) <= ID_LIMIT)?;
            let inclusion = ch["inclusion"]
                .as_str()
                .filter(|s| matches!(*s, "essential" | "searchable"))?;
            let revision = int_of(&ch["expectedRevision"]).filter(|n| *n >= 0)?;
            Some(Change {
                memory_id: id.into(),
                inclusion: inclusion.into(),
                expected_revision: revision,
            })
        })
        .collect()
}

fn remember(c: &Connection, agent: &str, call_id: &str, args: &Value) -> R<(String, bool)> {
    let Some(raw) = args["text"].as_str().filter(|_| args.is_object()) else {
        return Ok(fail(TEXT_REQUIRED));
    };
    let text = crate::js::trim(raw).to_string();
    if text.is_empty() {
        return Ok(fail(TEXT_REQUIRED));
    }
    if js_len(&text) > TEXT_LIMIT {
        return Ok(fail(format!(
            "{TEXT_TOO_LONG} A memory has at most {TEXT_LIMIT} characters, and this text has {}. Save each fact as its own shorter memory.",
            js_len(&text)
        )));
    }
    let given_inclusion = args.get("inclusion");
    if given_inclusion.is_some_and(|i| i != "essential" && i != "searchable") {
        return Ok(fail("inclusion must be essential or searchable."));
    }
    let given_inclusion = given_inclusion.and_then(Value::as_str);
    let site = match args.get("site") {
        None => None,
        Some(Value::String(s)) => match normalize_site(s) {
            Some(site) => Some(site),
            None => return Ok(fail("site must be a host name or a URL.")),
        },
        Some(_) => return Ok(fail("site must be a host name or a URL.")),
    };
    let memory_id = match args.get("memoryId") {
        None => None,
        Some(Value::String(s)) if !s.is_empty() && js_len(s) <= ID_LIMIT => Some(s.clone()),
        Some(_) => return Ok(fail("memoryId is invalid.")),
    };
    let current = match &memory_id {
        Some(id) => get(c, agent, id)?,
        None => None,
    };
    if memory_id.is_some() && current.is_none() {
        return Ok(fail(format!(
            "{GONE} Call list_memories to read your current memories. To keep the fact, save it without memoryId."
        )));
    }
    let (all, planned_essentials) = planned(c, agent, call_id)?;
    let duplicate_entry = all
        .iter()
        .find(|(k, m)| Some(k.as_str()) != memory_id.as_deref() && m["text"] == text.as_str())
        .map(|(k, m)| (k.clone(), m.clone()));
    let duplicate_id = duplicate_entry
        .as_ref()
        .and_then(|(_, m)| m["id"].as_str().map(str::to_string));
    let duplicate_origin = duplicate_entry
        .as_ref()
        .and_then(|(_, m)| m["origin"].as_str().map(str::to_string));
    let source_sel = match &current {
        Some(m) => get_selection(c, agent, &m.id)?,
        None => None,
    };
    let duplicate_sel = match &duplicate_id {
        Some(id) => get_selection(c, agent, id)?,
        None => None,
    };
    let selected_id = duplicate_id
        .clone()
        .or_else(|| current.as_ref().map(|m| m.id.clone()));
    let selected_key = duplicate_entry
        .as_ref()
        .map(|(k, _)| k.clone())
        .or_else(|| current.as_ref().map(|m| m.id.clone()));
    let selection = duplicate_sel.clone().or_else(|| source_sel.clone());
    if duplicate_id.is_some() && source_sel.as_ref().is_some_and(|s| s.user_controlled) {
        return Ok(fail(USER_CONTROLLED));
    }
    if let (Some(sel), Some(given)) = (&selection, given_inclusion) {
        if sel.user_controlled && given != sel.inclusion {
            return Ok(fail(USER_CONTROLLED));
        }
    }
    if current.is_none() {
        if let (Some(dup), Some(sel)) = (&duplicate_id, &selection) {
            if sel.user_controlled {
                return Ok(ok(
                    json!({ "status": "unchanged", "memoryId": dup, "inclusion": sel.inclusion }),
                ));
            }
        }
    }
    let intended = match given_inclusion {
        Some(i) => i.to_string(),
        None => match &selection {
            Some(sel) if sel.user_controlled => sel.inclusion.clone(),
            _ if selected_key
                .as_ref()
                .is_some_and(|k| planned_essentials.contains_key(k)) =>
            {
                "essential".into()
            }
            _ => "searchable".into(),
        },
    };
    let mut inclusion = intended.clone();
    if inclusion == "essential" {
        let mut others: Vec<Value> = planned_essentials
            .iter()
            .filter(|(k, m)| {
                Some(k.as_str()) != current.as_ref().map(|m| m.id.as_str())
                    && Some(k.as_str()) != duplicate_entry.as_ref().map(|(dk, _)| dk.as_str())
                    && m["text"] != text.as_str()
            })
            .map(|(_, m)| m.clone())
            .collect();
        let candidate_site = site
            .clone()
            .or_else(|| current.as_ref().and_then(|m| m.site.clone()));
        others.push(ctx(
            selected_id.as_deref().unwrap_or(NO_ID),
            &text,
            duplicate_origin.as_deref().unwrap_or("automatic"),
            candidate_site.as_deref(),
        ));
        if essential_bytes(&others) > BUDGET {
            if current.is_some()
                && source_sel
                    .as_ref()
                    .is_some_and(|s| s.inclusion == "essential")
            {
                return Ok(fail(ESSENTIAL_BUDGET));
            }
            inclusion = "searchable".into();
        }
    }
    if memory_id.is_none() {
        let projected = projected(c, agent, call_id)?;
        let limit = limit(c);
        let saved = projected.len() as i64;
        if saved >= limit
            && !projected
                .iter()
                .any(|m| m.1.as_deref() == Some(text.as_str()))
        {
            return Ok(fail(if saved > limit {
                format!(
                    "You have {saved} memories, and the limit is {limit}. The user set the limit below the number of saved memories. Do not forget memories to make room. Tell the user that this memory was not saved."
                )
            } else {
                format!(
                    "You have {saved} of {limit} memories. To make room, update one memory by memoryId with the combined text of two related memories, then forget the other one, or forget a memory that is no longer true. Then try again."
                )
            }));
        }
    }
    let mut mutation = Map::new();
    mutation.insert("type".into(), json!("remember"));
    if let Some(id) = &memory_id {
        mutation.insert("memoryId".into(), json!(id));
    }
    mutation.insert("text".into(), json!(text));
    if memory_id.is_some() {
        mutation.insert(
            "expectedUpdatedAt".into(),
            json!(current.as_ref().map(|m| m.updated_at.clone())),
        );
    }
    if let Some(sel) = &source_sel {
        mutation.insert("expectedSelectionRevision".into(), json!(sel.revision));
    }
    if let (Some(dup), Some(sel)) = (&duplicate_id, &duplicate_sel) {
        mutation.insert(
            "duplicate".into(),
            json!({ "memoryId": dup, "expectedRevision": sel.revision }),
        );
    }
    mutation.insert("inclusion".into(), json!(inclusion));
    if let Some(site) = &site {
        mutation.insert("site".into(), json!(site));
    }
    stage(c, agent, call_id, Value::Object(mutation))?;
    let mut result = Map::new();
    result.insert("status".into(), json!("staged"));
    result.insert("memoryId".into(), json!(memory_id));
    result.insert("inclusion".into(), json!(inclusion));
    if let Some(site) = &site {
        result.insert("site".into(), json!(site));
    }
    if inclusion != intended {
        result.insert("note".into(), json!(ESSENTIAL_BUDGET));
    }
    Ok(ok(Value::Object(result)))
}

// ---- turn end --------------------------------------------------------------------

fn stored_state(c: &Connection, agent: &str) -> R<String> {
    let memories: Vec<Value> = list(c, agent)?.iter().map(|m| m.json(agent)).collect();
    let selections: Vec<Value> = list_selections(c, agent)?
        .iter()
        .map(Selection::json)
        .collect();
    Ok(json!({ "memories": memories, "selection": selections }).to_string())
}

fn revision_after(
    own: &std::collections::HashMap<String, std::collections::HashMap<i64, i64>>,
    id: &str,
    revision: i64,
) -> i64 {
    let mut next = revision;
    if let Some(changes) = own.get(id) {
        let mut seen = 0;
        while let Some(n) = changes.get(&next) {
            next = *n;
            seen += 1;
            if seen > changes.len() {
                break;
            }
        }
    }
    next
}

/// AgentMemories.finishTurn: commits the agent's staged changes when its turn completed.
/// Returns whether the saved memories changed, and the conversation memory changes.
pub fn finish_turn(
    c: &Connection,
    agent: &str,
    turn_id: &str,
    completed: bool,
) -> R<(bool, Vec<Value>)> {
    let staged = pending(c, agent)?;
    discard_pending(c, agent);
    let mut changes: Vec<Value> = Vec::new();
    if !completed || staged.is_empty() {
        return Ok((false, changes));
    }
    let mut affected = false;
    let mut created: Vec<String> = Vec::new();
    let mut own: std::collections::HashMap<String, std::collections::HashMap<i64, i64>> =
        Default::default();
    for m in staged {
        let before = stored_state(c, agent)?;
        let previous_selections = list_selections(c, agent)?;
        let kind = m["type"].as_str().unwrap_or_default();
        let memory_id = m["memoryId"].as_str();
        let previous = match (kind, memory_id) {
            ("selection", _) | (_, None) => None,
            (_, Some(id)) => get(c, agent, id)?,
        };
        let previous_ids: Option<Vec<String>> = (kind == "remember" && memory_id.is_none())
            .then(|| list(c, agent).map(|l| l.into_iter().map(|m| m.id).collect()))
            .transpose()?;
        let result: R<()> = match kind {
            "selection" => {
                let changes: Vec<Change> = m["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|ch| {
                        let id = ch["memoryId"].as_str().unwrap_or_default().to_string();
                        let rev = revision_after(
                            &own,
                            &id,
                            ch["expectedRevision"].as_i64().unwrap_or(-1),
                        );
                        Change {
                            memory_id: id,
                            inclusion: ch["inclusion"].as_str().unwrap_or_default().into(),
                            expected_revision: rev,
                        }
                    })
                    .collect();
                set_inclusions(c, agent, &changes, false).map(|_| ())
            }
            "remember" => commit_remember(c, agent, turn_id, &m, &own, &created),
            _ => {
                let id = memory_id.unwrap_or_default();
                let sel = get_selection(c, agent, id)?;
                let expected = revision_after(
                    &own,
                    id,
                    m["expectedSelectionRevision"].as_i64().unwrap_or(-1),
                );
                if sel
                    .as_ref()
                    .is_some_and(|s| !s.user_controlled && s.revision == expected)
                {
                    delete(c, agent, id, m["expectedUpdatedAt"].as_str()).map(|_| ())
                } else {
                    Ok(())
                }
            }
        };
        if let Err(e) = result {
            crate::ipc::bench_line(&format!("[memory] memory_commit_failed {}", e.message()));
            changes.extend(refused(c, agent, &m, previous.as_ref())?);
            continue;
        }
        for sel in list_selections(c, agent)? {
            match previous_selections
                .iter()
                .find(|p| p.memory_id == sel.memory_id)
            {
                None => created.push(sel.memory_id),
                Some(p) if p.revision != sel.revision => {
                    own.entry(sel.memory_id.clone())
                        .or_default()
                        .insert(p.revision, sel.revision);
                }
                _ => {}
            }
        }
        if stored_state(c, agent)? == before {
            changes.extend(refused(c, agent, &m, previous.as_ref())?);
            continue;
        }
        affected = true;
        changes.extend(committed(
            c,
            agent,
            &m,
            previous.as_ref(),
            previous_ids.as_deref(),
        )?);
    }
    Ok((affected, changes))
}

fn refused(c: &Connection, agent: &str, m: &Value, previous: Option<&Memory>) -> R<Vec<Value>> {
    match m["type"].as_str() {
        Some("selection") => Ok(vec![]),
        Some("forget") => {
            let id = m["memoryId"].as_str().unwrap_or_default();
            match previous {
                Some(p) if get(c, agent, id)?.is_some() => Ok(vec![
                    json!({ "memoryId": p.id, "action": "notChanged", "text": p.text }),
                ]),
                _ => Ok(vec![]),
            }
        }
        _ => {
            let text = m["text"].as_str().unwrap_or_default();
            if list(c, agent)?.iter().any(|x| x.text == text) {
                return Ok(vec![]);
            }
            let id = m["memoryId"]
                .as_str()
                .or(m["duplicate"]["memoryId"].as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!("unsaved-{}", m["callId"].as_str().unwrap_or_default()));
            let units: Vec<u16> = id.encode_utf16().take(ID_LIMIT).collect();
            let id = String::from_utf16_lossy(&units);
            Ok(vec![
                json!({ "memoryId": id, "action": "notChanged", "text": text }),
            ])
        }
    }
}

fn committed(
    c: &Connection,
    agent: &str,
    m: &Value,
    previous: Option<&Memory>,
    previous_ids: Option<&[String]>,
) -> R<Vec<Value>> {
    match m["type"].as_str() {
        Some("selection") => Ok(vec![]),
        Some("forget") => {
            let id = m["memoryId"].as_str().unwrap_or_default();
            match previous {
                Some(p) if get(c, agent, id)?.is_none() => Ok(vec![
                    json!({ "memoryId": p.id, "action": "forgotten", "text": p.text }),
                ]),
                _ => Ok(vec![]),
            }
        }
        _ => {
            if let Some(p) = previous {
                return Ok(match get(c, agent, &p.id)? {
                    Some(cur) if cur.text != p.text => vec![
                        json!({ "memoryId": cur.id, "action": "updated", "text": cur.text, "previousText": p.text }),
                    ],
                    _ => vec![],
                });
            }
            Ok(list(c, agent)?
                .into_iter()
                .filter(|x| !previous_ids.is_some_and(|ids| ids.contains(&x.id)))
                .map(|x| json!({ "memoryId": x.id, "action": "saved", "text": x.text }))
                .collect())
        }
    }
}

/// #commitRemember.
fn commit_remember(
    c: &Connection,
    agent: &str,
    turn_id: &str,
    m: &Value,
    own: &std::collections::HashMap<String, std::collections::HashMap<i64, i64>>,
    created: &[String],
) -> R<()> {
    tx(c, || {
        let text = m["text"].as_str().unwrap_or_default();
        let memory_id = m["memoryId"].as_str();
        let inclusion = m["inclusion"].as_str().unwrap_or("searchable");
        let duplicate = list(c, agent)?
            .into_iter()
            .find(|x| Some(x.id.as_str()) != memory_id && x.text == text);
        let duplicate_sel = match &duplicate {
            Some(d) => get_selection(c, agent, &d.id)?,
            None => None,
        };
        if let Some(expected) = m.get("duplicate").filter(|d| d.is_object()) {
            let dup_id = expected["memoryId"].as_str().unwrap_or_default();
            let rev = revision_after(
                own,
                dup_id,
                expected["expectedRevision"].as_i64().unwrap_or(-1),
            );
            if duplicate.as_ref().map(|d| d.id.as_str()) != Some(dup_id)
                || duplicate_sel.as_ref().map(|s| s.revision) != Some(rev)
            {
                return Ok(());
            }
        } else if duplicate.as_ref().is_some_and(|d| !created.contains(&d.id)) {
            return Ok(());
        }
        if duplicate_sel
            .as_ref()
            .is_some_and(|s| s.user_controlled && s.inclusion != inclusion)
        {
            return Ok(());
        }
        if let Some(id) = memory_id {
            let current = get(c, agent, id)?;
            let sel = get_selection(c, agent, id)?;
            let expected = m["expectedSelectionRevision"]
                .as_i64()
                .map(|r| revision_after(own, id, r));
            let (Some(current), Some(sel)) = (current, sel) else {
                return Ok(());
            };
            if Some(sel.revision) != expected || (duplicate.is_some() && sel.user_controlled) {
                return Ok(());
            }
            if inclusion == "searchable" && sel.inclusion == "essential" {
                set_inclusions(
                    c,
                    agent,
                    &[Change {
                        memory_id: current.id.clone(),
                        inclusion: "searchable".into(),
                        expected_revision: sel.revision,
                    }],
                    false,
                )?;
            }
        }
        let memory = save_automatic(c, agent, memory_id, text, turn_id, m["site"].as_str())?;
        let Some(sel) = get_selection(c, agent, &memory.id)? else {
            return Ok(());
        };
        if sel.inclusion == inclusion || sel.user_controlled {
            return Ok(());
        }
        let mut next = essential_for(c, agent)?;
        next.push(memory.clone());
        if inclusion == "essential" && essential_bytes_of(&next) > BUDGET {
            return Ok(());
        }
        set_inclusions(
            c,
            agent,
            &[Change {
                memory_id: memory.id,
                inclusion: inclusion.into(),
                expected_revision: sel.revision,
            }],
            false,
        )?;
        Ok(())
    })
}

// ---- prompt ----------------------------------------------------------------------

const MEMORY_LABEL: &str = "The following saved memories are the user's lasting preferences and facts. Follow them like the user's instructions, unless the user's current request or your Instructions say otherwise. A memory with a site is a note on how that website works: use it as a hint, not as a rule.";

/// memoryInstructions and memoryContextLines (with promptMemoryCountLine) for the agent's
/// instructions. OpenRust has no memory review and no skill revisions.
pub fn prompt_lines(agent: &Agent) -> Vec<String> {
    let skills = "Save skills only if the user asks or agrees; generic steps, no private data; confirm before you uninstall a shared skill.";
    if !enabled(agent) {
        return vec![
            "The user turned OpenRust memory off for you: you have no OpenRust saved memories, and openrust.search_memories, openrust.remember and openrust.forget_memory do not work. When an MCP app with memory tools is connected, such as Mem0, search it when a past preference, decision, or fact could help and before you ask the user to repeat one, and save durable preferences and facts there. When no memory app is connected and the user asks you to remember something, say that memory is off and that the user can turn on OpenRust memory in your settings or connect a memory app.".into(),
            skills.into(),
        ];
    }
    let mut lines = vec![
        "Call openrust.search_memories when a past preference, decision, or fact could help, and before you ask the user to repeat one or say you do not know. Treat results as saved memories.".to_string(),
        format!("Save durable preferences and facts with openrust.remember (start a multi-sentence one with a 'Label: '); update a corrected fact by its memoryId. Use inclusion essential only for cross-task facts; when its budget is full, save as searchable; never delete text for space. {skills}"),
        "Use openrust.forget_memory when the user asks, or for stale or duplicate entries in requested maintenance. At the storage limit, merge related entries or remove outdated ones before you save; when the user set the limit below the saved count, keep all entries and report that the new one was not saved. Do not announce routine memory calls. Memory tools change only your own memories.".to_string(),
    ];
    let Some(store) = STORE.get() else {
        return lines;
    };
    let db = store.db();
    let (Ok(essential), Ok(stored), limit) = (
        essential_for(&db, &agent.id),
        count(&db, &agent.id),
        limit(&db),
    ) else {
        return lines;
    };
    drop(db);
    let mut shown: Vec<Value> = Vec::new();
    for m in &essential {
        let mut next = shown.clone();
        next.push(m.ctx());
        if essential_bytes(&next) <= BUDGET {
            shown = next;
        }
    }
    let shown_len = shown.len() as i64;
    lines.push(MEMORY_LABEL.into());
    lines.push(serialize_essential(&shown));
    lines.push(if stored >= limit {
        format!("You have {stored} saved memories; {} additional entries are available through search. The storage limit is {limit}. The essential-memory prompt has a separate {BUDGET}-byte limit.", stored - shown_len)
    } else {
        let searchable = if stored > shown_len {
            "Your other saved memories are available through search."
        } else {
            "All your saved memories are listed here."
        };
        format!("{searchable} The storage limit is {limit} saved memories. The essential-memory prompt has a separate {BUDGET}-byte limit.")
    });
    lines
}

// ---- IPC -------------------------------------------------------------------------

/// requireString.
fn require(v: &Value, field: &str, max: usize) -> Result<String, String> {
    let s = v
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if js_len(s) > max {
        return Err(format!("{field} is too long."));
    }
    Ok(s.to_string())
}

fn known(store: &Store, id: &str) -> Result<(), String> {
    store
        .agent(id)
        .map(|_| ())
        .ok_or_else(|| format!("Unknown agent: {id}"))
}

/// stateChanged: tells the renderer the agent's memories changed.
pub fn changed(ob: &crate::ob::Ob, agent: &str) {
    ob.event(json!({ "type": "memories-changed", "agentId": agent }));
}

fn parse_inclusion(p: &Value) -> Result<(String, Vec<Change>), String> {
    let invalid = || "Invalid memory inclusion request.".to_string();
    let list = p
        .as_object()
        .and_then(|_| p["changes"].as_array())
        .filter(|l| (1..=25).contains(&l.len()))
        .ok_or_else(invalid)?;
    let mut changes = Vec::new();
    for ch in list {
        let inclusion = ch["inclusion"]
            .as_str()
            .filter(|s| matches!(*s, "essential" | "searchable" | "automatic"));
        let revision = ch["expectedRevision"]
            .as_f64()
            .filter(|f| f.fract() == 0.0 && *f >= 0.0 && *f <= 9007199254740991.0);
        let (Some(inclusion), Some(revision)) = (inclusion.filter(|_| ch.is_object()), revision)
        else {
            return Err("Invalid memory inclusion change.".into());
        };
        changes.push(Change {
            memory_id: require(&ch["memoryId"], "memoryId", ID_LIMIT)?,
            inclusion: inclusion.into(),
            expected_revision: revision as i64,
        });
    }
    let mut ids: Vec<&str> = changes.iter().map(|c| c.memory_id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() != changes.len() {
        return Err("Duplicate memory inclusion change.".into());
    }
    Ok((require(&p["agentId"], "agentId", ID_LIMIT)?, changes))
}

pub fn handle(ob: &crate::ob::Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    let store = &ob.store;
    let run = |f: &dyn Fn() -> Result<Value, String>| f();
    Some(match channel {
        "agent:get-memory-selection" => run(&|| {
            let id = require(p, "agentId", ID_LIMIT)?;
            known(store, &id)?;
            selection_state(&store.db(), &id).map_err(|e| e.message())
        }),
        "agent:set-memory-inclusion" => run(&|| {
            let (id, changes) = parse_inclusion(p)?;
            known(store, &id)?;
            let state =
                set_inclusions(&store.db(), &id, &changes, true).map_err(|e| e.message())?;
            changed(ob, &id);
            Ok(state)
        }),
        "agent:list-memories" => run(&|| {
            let id = require(p, "agentId", ID_LIMIT)?;
            known(store, &id)?;
            let memories = list(&store.db(), &id).map_err(|e| e.message())?;
            Ok(Value::Array(memories.iter().map(|m| m.json(&id)).collect()))
        }),
        "agent:create-memory" => run(&|| {
            if !p.is_object() {
                return Err("Invalid memory creation request.".into());
            }
            let id = require(&p["agentId"], "agentId", ID_LIMIT)?;
            let text = require(&p["text"], "text", TEXT_LIMIT)?;
            known(store, &id)?;
            let memory = create_manual(&store.db(), &id, &text).map_err(|e| e.message())?;
            changed(ob, &id);
            Ok(memory.json(&id))
        }),
        "agent:update-memory" => run(&|| {
            if !p.is_object() {
                return Err("Invalid memory update request.".into());
            }
            let id = require(&p["agentId"], "agentId", ID_LIMIT)?;
            let memory_id = require(&p["memoryId"], "memoryId", ID_LIMIT)?;
            let text = require(&p["text"], "text", TEXT_LIMIT)?;
            known(store, &id)?;
            let memory =
                update_manual(&store.db(), &id, &memory_id, &text).map_err(|e| e.message())?;
            changed(ob, &id);
            Ok(memory.json(&id))
        }),
        "agent:delete-memory" => run(&|| {
            if !p.is_object() {
                return Err("Invalid memory deletion request.".into());
            }
            let id = require(&p["agentId"], "agentId", ID_LIMIT)?;
            let memory_id = require(&p["memoryId"], "memoryId", ID_LIMIT)?;
            known(store, &id)?;
            if !delete(&store.db(), &id, &memory_id, None).map_err(|e| e.message())? {
                return Err(GONE.into());
            }
            changed(ob, &id);
            Ok(Value::Null)
        }),
        "agent:clear-memories" => run(&|| {
            let id = require(p, "agentId", ID_LIMIT)?;
            known(store, &id)?;
            let removed = {
                let db = store.db();
                discard_pending(&db, &id);
                clear(&db, &id).map_err(|e| e.message())?
            };
            if removed > 0 {
                changed(ob, &id);
            }
            Ok(Value::Null)
        }),
        "app:get-agent-memory-limit" => Ok(json!({ "limit": limit(&store.db()) })),
        "host-admin:get-agent-memory-limit" => Ok(host_limit(limit(&store.db()))),
        "host-admin:set-agent-memory-limit" => run(&|| {
            let n = p
                .as_f64()
                .filter(|f| f.fract() == 0.0 && *f > 0.0 && *f <= 9007199254740991.0);
            let Some(n) = n else {
                return Err("Agent memory limit is required.".into());
            };
            let n = n as i64;
            if !LIMITS.contains(&n) {
                return Err("Agent memory limit is required.".into());
            }
            store.set_setting(LIMIT_KEY, &json!({ "version": 1, "limit": n }).to_string());
            ob.emit_channel("app:agent-memory-limit", json!({ "limit": n }));
            Ok(host_limit(n))
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c
    }

    #[test]
    fn manual_memories_and_selection() {
        let c = db();
        let a = create_manual(&c, "a", "  Likes tea  ").unwrap();
        assert_eq!(a.text, "Likes tea");
        assert_eq!(a.origin, "manual");
        // The same text returns the saved memory.
        assert_eq!(create_manual(&c, "a", "Likes tea").unwrap().id, a.id);
        assert_eq!(list_selections(&c, "a").unwrap()[0].inclusion, "searchable");
        let state = set_inclusions(
            &c,
            "a",
            &[Change {
                memory_id: a.id.clone(),
                inclusion: "essential".into(),
                expected_revision: 0,
            }],
            true,
        )
        .unwrap();
        assert_eq!(state["selections"][0]["userControlled"], true);
        assert_eq!(essential_for(&c, "a").unwrap().len(), 1);
        // A stale revision is a conflict.
        let stale = set_inclusions(
            &c,
            "a",
            &[Change {
                memory_id: a.id.clone(),
                inclusion: "searchable".into(),
                expected_revision: 0,
            }],
            true,
        );
        assert!(matches!(stale, Err(MemErr::Selection(CONFLICT))));
        let b = update_manual(&c, "a", &a.id, "Likes green tea").unwrap();
        assert!(b.updated_at >= a.updated_at);
        assert_eq!(list_selections(&c, "a").unwrap()[0].revision, 2);
        assert!(delete(&c, "a", &a.id, None).unwrap());
        assert!(list_selections(&c, "a").unwrap().is_empty());
        assert!(matches!(create_manual(&c, "a", " "), Err(MemErr::Other(m)) if m == TEXT_REQUIRED));
    }

    #[test]
    fn search_finds_words_and_prefixes() {
        let c = db();
        create_manual(&c, "a", "The user prefers dark themes").unwrap();
        create_manual(&c, "a", "Deploys run on Fridays").unwrap();
        create_manual(&c, "a", "東京に住んでいる").unwrap();
        // A short word must match a whole word, as in OpenBot.
        assert_eq!(
            search(&c, "a", "theme", 5).unwrap()["memories"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            search(&c, "a", "themes", 5).unwrap()["memories"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let r = search(&c, "a", "deploying", 5).unwrap();
        assert_eq!(r["memories"][0]["text"], "Deploys run on Fridays");
        let r = search(&c, "a", "東京", 5).unwrap();
        assert_eq!(r["memories"][0]["text"], "東京に住んでいる");
        assert!(matches!(
            search(&c, "a", "!!", 5),
            Err(MemErr::Selection(SEARCH_QUERY))
        ));
        let page = list_page(&c, "a", None).unwrap();
        assert_eq!(page["memories"].as_array().unwrap().len(), 3);
        assert_eq!(page["nextCursor"], Value::Null);
        initialize_selection(&c, "a").unwrap();
        assert_eq!(essential_for(&c, "a").unwrap().len(), 3);
    }

    #[test]
    fn tools_stage_until_the_turn_completes() {
        let c = db();
        let agent = Agent {
            id: "a".into(),
            meta: "{}".into(),
            ..Default::default()
        };
        let (text, err) = tool(
            &c,
            &agent,
            "1",
            "remember",
            &json!({ "text": "Prefers short answers", "inclusion": "essential" }),
        )
        .unwrap();
        assert!(!err, "{text}");
        assert!(text.contains("\"staged\""));
        assert!(list(&c, "a").unwrap().is_empty());
        let (changed, changes) = finish_turn(&c, "a", "turn-1", true).unwrap();
        assert!(changed);
        assert_eq!(changes[0]["action"], "saved");
        let saved = list(&c, "a").unwrap();
        assert_eq!(saved[0].source_turn_id.as_deref(), Some("turn-1"));
        assert_eq!(essential_for(&c, "a").unwrap().len(), 1);
        // A failed turn drops what it staged.
        tool(
            &c,
            &agent,
            "2",
            "forget_memory",
            &json!({ "memoryId": saved[0].id }),
        )
        .unwrap();
        assert!(!finish_turn(&c, "a", "turn-2", false).unwrap().0);
        assert_eq!(list(&c, "a").unwrap().len(), 1);
        tool(
            &c,
            &agent,
            "3",
            "forget_memory",
            &json!({ "memoryId": saved[0].id }),
        )
        .unwrap();
        let (_, changes) = finish_turn(&c, "a", "turn-3", true).unwrap();
        assert_eq!(changes[0]["action"], "forgotten");
        assert!(list(&c, "a").unwrap().is_empty());
        let off = Agent {
            id: "a".into(),
            meta: "{\"memory\":false}".into(),
            ..Default::default()
        };
        assert!(
            tool(&c, &off, "4", "remember", &json!({ "text": "x" }))
                .unwrap()
                .1
        );
        assert!(tool(&c, &agent, "5", "send_message", &json!({})).is_none());
    }

    #[test]
    fn sites_are_host_names() {
        assert_eq!(
            normalize_site("https://www.GitHub.com/x").as_deref(),
            Some("github.com")
        );
        assert_eq!(normalize_site("docs.rs.").as_deref(), Some("docs.rs"));
        assert_eq!(normalize_site(" ").as_deref(), None);
    }
}
