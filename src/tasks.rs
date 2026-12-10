//! Agent tasks (backend/agent-tasks/agent-tasks.ts, agent-threads/agent-thread-store.ts and the task
//! methods of agent-service.ts): conversations an agent runs beside its main chat, each with its own
//! queue, provider session and turns, up to the agent's task limit at once.
//!
//! A task's id is its thread id (`openbot-thread-<uuid>`, as OpenBot gives new threads), and that
//! id is the task's lane: its messages and queued deliveries are kept under it in the same
//! `messages` and `queue` tables the main chat keeps under the agent id.

use crate::ob::{Ob, iso};
use crate::store::{Agent, Store, now_ms};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

pub const OPEN_LIMIT: usize = 50;
const TITLE_LIMIT: usize = 120;
const PROGRESS_LIMIT: usize = 500;
const ERROR_LIMIT: usize = 2_000;
const QUEUED_PREVIEW: usize = 500;
const IDENTIFIER_LIMIT: usize = 128;
const LIMIT_MAX: i64 = 4;
const READS_LIMIT: usize = 1000;
const STOP_WAIT: Duration = Duration::from_secs(15);
const THREAD_PREFIX: &str = "openbot-thread-";

pub const THREAD_NOT_FOUND: &str = "This thread is not available.";
pub const THREAD_ARCHIVED: &str = "This thread is archived. Restore it to send a message.";
const TITLE_REQUIRED: &str = "Give the thread a short title.";
const STILL_RUNNING: &str = "This thread still runs. Stop it, then try again.";
const BRANCH_SOURCE_BUSY: &str = "Stop the current turn before you branch this chat.";
const BRANCH_MESSAGE_NOT_FOUND: &str = "You can branch only from a finished answer of the agent.";
const QUEUED_UNAVAILABLE: &str = "This queued message is no longer available.";
const BRANCH_TITLE: &str = "Branched chat";

fn open_limit_reached() -> String {
    format!(
        "This agent has {OPEN_LIMIT} open threads. Archive a thread, then start or restore another one."
    )
}

pub fn migrate(conn: &rusqlite::Connection) {
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_tasks (
            id TEXT PRIMARY KEY,
            agent_id TEXT NOT NULL,
            origin TEXT NOT NULL,
            title TEXT NOT NULL,
            title_source TEXT NOT NULL,
            routine_id TEXT,
            branch_source_thread TEXT,
            branch_source_message TEXT,
            branch_through_message TEXT,
            branch_request_id TEXT,
            session_id TEXT,
            session_provider TEXT,
            outcome TEXT,
            error TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            closed_at TEXT
        );
        CREATE INDEX IF NOT EXISTS agent_tasks_agent ON agent_tasks(agent_id, closed_at, updated_at);",
    );
    // A close the agent asked for from its MCP bridge, and the key of a start_task call.
    for column in [
        "close_requested INTEGER NOT NULL DEFAULT 0",
        "start_key TEXT",
    ] {
        let name = column.split(' ').next().unwrap_or_default();
        if conn
            .prepare(&format!("SELECT {name} FROM agent_tasks LIMIT 0"))
            .is_err()
        {
            let _ = conn.execute_batch(&format!("ALTER TABLE agent_tasks ADD COLUMN {column}"));
        }
    }
    if conn
        .prepare("SELECT session_provider FROM agent_tasks LIMIT 0")
        .is_err()
        && let Ok(tx) = conn.unchecked_transaction()
    {
        // Preserve older bindings under the provider recorded for their owner.
        if tx.execute_batch(
            "ALTER TABLE agent_tasks ADD COLUMN session_provider TEXT;
             UPDATE agent_tasks SET session_provider = (SELECT provider FROM agents WHERE id = agent_tasks.agent_id)
             WHERE session_id IS NOT NULL;",
        ).is_ok() {
            let _ = tx.commit();
        }
    }
}

/// The queue kind of a message an agent's own chat sends to its task (the brief and follow-ups).
pub const BRIEF_KIND: &str = "task-brief";
/// The queue kind (and message role) of a task report in the main chat.
pub const REPORT_KIND: &str = "task-report";
const UNFINISHED_LIMIT: usize = 8;
const REPORT_ANSWER_LIMIT: usize = 6000;
const REPORT_ERROR_LIMIT: usize = 500;
const REPORT_RUNNING_LIMIT: usize = 8;
const CUT_MARK: &str = "[…]";
const SEPARATOR: &str = "--- collaborator message ---";
const MESSAGE_TEXT_LIMIT: usize = 100_000;

/// A task's branch (AgentTaskBranch, stored).
#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub source_thread: String,
    pub source_message: String,
    pub through_message: String,
}

/// AgentThreadRecord.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    pub agent_id: String,
    pub origin: String,
    pub title: String,
    pub title_source: String,
    pub routine_id: Option<String>,
    pub branch: Option<Branch>,
    pub session_id: Option<String>,
    pub outcome: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
}

const COLUMNS: &str = "id, agent_id, origin, title, title_source, routine_id, branch_source_thread, branch_source_message,
    branch_through_message, CASE WHEN session_provider = (SELECT provider FROM agents WHERE id = agent_tasks.agent_id)
        THEN session_id END, outcome, error, created_at, updated_at, closed_at";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    let source: Option<String> = r.get(6)?;
    let message: Option<String> = r.get(7)?;
    let through: Option<String> = r.get(8)?;
    Ok(Task {
        id: r.get(0)?,
        agent_id: r.get(1)?,
        origin: r.get(2)?,
        title: r.get(3)?,
        title_source: r.get(4)?,
        routine_id: r.get(5)?,
        branch: match (source, message, through) {
            (Some(source_thread), Some(source_message), Some(through_message)) => Some(Branch {
                source_thread,
                source_message,
                through_message,
            }),
            _ => None,
        },
        session_id: r.get(9)?,
        outcome: r.get(10)?,
        error: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        closed_at: r.get(14)?,
    })
}

fn query(store: &Store, sql: &str, args: impl rusqlite::Params) -> Vec<Task> {
    let db = store.db();
    let Ok(mut st) = db.prepare(&format!("SELECT {COLUMNS} FROM agent_tasks {sql}")) else {
        return vec![];
    };
    st.query_map(args, row)
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

/// The task kept under this id (also its thread and lane).
pub fn task(store: &Store, id: &str) -> Option<Task> {
    task_in(&store.db(), id)
}

fn task_in(db: &Connection, id: &str) -> Option<Task> {
    if !id.starts_with(THREAD_PREFIX) {
        return None;
    }
    db.query_row(
        &format!("SELECT {COLUMNS} FROM agent_tasks WHERE id = ?1"),
        [id],
        row,
    )
    .ok()
}

/// AgentThreadStore.list: open tasks first, newest first, up to 50.
pub fn list(store: &Store, agent_id: &str) -> Vec<Task> {
    query(
        store,
        "WHERE agent_id = ?1 ORDER BY closed_at IS NOT NULL, updated_at DESC, id LIMIT ?2",
        params![agent_id, OPEN_LIMIT as i64],
    )
}

/// openTaskIds: open tasks, oldest first.
pub fn open(store: &Store, agent_id: &str) -> Vec<Task> {
    query(
        store,
        "WHERE agent_id = ?1 AND closed_at IS NULL ORDER BY created_at, id",
        [agent_id],
    )
}

/// Every open task of every agent.
pub fn all_open(store: &Store) -> Vec<Task> {
    query(store, "WHERE closed_at IS NULL ORDER BY created_at, id", [])
}

/// The agent a lane belongs to, with the task's own provider session when the lane is a task.
pub fn lane_agent(store: &Store, lane: &str) -> Option<(Agent, Option<Task>)> {
    let db = store.db();
    if let Some(t) = task_in(&db, lane) {
        let mut agent = Store::agent_in(&db, &t.agent_id).ok().flatten()?;
        agent.session_id = t.session_id.clone();
        return Some((agent, Some(t)));
    }
    Store::agent_in(&db, lane).ok().flatten().map(|a| (a, None))
}

/// The real agent id of a lane.
pub fn owner(store: &Store, lane: &str) -> String {
    task(store, lane)
        .map(|t| t.agent_id)
        .unwrap_or_else(|| lane.to_string())
}

pub fn set_session(store: &Store, id: &str, provider: &str, session: &str) {
    let _ = store.db().execute(
        "UPDATE agent_tasks SET session_id = ?3, session_provider = ?2
         WHERE id = ?1 AND closed_at IS NULL
         AND ?2 = (SELECT provider FROM agents WHERE id = agent_tasks.agent_id)",
        params![id, provider, session],
    );
}

fn set(store: &Store, id: &str, column: &str, value: Option<&str>) {
    let _ = store.db().execute(
        &format!("UPDATE agent_tasks SET {column} = ?2 WHERE id = ?1"),
        params![id, value],
    );
}

/// touch: the task moved to the top of its list.
pub fn touch(store: &Store, id: &str) {
    set(store, id, "updated_at", Some(&iso(now_ms())));
}

/// The agent's limit of task turns at once (agentTaskLimit): its own, else the server's default.
/// Every OpenRust provider runs turns at once.
pub fn limit(agent: &Agent) -> i64 {
    crate::ob::meta(agent)
        .get("taskLimit")
        .and_then(Value::as_i64)
        .filter(|n| (1..=LIMIT_MAX).contains(n))
        .unwrap_or_else(crate::host_settings::agent_task_limit)
}

/// fitAgentTaskTitle.
fn fit_title(title: &str) -> String {
    if crate::js::len(title) > TITLE_LIMIT {
        format!("{}…", crate::js::slice(title, TITLE_LIMIT - 1))
    } else {
        title.to_string()
    }
}

/// taskTitle: the first line of the text, with file references as names.
pub fn title_of(text: &str) -> String {
    let expanded = crate::attachments::expand_references(text, &[]);
    let line = expanded
        .split('\n')
        .map(crate::js::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    fit_title(line)
}

/// agentThreadTitle: a title the person may give.
fn valid_title(v: &Value) -> Option<String> {
    let title = crate::js::trim(v.as_str()?);
    let control = title
        .chars()
        .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}');
    (!title.is_empty() && crate::js::len(title) <= TITLE_LIMIT && !control)
        .then(|| title.to_string())
}

fn new_thread_id() -> String {
    format!("{THREAD_PREFIX}{}", uuid::Uuid::new_v4())
}

/// AgentTasks.create.
pub fn create(store: &Store, agent_id: &str, text: &str, origin: &str) -> Result<Task, String> {
    let id = create_in(&store.db(), agent_id, text, origin)?;
    task(store, &id).ok_or_else(|| THREAD_NOT_FOUND.to_string())
}

pub(crate) fn create_in(
    db: &Connection,
    agent_id: &str,
    text: &str,
    origin: &str,
) -> Result<String, String> {
    let title = title_of(text);
    if title.is_empty() {
        return Err(TITLE_REQUIRED.into());
    }
    require_room_in(db, agent_id)?;
    let now = iso(now_ms());
    let id = new_thread_id();
    let source = if origin == "agent" { "agent" } else { "auto" };
    db.execute(
            "INSERT INTO agent_tasks (id, agent_id, origin, title, title_source, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![id, agent_id, origin, title, source, now],
        )
        .map_err(|e| e.to_string())?;
    Ok(id)
}

fn require_room(store: &Store, agent_id: &str) -> Result<(), String> {
    require_room_in(&store.db(), agent_id)
}

fn require_room_in(db: &Connection, agent_id: &str) -> Result<(), String> {
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM agent_tasks WHERE agent_id = ? AND closed_at IS NULL",
            [agent_id],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    if count >= OPEN_LIMIT as i64 {
        return Err(open_limit_reached());
    }
    Ok(())
}

/// AgentTasks.require: the agent's task.
pub fn require(store: &Store, agent_id: &str, task_id: &str) -> Result<Task, String> {
    task(store, task_id)
        .filter(|t| t.agent_id == agent_id)
        .ok_or_else(|| THREAD_NOT_FOUND.to_string())
}

/// requireOpen: the agent's task, not archived.
pub fn require_open(store: &Store, agent_id: &str, task_id: &str) -> Result<Task, String> {
    let t = require(store, agent_id, task_id)?;
    if t.closed_at.is_some() {
        return Err(THREAD_ARCHIVED.into());
    }
    Ok(t)
}

/// Removes a task and everything kept under its lane.
fn remove(ob: &Ob, t: &Task) {
    let attachments = crate::attachments::of_lane(&ob.store, &t.id);
    {
        let db = ob.store.db();
        let _ = db.execute("DELETE FROM queue WHERE agent_id = ?1", [&t.id]);
        let _ = db.execute("DELETE FROM messages WHERE agent_id = ?1", [&t.id]);
        let _ = db.execute("DELETE FROM attachments WHERE agent_id = ?1", [&t.id]);
        crate::message_marks::forget(&db, &t.id);
        crate::conversation_reads::forget(&db, &t.id);
        let _ = db.execute("DELETE FROM agent_tasks WHERE id = ?1", [&t.id]);
    }
    for a in attachments {
        crate::attachments::remove_file_if_unused(&ob.store, &a.path);
    }
    crate::storage::invalidate();
}

/// deleteForAgent: an agent's tasks go with it.
pub fn delete_for_agent(ob: &Ob, agent_id: &str) {
    for t in query(&ob.store, "WHERE agent_id = ?1", [agent_id]) {
        ob.rt.cancel(&t.id);
        remove(ob, &t);
    }
}

// ---- shapes ---------------------------------------------------------------------

/// Progress lines of running tasks, sent at most every 150 ms (PROGRESS_PUBLISH_MS).
static PUBLISHED: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Turns that were stopped (by the person or by a close), so they send no report.
static STOPPED: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Turns stopped by the person, so their outcome reads as stopped in the report.
static USER_STOPS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn running_tasks(ob: &Ob, agent_id: &str, except: Option<&str>) -> usize {
    let running = ob.rt.running();
    open(&ob.store, agent_id)
        .iter()
        .filter(|t| Some(t.id.as_str()) != except && running.contains(&t.id))
        .count()
}

/// The reason a queued task waits (publicHold).
fn hold(ob: &Ob, agent: &Agent, t: &Task) -> Option<&'static str> {
    if running_tasks(ob, &agent.id, Some(&t.id)) as i64 >= limit(agent) {
        return Some("task-limit");
    }
    if !crate::usage_limits::may_drain(agent) && !crate::usage_limits::may_try(agent) {
        return Some("usage-limit");
    }
    if agent.paused {
        return Some("agent-busy");
    }
    if ob.rt.server_full() {
        return Some("server-busy");
    }
    None
}

/// The person-facing task (AgentTasks.#publicTask).
pub fn public(ob: &Ob, t: &Task) -> Value {
    let open = t.closed_at.is_none();
    let live = if open { ob.rt.live(&t.id) } else { None };
    let queued = if open { ob.store.queue(&t.id) } else { vec![] };
    let queued_messages: Vec<Value> = queued
        .iter()
        .map(|q| json!({"deliveryId": format!("q{}", q.id), "text": crate::js::slice(&crate::attachments::expand_references(&q.content, &[]), QUEUED_PREVIEW), "createdAt": iso(q.created_at)}))
        .collect();
    let state = if !open {
        "closed"
    } else if live.is_some() {
        "running"
    } else if !queued.is_empty() {
        "queued"
    } else {
        "idle"
    };
    let agent = ob.store.agent(&t.agent_id);
    let hold = match (state, &agent) {
        ("queued", Some(a)) => hold(ob, a, t),
        _ => None,
    };
    let progress = live
        .as_ref()
        .and_then(|l| l.tools.last())
        .map(|p| crate::js::slice(p, PROGRESS_LIMIT));
    let queue = if open {
        ob.queue(&t.id)["deliveries"].clone()
    } else {
        json!([])
    };
    json!({
        "id": t.id,
        "agentId": t.agent_id,
        "threadId": t.id,
        "origin": t.origin,
        "title": fit_title(&t.title),
        "state": state,
        "outcome": t.outcome,
        "hold": hold,
        "activeTurnId": live.as_ref().map(|l| l.turn_id.clone()),
        "progress": progress,
        "error": if t.outcome.as_deref() == Some("failed") { t.error.clone() } else { None },
        "queuedMessages": queued_messages,
        "queue": queue,
        "awaitedReplies": [],
        "createdAt": t.created_at,
        "updatedAt": t.updated_at,
        "closedAt": t.closed_at,
        "branch": public_branch(ob, t),
        "routineId": t.routine_id,
    })
}

fn public_branch(ob: &Ob, t: &Task) -> Value {
    let Some(b) = &t.branch else {
        return Value::Null;
    };
    if b.source_thread == t.agent_id {
        return json!({"sourceTaskId": null, "sourceTitle": null, "sourceMessageId": b.source_message, "throughMessageId": b.through_message});
    }
    let source = task(&ob.store, &b.source_thread);
    json!({
        "sourceTaskId": source.as_ref().map(|s| s.id.clone()).unwrap_or_else(|| b.source_thread.clone()),
        "sourceTitle": source.as_ref().map(|s| fit_title(&s.title)),
        "sourceMessageId": b.source_message,
        "throughMessageId": b.through_message,
    })
}

/// AgentTasks.snapshot.
pub fn snapshot(ob: &Ob, agent_id: &str) -> Value {
    let lim = ob.store.agent(agent_id).map_or(1, |a| limit(&a));
    let tasks: Vec<Value> = list(&ob.store, agent_id)
        .iter()
        .map(|t| public(ob, t))
        .collect();
    json!({"agentId": agent_id, "tasks": tasks, "limit": lim})
}

/// AgentTasks.changed: the task list goes to the renderer.
pub fn changed(ob: &Ob, agent_id: &str) {
    PUBLISHED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(agent_id);
    ob.event(json!({"type": "agent-tasks-changed", "snapshot": snapshot(ob, agent_id)}));
}

/// The task's conversation goes to the renderer (agent-task-conversation).
pub fn conversation(ob: &Ob, t: &Task) {
    ob.event(
        json!({"type": "agent-task-conversation", "taskId": t.id, "snapshot": ob.snapshot(&t.id)}),
    );
}

// ---- runtime events -------------------------------------------------------------

/// turn-started of a task's turn.
pub fn turn_started(ob: &Ob, t: &Task, turn_id: &str) {
    let mut stops = USER_STOPS.lock().unwrap_or_else(|e| e.into_inner());
    if stops.get(&t.id).is_some_and(|s| s != turn_id) {
        stops.remove(&t.id);
    }
    drop(stops);
    if t.error.is_some() {
        set(&ob.store, &t.id, "error", None);
    }
    touch(&ob.store, &t.id);
    changed(ob, &t.agent_id);
    conversation(ob, t);
}

/// turn-progress of a task's turn: the list with its progress, at most every 150 ms.
pub fn turn_progress(ob: &Ob, t: &Task) {
    conversation(ob, t);
    let due = {
        let mut published = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let due = published
            .get(&t.agent_id)
            .is_none_or(|at| now.duration_since(*at) >= Duration::from_millis(150));
        if due {
            published.insert(t.agent_id.clone(), now);
        }
        due
    };
    if due {
        ob.event(json!({"type": "agent-tasks-changed", "snapshot": snapshot(ob, &t.agent_id)}));
    }
}

/// turn-completed of a task's turn: its outcome, the list, thread-turn-completed, and the task
/// report to the main chat when the agent started the task.
pub fn turn_ended(
    ob: &Ob,
    t: &Task,
    turn_id: &str,
    status: &str,
    error: Option<&str>,
    kind: &str,
    answer: Option<&str>,
) {
    let outcome = match status {
        "completed" => "completed",
        "failed" => "failed",
        _ => "interrupted",
    };
    set(&ob.store, &t.id, "outcome", Some(outcome));
    if status == "failed" {
        let message = error.map(|e| crate::js::slice(e, ERROR_LIMIT));
        set(&ob.store, &t.id, "error", message.as_deref());
    }
    changed(ob, &t.agent_id);
    conversation(ob, t);
    let origin = if t.origin == "agent" { "agent" } else { "user" };
    ob.event(json!({
        "type": "thread-turn-completed", "taskId": t.id, "routine": t.routine_id.is_some(),
        "turn": {"type": "turn-completed", "agentId": t.agent_id, "threadId": t.id, "turnId": turn_id, "status": status, "origin": origin},
    }));
    let stopped = STOPPED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&t.id)
        .is_some_and(|s| s == turn_id);
    let by_user = USER_STOPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&t.id)
        .is_some_and(|s| s == turn_id);
    let current = task(&ob.store, &t.id).unwrap_or_else(|| t.clone());
    // #reportsTurn: a turn the agent's chat asked for, unless a close stopped it.
    if is_started(&current)
        && current.closed_at.is_none()
        && kind == BRIEF_KIND
        && (!stopped || by_user)
    {
        // A turn that did not complete reports its last (partial) answer.
        let partial = match answer {
            Some(_) => None,
            None => last_answer(&ob.store, &t.id),
        };
        let text = report_text(&current, status, answer.or(partial.as_deref()));
        ob.store.enqueue(&t.agent_id, &t.id, REPORT_KIND, &text);
        ob.queue_changed(&t.agent_id);
        ob.rt.notify();
    }
}

/// The answer the turn left in the lane: its last assistant message after its tool lines.
fn last_answer(store: &Store, lane: &str) -> Option<String> {
    store
        .messages(lane, 4)
        .into_iter()
        .rev()
        .find(|m| !matches!(m.role.as_str(), "error" | "tool"))
        .filter(|m| m.role == "assistant")
        .map(|m| m.content)
}

/// isStartedTask: a task the agent started with start_task.
fn is_started(t: &Task) -> bool {
    t.origin == "agent" && t.routine_id.is_none() && t.branch.is_none()
}

/// taskReportText: the final answer (cut at 6000 characters), the error, or the title.
fn report_text(t: &Task, status: &str, answer: Option<&str>) -> String {
    match answer.map(crate::js::trim).filter(|a| !a.is_empty()) {
        Some(a) if crate::js::len(a) > REPORT_ANSWER_LIMIT => {
            format!("{}\n{CUT_MARK}", crate::js::slice(a, REPORT_ANSWER_LIMIT))
        }
        Some(a) => a.to_string(),
        None => match (&t.error, status) {
            (Some(e), "failed") => crate::js::slice(e, REPORT_ERROR_LIMIT),
            _ => t.title.clone(),
        },
    }
}

/// The prompt of the brief and follow-ups the agent's chat sends to its task (deliveryPromptInput).
pub fn brief_prompt(text: &str) -> String {
    [
        "This message comes from your own chat, which started this task with openbot.start_task. The task is a separate conversation beside that chat.",
        "Do the work here, and do not end your turn while background work of yours still runs. End with a compact result that has the data your chat needs, without your steps: OpenBot sends your final answer to your chat. Do not send it with openbot.send_message.",
        SEPARATOR,
        text,
    ]
    .join("\n")
}

/// unfinished: running or with messages waiting.
fn finished(store: &Store, lane: &str) -> bool {
    !store
        .db()
        .query_row("SELECT EXISTS (SELECT 1 FROM queue WHERE agent_id = ?1 AND state IN ('pending', 'running'))", [lane], |r| r.get::<_, bool>(0))
        .unwrap_or(false)
}

/// The prompt of a task report in the main chat (taskReportFraming).
pub fn report_prompt(store: &Store, task_id: &str, text: &str) -> String {
    let report = task(store, task_id);
    let name = match &report {
        Some(t) => format!("\"{}\" (taskId {task_id})", t.title),
        None => format!("taskId {task_id}"),
    };
    let user_stopped = report.as_ref().is_some_and(|t| {
        t.outcome.as_deref() == Some("interrupted")
            && USER_STOPS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&t.id)
    });
    let outcome = if user_stopped {
        Some("stopped")
    } else {
        report.as_ref().and_then(|t| t.outcome.as_deref())
    };
    let status = match (outcome, &report) {
        (Some("failed"), _) => format!(
            "Task report from OpenBot: task {name}, which you started with openbot.start_task, failed. The text below is its error or last answer."
        ),
        (Some("stopped"), _) => format!(
            "Task report from OpenBot: the user stopped task {name}, which you started with openbot.start_task. Do not start it again unless the user asks. The text below is its last answer, so part of the work can be done."
        ),
        (Some("interrupted"), _) => format!(
            "Task report from OpenBot: task {name}, which you started with openbot.start_task, stopped before it finished. The text below is its last answer, or its title when it gave none, so part of the work can be done."
        ),
        (_, None) => format!(
            "Task report from OpenBot: task {name}, which you started with openbot.start_task, is closed. The text below is its last answer, or its title when it gave none."
        ),
        (_, Some(t)) if t.closed_at.is_some() => format!(
            "Task report from OpenBot: task {name}, which you started with openbot.start_task, is closed. The text below is its last answer, or its title when it gave none."
        ),
        _ => format!(
            "Task report from OpenBot: task {name}, which you started with openbot.start_task, ended its turn. The text below is its final answer."
        ),
    };
    let mut lines = vec![
        status,
        format!(
            "The user can read the whole task in its tab. When the text ends with \"{CUT_MARK}\", it is cut: openbot.history_read with this taskId gives the rest."
        ),
    ];
    if let Some(t) = &report {
        let running: Vec<String> = open(store, &t.agent_id)
            .iter()
            .filter(|o| o.id != t.id && is_started(o) && !finished(store, &o.id))
            .take(REPORT_RUNNING_LIMIT)
            .map(|o| format!("\"{}\" (taskId {})", o.title, o.id))
            .collect();
        if !running.is_empty() {
            lines.push(format!("Still running: {}.", running.join(", ")));
        }
    }
    lines.push("While other tasks still run, tell the user in one line what is done, and give all results together after the last report. To continue a task, call openbot.message_task with {taskId, text}. To stop one, call openbot.close_task with {taskId}.".into());
    lines.push(SEPARATOR.into());
    lines.push(text.into());
    lines.join("\n")
}

/// Closes the agent asked for from its MCP bridge: the running turn stops (not by the person).
pub fn stop_requested(rt: &crate::runtime::Runtime, store: &Store) {
    for t in query(store, "WHERE close_requested = 1 AND closed_at IS NULL", []) {
        if let Some(live) = rt.live(&t.id) {
            STOPPED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(t.id.clone(), live.turn_id);
            rt.cancel(&t.id);
        }
    }
}

// ---- the agent's task tools (openbot.start_task, message_task, close_task) --------------

fn tool_result(value: Value) -> (String, bool) {
    (value.to_string(), false)
}

fn tool_failure(message: &str) -> (String, bool) {
    (json!({"error": message}).to_string(), true)
}

/// A strict object with these string fields, trimmed, each within its limit (the zod schemas).
fn strict_fields(args: &Value, fields: &[(&str, usize)]) -> Option<Vec<String>> {
    let obj = args.as_object()?;
    if obj.keys().any(|k| !fields.iter().any(|(f, _)| f == k)) {
        return None;
    }
    fields
        .iter()
        .map(|(f, max)| {
            let v = crate::js::trim(obj.get(*f)?.as_str()?);
            (!v.is_empty() && crate::js::len(v) <= *max).then(|| v.to_string())
        })
        .collect()
}

fn unfinished(store: &Store, agent_id: &str) -> usize {
    open(store, agent_id)
        .iter()
        .filter(|t| t.routine_id.is_none() && !finished(store, &t.id))
        .count()
}

/// The agent's task tools, run by its MCP bridge (AgentTasks.handleTool). `lane` is set when the
/// turn runs in a task; `turn` keys a retried start_task call.
pub fn tool(
    store: &Store,
    me: &str,
    lane: Option<&str>,
    turn: &str,
    name: &str,
    args: &Value,
) -> Option<(String, bool)> {
    let in_task = lane.is_some_and(|l| l != me);
    Some(match name {
        "start_task" => {
            let Some(fields) = strict_fields(
                args,
                &[("title", TITLE_LIMIT), ("brief", MESSAGE_TEXT_LIMIT)],
            ) else {
                return Some(tool_failure(
                    "Give the task a title of at most 120 characters and a brief that says what to do.",
                ));
            };
            if in_task {
                return Some(tool_failure(OWN_CHAT_ONLY));
            }
            start_tool(store, me, turn, &fields[0], &fields[1])
        }
        "message_task" => {
            let Some(fields) = strict_fields(
                args,
                &[("taskId", IDENTIFIER_LIMIT), ("text", MESSAGE_TEXT_LIMIT)],
            ) else {
                return Some(tool_failure(CONTROL_INVALID));
            };
            if in_task {
                return Some(tool_failure(OWN_CHAT_ONLY));
            }
            message_tool(store, me, &fields[0], &fields[1])
        }
        "close_task" => {
            let Some(fields) = strict_fields(args, &[("taskId", IDENTIFIER_LIMIT)]) else {
                return Some(tool_failure(CONTROL_INVALID));
            };
            if in_task {
                return Some(tool_failure(OWN_CHAT_ONLY));
            }
            close_tool(store, me, &fields[0])
        }
        _ => return None,
    })
}

const OWN_CHAT_ONLY: &str = "Start a task only from your own chat. A channel, a messaging conversation or another task cannot start one.";
const CONTROL_INVALID: &str =
    "Give the taskId of a task that you started. A message also needs text.";
const TASK_NOT_FOUND: &str = "This task is not available.";
const TASK_STILL_RUNNING: &str = "This task still runs. Wait until it stops, then close it.";

fn unfinished_limit() -> String {
    format!(
        "This agent already has {UNFINISHED_LIMIT} unfinished tasks. Start another task when one of them ends."
    )
}

const STARTED_NOTE: &str = "The task runs in its own conversation beside this chat, and the user can follow it in its tab. When its turn ends, OpenBot sends its final answer to your main chat as a task report. Start the other independent tasks now, do the quick parts yourself, tell the user in one sentence what runs, and end your turn. Do not wait for the task or read it to check progress.";

fn start_tool(store: &Store, me: &str, turn: &str, title: &str, brief: &str) -> (String, bool) {
    use sha2::Digest;
    let key = format!(
        "start-task:{:x}",
        sha2::Sha256::digest(json!([me, turn, title, brief]).to_string())
    );
    if let Some(t) = query(
        store,
        "WHERE agent_id = ?1 AND start_key = ?2",
        params![me, key],
    )
    .into_iter()
    .next()
    {
        return tool_result(json!({"taskId": t.id, "title": t.title, "note": STARTED_NOTE}));
    }
    let Some(agent) = store.agent(me) else {
        return tool_failure(TASK_NOT_FOUND);
    };
    if unfinished(store, me) >= UNFINISHED_LIMIT {
        return tool_failure(&unfinished_limit());
    }
    // #archivedToKeepAFreePlace: idle started tasks the person never wrote in make room.
    let open_now = open(store, me);
    let places = (open_now.len() + 1).saturating_sub(OPEN_LIMIT - 1);
    let mut idle: Vec<&Task> = open_now
        .iter()
        .filter(|t| is_started(t) && finished(store, &t.id))
        .filter(|t| {
            !store
                .db()
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM messages WHERE agent_id = ?1 AND role = 'user')",
                    [&t.id],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(true)
        })
        .collect();
    idle.sort_by(|a, b| a.updated_at.cmp(&b.updated_at));
    let archived: Vec<&Task> = idle.into_iter().take(places).collect();
    if open_now.len() - archived.len() >= OPEN_LIMIT {
        return tool_failure(&open_limit_reached());
    }
    for t in &archived {
        set(store, &t.id, "closed_at", Some(&iso(now_ms())));
    }
    let t = match create(store, me, title, "agent") {
        Ok(t) => t,
        Err(e) => return tool_failure(&e),
    };
    set(store, &t.id, "start_key", Some(&key));
    store.enqueue(&t.id, &agent.name, BRIEF_KIND, brief);
    tool_result(json!({"taskId": t.id, "title": t.title, "note": STARTED_NOTE}))
}

fn message_tool(store: &Store, me: &str, task_id: &str, text: &str) -> (String, bool) {
    let Some(t) = task(store, task_id).filter(|t| is_started(t) && t.agent_id == me) else {
        return tool_failure(TASK_NOT_FOUND);
    };
    let Some(agent) = store.agent(me) else {
        return tool_failure(TASK_NOT_FOUND);
    };
    let running = t.closed_at.is_none() && !finished(store, &t.id);
    if !running && unfinished(store, me) >= UNFINISHED_LIMIT {
        return tool_failure(&unfinished_limit());
    }
    if t.closed_at.is_some() {
        if open(store, me).len() >= OPEN_LIMIT {
            return tool_failure(&open_limit_reached());
        }
        set(store, &t.id, "closed_at", None);
    }
    store.enqueue(&t.id, &agent.name, BRIEF_KIND, text);
    tool_result(json!({
        "taskId": t.id, "title": t.title,
        "state": if running { "queued after the current turn of the task" } else { "sent" },
        "note": "The task answers in its own conversation, and OpenBot sends that answer to your main chat as a task report. Continue with other work or end your turn.",
    }))
}

/// close_task from the bridge: queued messages go, the app stops the running turn, then the
/// task is archived (up to 15 s, like closeTask).
fn close_tool(store: &Store, me: &str, task_id: &str) -> (String, bool) {
    let Some(t) = task(store, task_id).filter(|t| is_started(t) && t.agent_id == me) else {
        return tool_failure(TASK_NOT_FOUND);
    };
    if t.closed_at.is_none() {
        let _ = store.db().execute(
            "DELETE FROM queue WHERE agent_id = ?1 AND state = 'pending'",
            [&t.id],
        );
        let _ = store.db().execute(
            "UPDATE agent_tasks SET close_requested = 1 WHERE id = ?1",
            [&t.id],
        );
        let deadline = Instant::now() + STOP_WAIT;
        while !finished(store, &t.id) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = store.db().execute(
            "UPDATE agent_tasks SET close_requested = 0 WHERE id = ?1",
            [&t.id],
        );
        if !finished(store, &t.id) {
            return tool_failure(TASK_STILL_RUNNING);
        }
        set(store, &t.id, "closed_at", Some(&iso(now_ms())));
    }
    tool_result(json!({"taskId": t.id, "title": t.title, "state": "closed"}))
}

/// The tool definitions the agent's MCP bridge lists.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "start_task",
            "description": "Start a task: a separate conversation of yours that runs beside this chat, at the same time, with its own context. The brief is its first message: write everything it needs, because it does not see this chat. Its final answer comes back to this chat as a task report. Only your own chat can start a task.",
            "inputSchema": {"type": "object", "properties": {"title": {"type": "string", "minLength": 1, "maxLength": TITLE_LIMIT}, "brief": {"type": "string", "minLength": 1, "maxLength": MESSAGE_TEXT_LIMIT}}, "required": ["title", "brief"], "additionalProperties": false}
        }),
        json!({
            "name": "message_task",
            "description": "Send a follow-up to a task that you started. It runs after the task's current turn, and its answer comes back as a task report. An archived task opens again.",
            "inputSchema": {"type": "object", "properties": {"taskId": {"type": "string", "minLength": 1, "maxLength": IDENTIFIER_LIMIT}, "text": {"type": "string", "minLength": 1, "maxLength": MESSAGE_TEXT_LIMIT}}, "required": ["taskId", "text"], "additionalProperties": false}
        }),
        json!({
            "name": "close_task",
            "description": "Stop a task that you started and archive it. The user can still read it.",
            "inputSchema": {"type": "object", "properties": {"taskId": {"type": "string", "minLength": 1, "maxLength": IDENTIFIER_LIMIT}}, "required": ["taskId"], "additionalProperties": false}
        }),
    ]
}

// ---- channels -------------------------------------------------------------------

fn required(v: &Value, field: &str) -> Result<String, String> {
    let s = v
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(s) > IDENTIFIER_LIMIT {
        return Err(format!("{field} is too long."));
    }
    Ok(s.to_string())
}

/// parseAgentTask.
fn task_input(p: &Value) -> Result<(String, String), String> {
    if !p.is_object() {
        return Err("Invalid task request.".into());
    }
    Ok((
        required(&p["agentId"], "agentId")?,
        required(&p["taskId"], "taskId")?,
    ))
}

/// parsePageLimit.
fn page_limit(v: &Value) -> Result<usize, String> {
    match v {
        Value::Null => Ok(50),
        v => v
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (1.0..=100.0).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| "The conversation page limit must be between 1 and 100.".into()),
    }
}

fn known_agent(store: &Store, agent_id: &str) -> Result<Agent, String> {
    store
        .agent(agent_id)
        .ok_or_else(|| format!("Unknown agent: {agent_id}"))
}

/// Client message ids of started tasks (startTask's idempotency key).
static STARTED: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// startTask: a new task with the person's first message.
fn start(ob: &Ob, p: &Value) -> Result<Value, String> {
    let input = ob.parse_send(p)?;
    let key = input
        .client_message_id
        .as_ref()
        .map(|c| format!("{}:{c}", input.agent_id));
    if let Some(started) = key.as_ref().and_then(|k| {
        STARTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(k)
            .cloned()
    }) {
        if let Ok(t) = require(&ob.store, &input.agent_id, &started) {
            return Ok(public(ob, &t));
        }
    }
    known_agent(&ob.store, &input.agent_id)?;
    let title_text = match crate::js::trim(&input.text) {
        "" => input
            .draft_ids
            .first()
            .and_then(|d| crate::attachments::draft_name(d))
            .unwrap_or_default(),
        text => text.to_string(),
    };
    let t = create(&ob.store, &input.agent_id, &title_text, "user")?;
    changed(ob, &t.agent_id);
    let mut send = p.clone();
    send["taskId"] = json!(t.id);
    if let Err(e) = ob.send(&send) {
        remove(ob, &t);
        changed(ob, &t.agent_id);
        return Err(e);
    }
    if let Some(k) = key {
        STARTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(k, t.id.clone());
    }
    let t = task(&ob.store, &t.id).unwrap_or(t);
    Ok(public(ob, &t))
}

/// runQueuedMessageAsTask: a queued message of the main chat moves to a new task.
fn run_queued(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid task request.".into());
    }
    let agent_id = required(&p["agentId"], "agentId")?;
    let delivery = required(&p["deliveryId"], "deliveryId")?;
    let id = delivery
        .strip_prefix('q')
        .and_then(|n| n.parse::<i64>().ok())
        .ok_or(QUEUED_UNAVAILABLE)?;
    let content: String = ob
        .store
        .db()
        .query_row(
            "SELECT content FROM queue WHERE id = ?1 AND agent_id = ?2 AND state = 'pending'",
            params![id, agent_id],
            |r| r.get(0),
        )
        .map_err(|_| QUEUED_UNAVAILABLE.to_string())?;
    let t = create(&ob.store, &agent_id, &content, "user")?;
    {
        let db = ob.store.db();
        let moved = db
            .execute(
                "UPDATE queue SET agent_id = ?2, ord = NULL WHERE id = ?1 AND state = 'pending'",
                params![id, t.id],
            )
            .unwrap_or(0);
        if moved == 0 {
            drop(db);
            remove(ob, &t);
            return Err(QUEUED_UNAVAILABLE.into());
        }
        let _ = db.execute(
            "UPDATE attachments SET agent_id = ?2 WHERE queue_id = ?1",
            params![id, t.id],
        );
    }
    ob.event(json!({"type": "queue-changed", "snapshot": ob.queue(&agent_id)}));
    changed(ob, &agent_id);
    ob.rt.notify();
    Ok(public(ob, &t))
}

/// stopTask: the task's queued messages are cancelled and its turn stops.
fn stop(ob: &Ob, t: &Task, by_user: bool) {
    for q in ob.store.queue(&t.id) {
        ob.store.cancel_item(q.id);
        crate::routines::delivery_cancelled(ob, q.id);
        crate::workflow_runs::delivery_cancelled(ob, q.id);
        crate::messaging::delivery_cancelled(&ob.store, q.id);
    }
    if let Some(live) = ob.rt.live(&t.id) {
        STOPPED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(t.id.clone(), live.turn_id.clone());
        if by_user {
            USER_STOPS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(t.id.clone(), live.turn_id);
        } else {
            USER_STOPS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&t.id);
        }
        ob.rt.cancel(&t.id);
    }
    changed(ob, &t.agent_id);
}

/// closeTask: the task stops, then is archived.
fn close(ob: &Ob, agent_id: &str, task_id: &str) -> Result<(), String> {
    let t = require(&ob.store, agent_id, task_id)?;
    stop(ob, &t, false);
    let deadline = Instant::now() + STOP_WAIT;
    while ob.rt.live(&t.id).is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let dispatch = ob.rt.dispatch();
    let t = require(&ob.store, agent_id, task_id)?;
    if ob.rt.live(&t.id).is_some()
        || crate::context::is_compacting(&t.id)
        || !ob.store.queue(&t.id).is_empty()
    {
        return Err(STILL_RUNNING.into());
    }
    set(&ob.store, &t.id, "closed_at", Some(&iso(now_ms())));
    drop(dispatch);
    changed(ob, agent_id);
    ob.rt.notify();
    Ok(())
}

/// reopenTask.
fn reopen(ob: &Ob, agent_id: &str, task_id: &str) -> Result<(), String> {
    let t = require(&ob.store, agent_id, task_id)?;
    if t.closed_at.is_some() {
        require_room(&ob.store, agent_id)?;
    }
    set(&ob.store, &t.id, "closed_at", None);
    changed(ob, agent_id);
    ob.rt.notify();
    Ok(())
}

/// renameTask: the person's title stays.
fn rename(ob: &Ob, p: &Value) -> Result<(), String> {
    let (agent_id, task_id) = task_input(p)?;
    let title = valid_title(&p["title"]).ok_or("Invalid title.")?;
    let t = require(&ob.store, &agent_id, &task_id)?;
    let _ = ob.store.db().execute(
        "UPDATE agent_tasks SET title = ?2, title_source = 'user' WHERE id = ?1",
        params![t.id, title],
    );
    changed(ob, &agent_id);
    Ok(())
}

/// deleteTask: an idle task and its whole conversation.
fn delete(ob: &Ob, agent_id: &str, task_id: &str) -> Result<(), String> {
    let dispatch = ob.rt.dispatch();
    let t = require(&ob.store, agent_id, task_id)?;
    if ob.rt.live(&t.id).is_some() || crate::context::is_compacting(&t.id) {
        return Err(STILL_RUNNING.into());
    }
    for q in ob.store.queue(&t.id) {
        ob.store.cancel_item(q.id);
    }
    remove(ob, &t);
    drop(dispatch);
    ob.event(json!({"type": "message-pins-changed", "agentId": agent_id}));
    changed(ob, agent_id);
    ob.rt.notify();
    Ok(())
}

/// listArchivedTasks: archived tasks, newest first, after the cursor.
fn archived(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid task request.".into());
    }
    let before = &p["before"];
    let cursor = match before {
        Value::Null => None,
        b => {
            let updated = b["updatedAt"]
                .as_str()
                .filter(|s| !s.is_empty() && crate::js::len(s) <= 160);
            let thread = b["threadId"]
                .as_str()
                .filter(|s| !s.is_empty() && crate::js::len(s) <= IDENTIFIER_LIMIT);
            match (b.is_object(), updated, thread) {
                (true, Some(u), Some(t)) => Some((u.to_string(), t.to_string())),
                _ => return Err("Invalid archived thread place.".into()),
            }
        }
    };
    let agent_id = required(&p["agentId"], "agentId")?;
    let (updated, thread) = cursor.unzip();
    let rows = query(
        &ob.store,
        "WHERE agent_id = ?1 AND closed_at IS NOT NULL AND (?2 IS NULL OR updated_at < ?2 OR (updated_at = ?2 AND id > ?3))
         ORDER BY updated_at DESC, id LIMIT ?4",
        params![agent_id, updated, thread, OPEN_LIMIT as i64 + 1],
    );
    let tasks: Vec<Value> = rows
        .iter()
        .take(OPEN_LIMIT)
        .map(|t| public(ob, t))
        .collect();
    Ok(json!({"tasks": tasks, "hasMore": rows.len() > OPEN_LIMIT}))
}

/// The task's conversation as a page of its snapshot.
fn page(ob: &Ob, t: &Task, before: Option<&str>, around: Option<&str>, limit: usize) -> Value {
    let snapshot = ob.snapshot(&t.id);
    let messages = snapshot["messages"].as_array().cloned().unwrap_or_default();
    let conversation = |slice: &[Value]| {
        let mut c = snapshot.clone();
        c["messages"] = Value::Array(slice.to_vec());
        c
    };
    if let Some(id) = around {
        let Some(at) = messages.iter().position(|m| m["id"] == id) else {
            return json!({"conversation": conversation(&[]), "hasOlder": false, "hasNewer": false});
        };
        let start = at.saturating_sub(limit / 2);
        let end = (start + limit).min(messages.len());
        return json!({"conversation": conversation(&messages[start..end]), "hasOlder": start > 0, "hasNewer": end < messages.len()});
    }
    let end = before.and_then(|id| messages.iter().position(|m| m["id"] == id));
    let Some(end) = end else {
        return json!({"conversation": conversation(&[]), "hasOlder": false});
    };
    if limit == 0 {
        return json!({"conversation": conversation(&[]), "hasOlder": end > 0});
    }
    let start = end.saturating_sub(limit);
    json!({"conversation": conversation(&messages[start..end]), "hasOlder": start > 0})
}

/// branchTask: a new task with the chat up to an answer of the agent.
fn branch(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid branch request.".into());
    }
    let agent_id = required(&p["agentId"], "agentId")?;
    let source_task = match &p["taskId"] {
        Value::Null => None,
        v => Some(required(v, "taskId")?),
    };
    let message_id = required(&p["messageId"], "messageId")?;
    let request_id = required(&p["requestId"], "requestId")?;
    known_agent(&ob.store, &agent_id)?;
    if let Some(earlier) = query(
        &ob.store,
        "WHERE agent_id = ?1 AND branch_request_id = ?2",
        params![agent_id, request_id],
    )
    .into_iter()
    .next()
    {
        return Ok(public(ob, &earlier));
    }
    let (source_lane, source_title) = match &source_task {
        None => (agent_id.clone(), None),
        Some(id) => {
            let t = require(&ob.store, &agent_id, id)?;
            let title = if t.branch.is_some() && t.title_source == "auto" {
                regex::Regex::new(r" #\d+$")
                    .map(|r| r.replace(&t.title, "").to_string())
                    .unwrap_or(t.title.clone())
            } else {
                t.title.clone()
            };
            (t.id, Some(title))
        }
    };
    if ob.rt.live(&source_lane).is_some()
        || !ob.store.queue(&source_lane).is_empty() && source_task.is_some()
    {
        return Err(BRANCH_SOURCE_BUSY.into());
    }
    require_room(&ob.store, &agent_id)?;
    // The chosen message: a finished answer of the agent; the branch keeps the chat up to it.
    let rows = ob.store.messages(&source_lane, i64::MAX as usize);
    let chosen = rows
        .iter()
        .position(|m| {
            (m.role == "assistant")
                && m.ext_id.clone().unwrap_or_else(|| format!("m{}", m.id)) == message_id
        })
        .ok_or(BRANCH_MESSAGE_NOT_FOUND)?;
    let kept = &rows[..=chosen];
    let title = match source_title {
        None => {
            let first = kept
                .iter()
                .rev()
                .find(|m| m.role == "user")
                .map(|m| title_of(&m.content))
                .unwrap_or_default();
            if first.is_empty() {
                BRANCH_TITLE.to_string()
            } else {
                first
            }
        }
        Some(source) => branch_title(
            &source,
            &query(&ob.store, "WHERE agent_id = ?1", [&agent_id])
                .iter()
                .map(|t| t.title.clone())
                .collect::<Vec<_>>(),
        ),
    };
    let id = new_thread_id();
    let now = iso(now_ms());
    let through = {
        let db = ob.store.db();
        let mut last = String::new();
        for m in kept {
            let _ = db.execute(
                "INSERT INTO messages (agent_id, role, author, content, created_at, ext_id, reply_to) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, m.role, m.author, m.content, m.created_at, m.ext_id, m.reply_to],
            );
            last = m
                .ext_id
                .clone()
                .unwrap_or_else(|| format!("m{}", db.last_insert_rowid()));
        }
        db.execute(
            "INSERT INTO agent_tasks (id, agent_id, origin, title, title_source, branch_source_thread, branch_source_message, branch_through_message, branch_request_id, created_at, updated_at)
             VALUES (?1, ?2, 'user', ?3, 'auto', ?4, ?5, ?6, ?7, ?8, ?8)",
            params![id, agent_id, title, source_lane, message_id, last, request_id, now],
        )
        .map_err(|e| e.to_string())?;
        last
    };
    let _ = crate::conversation_reads::mark_lane_read(ob, &id, Some(&through));
    let t = task(&ob.store, &id).ok_or(THREAD_NOT_FOUND)?;
    changed(ob, &agent_id);
    Ok(public(ob, &t))
}

/// branchTitle: `<title> #2`, `#3`, ... after the highest number in use.
fn branch_title(source: &str, titles: &[String]) -> String {
    let room = TITLE_LIMIT - 6;
    let root = if crate::js::len(source) > room {
        format!("{}…", crate::js::slice(source, room - 1))
    } else {
        source.to_string()
    };
    let prefix = format!("{root} #");
    let last = titles
        .iter()
        .filter_map(|t| t.strip_prefix(&prefix))
        .filter(|n| (1..=4).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|n| n.parse::<u32>().ok())
        .fold(1, u32::max);
    format!("{prefix}{}", last + 1)
}

/// listTaskReads: the read state of every open task.
fn reads(ob: &Ob, agent_id: &str) -> Value {
    let list: Vec<Value> = list(&ob.store, agent_id)
        .iter()
        .filter(|t| t.closed_at.is_none())
        .take(READS_LIMIT)
        .map(|t| {
            let mut state = crate::conversation_reads::read_state(ob, &t.id);
            state["taskId"] = json!(t.id);
            state
        })
        .collect();
    Value::Array(list)
}

/// markTaskRead.
fn mark_read(ob: &Ob, p: &Value) -> Result<Value, String> {
    let (agent_id, task_id) = task_input(p)?;
    let through = required(&p["throughMessageId"], "throughMessageId")?;
    let t = require(&ob.store, &agent_id, &task_id)?;
    let previous = crate::conversation_reads::read_state(ob, &t.id)["throughMessageId"].clone();
    let mut state = crate::conversation_reads::mark_lane_read(ob, &t.id, Some(&through))?;
    if state["throughMessageId"] != previous {
        ob.event(json!({"type": "agent-thread-reads-changed", "agentId": agent_id}));
    }
    state["taskId"] = json!(t.id);
    Ok(state)
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:tasks:list" => required(p, "agentId").map(|id| snapshot(ob, &id)),
        "agent:tasks:list-archived" => archived(ob, p),
        "agent:tasks:read" => task_input(p)
            .and_then(|(a, t)| require(&ob.store, &a, &t))
            .map(|t| ob.snapshot(&t.id)),
        "agent:tasks:read-page" => (|| {
            let (a, t) = task_input(p)?;
            let before = required(&p["beforeMessageId"], "beforeMessageId")?;
            let limit = if p["limit"] == json!(0) {
                0
            } else {
                page_limit(&p["limit"])?
            };
            let t = require(&ob.store, &a, &t)?;
            Ok(page(ob, &t, Some(&before), None, limit))
        })(),
        "agent:tasks:read-around" => (|| {
            let (a, t) = task_input(p)?;
            let message = required(&p["messageId"], "messageId")?;
            let limit = page_limit(&p["limit"])?;
            let t = require(&ob.store, &a, &t)?;
            Ok(page(ob, &t, None, Some(&message), limit))
        })(),
        "agent:tasks:start" => start(ob, p),
        "agent:tasks:run-queued-message" => run_queued(ob, p),
        "agent:tasks:branch" => branch(ob, p),
        "agent:tasks:stop" => task_input(p)
            .and_then(|(a, t)| require(&ob.store, &a, &t))
            .map(|t| {
                stop(ob, &t, true);
                Value::Null
            }),
        "agent:tasks:close" => task_input(p)
            .and_then(|(a, t)| close(ob, &a, &t))
            .map(|_| Value::Null),
        "agent:tasks:reopen" => task_input(p)
            .and_then(|(a, t)| reopen(ob, &a, &t))
            .map(|_| Value::Null),
        "agent:tasks:rename" => rename(ob, p).map(|_| Value::Null),
        "agent:tasks:delete" => task_input(p)
            .and_then(|(a, t)| delete(ob, &a, &t))
            .map(|_| Value::Null),
        "agent:tasks:reads" => required(p, "agentId").map(|id| reads(ob, &id)),
        "agent:tasks:mark-read" => mark_read(ob, p),
        _ => return None,
    })
}

/// The lane of a queued or running delivery (`q<id>`).
pub fn lane_of_delivery(store: &Store, delivery_id: &str) -> Option<String> {
    let id = delivery_id.strip_prefix('q')?.parse::<i64>().ok()?;
    store
        .db()
        .query_row("SELECT agent_id FROM queue WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(
            title_of("\n  Fazer o relatório \nresto"),
            "Fazer o relatório"
        );
        assert_eq!(title_of("olha @[a.png](attachment:x1)"), "olha a.png");
        let long = "a".repeat(130);
        assert_eq!(crate::js::len(&title_of(&long)), 120);
        assert!(title_of(&long).ends_with('…'));
        assert_eq!(
            branch_title(
                "Plano",
                &["Plano #2".into(), "Plano #7".into(), "Outro #9".into()]
            ),
            "Plano #8"
        );
        assert_eq!(branch_title("Plano", &[]), "Plano #2");
        assert_eq!(valid_title(&json!(" ok ")), Some("ok".into()));
        assert_eq!(valid_title(&json!("a\nb")), None);
    }

    #[test]
    fn create_list_and_limits() {
        let store = Store::memory();
        let agent = Agent {
            id: "a1".into(),
            name: "Ana".into(),
            provider: "claude".into(),
            ..Default::default()
        };
        store.insert_agent(&agent).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            create(&store, "a1", "   ", "user").err(),
            Some(TITLE_REQUIRED.into())
        );
        let t = create(&store, "a1", "Pesquisar voos", "user").unwrap_or_else(|e| panic!("{e}"));
        assert!(t.id.starts_with(THREAD_PREFIX));
        assert_eq!(
            (t.title.as_str(), t.title_source.as_str()),
            ("Pesquisar voos", "auto")
        );
        assert_eq!(
            lane_agent(&store, &t.id).map(|(a, task)| (a.id, task.is_some())),
            Some(("a1".into(), true))
        );
        assert_eq!(owner(&store, &t.id), "a1");
        assert_eq!(
            require(&store, "outro", &t.id).err(),
            Some(THREAD_NOT_FOUND.into())
        );
        set(&store, &t.id, "closed_at", Some("2026-01-01T00:00:00.000Z"));
        assert_eq!(
            require_open(&store, "a1", &t.id).err(),
            Some(THREAD_ARCHIVED.into())
        );
        assert!(open(&store, "a1").is_empty());
        assert_eq!(list(&store, "a1").len(), 1);
        assert_eq!(
            limit(&agent),
            crate::host_settings::AGENT_TASK_LIMIT_DEFAULT
        );
    }

    #[test]
    fn agent_task_tools() {
        let store = Store::memory();
        let agent = Agent {
            id: "a1".into(),
            name: "Ana".into(),
            provider: "claude".into(),
            ..Default::default()
        };
        store.insert_agent(&agent).unwrap_or_else(|e| panic!("{e}"));
        let call = |lane: Option<&str>, name: &str, args: Value| {
            let (text, failed) = tool(&store, "a1", lane, "turn-1", name, &args)
                .unwrap_or_else(|| panic!("{name} is a task tool"));
            (
                serde_json::from_str::<Value>(&text).unwrap_or_default(),
                failed,
            )
        };
        assert!(tool(&store, "a1", None, "t", "list_agents", &json!({})).is_none());
        let (bad, failed) = call(
            None,
            "start_task",
            json!({"title": "x", "brief": "y", "extra": 1}),
        );
        assert!(
            failed
                && bad["error"]
                    .as_str()
                    .is_some_and(|e| e.starts_with("Give the task a title"))
        );
        let (started, failed) = call(
            None,
            "start_task",
            json!({"title": " Voos ", "brief": "Ache voos para Lima."}),
        );
        assert!(!failed);
        let id = started["taskId"].as_str().unwrap_or_default().to_string();
        assert_eq!(started["title"], "Voos");
        // A retried call of the same turn gives the same task.
        let (again, _) = call(
            None,
            "start_task",
            json!({"title": "Voos", "brief": "Ache voos para Lima."}),
        );
        assert_eq!(again["taskId"], json!(id));
        assert_eq!(open(&store, "a1").len(), 1);
        let queued = store.queue(&id);
        assert_eq!(
            (
                queued.len(),
                queued[0].kind.as_str(),
                queued[0].author.as_str()
            ),
            (1, BRIEF_KIND, "Ana")
        );
        // A task cannot start or steer other tasks.
        let (refused, failed) = call(Some(&id), "start_task", json!({"title": "b", "brief": "c"}));
        assert!(failed && refused["error"] == OWN_CHAT_ONLY);
        let (sent, _) = call(
            None,
            "message_task",
            json!({"taskId": id, "text": "E para Cusco?"}),
        );
        assert_eq!(sent["state"], "queued after the current turn of the task");
        let (missing, failed) = call(
            None,
            "message_task",
            json!({"taskId": "openbot-thread-x", "text": "oi"}),
        );
        assert!(failed && missing["error"] == TASK_NOT_FOUND);
        let (closed, failed) = call(None, "close_task", json!({"taskId": id}));
        assert!(!failed && closed["state"] == "closed");
        assert!(store.queue(&id).is_empty() && open(&store, "a1").is_empty());
        // A follow-up opens an archived task again.
        let (reopened, _) = call(
            None,
            "message_task",
            json!({"taskId": id, "text": "Mais uma"}),
        );
        assert_eq!(reopened["state"], "sent");
        assert_eq!(open(&store, "a1").len(), 1);
    }

    #[test]
    fn reports() {
        let t = Task {
            id: "openbot-thread-1".into(),
            agent_id: "a1".into(),
            origin: "agent".into(),
            title: "Voos".into(),
            title_source: "agent".into(),
            routine_id: None,
            branch: None,
            session_id: None,
            outcome: None,
            error: Some("boom".into()),
            created_at: String::new(),
            updated_at: String::new(),
            closed_at: None,
        };
        assert!(is_started(&t));
        assert_eq!(report_text(&t, "completed", Some("  pronto ")), "pronto");
        let long = "x".repeat(REPORT_ANSWER_LIMIT + 5);
        assert_eq!(
            report_text(&t, "completed", Some(&long)),
            format!(
                "{}
{CUT_MARK}",
                "x".repeat(REPORT_ANSWER_LIMIT)
            )
        );
        assert_eq!(report_text(&t, "failed", None), "boom");
        assert_eq!(report_text(&t, "interrupted", None), "Voos");
        let store = Store::memory();
        let prompt = report_prompt(&store, "openbot-thread-9", "texto");
        assert!(prompt.starts_with("Task report from OpenBot: task taskId openbot-thread-9"));
        assert!(prompt.ends_with(&format!(
            "{SEPARATOR}
texto"
        )));
        assert!(brief_prompt("faça").ends_with(&format!(
            "{SEPARATOR}
faça"
        )));
    }
}
