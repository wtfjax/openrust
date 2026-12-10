//! SQLite persistence: agents, messages and a crash-safe FIFO queue.
//!
//! One connection per process (WAL mode), so the GUI and the `openrust mcp`
//! helper processes that agents spawn can share the database safely.

use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn new_id() -> String {
    // 16 random-ish hex chars: time + process + counter mixed through splitmix64.
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut x = (now_ms() as u64)
        ^ ((std::process::id() as u64) << 32)
        ^ COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    format!("{x:016x}")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub model: String,
    pub instructions: String,
    pub workspace: String,
    pub session_id: Option<String>,
    pub paused: bool,
    /// Base URL for OpenAI-compatible providers.
    pub endpoint: String,
    /// API key for OpenAI-compatible providers (stored locally only).
    pub api_key: String,
    /// Command line for custom ACP agents.
    pub command: String,
    pub created_at: i64,
    pub position: i64,
    /// OpenBot interface fields (avatar, title, description, reasoning…) as JSON.
    pub meta: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub id: i64,
    pub agent_id: String,
    /// `user`, `assistant`, `agent` (from another agent), `tool`, `error`, `system`.
    pub role: String,
    pub author: String,
    pub content: String,
    pub created_at: i64,
    /// Id the renderer already knows this message by (the queue delivery
    /// `q<id>` for user messages), so its optimistic copy is replaced.
    pub ext_id: Option<String>,
    /// The message this one replies to.
    pub reply_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueueItem {
    pub id: i64,
    pub agent_id: String,
    pub author: String,
    /// `user` or `agent`.
    pub kind: String,
    pub content: String,
    pub created_at: i64,
}

pub struct Store {
    conn: Mutex<Connection>,
    restart_gate: Mutex<bool>,
    provider_activity: Mutex<HashMap<String, usize>>,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS agents (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL DEFAULT '',
    instructions TEXT NOT NULL DEFAULT '',
    workspace TEXT NOT NULL,
    session_id TEXT,
    paused INTEGER NOT NULL DEFAULT 0,
    endpoint TEXT NOT NULL DEFAULT '',
    api_key TEXT NOT NULL DEFAULT '',
    command TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    position INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id TEXT NOT NULL,
    role TEXT NOT NULL,
    author TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS messages_agent ON messages(agent_id, id);
CREATE INDEX IF NOT EXISTS messages_agent_created ON messages(agent_id, created_at);
CREATE TABLE IF NOT EXISTS queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id TEXT NOT NULL,
    author TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL DEFAULT 'user',
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending'
);
CREATE INDEX IF NOT EXISTS queue_agent ON queue(agent_id, state, id);
CREATE TABLE IF NOT EXISTS routines (
    id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL,
    name TEXT NOT NULL,
    instruction TEXT NOT NULL,
    active INTEGER NOT NULL,
    timezone TEXT NOT NULL,
    limit_policy TEXT NOT NULL,
    missed_policy TEXT NOT NULL,
    run_in TEXT NOT NULL DEFAULT 'chat',
    check_script TEXT,
    paused_by_run TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    trigger_id TEXT NOT NULL,
    schedule_json TEXT NOT NULL,
    next_run_at TEXT NOT NULL,
    trigger_created_at TEXT NOT NULL,
    trigger_updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS routines_agent ON routines(agent_id);
CREATE TABLE IF NOT EXISTS routine_runs (
    id TEXT PRIMARY KEY,
    routine_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    trigger_id TEXT,
    kind TEXT NOT NULL,
    source TEXT,
    scheduled_for TEXT NOT NULL,
    routine_name TEXT NOT NULL,
    instruction TEXT NOT NULL,
    status TEXT NOT NULL,
    error TEXT,
    missed_count INTEGER,
    missed_until TEXT,
    delivery_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS routine_runs_routine ON routine_runs(routine_id, created_at);
CREATE INDEX IF NOT EXISTS routine_runs_delivery ON routine_runs(delivery_id);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS provider_account_metadata (
    provider TEXT NOT NULL,
    account_id TEXT NOT NULL,
    state TEXT NOT NULL,
    label TEXT,
    email TEXT,
    uses_api_key INTEGER CHECK (uses_api_key IN (0, 1)),
    PRIMARY KEY (provider, account_id)
);
CREATE TABLE IF NOT EXISTS provider_account_keys (
    provider TEXT NOT NULL,
    account_id TEXT NOT NULL,
    encrypted TEXT NOT NULL,
    PRIMARY KEY (provider, account_id),
    FOREIGN KEY (provider, account_id) REFERENCES provider_account_metadata(provider, account_id)
        ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS provider_account_pools (
    provider TEXT PRIMARY KEY,
    left_out TEXT NOT NULL,
    strategy TEXT CHECK (strategy IN ('spread'))
);
PRAGMA user_version = 1;
"#;

const AGENT_COLS: &str = "id, name, provider, model, instructions, workspace, session_id, paused, endpoint, api_key, command, created_at, position, meta";

fn migrate(conn: &Connection) {
    let _ = conn.execute_batch(crate::workflows::SCHEMA);
    if let Err(e) = conn.execute_batch(crate::memories::SCHEMA) {
        eprintln!("memories schema: {e}");
    }
    let has_meta = conn.prepare("SELECT meta FROM agents LIMIT 0").is_ok();
    if !has_meta {
        let _ = conn.execute_batch("ALTER TABLE agents ADD COLUMN meta TEXT NOT NULL DEFAULT '{}'");
    }
    if conn.prepare("SELECT ord FROM queue LIMIT 0").is_err() {
        let _ = conn.execute_batch(
            "ALTER TABLE queue ADD COLUMN ord INTEGER;
             ALTER TABLE queue ADD COLUMN edit_id TEXT;
             ALTER TABLE queue ADD COLUMN edit_started INTEGER;
             ALTER TABLE queue ADD COLUMN finished_edits TEXT;
             ALTER TABLE queue ADD COLUMN steer_fallback TEXT;",
        );
    }
    if conn.prepare("SELECT ext_id FROM messages LIMIT 0").is_err() {
        let _ = conn.execute_batch("ALTER TABLE messages ADD COLUMN ext_id TEXT");
    }
    crate::message_marks::migrate(conn);
    crate::turn_state::migrate(conn);
    crate::usage_limits::migrate(conn);
    crate::attachments::migrate(conn);
    crate::tasks::migrate(conn);
    crate::browser_profiles::migrate(conn);
    crate::conversation_reads::migrate(conn);
}

fn row_agent(r: &rusqlite::Row) -> rusqlite::Result<Agent> {
    Ok(Agent {
        id: r.get(0)?,
        name: r.get(1)?,
        provider: r.get(2)?,
        model: r.get(3)?,
        instructions: r.get(4)?,
        workspace: r.get(5)?,
        session_id: r.get(6)?,
        paused: r.get::<_, i64>(7)? != 0,
        endpoint: r.get(8)?,
        api_key: r.get(9)?,
        command: r.get(10)?,
        created_at: r.get(11)?,
        position: r.get(12)?,
        meta: r.get(13)?,
    })
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;",
        )?;
        conn.execute_batch(SCHEMA)?;
        conn.execute_batch(crate::channels::SCHEMA)?;
        conn.execute_batch(crate::messaging::SCHEMA)?;
        conn.execute_batch(crate::agent_waits::SCHEMA)?;
        conn.execute_batch(crate::agent_import::SCHEMA)?;
        migrate(&conn);
        Ok(Store {
            conn: Mutex::new(conn),
            restart_gate: Mutex::new(false),
            provider_activity: Mutex::new(HashMap::new()),
        })
    }

    #[cfg(test)]
    pub fn memory() -> Store {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(crate::channels::SCHEMA).unwrap();
        conn.execute_batch(crate::messaging::SCHEMA).unwrap();
        conn.execute_batch(crate::agent_waits::SCHEMA).unwrap();
        conn.execute_batch(crate::agent_import::SCHEMA).unwrap();
        migrate(&conn);
        Store {
            conn: Mutex::new(conn),
            restart_gate: Mutex::new(false),
            provider_activity: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn restart_gate(&self) -> std::sync::MutexGuard<'_, bool> {
        self.restart_gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn admit_work(&self) -> Option<std::sync::MutexGuard<'_, bool>> {
        let gate = self.restart_gate();
        (!*gate).then_some(gate)
    }

    pub(crate) fn provider_activity(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.provider_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Changes whenever *another* connection commits (e.g. an `openrust mcp` helper).
    pub fn data_version(&self) -> i64 {
        self.db()
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap_or(0)
    }

    /// Items left `running` by a crash go back to the front of the queue.
    pub fn recover_queue(&self) {
        let mut db = self.db();
        let result = (|| -> rusqlite::Result<()> {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            crate::channels::turns::recover_interrupted(&tx)?;
            tx.execute("UPDATE queue SET state='pending' WHERE state='running'", [])?;
            tx.commit()
        })();
        if let Err(error) = result {
            eprintln!("[queue] could not recover interrupted turns: {error}");
        }
    }

    // ---- agents -------------------------------------------------------------

    pub fn agents(&self) -> Vec<Agent> {
        let db = self.db();
        let mut st = db
            .prepare(&format!(
                "SELECT {AGENT_COLS} FROM agents ORDER BY position, created_at"
            ))
            .unwrap();
        st.query_map([], row_agent)
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn agent(&self, id: &str) -> Option<Agent> {
        Self::agent_in(&self.db(), id).ok().flatten()
    }

    pub(crate) fn agent_in(db: &Connection, id: &str) -> rusqlite::Result<Option<Agent>> {
        db.query_row(
            &format!("SELECT {AGENT_COLS} FROM agents WHERE id=?1"),
            [id],
            row_agent,
        )
        .optional()
    }

    pub fn agent_by_name(&self, name: &str) -> Option<Agent> {
        let needle = name.trim().to_lowercase();
        self.agents()
            .into_iter()
            .find(|a| a.id == name.trim() || a.name.to_lowercase() == needle)
    }

    pub fn insert_agent(&self, a: &Agent) -> rusqlite::Result<()> {
        Self::insert_agent_in(&self.db(), a)
    }

    pub(crate) fn insert_agent_in(db: &Connection, a: &Agent) -> rusqlite::Result<()> {
        let pos: i64 = db
            .query_row("SELECT COALESCE(MAX(position),0)+1 FROM agents", [], |r| {
                r.get(0)
            })
            .unwrap_or(0);
        let changed = db.execute(
            &format!(
                "INSERT INTO agents ({AGENT_COLS})
             SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14
             WHERE NOT EXISTS(SELECT 1 FROM settings WHERE key=?15 AND value='1')"
            ),
            params![
                a.id,
                a.name,
                a.provider,
                a.model,
                a.instructions,
                a.workspace,
                a.session_id,
                a.paused as i64,
                a.endpoint,
                a.api_key,
                a.command,
                a.created_at,
                pos,
                if a.meta.is_empty() {
                    "{}"
                } else {
                    a.meta.as_str()
                },
                crate::provider_use::key(&a.provider)
            ],
        )?;
        if changed == 0 {
            return Err(crate::provider_use::assignment_error(&a.provider));
        }
        Ok(())
    }

    pub fn update_agent(&self, a: &Agent) -> rusqlite::Result<()> {
        Self::update_agent_in(&self.db(), a)
    }

    pub(crate) fn update_agent_in(db: &Connection, a: &Agent) -> rusqlite::Result<()> {
        let changed = db.execute(
            "UPDATE agents SET name=?2, provider=?3, model=?4, instructions=?5, workspace=?6, session_id=?7,
             paused=?8, endpoint=?9, api_key=?10, command=?11, meta=?12 WHERE id=?1
             AND ((provider=?3 AND model=?4) OR NOT EXISTS(SELECT 1 FROM settings WHERE key=?13 AND value='1'))",
            params![
                a.id, a.name, a.provider, a.model, a.instructions, a.workspace, a.session_id,
                a.paused as i64, a.endpoint, a.api_key, a.command,
                if a.meta.is_empty() { "{}" } else { a.meta.as_str() },
                crate::provider_use::key(&a.provider)
            ],
        )?;
        if changed == 0
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1)",
                [&a.id],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(crate::provider_use::assignment_error(&a.provider));
        }
        Ok(())
    }

    pub fn delete_agent(&self, id: &str) {
        let mut connection = self.db();
        let Ok(db) = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        else {
            return;
        };
        let _ = db.execute("DELETE FROM queue WHERE agent_id=?1", [id]);
        let _ = db.execute("DELETE FROM messages WHERE agent_id=?1", [id]);
        let _ = db.execute("DELETE FROM routine_runs WHERE agent_id=?1", [id]);
        let _ = db.execute("DELETE FROM routines WHERE agent_id=?1", [id]);
        let _ = db.execute(
            "DELETE FROM projection_agent_memories WHERE agent_id=?1",
            [id],
        );
        crate::memories::discard_pending(&db, id);
        crate::message_marks::forget(&db, id);
        crate::conversation_reads::forget(&db, id);
        if db.execute("DELETE FROM agents WHERE id=?1", [id]).is_ok() {
            let _ = crate::dashboard::remove_agent(&db, id);
            let _ = db.commit();
        }
    }

    pub fn set_session(&self, id: &str, session: Option<&str>) {
        let _ = self.db().execute(
            "UPDATE agents SET session_id=?2 WHERE id=?1",
            params![id, session],
        );
    }

    // ---- messages -----------------------------------------------------------

    pub fn messages(&self, agent_id: &str, limit: usize) -> Vec<Message> {
        self.messages_before(agent_id, None, limit)
    }

    pub(crate) fn messages_before(
        &self,
        agent_id: &str,
        before: Option<i64>,
        limit: usize,
    ) -> Vec<Message> {
        let db = self.db();
        let mut st = db
            .prepare(
                "SELECT id, agent_id, role, author, content, created_at, ext_id, reply_to FROM
                 (SELECT * FROM messages WHERE agent_id=?1 AND (?3 IS NULL OR id < ?3)
                  ORDER BY id DESC LIMIT ?2) ORDER BY id",
            )
            .unwrap();
        st.query_map(params![agent_id, limit as i64, before], |r| {
            Ok(Message {
                id: r.get(0)?,
                agent_id: r.get(1)?,
                role: r.get(2)?,
                author: r.get(3)?,
                content: r.get(4)?,
                created_at: r.get(5)?,
                ext_id: r.get(6)?,
                reply_to: r.get(7)?,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    pub fn add_message(&self, agent_id: &str, role: &str, author: &str, content: &str) -> i64 {
        self.add_message_ext(agent_id, role, author, content, None)
    }

    pub fn add_message_ext(
        &self,
        agent_id: &str,
        role: &str,
        author: &str,
        content: &str,
        ext_id: Option<&str>,
    ) -> i64 {
        let db = self.db();
        // A retried message is already in the chat.
        if let Some(ext) = ext_id {
            let kept = db.query_row(
                "SELECT id FROM messages WHERE agent_id = ?1 AND ext_id = ?2",
                params![agent_id, ext],
                |r| r.get(0),
            );
            if let Ok(row) = kept {
                return row;
            }
        }
        let _ = db.execute(
            "INSERT INTO messages (agent_id, role, author, content, created_at, ext_id) VALUES (?1,?2,?3,?4,?5,?6)",
            params![agent_id, role, author, content, now_ms(), ext_id],
        );
        db.last_insert_rowid()
    }

    pub fn clear_messages(&self, agent_id: &str) {
        let _ = self
            .db()
            .execute("DELETE FROM messages WHERE agent_id=?1", [agent_id]);
        crate::message_marks::forget(&self.db(), agent_id);
    }

    // ---- queue --------------------------------------------------------------

    pub fn enqueue(&self, agent_id: &str, author: &str, kind: &str, content: &str) -> i64 {
        let db = self.db();
        Self::enqueue_in(&db, agent_id, author, kind, content)
            .unwrap_or_else(|_| db.last_insert_rowid())
    }

    pub(crate) fn enqueue_in(
        db: &Connection,
        agent_id: &str,
        author: &str,
        kind: &str,
        content: &str,
    ) -> rusqlite::Result<i64> {
        db.execute(
            "INSERT INTO queue (agent_id, author, kind, content, created_at) VALUES (?1,?2,?3,?4,?5)",
            params![agent_id, author, kind, content, now_ms()],
        )?;
        Ok(db.last_insert_rowid())
    }

    pub fn queue(&self, agent_id: &str) -> Vec<QueueItem> {
        let db = self.db();
        let mut st = db
            .prepare(
                "SELECT id, agent_id, author, kind, content, created_at FROM queue
                 WHERE agent_id=?1 AND state='pending' ORDER BY COALESCE(ord, id), id",
            )
            .unwrap();
        st.query_map([agent_id], |r| {
            Ok(QueueItem {
                id: r.get(0)?,
                agent_id: r.get(1)?,
                author: r.get(2)?,
                kind: r.get(3)?,
                content: r.get(4)?,
                created_at: r.get(5)?,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    pub fn pending_counts(&self) -> HashMap<String, usize> {
        let db = self.db();
        let mut st = db
            .prepare("SELECT agent_id, COUNT(*) FROM queue WHERE state='pending' GROUP BY agent_id")
            .unwrap();
        st.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// The item a lane would start next (its queue head), without claiming it.
    pub fn peek_next(&self, agent_id: &str) -> Option<QueueItem> {
        Self::next_pending(&self.db(), agent_id)
    }

    pub(crate) fn next_pending(db: &Connection, agent_id: &str) -> Option<QueueItem> {
        db.query_row(
            "SELECT id, agent_id, author, kind, content, created_at FROM queue
                 WHERE agent_id=?1 AND state='pending'
                   AND NOT (edit_id IS NOT NULL AND edit_started > ?2)
                 ORDER BY COALESCE(ord, id), id LIMIT 1",
            params![agent_id, now_ms() - crate::queue_controls::EDIT_HOLD_MS],
            |r| {
                Ok(QueueItem {
                    id: r.get(0)?,
                    agent_id: r.get(1)?,
                    author: r.get(2)?,
                    kind: r.get(3)?,
                    content: r.get(4)?,
                    created_at: r.get(5)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Atomically claims the oldest pending item of an agent (FIFO).
    pub fn claim_next(&self, agent_id: &str) -> Option<QueueItem> {
        let _admission = self.admit_work()?;
        if crate::context::is_compacting(agent_id) {
            return None;
        }
        let db = self.db();
        let item = Self::next_pending(&db, agent_id)?;
        let changed = db
            .execute(
                "UPDATE queue SET state='running' WHERE id=?1 AND state='pending'",
                [item.id],
            )
            .unwrap_or(0);
        (changed == 1).then_some(item)
    }

    pub fn finish_item(&self, id: i64) {
        let _ = self.db().execute("DELETE FROM queue WHERE id=?1", [id]);
    }

    pub fn cancel_item(&self, id: i64) {
        let _ = self
            .db()
            .execute("DELETE FROM queue WHERE id=?1 AND state='pending'", [id]);
    }

    // ---- settings -----------------------------------------------------------

    pub fn setting(&self, key: &str) -> Option<String> {
        Self::setting_in(&self.db(), key).ok().flatten()
    }

    pub(crate) fn setting_in(db: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
        db.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
            r.get(0)
        })
        .optional()
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        let _ = Self::set_setting_in(&self.db(), key, value);
    }

    pub(crate) fn set_setting_in(db: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
        db.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) {
        let _ = self
            .db()
            .execute("DELETE FROM settings WHERE key=?1", [key]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str) -> Agent {
        Agent {
            id: new_id(),
            name: name.into(),
            provider: "claude".into(),
            workspace: "/tmp".into(),
            created_at: now_ms(),
            ..Default::default()
        }
    }

    #[test]
    fn queue_is_fifo_and_claim_is_exclusive() {
        let s = Store::memory();
        let a = agent("A");
        s.insert_agent(&a).unwrap();
        s.enqueue(&a.id, "you", "user", "one");
        s.enqueue(&a.id, "you", "user", "two");
        let first = s.claim_next(&a.id).unwrap();
        assert_eq!(first.content, "one");
        assert_eq!(s.queue(&a.id).len(), 1);
        s.finish_item(first.id);
        assert_eq!(s.claim_next(&a.id).unwrap().content, "two");
        assert!(s.claim_next(&a.id).is_none());
    }

    #[test]
    fn crashed_items_are_recovered() {
        let s = Store::memory();
        let a = agent("A");
        s.insert_agent(&a).unwrap();
        s.enqueue(&a.id, "you", "user", "x");
        s.claim_next(&a.id).unwrap();
        assert!(s.claim_next(&a.id).is_none());
        s.recover_queue();
        assert_eq!(s.claim_next(&a.id).unwrap().content, "x");
    }

    #[test]
    fn agents_roundtrip_and_delete_cascade() {
        let s = Store::memory();
        let mut a = agent("Alice");
        s.insert_agent(&a).unwrap();
        a.model = "opus".into();
        a.paused = true;
        s.update_agent(&a).unwrap();
        let got = s.agent(&a.id).unwrap();
        assert_eq!(got.model, "opus");
        assert!(got.paused);
        assert_eq!(s.agent_by_name("alice").unwrap().id, a.id);
        s.add_message(&a.id, "user", "you", "hi");
        s.delete_agent(&a.id);
        assert!(s.agent(&a.id).is_none());
        assert!(s.messages(&a.id, 10).is_empty());
    }

    #[test]
    fn messages_limit_keeps_latest_in_order() {
        let s = Store::memory();
        let a = agent("A");
        s.insert_agent(&a).unwrap();
        for i in 0..5 {
            s.add_message(&a.id, "user", "you", &i.to_string());
        }
        let m = s.messages(&a.id, 2);
        assert_eq!(
            m.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            ["3", "4"]
        );
    }
}
