//! Workflows, ported from OpenBot's workflow store (src/backend/workflows/workflow-store.ts), the
//! store part of its workflow service (workflows.ts), the input checks
//! (src/main/ipc/workflow-inputs.ts) and the IPC handlers (src/main/ipc/workflow-handlers.ts).
//! A workflow is a graph of steps that OpenRust saves with a revision; each save may keep a
//! version, and an older version can be opened or restored.

use crate::ob::Ob;
use crate::schedule::{self, iso, parse_instant};
use crate::store::{Store, now_ms};
use crate::workflow_graph as graph;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const AUTO_VERSION_INTERVAL_MS: i64 = 5 * 60_000;
const MAX_VERSIONS: i64 = 50;
const STORED_TRIGGER_KINDS: [&str; 3] = ["manual", "schedule", "webhook"];

const MISSING: &str = "This workflow no longer exists.";
const VERSION_MISSING: &str = "This version of the workflow no longer exists.";
const UNKNOWN_VALUE: &str =
    "This OpenBot does not know a setting of a step. Update OpenBot, then try again.";
const NEWER_STEPS: &str =
    "This workflow has steps from a newer OpenBot. Update OpenBot to change it.";
const TOO_LARGE: &str =
    "This workflow is too large to save. Remove some drawings or long texts, then try again.";
const STORED_INVALID: &str = "The stored workflow graph is invalid.";

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS workflows (
    workflow_id TEXT PRIMARY KEY,
    title TEXT NOT NULL CHECK(length(title) BETWEEN 1 AND 160),
    graph_revision INTEGER NOT NULL DEFAULT 0 CHECK(graph_revision >= 0),
    strokes_json TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(strokes_json)),
    next_run_number INTEGER NOT NULL DEFAULT 1 CHECK(next_run_number >= 1),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    paused INTEGER NOT NULL DEFAULT 0 CHECK(paused IN (0, 1))
);
CREATE TABLE IF NOT EXISTS workflow_nodes (
    workflow_id TEXT NOT NULL REFERENCES workflows(workflow_id) ON DELETE CASCADE,
    node_id TEXT NOT NULL,
    position INTEGER NOT NULL CHECK(position >= 0),
    kind TEXT NOT NULL,
    agent_id TEXT,
    x REAL NOT NULL,
    y REAL NOT NULL,
    width REAL,
    height REAL,
    font REAL,
    locked INTEGER NOT NULL DEFAULT 0 CHECK(locked IN (0, 1)),
    fields_json TEXT NOT NULL CHECK(json_valid(fields_json)),
    schedule_json TEXT CHECK(schedule_json IS NULL OR (kind = 'trigger' AND json_valid(schedule_json))),
    PRIMARY KEY(workflow_id, node_id)
);
CREATE INDEX IF NOT EXISTS workflow_nodes_agent ON workflow_nodes(agent_id) WHERE agent_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS workflow_edges (
    workflow_id TEXT NOT NULL,
    edge_id TEXT NOT NULL,
    position INTEGER NOT NULL CHECK(position >= 0),
    from_node_id TEXT NOT NULL,
    to_node_id TEXT NOT NULL,
    port_type TEXT NOT NULL CHECK(port_type IN ('text', 'image', 'file')),
    branch TEXT CHECK(branch IS NULL OR branch IN ('yes', 'no')),
    CHECK(from_node_id <> to_node_id),
    PRIMARY KEY(workflow_id, edge_id),
    FOREIGN KEY(workflow_id, from_node_id) REFERENCES workflow_nodes(workflow_id, node_id) ON DELETE CASCADE,
    FOREIGN KEY(workflow_id, to_node_id) REFERENCES workflow_nodes(workflow_id, node_id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS workflow_versions (
    version_id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL REFERENCES workflows(workflow_id) ON DELETE CASCADE,
    graph_revision INTEGER NOT NULL CHECK(graph_revision >= 0),
    kind TEXT NOT NULL CHECK(kind IN ('auto', 'restore', 'run')),
    graph_json TEXT NOT NULL CHECK(json_valid(graph_json)),
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS workflow_versions_recent ON workflow_versions(workflow_id, created_at DESC, version_id);
CREATE TABLE IF NOT EXISTS workflow_triggers (
    workflow_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('manual', 'schedule', 'webhook')),
    timezone TEXT,
    schedule_json TEXT CHECK(schedule_json IS NULL OR json_valid(schedule_json)),
    next_due_at TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(workflow_id, node_id),
    FOREIGN KEY(workflow_id, node_id) REFERENCES workflow_nodes(workflow_id, node_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS workflow_triggers_due ON workflow_triggers(next_due_at) WHERE next_due_at IS NOT NULL;
CREATE TABLE IF NOT EXISTS workflow_trigger_webhooks (
    workflow_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    route_id TEXT NOT NULL UNIQUE,
    secret_ciphertext TEXT NOT NULL,
    url TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(workflow_id, node_id),
    FOREIGN KEY(workflow_id, node_id) REFERENCES workflow_triggers(workflow_id, node_id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS workflow_runs (
    run_id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL REFERENCES workflows(workflow_id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK(number >= 1),
    trigger_node_id TEXT,
    from_node_id TEXT,
    source TEXT NOT NULL CHECK(source IN ('manual', 'schedule', 'webhook', 'github', 'discord', 'telegram', 'slack')),
    scheduled_for TEXT,
    idempotency_key TEXT NOT NULL,
    graph_revision INTEGER NOT NULL CHECK(graph_revision >= 0),
    graph_json TEXT NOT NULL CHECK(json_valid(graph_json)),
    payload TEXT,
    status TEXT NOT NULL CHECK(status IN ('running', 'approval', 'stopping', 'done', 'failed', 'stopped')),
    error TEXT,
    started_at TEXT NOT NULL,
    ended_at TEXT,
    updated_at TEXT NOT NULL,
    UNIQUE(workflow_id, number),
    UNIQUE(workflow_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS workflow_runs_recent ON workflow_runs(workflow_id, started_at DESC, run_id);
CREATE TABLE IF NOT EXISTS workflow_steps (
    step_id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL REFERENCES workflows(workflow_id) ON DELETE CASCADE,
    run_id TEXT REFERENCES workflow_runs(run_id) ON DELETE CASCADE,
    node_id TEXT NOT NULL,
    attempt INTEGER NOT NULL CHECK(attempt >= 1),
    request_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    agent_id TEXT,
    status TEXT NOT NULL CHECK(status IN ('running', 'approval', 'done', 'failed', 'stopped', 'skipped')),
    delivery_id TEXT,
    turn_id TEXT,
    input TEXT NOT NULL DEFAULT '',
    output TEXT,
    branch TEXT CHECK(branch IS NULL OR branch IN ('yes', 'no')),
    error TEXT,
    started_at TEXT,
    ended_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    settings_json TEXT CHECK(settings_json IS NULL OR json_valid(settings_json)),
    sources_json TEXT CHECK(sources_json IS NULL OR json_valid(sources_json)),
    UNIQUE(workflow_id, request_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS workflow_steps_attempt ON workflow_steps(run_id, node_id, attempt) WHERE run_id IS NOT NULL;
"#;

const SUMMARY_SELECT: &str = "
  SELECT w.workflow_id, w.title, w.graph_revision, w.strokes_json, w.updated_at, w.paused,
    (SELECT COUNT(*) FROM workflow_nodes AS n
      WHERE n.workflow_id = w.workflow_id AND n.kind NOT IN ('text', 'note', 'shape')) AS steps,
    (SELECT r.status FROM workflow_runs AS r WHERE r.workflow_id = w.workflow_id
      ORDER BY r.started_at DESC, r.run_id DESC LIMIT 1) AS last_run_status,
    (SELECT COALESCE(r.ended_at, r.started_at) FROM workflow_runs AS r WHERE r.workflow_id = w.workflow_id
      ORDER BY r.started_at DESC, r.run_id DESC LIMIT 1) AS last_run_at
  FROM workflows AS w";

type Res<T> = Result<T, String>;

fn sql<T>(r: rusqlite::Result<T>) -> Res<T> {
    r.map_err(|e| e.to_string())
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// A JavaScript number as JSON: whole numbers without a fraction.
fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// `===` of two field values.
fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

fn read_json(text: Option<String>, valid: impl Fn(&Value) -> bool) -> Value {
    text.and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(|v| valid(v))
        .unwrap_or(Value::Null)
}

// ---- reading -------------------------------------------------------------------

fn summary(r: &Row) -> rusqlite::Result<Value> {
    let status: Option<String> = r.get("last_run_status")?;
    let at: Option<String> = r.get("last_run_at")?;
    let last_run = match (status, at) {
        (Some(s), Some(at)) if graph::RUN_STATUSES.contains(&s.as_str()) => {
            json!({ "status": s, "at": at })
        }
        _ => Value::Null,
    };
    let mut s = json!({
        "id": r.get::<_, String>("workflow_id")?,
        "title": r.get::<_, String>("title")?,
        "steps": r.get::<_, i64>("steps")?,
        "updatedAt": r.get::<_, String>("updated_at")?,
        "lastRun": last_run,
    });
    if r.get::<_, i64>("paused")? == 1 {
        s["paused"] = json!(true);
    }
    Ok(s)
}

struct NodeRow {
    id: String,
    kind: String,
    x: f64,
    y: f64,
    width: Option<f64>,
    height: Option<f64>,
    font: Option<f64>,
    locked: i64,
    fields: Option<String>,
    schedule: Option<String>,
}

const NODE_COLS: &str =
    "node_id, kind, x, y, width, height, font, locked, fields_json, schedule_json";

fn node_row(r: &Row) -> rusqlite::Result<NodeRow> {
    Ok(NodeRow {
        id: r.get(0)?,
        kind: r.get(1)?,
        x: r.get(2)?,
        y: r.get(3)?,
        width: r.get(4)?,
        height: r.get(5)?,
        font: r.get(6)?,
        locked: r.get(7)?,
        fields: r.get(8)?,
        schedule: r.get(9)?,
    })
}

/// `toNode`: the stored node, or `None` when this OpenRust cannot read it.
fn to_node(r: &NodeRow) -> Option<Value> {
    let mut node = json!({ "id": r.id, "kind": r.kind, "at": { "x": num(r.x), "y": num(r.y) } });
    if r.width.is_some() || r.height.is_some() || r.font.is_some() {
        let mut size = Map::new();
        for (key, value) in [("width", r.width), ("height", r.height), ("font", r.font)] {
            if let Some(v) = value {
                size.insert(key.into(), num(v));
            }
        }
        node["size"] = Value::Object(size);
    }
    if r.locked == 1 {
        node["locked"] = json!(true);
    }
    node["fields"] = read_json(r.fields.clone(), Value::is_object);
    if r.schedule.is_some() {
        node["schedule"] = read_json(r.schedule.clone(), |s| {
            schedule::Schedule::parse(s).is_some()
        });
    }
    graph::is_node(&node).then_some(node)
}

/// `placeholder`: a locked note in place of a step from a newer OpenBot.
fn placeholder(r: &NodeRow) -> Option<Value> {
    let at = if r.x.is_finite() && r.y.is_finite() {
        json!({ "x": num(r.x), "y": num(r.y) })
    } else {
        json!({ "x": 0, "y": 0 })
    };
    let node = json!({ "id": r.id, "kind": "note", "at": at, "locked": true, "fields": {} });
    graph::is_node(&node).then_some(node)
}

fn edge_row(r: &Row) -> rusqlite::Result<Value> {
    let mut edge = json!({
        "id": r.get::<_, String>(0)?,
        "from": r.get::<_, String>(1)?,
        "to": r.get::<_, String>(2)?,
        "type": r.get::<_, String>(3)?,
    });
    if let Some(branch) = r.get::<_, Option<String>>(4)? {
        edge["branch"] = json!(branch);
    }
    Ok(edge)
}

/// `toGraph`: the graph and whether a part of it could not be read.
fn to_graph(
    node_rows: &[NodeRow],
    edge_rows: Vec<Value>,
    strokes: Option<String>,
) -> (Value, bool) {
    let mut nodes = Vec::new();
    let mut readable = std::collections::HashSet::new();
    let mut unreadable = false;
    for row in node_rows {
        let node = to_node(row);
        match &node {
            Some(_) => {
                readable.insert(row.id.clone());
            }
            None => unreadable = true,
        }
        if let Some(shown) = node.or_else(|| placeholder(row)) {
            nodes.push(shown);
        }
    }
    let edges: Vec<Value> = edge_rows
        .into_iter()
        .filter(|e| {
            let keep = graph::is_edge(e)
                && e["from"].as_str().is_some_and(|f| readable.contains(f))
                && e["to"].as_str().is_some_and(|t| readable.contains(t));
            unreadable |= !keep;
            keep
        })
        .collect();
    let full =
        json!({ "nodes": nodes, "edges": edges, "strokes": read_json(strokes, Value::is_array) });
    if graph::is_graph(&full) {
        return (full, unreadable);
    }
    let bare = json!({ "nodes": full["nodes"], "edges": full["edges"], "strokes": [] });
    (
        if graph::is_graph(&bare) {
            bare
        } else {
            graph::empty()
        },
        true,
    )
}

fn stored_graph(db: &Connection, id: &str, strokes: Option<String>) -> Res<(Value, bool)> {
    let mut st = sql(db.prepare(&format!(
        "SELECT {NODE_COLS} FROM workflow_nodes WHERE workflow_id = ?1 ORDER BY position, node_id"
    )))?;
    let nodes: Vec<NodeRow> = sql(st.query_map([id], node_row).and_then(Iterator::collect))?;
    let mut st = sql(db.prepare(
        "SELECT edge_id, from_node_id, to_node_id, port_type, branch FROM workflow_edges WHERE workflow_id = ?1 ORDER BY position, edge_id",
    ))?;
    let edges: Vec<Value> = sql(st.query_map([id], edge_row).and_then(Iterator::collect))?;
    Ok(to_graph(&nodes, edges, strokes))
}

fn triggers(db: &Connection, id: &str) -> Res<Vec<Value>> {
    let mut st = sql(db.prepare(
        "SELECT t.node_id, t.kind, CASE WHEN w.paused = 1 THEN NULL ELSE t.next_due_at END AS next_due_at, h.url
         FROM workflow_triggers AS t
         JOIN workflows AS w ON w.workflow_id = t.workflow_id
         LEFT JOIN workflow_trigger_webhooks AS h ON h.workflow_id = t.workflow_id AND h.node_id = t.node_id
         WHERE t.workflow_id = ?1 ORDER BY t.node_id",
    ))?;
    sql(st
        .query_map([id], |r| {
            Ok(json!({
                "nodeId": r.get::<_, String>(0)?,
                "type": r.get::<_, String>(1)?,
                "nextDueAt": r.get::<_, Option<String>>(2)?,
                "webhookUrl": r.get::<_, Option<String>>(3)?,
            }))
        })
        .and_then(Iterator::collect))
}

/// `detail`.
fn detail(db: &Connection, id: &str) -> Res<Option<Value>> {
    let row = sql(db
        .query_row(
            &format!("{SUMMARY_SELECT} WHERE w.workflow_id = ?1"),
            [id],
            |r| {
                Ok((
                    summary(r)?,
                    r.get::<_, i64>("graph_revision")?,
                    r.get::<_, Option<String>>("strokes_json")?,
                ))
            },
        )
        .optional())?;
    let Some((summary, revision, strokes)) = row else {
        return Ok(None);
    };
    let (g, unreadable) = stored_graph(db, id, strokes)?;
    let mut d = json!({
        "summary": summary,
        "format": graph::graph_format(&g),
        "graph": g,
        "revision": revision,
        "triggers": triggers(db, id)?,
        "hostFormat": graph::FORMAT,
    });
    if unreadable {
        d["needsNewerApp"] = json!(true);
    }
    Ok(Some(d))
}

pub(crate) fn require_detail(db: &Connection, id: &str) -> Res<Value> {
    detail(db, id)?.ok_or_else(|| MISSING.to_string())
}

pub fn list(store: &Store) -> Res<Vec<Value>> {
    let db = store.db();
    let mut st = sql(db.prepare(&format!(
        "{SUMMARY_SELECT} ORDER BY w.updated_at DESC, w.workflow_id"
    )))?;
    sql(st.query_map([], summary).and_then(Iterator::collect))
}

// ---- checks --------------------------------------------------------------------

/// `assertRunnable`.
fn assert_runnable(g: &Value) -> Res<()> {
    match graph::graph_problem(g) {
        None => Ok(()),
        Some(problem) => Err(match problem {
            "annotation" => "Text, notes and shapes cannot have connections.",
            "port" => "A step cannot take this type of input.",
            "branch" => "Only a condition can have yes and no connections.",
            "condition-branch" => "Each connection from a condition must be yes or no.",
            _ => "These two steps already have this connection.",
        }
        .into()),
    }
}

/// `assertKnownValues`: a value this OpenRust does not know may stay only as it was saved.
fn assert_known_values(g: &Value, saved: impl FnOnce() -> Res<Vec<Value>>) -> Res<()> {
    let unknown: Vec<(&Value, &str)> = graph::nodes(g)
        .iter()
        .flat_map(|n| {
            graph::unknown_fields(n)
                .into_iter()
                .map(move |name| (n, name))
        })
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let before = saved()?;
    let changed = unknown.iter().any(|(node, name)| {
        !before.iter().any(|old| {
            old["id"] == node["id"]
                && old["kind"] == node["kind"]
                && same(old["fields"].get(*name), node["fields"].get(*name))
        })
    });
    if changed {
        Err(UNKNOWN_VALUE.into())
    } else {
        Ok(())
    }
}

/// `#savedNodes`: the stored nodes, of any workflow, with the ids of these nodes.
fn saved_nodes(db: &Connection, nodes: &[Value]) -> Res<Vec<Value>> {
    let mut ids: Vec<&str> = nodes.iter().filter_map(|n| n["id"].as_str()).collect();
    ids.dedup();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; ids.len()].join(", ");
    let mut st = sql(db.prepare(&format!(
        "SELECT {NODE_COLS} FROM workflow_nodes WHERE node_id IN ({marks})"
    )))?;
    let rows: Vec<NodeRow> = sql(st
        .query_map(rusqlite::params_from_iter(ids), node_row)
        .and_then(Iterator::collect))?;
    Ok(rows.iter().filter_map(to_node).collect())
}

/// `#refusePlaceholders`: a step from a newer OpenBot cannot be changed here.
fn refuse_placeholders(db: &Connection, id: &str, saved: &Value, g: &Value) -> Res<()> {
    if saved.get("needsNewerApp").is_some() {
        return Err(NEWER_STEPS.into());
    }
    let mut st =
        sql(db.prepare("SELECT node_id, kind FROM workflow_nodes WHERE workflow_id = ?1"))?;
    let stored: HashMap<String, String> = sql(st
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .and_then(Iterator::collect))?;
    let placeholder = |n: &Value| {
        n["kind"] == "note"
            && n["locked"] == true
            && n["id"]
                .as_str()
                .and_then(|i| stored.get(i))
                .is_some_and(|kind| kind != "note")
    };
    if graph::nodes(g).iter().any(placeholder) {
        Err(NEWER_STEPS.into())
    } else {
        Ok(())
    }
}

// ---- writing -------------------------------------------------------------------

fn trigger_kind(node: &Value) -> Option<&'static str> {
    if node["kind"] != "trigger" {
        return None;
    }
    let value = node["fields"]
        .get("trigger")
        .map_or(Some("manual"), Value::as_str)?;
    STORED_TRIGGER_KINDS.iter().find(|k| **k == value).copied()
}

/// `workflowScheduleDueAt`: the next time a schedule is due, or `None` when it cannot run.
fn next_due_at(store_tz: &str, schedule: &Value, zone: Option<&str>, now: i64) -> Option<String> {
    let s = schedule::Schedule::parse(schedule)?;
    let tz = schedule::timezone(zone.unwrap_or(store_tz)).ok()?;
    schedule::next_valid(&s, tz, now).ok().map(iso)
}

/// `#writeGraph`.
fn write_graph(db: &Connection, tz: &str, id: &str, g: &Value, now: i64) -> Res<()> {
    let at = iso(now);
    let nodes = graph::nodes(g);
    let desired: Vec<(&Value, &str)> = nodes
        .iter()
        .filter_map(|n| trigger_kind(n).map(|k| (n, k)))
        .collect();
    let wanted = |node_id: &str| {
        desired
            .iter()
            .find(|(n, _)| n["id"] == node_id)
            .map(|(_, k)| *k)
    };
    let mut st = sql(db.prepare("SELECT node_id, kind, schedule_json, timezone FROM workflow_triggers WHERE workflow_id = ?1"))?;
    type Existing = (String, String, Option<String>, Option<String>);
    let existing: Vec<Existing> = sql(st
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .and_then(Iterator::collect))?;
    for (node_id, kind, ..) in &existing {
        let next = wanted(node_id);
        if kind == "webhook" && next != Some("webhook") {
            sql(db.execute(
                "DELETE FROM workflow_trigger_webhooks WHERE workflow_id = ?1 AND node_id = ?2",
                [id, node_id],
            ))?;
        }
        if next.is_none() {
            sql(db.execute(
                "DELETE FROM workflow_triggers WHERE workflow_id = ?1 AND node_id = ?2",
                [id, node_id],
            ))?;
        }
    }
    let mut st = sql(db.prepare("SELECT node_id FROM workflow_nodes WHERE workflow_id = ?1"))?;
    let stored: Vec<String> = sql(st.query_map([id], |r| r.get(0)).and_then(Iterator::collect))?;
    for node_id in stored {
        if !nodes.iter().any(|n| n["id"] == node_id.as_str()) {
            sql(db.execute(
                "DELETE FROM workflow_nodes WHERE workflow_id = ?1 AND node_id = ?2",
                [id, &node_id],
            ))?;
        }
    }
    sql(db.execute("DELETE FROM workflow_edges WHERE workflow_id = ?1", [id]))?;
    for (position, node) in nodes.iter().enumerate() {
        let size = |k: &str| node["size"][k].as_f64();
        sql(db.execute(
            "INSERT INTO workflow_nodes (workflow_id, node_id, position, kind, agent_id, x, y, width, height, font, locked,
               fields_json, schedule_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(workflow_id, node_id) DO UPDATE SET position = excluded.position, kind = excluded.kind,
               agent_id = excluded.agent_id, x = excluded.x, y = excluded.y, width = excluded.width,
               height = excluded.height, font = excluded.font, locked = excluded.locked,
               fields_json = excluded.fields_json, schedule_json = excluded.schedule_json",
            params![
                id,
                node["id"].as_str(),
                position as i64,
                node["kind"].as_str(),
                graph::node_agent_id(node),
                node["at"]["x"].as_f64(),
                node["at"]["y"].as_f64(),
                size("width"),
                size("height"),
                size("font"),
                (node["locked"] == true) as i64,
                node["fields"].to_string(),
                node.get("schedule").map(Value::to_string),
            ],
        ))?;
    }
    for (position, edge) in graph_edges(g).iter().enumerate() {
        sql(db.execute(
            "INSERT INTO workflow_edges (workflow_id, edge_id, position, from_node_id, to_node_id, port_type, branch)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, edge["id"].as_str(), position as i64, edge["from"].as_str(), edge["to"].as_str(), edge["type"].as_str(), edge["branch"].as_str()],
        ))?;
    }
    for (node, kind) in &desired {
        let node_id = node["id"].as_str().unwrap_or("");
        let timezone = graph::node_timezone(node);
        let schedule_json = if *kind == "schedule" {
            node.get("schedule").map(Value::to_string)
        } else {
            None
        };
        let unchanged = existing
            .iter()
            .any(|(n, k, s, t)| n == node_id && k == kind && *s == schedule_json && *t == timezone);
        if unchanged {
            continue;
        }
        let due = match (*kind, node.get("schedule")) {
            ("schedule", Some(s)) => next_due_at(tz, s, timezone.as_deref(), now),
            _ => None,
        };
        sql(db.execute(
            "INSERT INTO workflow_triggers (workflow_id, node_id, kind, timezone, schedule_json, next_due_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(workflow_id, node_id) DO UPDATE SET kind = excluded.kind, timezone = excluded.timezone,
               schedule_json = excluded.schedule_json, next_due_at = excluded.next_due_at, updated_at = excluded.updated_at",
            params![id, node_id, kind, timezone, schedule_json, due, at],
        ))?;
    }
    sql(db.execute(
        "UPDATE workflows SET strokes_json = ?1, updated_at = ?2 WHERE workflow_id = ?3",
        params![g["strokes"].to_string(), at, id],
    ))?;
    Ok(())
}

fn graph_edges(g: &Value) -> &[Value] {
    g["edges"].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn revision(db: &Connection, id: &str) -> Res<i64> {
    sql(db
        .query_row(
            "SELECT graph_revision FROM workflows WHERE workflow_id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional())?
    .ok_or_else(|| MISSING.to_string())
}

fn bump_revision(db: &Connection, id: &str, now: i64) -> Res<i64> {
    sql(db.execute(
        "UPDATE workflows SET graph_revision = graph_revision + 1, updated_at = ?1 WHERE workflow_id = ?2",
        params![iso(now), id],
    ))?;
    revision(db, id)
}

pub(crate) fn add_version(
    db: &Connection,
    id: &str,
    revision: i64,
    kind: &str,
    g: &Value,
    now: i64,
) -> Res<()> {
    sql(db.execute(
        "INSERT INTO workflow_versions (version_id, workflow_id, graph_revision, kind, graph_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![new_id(), id, revision, kind, g.to_string(), iso(now)],
    ))?;
    sql(db.execute(
        "DELETE FROM workflow_versions WHERE workflow_id = ?1 AND version_id NOT IN (
           SELECT version_id FROM workflow_versions WHERE workflow_id = ?1
           ORDER BY created_at DESC, version_id DESC LIMIT ?2
         )",
        params![id, MAX_VERSIONS],
    ))?;
    Ok(())
}

/// Runs `work` in one transaction, as `workflowTransaction` does.
fn transaction<T>(db: &Connection, work: impl FnOnce(&Connection) -> Res<T>) -> Res<T> {
    let tx = sql(db.unchecked_transaction())?;
    let value = work(&tx)?;
    sql(tx.commit())?;
    Ok(value)
}

pub fn create(store: &Store, title: &str, g: Option<Value>, paused: bool, now: i64) -> Res<Value> {
    let g = g.unwrap_or_else(graph::empty);
    assert_runnable(&g)?;
    let tz = crate::timezone::effective(store);
    let db = store.db();
    assert_known_values(&g, || saved_nodes(&db, graph::nodes(&g)))?;
    let id = new_id();
    transaction(&db, |db| {
        let at = iso(now);
        sql(db.execute(
            "INSERT INTO workflows (workflow_id, title, paused, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![id, crate::js::trim(title), paused as i64, at],
        ))?;
        write_graph(db, &tz, &id, &g, now)?;
        require_detail(db, &id)
    })
}

fn rename(store: &Store, id: &str, title: &str, now: i64) -> Res<Value> {
    let db = store.db();
    let changed = sql(db.execute(
        "UPDATE workflows SET title = ?1, updated_at = ?2 WHERE workflow_id = ?3",
        params![crate::js::trim(title), iso(now), id],
    ))?;
    if changed == 0 {
        return Err(MISSING.into());
    }
    Ok(require_detail(&db, id)?["summary"].take())
}

fn set_paused(store: &Store, id: &str, paused: bool, now: i64) -> Res<Value> {
    let tz = crate::timezone::effective(store);
    let db = store.db();
    transaction(&db, |db| {
        let before: i64 = sql(db
            .query_row(
                "SELECT paused FROM workflows WHERE workflow_id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional())?
        .ok_or(MISSING)?;
        sql(db.execute(
            "UPDATE workflows SET paused = ?1, updated_at = ?2 WHERE workflow_id = ?3",
            params![paused as i64, iso(now), id],
        ))?;
        if !paused && before == 1 {
            plan_schedules_from(db, &tz, id, now)?;
        }
        Ok(require_detail(db, id)?["summary"].take())
    })
}

/// `#planSchedulesFrom`: a resumed workflow's schedules start again from now.
fn plan_schedules_from(db: &Connection, tz: &str, id: &str, now: i64) -> Res<()> {
    let mut st = sql(db.prepare("SELECT node_id, schedule_json, timezone FROM workflow_triggers WHERE workflow_id = ?1 AND kind = 'schedule'"))?;
    let rows: Vec<(String, Option<String>, Option<String>)> = sql(st
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .and_then(Iterator::collect))?;
    for (node_id, schedule_json, timezone) in rows {
        let s = read_json(schedule_json, |s| schedule::Schedule::parse(s).is_some());
        let due = if s.is_null() {
            None
        } else {
            next_due_at(tz, &s, timezone.as_deref(), now)
        };
        sql(db.execute(
            "UPDATE workflow_triggers SET next_due_at = ?1, updated_at = ?2 WHERE workflow_id = ?3 AND node_id = ?4",
            params![due, iso(now), id, node_id],
        ))?;
    }
    Ok(())
}

fn remove(store: &Store, id: &str) -> Res<bool> {
    let db = store.db();
    transaction(&db, |db| {
        Ok(sql(db.execute("DELETE FROM workflows WHERE workflow_id = ?1", [id]))? > 0)
    })
}

fn save_graph(store: &Store, id: &str, base: i64, g: &Value, now: i64) -> Res<Value> {
    assert_runnable(g)?;
    let tz = crate::timezone::effective(store);
    let db = store.db();
    transaction(&db, |db| {
        if revision(db, id)? != base {
            return Ok(json!({ "ok": false, "conflict": require_detail(db, id)? }));
        }
        let saved = require_detail(db, id)?;
        refuse_placeholders(db, id, &saved, g)?;
        assert_known_values(g, || Ok(graph::nodes(&saved["graph"]).to_vec()))?;
        write_graph(db, &tz, id, g, now)?;
        let next = bump_revision(db, id, now)?;
        let last: Option<String> = sql(db.query_row(
            "SELECT MAX(created_at) FROM workflow_versions WHERE workflow_id = ?1",
            [id],
            |r| r.get(0),
        ))?;
        let last = last.map(|at| parse_instant(&at).map_or(f64::NAN, |ms| ms as f64));
        if last.is_none_or(|ms| now as f64 - ms >= AUTO_VERSION_INTERVAL_MS as f64) {
            add_version(db, id, next, "auto", g, now)?;
        }
        Ok(json!({ "ok": true, "revision": next }))
    })
}

fn versions(store: &Store, id: &str) -> Res<Vec<Value>> {
    let db = store.db();
    require_detail(&db, id)?;
    let mut st = sql(db.prepare(
        "SELECT version_id, graph_revision, kind, created_at FROM workflow_versions WHERE workflow_id = ?1
         ORDER BY created_at DESC, version_id DESC",
    ))?;
    sql(st
        .query_map([id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "at": r.get::<_, String>(3)?,
                "kind": r.get::<_, String>(2)?,
                "revision": r.get::<_, i64>(1)?,
            }))
        })
        .and_then(Iterator::collect))
}

fn version_json(db: &Connection, id: &str, version: &str) -> Res<Option<String>> {
    sql(db
        .query_row(
            "SELECT graph_json FROM workflow_versions WHERE workflow_id = ?1 AND version_id = ?2",
            [id, version],
            |r| r.get(0),
        )
        .optional())
}

/// `storedGraph`.
fn parse_stored(text: &str) -> Res<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(graph::is_graph)
        .ok_or_else(|| STORED_INVALID.to_string())
}

fn version_graph(store: &Store, id: &str, version: &str) -> Res<Value> {
    let db = store.db();
    parse_stored(&version_json(&db, id, version)?.ok_or(VERSION_MISSING)?)
}

fn restore_version(store: &Store, id: &str, version: &str, now: i64) -> Res<Value> {
    let tz = crate::timezone::effective(store);
    let db = store.db();
    transaction(&db, |db| {
        let g = parse_stored(&version_json(db, id, version)?.ok_or(VERSION_MISSING)?)?;
        assert_runnable(&g)?;
        let current = require_detail(db, id)?;
        if current.get("needsNewerApp").is_some() {
            return Err(NEWER_STEPS.into());
        }
        add_version(
            db,
            id,
            current["revision"].as_i64().unwrap_or(0),
            "restore",
            &current["graph"],
            now,
        )?;
        write_graph(db, &tz, id, &g, now)?;
        bump_revision(db, id, now)?;
        require_detail(db, id)
    })
}

// ---- runs ----------------------------------------------------------------------

const RUN_COLS: &str =
    "run_id, workflow_id, number, trigger_node_id, source, status, error, started_at, ended_at";
const STEP_COLS: &str = "step_id, workflow_id, run_id, node_id, attempt, agent_id, status, output, branch, error, started_at, ended_at, kind, delivery_id";
const RUN_MISSING: &str = "This run no longer exists.";
const STEP_MISSING: &str = "This step no longer exists.";

/// `publicRun`.
fn public_run(r: &Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "workflowId": r.get::<_, String>(1)?,
        "number": r.get::<_, i64>(2)?,
        "triggerNodeId": r.get::<_, Option<String>>(3)?,
        "source": r.get::<_, String>(4)?,
        "status": r.get::<_, String>(5)?,
        "error": r.get::<_, Option<String>>(6)?,
        "startedAt": r.get::<_, String>(7)?,
        "endedAt": r.get::<_, Option<String>>(8)?,
    }))
}

/// `shownStep`: an agent step whose message still waits in the agent's queue is `waiting`.
fn waits_in_queue(db: &Connection, kind: &str, status: &str, delivery: Option<&str>) -> bool {
    let item = delivery
        .and_then(|d| d.strip_prefix('q'))
        .and_then(|n| n.parse::<i64>().ok());
    kind == "agent"
        && status == "running"
        && item.is_some_and(|id| {
            db.query_row(
                "SELECT 1 FROM queue WHERE id = ?1 AND state = 'pending'",
                [id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
        })
}

/// `publicStep`, with the `waiting` mark of `shownStep`.
fn public_step_in(db: &Connection, r: &Row) -> rusqlite::Result<Value> {
    let mut step = public_step(r)?;
    let (kind, delivery): (String, Option<String>) = (r.get(12)?, r.get(13)?);
    if waits_in_queue(
        db,
        &kind,
        step["status"].as_str().unwrap_or(""),
        delivery.as_deref(),
    ) {
        step["waiting"] = json!(true);
    }
    Ok(step)
}

fn public_step(r: &Row) -> rusqlite::Result<Value> {
    let branch: Option<String> = r.get(8)?;
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "workflowId": r.get::<_, String>(1)?,
        "runId": r.get::<_, Option<String>>(2)?,
        "nodeId": r.get::<_, String>(3)?,
        "attempt": r.get::<_, i64>(4)?,
        "agentId": r.get::<_, Option<String>>(5)?,
        "status": r.get::<_, String>(6)?,
        "output": r.get::<_, Option<String>>(7)?,
        "branch": branch.filter(|b| b == "yes" || b == "no"),
        "error": r.get::<_, Option<String>>(9)?,
        "startedAt": r.get::<_, Option<String>>(10)?,
        "endedAt": r.get::<_, Option<String>>(11)?,
    }))
}

fn run_steps(db: &Connection, run_id: &str) -> Res<Vec<Value>> {
    let mut st = sql(db.prepare(&format!("SELECT {STEP_COLS} FROM workflow_steps WHERE run_id = ?1 ORDER BY created_at, attempt, step_id")))?;
    sql(st
        .query_map([run_id], |r| public_step_in(db, r))
        .and_then(Iterator::collect))
}

/// `page`: the newest runs first, `limit` at a time, with the steps run alone on the first page.
fn run_page(store: &Store, id: &str, before: Option<&str>, limit: i64) -> Res<Value> {
    let db = store.db();
    require_detail(&db, id)?;
    let rows: Vec<Value> = match before {
        None => {
            let mut st = sql(db.prepare(&format!(
                "SELECT {RUN_COLS} FROM workflow_runs WHERE workflow_id = ?1 ORDER BY started_at DESC, run_id DESC LIMIT ?2"
            )))?;
            sql(st
                .query_map(params![id, limit + 1], public_run)
                .and_then(Iterator::collect))?
        }
        Some(cursor) => {
            let (started, run) = cursor.rsplit_once('|').unwrap_or((cursor, ""));
            let mut st = sql(db.prepare(&format!(
                "SELECT {RUN_COLS} FROM workflow_runs WHERE workflow_id = ?1 AND (started_at < ?2 OR (started_at = ?2 AND run_id < ?3))
                 ORDER BY started_at DESC, run_id DESC LIMIT ?4"
            )))?;
            sql(st
                .query_map(params![id, started, run, limit + 1], public_run)
                .and_then(Iterator::collect))?
        }
    };
    let shown = &rows[..rows.len().min(limit as usize)];
    let next = match (rows.len() as i64 > limit, shown.last()) {
        (true, Some(last)) => json!(format!(
            "{}|{}",
            last["startedAt"].as_str().unwrap_or(""),
            last["id"].as_str().unwrap_or("")
        )),
        _ => Value::Null,
    };
    let solo: Vec<Value> = if before.is_none() {
        let mut st = sql(db.prepare(&format!(
            "SELECT {STEP_COLS} FROM workflow_steps WHERE workflow_id = ?1 AND run_id IS NULL ORDER BY created_at DESC, step_id DESC LIMIT ?2"
        )))?;
        sql(st
            .query_map(params![id, limit], |r| public_step_in(&db, r))
            .and_then(Iterator::collect))?
    } else {
        Vec::new()
    };
    let runs = shown
        .iter()
        .map(|run| {
            Ok(json!({ "run": run, "steps": run_steps(&db, run["id"].as_str().unwrap_or(""))? }))
        })
        .collect::<Res<Vec<Value>>>()?;
    Ok(json!({ "runs": runs, "soloSteps": solo, "nextBefore": next }))
}

/// `detail` for the run engine.
pub(crate) fn detail_value(db: &Connection, id: &str) -> Res<Option<Value>> {
    detail(db, id)
}

/// `runDetail`.
pub(crate) fn run_detail_value(store: &Store, run_id: &str) -> Res<Value> {
    run_detail(store, run_id)
}

/// `shownStep` of one step.
pub(crate) fn step_value(store: &Store, step_id: &str) -> Res<Option<Value>> {
    let db = store.db();
    sql(db
        .query_row(
            &format!("SELECT {STEP_COLS} FROM workflow_steps WHERE step_id = ?1"),
            [step_id],
            |r| public_step_in(&db, r),
        )
        .optional())
}

fn run_detail(store: &Store, run_id: &str) -> Res<Value> {
    run_detail_in(&store.db(), run_id)
}

pub(crate) fn run_detail_in(db: &Connection, run_id: &str) -> Res<Value> {
    let run = sql(db
        .query_row(
            &format!("SELECT {RUN_COLS} FROM workflow_runs WHERE run_id = ?1"),
            [run_id],
            public_run,
        )
        .optional())?
    .ok_or(RUN_MISSING)?;
    Ok(json!({ "run": run, "steps": run_steps(db, run_id)? }))
}

fn step_settings(store: &Store, step_id: &str) -> Res<Value> {
    let db = store.db();
    let (settings, sources): (Option<String>, Option<String>) = sql(db
        .query_row(
            "SELECT settings_json, sources_json FROM workflow_steps WHERE step_id = ?1",
            [step_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional())?
    .ok_or(STEP_MISSING)?;
    let parse = |t: Option<String>| {
        t.and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .unwrap_or(Value::Null)
    };
    Ok(json!({ "settings": parse(settings), "sources": parse(sources) }))
}

// ---- inputs --------------------------------------------------------------------

/// `requireString`.
pub(crate) fn require_string<'a>(v: &'a Value, field: &str) -> Res<&'a str> {
    let s = v
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(s) > 128 {
        return Err(format!("{field} is too long."));
    }
    Ok(s)
}

fn keep(src: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| src.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    )
}

/// `knownGraph`: only the keys OpenBot knows, and no larger than 1 MiB.
fn known_graph(g: &Value) -> Res<Value> {
    let map = |key: &str, f: &dyn Fn(&Value) -> Value| -> Vec<Value> {
        g[key].as_array().into_iter().flatten().map(f).collect()
    };
    let point = |p: &Value| keep(p, &["x", "y"]);
    let known = json!({
        "nodes": map("nodes", &|n| {
            let mut node = keep(n, &["id", "kind"]);
            node["at"] = point(&n["at"]);
            if let Some(size) = n.get("size") {
                node["size"] = keep(size, &["width", "height", "font"]);
            }
            for key in ["locked", "fields", "schedule"] {
                if let Some(v) = n.get(key) {
                    node[key] = v.clone();
                }
            }
            node
        }),
        "edges": map("edges", &|e| keep(e, &["id", "from", "to", "type", "branch"])),
        "strokes": map("strokes", &|s| {
            let mut stroke = keep(s, &["id", "brush", "color", "width"]);
            stroke["points"] = Value::Array(s["points"].as_array().into_iter().flatten().map(point).collect());
            stroke
        }),
    });
    if known.to_string().len() > graph::GRAPH_BYTES {
        return Err(TOO_LARGE.into());
    }
    Ok(known)
}

fn is_revision(v: Option<&Value>) -> bool {
    v.and_then(Value::as_i64).is_some_and(|n| n >= 0)
        || v.and_then(Value::as_f64)
            .is_some_and(|n| n >= 0.0 && n.fract() == 0.0 && n <= 9_007_199_254_740_991.0)
}

/// `prepareWorkflowSchedules` and `withoutStaleGitHubRepositories`.
fn prepare_graph(store: &Store, mut g: Value, now: i64) -> Res<Value> {
    let tz = crate::timezone::effective(store);
    for node in g["nodes"].as_array_mut().into_iter().flatten() {
        if let Some(s) = node.get("schedule").cloned() {
            let zone = graph::node_timezone(node).unwrap_or_else(|| tz.clone());
            let normalized = schedule::normalize(&s, now);
            schedule::validate(&normalized, &zone)?;
            node["schedule"] = normalized;
        }
        let stale = node["kind"] == "trigger"
            && node["fields"]["trigger"] == "github"
            && node["fields"].get("repositories").is_some()
            && graph::list_field(node["fields"]["repositories"].as_str().unwrap_or(""))
                .first()
                .copied()
                != node["fields"]["repository"].as_str();
        if stale {
            if let Some(fields) = node["fields"].as_object_mut() {
                fields.remove("repositories");
            }
        }
    }
    Ok(g)
}

fn changed(ob: &Ob, id: &str) {
    ob.event(json!({ "type": "workflows-changed", "workflowId": id }));
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    let store = &ob.store;
    let now = now_ms();
    let id = || require_string(p, "workflowId");
    let version = || {
        if p.is_object()
            && graph::is_identifier(p.get("workflowId"))
            && graph::is_identifier(p.get("versionId"))
        {
            Ok((
                p["workflowId"].as_str().unwrap_or(""),
                p["versionId"].as_str().unwrap_or(""),
            ))
        } else {
            Err("Invalid workflow version.".to_string())
        }
    };
    Some(match channel {
        "workflows:list" => list(store).map(Value::Array),
        "workflows:get" => id().and_then(|id| require_detail(&store.db(), id)),
        "workflows:create" => (|| {
            let valid = p.is_object()
                && graph::is_title(p.get("title"))
                && p.get("graph").is_none_or(graph::is_graph)
                && p.get("paused").is_none_or(|v| v == true);
            if !valid {
                return Err("Invalid workflow.".to_string());
            }
            let g = p
                .get("graph")
                .map(known_graph)
                .transpose()?
                .map(|g| prepare_graph(store, g, now))
                .transpose()?;
            let d = create(
                store,
                p["title"].as_str().unwrap_or(""),
                g,
                p.get("paused").is_some(),
                now,
            )?;
            changed(ob, d["summary"]["id"].as_str().unwrap_or(""));
            Ok(d)
        })(),
        "workflows:rename" => (|| {
            if !(p.is_object()
                && graph::is_identifier(p.get("workflowId"))
                && graph::is_title(p.get("title")))
            {
                return Err("Invalid workflow title.".to_string());
            }
            let s = rename(
                store,
                p["workflowId"].as_str().unwrap_or(""),
                p["title"].as_str().unwrap_or(""),
                now,
            )?;
            changed(ob, s["id"].as_str().unwrap_or(""));
            Ok(s)
        })(),
        "workflows:setPaused" => (|| {
            if !(p.is_object()
                && graph::is_identifier(p.get("workflowId"))
                && p.get("paused").is_some_and(Value::is_boolean))
            {
                return Err("Invalid workflow.".to_string());
            }
            let s = set_paused(
                store,
                p["workflowId"].as_str().unwrap_or(""),
                p["paused"] == true,
                now,
            )?;
            changed(ob, s["id"].as_str().unwrap_or(""));
            Ok(s)
        })(),
        "workflows:delete" => id().and_then(|id| {
            if remove(store, id)? {
                changed(ob, id);
            }
            Ok(Value::Null)
        }),
        "workflows:save-graph" => (|| {
            let valid = p.is_object()
                && graph::is_identifier(p.get("workflowId"))
                && is_revision(p.get("baseRevision"))
                && p.get("graph").is_some_and(graph::is_graph);
            if !valid {
                return Err("Invalid workflow graph.".to_string());
            }
            let wid = p["workflowId"].as_str().unwrap_or("");
            let g = prepare_graph(store, known_graph(&p["graph"])?, now)?;
            let result = save_graph(
                store,
                wid,
                p["baseRevision"].as_f64().unwrap_or(-1.0) as i64,
                &g,
                now,
            )?;
            if result["ok"] == true {
                changed(ob, wid);
            }
            Ok(result)
        })(),
        "workflows:versions" => id().and_then(|id| versions(store, id)).map(Value::Array),
        "workflows:version-graph" => version().and_then(|(w, v)| version_graph(store, w, v)),
        "workflows:restore-version" => version().and_then(|(w, v)| {
            let d = restore_version(store, w, v, now)?;
            changed(ob, w);
            Ok(d)
        }),
        "workflows:runs" => (|| {
            let before = p.get("before");
            let valid = p.is_object()
                && graph::is_identifier(p.get("workflowId"))
                && before.is_none_or(|b| {
                    b.as_str()
                        .is_some_and(|s| !s.is_empty() && crate::js::len(s) <= 64)
                })
                && p["limit"].as_i64().is_some_and(|n| (1..=50).contains(&n));
            if !valid {
                return Err("Invalid workflow runs request.".to_string());
            }
            run_page(
                store,
                p["workflowId"].as_str().unwrap_or(""),
                before.and_then(Value::as_str),
                p["limit"].as_i64().unwrap_or(1),
            )
        })(),
        "workflows:run" => require_string(p, "runId").and_then(|id| run_detail(store, id)),
        "workflows:step-settings" => {
            require_string(p, "stepId").and_then(|id| step_settings(store, id))
        }
        // GitHub events reach a workflow only through a connected GitHub app, which OpenRust does not
        // have yet: no deliveries and no GitHub runs, as OpenBot shows without one.
        "workflows:github-history" => id().and_then(|id| {
            require_detail(&store.db(), id)?;
            Ok(json!({ "deliveries": [], "runs": [] }))
        }),
        // Where a member looks in a workflow, shown to the other members of a team server. Without a
        // team there is no member to show it to, so OpenBot keeps nothing (`HostService.setWorkflowSpot`).
        "workflows:set-spot" => {
            let id_ok =
                |v: Option<&Value>| v.is_some_and(|v| v.is_null() || graph::is_identifier(Some(v)));
            let coordinate = |v: &Value| v.as_f64().is_some_and(|n| n.abs() <= 10_000_000.0);
            let point_ok = |v: Option<&Value>| {
                v.is_some_and(|v| {
                    v.is_null() || (v.is_object() && coordinate(&v["x"]) && coordinate(&v["y"]))
                })
            };
            if p.is_object()
                && id_ok(p.get("workflowId"))
                && point_ok(p.get("at"))
                && id_ok(p.get("selected"))
            {
                Ok(Value::Null)
            } else {
                Err("Invalid workflow presence payload.".into())
            }
        }
        "workflows:github-catalog" => Ok(json!({ "connected": false, "repositories": [] })),
        // Media steps use the user's own Sunra or Higgsfield accounts. With none added OpenBot lists no
        // provider and no model. OpenBot's own credits go through its servers, which OpenRust never uses.
        "workflows:media-providers" => {
            Ok(json!({ "sunra": false, "higgsfield": false, "accounts": [], "openbot": false }))
        }
        "workflows:media-credits" => {
            Ok(json!({ "sunra": null, "higgsfield": null, "accounts": [] }))
        }
        "workflows:media-catalog" => Ok(json!({ "models": [] })),
        "workflows:media-price" => Ok(json!({ "credits": null })),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let s = Store::memory();
        s.db().execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        s
    }

    fn g(text: &str) -> Value {
        json!({
            "nodes": [
                { "id": "a", "kind": "prompt", "at": { "x": 10, "y": 20.5 }, "fields": { "text": text } },
                { "id": "b", "kind": "agent", "at": { "x": 300, "y": 20 }, "size": { "width": 240 }, "fields": { "agentId": "x" } }
            ],
            "edges": [{ "id": "e", "from": "a", "to": "b", "type": "text" }],
            "strokes": []
        })
    }

    #[test]
    fn create_save_and_restore() {
        let s = store();
        let d = create(&s, "  Daily  ", Some(g("one")), false, 1_000).unwrap();
        let id = d["summary"]["id"].as_str().unwrap().to_string();
        assert_eq!(d["summary"]["title"], "Daily");
        assert_eq!(d["summary"]["steps"], 2);
        assert_eq!(d["graph"], g("one"));
        assert_eq!(d["revision"], 0);
        let saved = save_graph(&s, &id, 0, &g("two"), 2_000).unwrap();
        assert_eq!(saved, json!({ "ok": true, "revision": 1 }));
        let conflict = save_graph(&s, &id, 0, &g("three"), 3_000).unwrap();
        assert_eq!(conflict["ok"], false);
        assert_eq!(conflict["conflict"]["graph"], g("two"));
        save_graph(&s, &id, 1, &g("three"), 4_000).unwrap();
        let v = versions(&s, &id).unwrap();
        assert_eq!(
            v.len(),
            1,
            "a second save within 5 minutes keeps no version"
        );
        let restored = restore_version(&s, &id, v[0]["id"].as_str().unwrap(), 5_000).unwrap();
        assert_eq!(restored["graph"], g("two"));
        assert_eq!(restored["revision"], 3);
        assert_eq!(versions(&s, &id).unwrap()[0]["kind"], "restore");
        assert_eq!(list(&s).unwrap().len(), 1);
        assert!(remove(&s, &id).unwrap());
        assert!(list(&s).unwrap().is_empty());
    }

    #[test]
    fn refuses_bad_graphs() {
        let s = store();
        let mut bad = g("x");
        bad["nodes"][1]["kind"] = json!("note");
        assert_eq!(
            create(&s, "W", Some(bad), false, 0).unwrap_err(),
            "Text, notes and shapes cannot have connections."
        );
        let mut unknown = g("x");
        unknown["nodes"][0] = json!({ "id": "a", "kind": "output", "at": { "x": 0, "y": 0 }, "fields": { "target": "fax" } });
        unknown["edges"] = json!([]);
        assert_eq!(
            create(&s, "W", Some(unknown), false, 0).unwrap_err(),
            UNKNOWN_VALUE
        );
    }
}
