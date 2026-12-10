//! Persistent routine settings and run history for local shared channels.
// coverage-partial: agent:channel-routines:create — agenda rotinas locais com uma tarefa, inclusive em canais isolados; faltam múltiplos destinatários e remoto.
// coverage-partial: agent:channel-routines:update — reagenda rotinas locais com uma tarefa, inclusive em canais isolados; faltam múltiplos destinatários e remoto.
// coverage-partial: agent:channel-routines:test — vincula uma tarefa ao responsável ou único membro, inclusive em canais isolados; faltam múltiplos destinatários e remoto.

use super::{
    ARCHIVED, db_error, history, require, require_exists, required, revision, turns, write,
};
use crate::ipc::Backend;
use crate::ob::Ob;
use crate::routines::{MISSED_WALK_LIMIT, SKIPPED_RUN_OPEN, missed_occurrences};
use crate::schedule::{self, Schedule};
use crate::store::{Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const GONE: &str = "This routine no longer exists.";
const MAX_ROUTINES: i64 = 64;
const MAX_RUNS: i64 = 100;
const SKIPPED_USAGE_LIMIT: &str = "Skipped: usage limit reached";
const SCHEDULED_CHANNELS: &str = "
    FROM channel_routines AS routine JOIN channels AS channel ON channel.id = routine.channel_id
    WHERE json_extract(routine.document, '$.active') = 1
      AND json_extract(channel.document, '$.archived') IS NOT 1";
const NEXT_RUN_AT: &str = "json_extract(routine.document, '$.trigger.nextRunAt')";

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Routine {
    id: String,
    channel_id: String,
    name: String,
    instruction: String,
    active: bool,
    timezone: String,
    trigger: Trigger,
    limit_policy: String,
    missed_policy: String,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Trigger {
    id: String,
    routine_id: String,
    schedule: Value,
    next_run_at: String,
    created_at: String,
    updated_at: String,
}

#[derive(Default)]
struct Change<'a> {
    name: Option<&'a str>,
    instruction: Option<&'a str>,
    active: Option<bool>,
    schedule: Option<&'a Value>,
    limit_policy: Option<&'a str>,
    missed_policy: Option<&'a str>,
}

fn channel(payload: &Value) -> Result<&str, String> {
    required(payload, "channelId", 128)
}

fn input_channel<'a>(payload: &'a Value, kind: &str) -> Result<&'a str, String> {
    if !payload.is_object() {
        return Err(format!("Invalid routine {kind} request."));
    }
    channel(&payload["channelId"])
}

fn reference(payload: &Value) -> Result<(&str, &str), String> {
    Ok((
        input_channel(payload, "deletion")?,
        required(&payload["routineId"], "routineId", 128)?,
    ))
}

fn optional_text<'a>(
    payload: &'a Value,
    key: &str,
    limit: usize,
) -> Result<Option<&'a str>, String> {
    payload
        .get(key)
        .map(|value| required(value, key, limit))
        .transpose()
}

fn optional_policy<'a>(
    payload: &'a Value,
    key: &str,
    choices: &[&str],
    error: &str,
) -> Result<Option<&'a str>, String> {
    payload
        .get(key)
        .map(|value| {
            value
                .as_str()
                .filter(|value| choices.contains(value))
                .ok_or_else(|| error.to_owned())
        })
        .transpose()
}

fn parse_change(payload: &Value) -> Result<Change<'_>, String> {
    let name = optional_text(payload, "name", 80)?;
    let instruction = optional_text(payload, "instruction", 100_000)?;
    let active = payload
        .get("active")
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| "active must be a boolean.".to_owned())
        })
        .transpose()?;
    let schedule = payload.get("schedule");
    if schedule.is_some_and(|value| Schedule::parse(value).is_none()) {
        return Err("Invalid routine schedule.".into());
    }
    let limit_policy = optional_policy(
        payload,
        "limitPolicy",
        &["wait", "skip"],
        "Invalid routine limit policy.",
    )?;
    let missed_policy = optional_policy(
        payload,
        "missedPolicy",
        &["skip", "run-once"],
        "Invalid routine missed-run policy.",
    )?;
    Ok(Change {
        name,
        instruction,
        active,
        schedule,
        limit_policy,
        missed_policy,
    })
}

fn list(store: &Store, channel_id: &str) -> Result<Value, String> {
    documents(
        store,
        channel_id,
        "SELECT document FROM channel_routines WHERE channel_id=?1 ORDER BY updated_at DESC, id",
        [channel_id],
    )
}

fn documents(
    store: &Store,
    channel_id: &str,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Value, String> {
    let db = store.db();
    require_exists(&db, channel_id)?;
    let mut statement = db.prepare(sql).map_err(db_error)?;
    let entries = statement
        .query_map(params, |row| row.get::<_, String>(0))
        .map_err(db_error)?;
    entries
        .map(|entry| {
            serde_json::from_str(&entry.map_err(db_error)?).map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<Value>, _>>()
        .map(Value::Array)
}

fn get(db: &Connection, channel_id: &str, routine_id: &str) -> Result<Routine, String> {
    let document = db
        .query_row(
            "SELECT document FROM channel_routines WHERE channel_id=?1 AND id=?2",
            [channel_id, routine_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(db_error)?
        .ok_or(GONE)?;
    serde_json::from_str(&document).map_err(|error| error.to_string())
}

fn next_at(input: &Value, timezone: &str, now: i64, active: bool) -> Result<i64, String> {
    let (parsed, zone) = schedule::validate(input, timezone)?;
    if parsed.is_once() && !active {
        return schedule::once_instant(&parsed, zone);
    }
    schedule::next_valid(&parsed, zone, now)
}

fn trigger(routine_id: &str, schedule: Value, next: i64, stamp: &str) -> Trigger {
    Trigger {
        id: uuid::Uuid::new_v4().to_string(),
        routine_id: routine_id.to_owned(),
        schedule,
        next_run_at: schedule::iso(next),
        created_at: stamp.to_owned(),
        updated_at: stamp.to_owned(),
    }
}

fn create(store: &Store, channel_id: &str, payload: &Value, now: i64) -> Result<Value, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let result = insert_in(&tx, channel_id, payload, now)?;
    tx.commit().map_err(db_error)?;
    Ok(result)
}

pub(crate) fn insert_in(
    db: &Connection,
    channel_id: &str,
    payload: &Value,
    now: i64,
) -> Result<Value, String> {
    let active = payload["active"]
        .as_bool()
        .ok_or("active must be a boolean.")?;
    let name = required(&payload["name"], "name", 80)?;
    let instruction = required(&payload["instruction"], "instruction", 100_000)?;
    let timezone = required(&payload["timezone"], "timezone", 128)?;
    let change = parse_change(payload)?;
    let input = schedule::normalize(change.schedule.ok_or("Invalid routine schedule.")?, now);
    let next = next_at(&input, timezone, now, active)?;
    let id = uuid::Uuid::new_v4().to_string();
    let stamp = schedule::iso(now);
    let once = input["kind"] == "once";
    let routine = Routine {
        trigger: trigger(&id, input, next, &stamp),
        id,
        channel_id: channel_id.to_owned(),
        name: crate::js::trim(name).to_owned(),
        instruction: crate::js::trim(instruction).to_owned(),
        active,
        timezone: timezone.to_owned(),
        limit_policy: if once {
            "wait"
        } else {
            change.limit_policy.unwrap_or("wait")
        }
        .into(),
        missed_policy: change
            .missed_policy
            .unwrap_or(if once { "run-once" } else { "skip" })
            .into(),
        updated_at: stamp.clone(),
        created_at: stamp,
    };
    require_exists(db, channel_id)?;
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM channel_routines WHERE channel_id=?1",
            [channel_id],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if count >= MAX_ROUTINES {
        return Err(format!(
            "A channel can have at most {MAX_ROUTINES} routines."
        ));
    }
    let document = serde_json::to_value(&routine).map_err(|error| error.to_string())?;
    db.execute(
        "INSERT INTO channel_routines(id, channel_id, updated_at, document) VALUES (?1, ?2, ?3, ?4)",
        params![routine.id, channel_id, now, document.to_string()],
    ).map_err(db_error)?;
    Ok(document)
}

fn update(store: &Store, channel_id: &str, payload: &Value, now: i64) -> Result<Value, String> {
    let id = required(&payload["routineId"], "routineId", 128)?;
    let change = parse_change(payload)?;
    if change.name.is_none()
        && change.instruction.is_none()
        && change.active.is_none()
        && change.schedule.is_none()
        && change.limit_policy.is_none()
        && change.missed_policy.is_none()
    {
        return Err("A routine update is required.".into());
    }
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    require_exists(&tx, channel_id)?;
    let mut routine = get(&tx, channel_id, id)?;
    let active = change.active.unwrap_or(routine.active);
    let stamp = schedule::iso(now);
    if let Some(input) = change.schedule {
        let input = schedule::normalize(input, now);
        let next = next_at(&input, &routine.timezone, now, active)?;
        routine.trigger = trigger(id, input, next, &stamp);
    } else if active && !routine.active {
        let next = schedule::next_occurrence(&routine.trigger.schedule, &routine.timezone, now)?;
        routine.trigger.next_run_at = schedule::iso(next);
        routine.trigger.updated_at = stamp.clone();
    }
    if let Some(name) = change.name {
        routine.name = crate::js::trim(name).into();
    }
    if let Some(instruction) = change.instruction {
        routine.instruction = crate::js::trim(instruction).into();
    }
    if routine.trigger.schedule["kind"] == "once" {
        routine.limit_policy = "wait".into();
    } else if let Some(policy) = change.limit_policy {
        routine.limit_policy = policy.into();
    }
    if let Some(policy) = change.missed_policy {
        routine.missed_policy = policy.into();
    }
    routine.active = active;
    routine.updated_at = stamp;
    let document = serde_json::to_value(routine).map_err(|error| error.to_string())?;
    tx.execute(
        "UPDATE channel_routines SET updated_at=?1, document=?2 WHERE channel_id=?3 AND id=?4",
        params![now, document.to_string(), channel_id, id],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(document)
}

fn delete(store: &Store, channel_id: &str, id: &str) -> Result<u64, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut channel = require(&tx, channel_id)?;
    if tx
        .execute(
            "DELETE FROM channel_routines WHERE channel_id=?1 AND id=?2",
            [channel_id, id],
        )
        .map_err(db_error)?
        == 0
    {
        return Err(GONE.into());
    }
    write(&tx, channel_id, &mut channel)?;
    tx.commit().map_err(db_error)?;
    Ok(revision(&channel))
}

enum Target {
    Queue(String),
    Skip,
    Refuse(&'static str),
}

fn target(
    db: &Connection,
    channel: &Map<String, Value>,
    routine: &Routine,
) -> Result<Target, String> {
    if channel.get("archived").and_then(Value::as_bool) == Some(true) {
        return Ok(Target::Refuse(ARCHIVED));
    }
    let mut members = Vec::new();
    for id in turns::members(channel)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|member| member["agentId"].as_str())
    {
        if let Some(agent) = Store::agent_in(db, id).map_err(db_error)? {
            members.push(agent);
        }
    }
    let lead = channel.get("leadAgentId").and_then(Value::as_str);
    let agent = members
        .iter()
        .find(|agent| Some(agent.id.as_str()) == lead)
        .or_else(|| (members.len() == 1).then(|| &members[0]));
    let Some(agent) = agent else {
        return Ok(Target::Refuse(if members.is_empty() {
            "A channel member is unavailable."
        } else {
            "Choose a lead agent for this channel before running the routine."
        }));
    };
    if routine.limit_policy == "skip" && !crate::usage_limits::may_drain(agent) {
        return Ok(Target::Skip);
    }
    Ok(Target::Queue(agent.id.clone()))
}

fn test_run(
    store: &Store,
    channel_id: &str,
    id: &str,
    now: i64,
) -> Result<(Value, Option<u64>), String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut channel = require(&tx, channel_id)?;
    let routine = get(&tx, channel_id, id)?;
    let mut run = new_run(&routine, now, now, false);
    let target = target(&tx, &channel, &routine)?;
    let revision = run_for_target(&tx, &mut channel, &routine, &mut run, now, target)?;
    tx.commit().map_err(db_error)?;
    Ok((run, revision))
}

fn new_run(routine: &Routine, now: i64, scheduled_for: i64, scheduled: bool) -> Value {
    let run_id = uuid::Uuid::new_v4().to_string();
    let started = schedule::iso(now);
    let mut run = json!({
        "id": run_id, "routineId": routine.id, "channelId": routine.channel_id,
        "triggerId": scheduled.then_some(&routine.trigger.id),
        "kind": if scheduled { "scheduled" } else { "manual" },
        "scheduledFor": schedule::iso(scheduled_for),
        "routineName": routine.name, "instruction": routine.instruction,
        "requestMessageId": null, "status": "queued", "error": null,
        "createdAt": started, "updatedAt": started,
    });
    if !scheduled {
        run["source"] = json!("test");
    }
    run
}

fn run_for_target(
    db: &Connection,
    channel: &mut Map<String, Value>,
    routine: &Routine,
    run: &mut Value,
    now: i64,
    target: Target,
) -> Result<Option<u64>, String> {
    let channel_id = &routine.channel_id;
    let run_id = run["id"].as_str().expect("run ID").to_owned();
    let queue = match target {
        Target::Skip => {
            run["status"] = json!("cancelled");
            None
        }
        Target::Refuse(error) => {
            run["status"] = json!("failed");
            run["error"] = json!(error);
            run["requestMessageId"] = json!(uuid::Uuid::new_v4().to_string());
            None
        }
        Target::Queue(agent) => {
            let request = uuid::Uuid::new_v4().to_string();
            history::append(
                db,
                channel_id,
                &request,
                json!({"kind":"member", "id":format!("routine:{}", routine.id), "name":routine.name}),
                json!({"id":request, "author":"user", "source":"routine", "text":routine.instruction,
                    "createdAt":run["createdAt"], "status":"completed"}),
            )?;
            let operation = format!("channel-routine-run:{run_id}");
            let item = turns::enqueue(db, channel, channel_id, &agent, &request, &operation)?;
            db.execute(
                "INSERT INTO channel_commands (operation_id, channel_id) VALUES (?1, ?2)",
                params![operation, channel_id],
            )
            .map_err(db_error)?;
            write(db, channel_id, channel)?;
            run["requestMessageId"] = json!(request);
            Some((item, agent))
        }
    };
    save_run(db, routine, run, now)?;
    if let Some((item, agent)) = &queue {
        db.execute(
            "INSERT INTO channel_routine_jobs (queue_id, run_id) VALUES (?1, ?2)",
            params![item, run_id],
        )
        .map_err(db_error)?;
        super::routine_tasks::link(
            db,
            channel_id,
            &run_id,
            run["requestMessageId"]
                .as_str()
                .expect("queued routine request"),
            agent,
            false,
        )?;
    }
    Ok(queue.map(|_| revision(channel)))
}

fn save_run(db: &Connection, routine: &Routine, run: &Value, now: i64) -> Result<(), String> {
    db.execute(
        "INSERT INTO channel_routine_runs(id, channel_id, routine_id, created_at, document) VALUES (?1,?2,?3,?4,?5)",
        params![run["id"].as_str(), routine.channel_id, routine.id, now, run.to_string()],
    ).map_err(db_error)?;
    Ok(())
}

pub(crate) fn next_due_at(store: &Store) -> Option<i64> {
    store
        .db()
        .query_row(
            &format!("SELECT MIN({NEXT_RUN_AT}) {SCHEDULED_CHANNELS}"),
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
        .and_then(|at| schedule::parse_instant(&at))
}

fn due_channels(store: &Store, now: i64) -> Result<Vec<(String, String)>, String> {
    let db = store.db();
    let mut due = db
        .prepare(&format!(
            "SELECT routine.channel_id, routine.id {SCHEDULED_CHANNELS}
         AND {NEXT_RUN_AT} <= ?1 ORDER BY {NEXT_RUN_AT}, routine.id"
        ))
        .map_err(db_error)?;
    let rows = due
        .query_map([schedule::iso(now)], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(db_error)?;
    rows.collect::<rusqlite::Result<_>>().map_err(db_error)
}

pub(crate) fn tick(ob: &Ob, started_at: i64, now: i64) {
    let due = match due_channels(&ob.store, now) {
        Ok(due) => due,
        Err(error) => {
            eprintln!("[channel routines] could not read the schedule: {error}");
            return;
        }
    };
    for (channel_id, routine_id) in due {
        match fire_due(&ob.store, &channel_id, &routine_id, started_at, now) {
            Ok(Some(update)) => {
                if let Some(revision) = update.revision {
                    ob.event(json!({"type":"channels-changed", "channelId":channel_id, "revision":revision}));
                    ob.rt.notify();
                }
                ob.event(json!({"type":"channel-routines-changed", "channelId":channel_id}));
            }
            Ok(None) => {}
            Err(error) => eprintln!("[channel routines] could not process an occurrence: {error}"),
        }
    }
}

fn has_live_run(db: &Connection, routine: &Routine) -> Result<bool, String> {
    db.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM channel_routine_runs AS run
            WHERE run.channel_id = ?1 AND run.routine_id = ?2
              AND (
                (json_extract(run.document, '$.status') IN ('queued', 'running')
                 AND EXISTS (SELECT 1 FROM channel_routine_jobs WHERE run_id = run.id))
                OR
                (json_extract(run.document, '$.status') = 'needs-attention'
                 AND EXISTS (SELECT 1 FROM channel_routine_tasks WHERE run_id = run.id AND channel_id = ?1))
              )
        )",
        params![routine.channel_id, routine.id],
        |row| row.get(0),
    ).map_err(db_error)
}

fn record_skipped(
    db: &Connection,
    routine: &Routine,
    now: i64,
    first: i64,
    last: i64,
    count: i64,
    reason: Option<&str>,
) -> Result<(), String> {
    if let Some(reason) = reason {
        let latest = db.query_row(
            "SELECT document FROM channel_routine_runs WHERE channel_id = ?1 AND routine_id = ?2
             ORDER BY created_at DESC, id DESC LIMIT 1",
            params![routine.channel_id, routine.id],
            |row| row.get::<_, String>(0),
        ).optional().map_err(db_error)?;
        if let Some(latest) = latest {
            let mut run: Value =
                serde_json::from_str(&latest).map_err(|error| error.to_string())?;
            let until = run["missed"]["until"]
                .as_str()
                .or_else(|| run["scheduledFor"].as_str());
            if run["triggerId"] == routine.trigger.id.as_str()
                && run["status"] == "cancelled"
                && run["error"] == reason
                && let Some(previous_count) = run["missed"]["count"].as_i64()
                && until.and_then(schedule::parse_instant).and_then(|at| {
                    schedule::next_occurrence(&routine.trigger.schedule, &routine.timezone, at).ok()
                }) == Some(first)
            {
                run["missed"] = json!({"count": (previous_count + count).min(MISSED_WALK_LIMIT), "until": schedule::iso(last)});
                run["updatedAt"] = json!(schedule::iso(now));
                db.execute(
                    "UPDATE channel_routine_runs SET document = ?1 WHERE id = ?2",
                    params![run.to_string(), run["id"].as_str()],
                )
                .map_err(db_error)?;
                return Ok(());
            }
        }
    }
    let mut run = new_run(routine, now, first, true);
    run["status"] = json!("cancelled");
    run["error"] = json!(reason);
    run["missed"] = json!({"count": count, "until": (count > 1).then(|| schedule::iso(last))});
    save_run(db, routine, &run, now)
}

#[derive(Debug)]
struct DueUpdate {
    revision: Option<u64>,
}

// Trigger advancement and queue delivery share a transaction, so a restart can only see
// the old due time or the advanced routine with its durable run and queue entry.
fn fire_due(
    store: &Store,
    channel_id: &str,
    routine_id: &str,
    started_at: i64,
    now: i64,
) -> Result<Option<DueUpdate>, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let document = tx
        .query_row(
            &format!(
                "SELECT routine.document {SCHEDULED_CHANNELS}
            AND routine.channel_id = ?1 AND routine.id = ?2 AND {NEXT_RUN_AT} <= ?3"
            ),
            params![channel_id, routine_id, schedule::iso(now)],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(db_error)?;
    let Some(document) = document else {
        return Ok(None);
    };
    let mut routine: Routine =
        serde_json::from_str(&document).map_err(|error| error.to_string())?;
    let due = schedule::parse_instant(&routine.trigger.next_run_at)
        .ok_or("Invalid stored routine date.")?;
    let mut channel = require(&tx, channel_id)?;
    let (next, revision) = if routine.trigger.schedule["kind"] == "once" {
        let revision = if due <= started_at && routine.missed_policy != "run-once" {
            record_skipped(&tx, &routine, now, due, due, 1, None)?;
            None
        } else if has_live_run(&tx, &routine)? {
            None
        } else {
            let mut run = new_run(&routine, now, due, true);
            let target = target(&tx, &channel, &routine)?;
            run_for_target(&tx, &mut channel, &routine, &mut run, now, target)?
        };
        (None, revision)
    } else {
        let (next, revision) = fire_recurring(&tx, &mut channel, &routine, due, started_at, now)?;
        (Some(next), revision)
    };

    if let Some(next) = next {
        routine.trigger.next_run_at = schedule::iso(next);
        routine.trigger.updated_at = schedule::iso(now);
    } else {
        routine.active = false;
        routine.updated_at = schedule::iso(now);
    }
    tx.execute(
        "UPDATE channel_routines SET updated_at = COALESCE(?1, updated_at), document = ?2
         WHERE channel_id = ?3 AND id = ?4",
        params![
            next.is_none().then_some(now),
            serde_json::to_string(&routine).map_err(|e| e.to_string())?,
            channel_id,
            routine_id
        ],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(Some(DueUpdate { revision }))
}

fn fire_recurring(
    db: &Connection,
    channel: &mut Map<String, Value>,
    routine: &Routine,
    due: i64,
    started_at: i64,
    now: i64,
) -> Result<(i64, Option<u64>), String> {
    let occurrences = |first, through| {
        missed_occurrences(&routine.trigger.schedule, &routine.timezone, first, through)
    };
    let mut first = due;
    if due <= started_at {
        let missed = occurrences(due, started_at)?;
        if routine.missed_policy == "run-once" {
            if let Some(previous) = missed.previous {
                let count = if missed.truncated {
                    missed.count
                } else {
                    missed.count - 1
                };
                record_skipped(db, routine, now, due, previous, count, None)?;
            }
            first = missed.last;
        } else {
            record_skipped(db, routine, now, due, missed.last, missed.count, None)?;
            first = missed.next;
        }
    }
    if first > now {
        return Ok((first, None));
    }
    let due = occurrences(first, now)?;
    if has_live_run(db, routine)? {
        record_skipped(
            db,
            routine,
            now,
            first,
            due.last,
            due.count,
            Some(SKIPPED_RUN_OPEN),
        )?;
        return Ok((due.next, None));
    }
    let target = target(db, channel, routine)?;
    if matches!(target, Target::Skip) {
        record_skipped(
            db,
            routine,
            now,
            first,
            due.last,
            due.count,
            Some(SKIPPED_USAGE_LIMIT),
        )?;
        return Ok((due.next, None));
    }
    let mut run = new_run(routine, now, due.last, true);
    let revision = run_for_target(db, channel, routine, &mut run, now, target)?;
    Ok((due.next, revision))
}

pub(super) fn set_job_status(
    db: &Connection,
    item: i64,
    status: &str,
    error: Option<&str>,
) -> Result<bool, String> {
    let changed = db.execute(
        "UPDATE channel_routine_runs SET document = json_set(document, '$.status', ?2, '$.error', ?3, '$.updatedAt', ?4)
         WHERE id = (SELECT run_id FROM channel_routine_jobs WHERE queue_id = ?1)",
        params![item, status, error, schedule::iso(now_ms())],
    ).map_err(db_error)?;
    Ok(changed != 0)
}

pub(super) fn job_matches(
    db: &Connection,
    item: i64,
    channel: &str,
    request: &str,
) -> Result<bool, String> {
    db.query_row(
        "SELECT run.channel_id = ?2 AND json_extract(run.document, '$.requestMessageId') IS ?3
         FROM channel_routine_jobs AS job JOIN channel_routine_runs AS run ON run.id = job.run_id WHERE job.queue_id = ?1",
        params![item, channel, request], |row| row.get(0),
    ).optional().map(|matches| matches.unwrap_or(true)).map_err(db_error)
}

pub(super) fn recover_running_jobs(db: &Connection) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE channel_routine_runs SET document = json_set(document, '$.status', 'queued', '$.error', NULL, '$.updatedAt', ?1)
         WHERE id IN (SELECT job.run_id FROM channel_routine_jobs AS job JOIN queue ON queue.id = job.queue_id
                      WHERE queue.state = 'running')",
        [schedule::iso(now_ms())],
    )?;
    Ok(())
}

pub(crate) fn job_channel(store: &Store, item: i64) -> Result<Option<String>, String> {
    store.db().query_row(
        "SELECT run.channel_id FROM channel_routine_jobs AS job JOIN channel_routine_runs AS run ON run.id = job.run_id
         WHERE job.queue_id = ?1",
        [item], |row| row.get(0),
    ).optional().map_err(db_error)
}

fn list_runs(store: &Store, channel_id: &str, id: &str, limit: i64) -> Result<Value, String> {
    documents(
        store,
        channel_id,
        "SELECT document FROM channel_routine_runs WHERE channel_id=?1 AND routine_id=?2
         ORDER BY created_at DESC, id DESC LIMIT ?3",
        params![channel_id, id, limit],
    )
}

fn limit(payload: &Value) -> Result<i64, String> {
    let value = &payload["limit"];
    if value.is_null() {
        return Ok(50);
    }
    value
        .as_f64()
        .filter(|number| number.fract() == 0.0 && (1.0..=MAX_RUNS as f64).contains(number))
        .map(|number| number as i64)
        .ok_or_else(|| "Invalid routine history limit.".into())
}

fn changed(b: &Backend, channel_id: &str, result: Value) -> Value {
    b.ob.event(json!({"type": "channel-routines-changed", "channelId": channel_id}));
    result
}

fn schedule_changed(b: &Backend, channel_id: &str, result: Value) -> Value {
    crate::routines::arm();
    changed(b, channel_id, result)
}

pub(super) fn handle(b: &Backend, name: &str, payload: &Value) -> Option<Result<Value, String>> {
    Some(match name {
        "agent:channel-routines:list" => channel(payload).and_then(|id| list(&b.store, id)),
        "agent:channel-routines:create" => input_channel(payload, "creation").and_then(|id| {
            create(&b.store, id, payload, now_ms()).map(|routine| schedule_changed(b, id, routine))
        }),
        "agent:channel-routines:update" => input_channel(payload, "update").and_then(|id| {
            update(&b.store, id, payload, now_ms()).map(|routine| schedule_changed(b, id, routine))
        }),
        "agent:channel-routines:delete" => reference(payload).and_then(|(channel_id, id)| {
            let revision = delete(&b.store, channel_id, id)?;
            super::changed(b, channel_id, revision);
            Ok(schedule_changed(b, channel_id, Value::Null))
        }),
        "agent:channel-routines:test" => reference(payload).and_then(|(channel_id, id)| {
            let (run, revision) = test_run(&b.store, channel_id, id, now_ms())?;
            if let Some(revision) = revision {
                super::changed(b, channel_id, revision);
                b.ob.rt.notify();
            }
            Ok(changed(b, channel_id, run))
        }),
        "agent:channel-routines:runs" => reference(payload)
            .and_then(|(channel_id, id)| list_runs(&b.store, channel_id, id, limit(payload)?)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{command, page};
    use crate::proc::Cancel;
    use crate::providers::Ev;
    use crate::store::Agent;

    fn fixture() -> Store {
        let store = Store::memory();
        seed_agents(&store);
        store
    }

    fn seed_agents(store: &Store) {
        store.db().execute_batch("PRAGMA foreign_keys=ON").unwrap();
        for id in ["worker", "other"] {
            store
                .insert_agent(&Agent {
                    id: id.into(),
                    name: id.into(),
                    provider: "codex".into(),
                    model: "routine-test-model".into(),
                    ..Agent::default()
                })
                .unwrap();
        }
    }

    fn save_channel(
        store: &Store,
        channel: &str,
        operation: &str,
        members: &[&str],
        lead: Option<&str>,
    ) {
        let members = members
            .iter()
            .map(|id| json!({"agentId":id}))
            .collect::<Vec<_>>();
        command(store, &json!({"type":"save", "channelId":channel, "operationId":operation,
            "draft":{"name":channel, "title":"", "instructions":"", "members":members, "leadAgentId":lead}})).unwrap();
    }

    fn seed_routine(store: &Store, channel: &str) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let stamp = schedule::iso(0);
        let routine = json!({"id":id, "channelId":channel, "name":"Test fixture", "instruction":"Simulated instruction",
            "active":false, "timezone":"UTC", "limitPolicy":"wait", "missedPolicy":"skip", "createdAt":stamp,
            "updatedAt":stamp, "trigger":{"id":"fixture-trigger", "routineId":id, "schedule":{"kind":"interval","everyMinutes":60},
                "nextRunAt":stamp, "createdAt":stamp, "updatedAt":stamp}});
        store.db().execute("INSERT INTO channel_routines(id, channel_id, updated_at, document) VALUES (?1,?2,0,?3)",
            params![id, channel, routine.to_string()]).unwrap();
        id
    }

    fn status(store: &Store, channel: &str, routine: &str) -> Value {
        list_runs(store, channel, routine, 1).unwrap()[0]["status"].clone()
    }

    fn task_action(kind: &str, operation: &str, task: &Value, recipient: Option<&str>) -> Value {
        json!({
            "type":kind, "operationId":operation, "channelId":"alpha",
            "taskId":task, "recipientAgentId":recipient,
        })
    }

    #[test]
    fn stopping_a_running_task_rejects_stale_output_and_reassigns_the_same_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("channel-task-controls.sqlite");
        let store = Store::open(&path).unwrap();
        seed_agents(&store);
        save_channel(
            &store,
            "alpha",
            "create-alpha",
            &["worker", "other"],
            Some("worker"),
        );
        save_channel(&store, "beta", "create-beta", &["worker"], None);
        let routine = seed_routine(&store, "alpha");
        let beta_routine = seed_routine(&store, "beta");
        let (run, _) = test_run(&store, "alpha", &routine, 1_000).unwrap();
        test_run(&store, "beta", &beta_routine, 1_000).unwrap();
        let alpha = json!({"channelId":"alpha"});
        let beta = json!({"channelId":"beta"});
        let task = page(&store, &alpha).unwrap()["tasks"][0]["id"].clone();
        let beta_before = page(&store, &beta).unwrap();
        let mut cross_channel = task_action("stop", "wrong-channel", &task, None);
        cross_channel["channelId"] = json!("beta");
        assert!(command(&store, &cross_channel).is_err());
        assert!(command(&store, &task_action("cancel", "too-early", &task, None)).is_err());

        let old_lane = turns::threads(&store.db(), "alpha").unwrap()[0]["threadId"]
            .as_str()
            .unwrap()
            .to_owned();
        let old_item = turns::claim(&store, &old_lane).unwrap().unwrap();
        let stop = task_action("stop", "stop-alpha", &task, None);
        let stopped = turns::run(
            &store,
            &old_item,
            &Cancel::default(),
            |_| {},
            |input, emit, _| {
                assert!(input.mcp_exe.is_some());
                emit(Ev::Session("superseded-provider-session".into()));
                let (_, _, interrupted) = super::super::apply_command(&store, &stop).unwrap();
                let interrupted = interrupted.unwrap();
                assert_eq!(
                    (interrupted.lane, interrupted.item),
                    (old_lane.clone(), old_item.id)
                );
                assert!(!super::super::history_tool::available(
                    &store,
                    "worker",
                    &old_lane,
                    &format!("turn-{}", old_item.id)
                ));
                Ok("Stale provider reply".into())
            },
        )
        .unwrap();
        assert!(stopped.is_none());
        let paused = page(&store, &alpha).unwrap();
        assert_eq!(paused["tasks"][0]["state"], "paused");
        assert_eq!(paused["tasks"][0]["assignmentCount"], 1);
        assert_eq!(paused["messages"].as_array().unwrap().len(), 1);
        assert_eq!(status(&store, "alpha", &routine), "needs-attention");
        assert!(
            history::delete_message(
                &store,
                &json!({
                    "channelId":"alpha", "messageId":run["requestMessageId"]
                })
            )
            .is_err()
        );
        assert_eq!(page(&store, &beta).unwrap(), beta_before);
        let stored_routine = get(&store.db(), "alpha", &routine).unwrap();
        assert!(has_live_run(&store.db(), &stored_routine).unwrap());
        drop(store);

        let store = Store::open(&path).unwrap();
        store.recover_queue();
        let replayed = command(&store, &stop).unwrap().1;
        assert_eq!(replayed["revision"], paused["channel"]["revision"]);
        assert!(store.queue(&old_lane).is_empty());
        assert!(
            command(
                &store,
                &task_action("reassign", "bad-owner", &task, Some("missing"))
            )
            .is_err()
        );
        assert_eq!(page(&store, &alpha).unwrap(), paused);
        save_channel(&store, "alpha", "remove-worker", &["other"], None);
        assert!(command(&store, &task_action("resume", "removed-owner", &task, None)).is_err());
        let reassign = task_action("reassign", "new-owner", &task, Some("other"));
        command(&store, &reassign).unwrap();
        command(&store, &reassign).unwrap();
        let reassigned = page(&store, &alpha).unwrap();
        assert_eq!(reassigned["tasks"][0]["id"], task);
        assert_eq!(reassigned["tasks"][0]["state"], "queued");
        assert_eq!(reassigned["tasks"][0]["ownerAgentId"], "other");
        assert_eq!(reassigned["tasks"][0]["assignmentCount"], 0);
        let other_lane = turns::ready_lanes(&store, "other").unwrap().remove(0);
        assert_eq!(store.queue(&other_lane).len(), 1);
        let item = turns::claim(&store, &other_lane).unwrap().unwrap();
        turns::run(
            &store,
            &item,
            &Cancel::default(),
            |(channel, _)| assert_eq!(channel, "alpha"),
            |input, _, _| {
                assert_eq!(input.agent.id, "other");
                assert!(input.agent.session_id.is_none());
                assert!(input.mcp_exe.is_some());
                Ok("Reassigned result".into())
            },
        )
        .unwrap()
        .unwrap();
        let completed = page(&store, &alpha).unwrap();
        assert_eq!(completed["tasks"][0]["state"], "completed");
        assert_eq!(completed["tasks"][0]["assignmentCount"], 1);
        assert_eq!(completed["messages"][1]["taskId"], task);
        assert_eq!(completed["messages"][1]["author"]["id"], "other");
        assert_eq!(
            completed["messages"][1]["message"]["text"],
            "Reassigned result"
        );
        assert!(
            command(
                &store,
                &task_action("resume", "after-complete", &task, None)
            )
            .is_err()
        );
        assert_eq!(page(&store, &beta).unwrap(), beta_before);
    }

    #[test]
    fn paused_routine_task_resumes_once_and_can_be_cancelled_or_cleared() {
        let store = fixture();
        save_channel(&store, "alpha", "create-alpha", &["worker"], None);
        let routine = seed_routine(&store, "alpha");
        test_run(&store, "alpha", &routine, 1_000).unwrap();
        let alpha = json!({"channelId":"alpha"});
        let task = page(&store, &alpha).unwrap()["tasks"][0]["id"].clone();
        command(&store, &task_action("stop", "pause", &task, None)).unwrap();
        assert!(turns::ready_lanes(&store, "worker").unwrap().is_empty());
        history::clear_context(&store, "alpha").unwrap().unwrap();
        assert_eq!(page(&store, &alpha).unwrap()["tasks"][0]["state"], "paused");
        let resume = task_action("resume", "resume", &task, None);
        command(&store, &resume).unwrap();
        command(&store, &resume).unwrap();
        let lane = turns::ready_lanes(&store, "worker").unwrap().remove(0);
        assert_eq!(store.queue(&lane).len(), 1);
        assert!(history::delete_history(&store, "alpha").is_err());
        command(&store, &task_action("stop", "pause-again", &task, None)).unwrap();
        command(&store, &task_action("cancel", "cancel", &task, None)).unwrap();
        assert!(store.queue(&lane).is_empty());
        assert_eq!(
            page(&store, &alpha).unwrap()["tasks"][0]["state"],
            "cancelled"
        );
        let stored_routine = get(&store.db(), "alpha", &routine).unwrap();
        assert!(!has_live_run(&store.db(), &stored_routine).unwrap());

        test_run(&store, "alpha", &routine, 2_000).unwrap();
        let current = page(&store, &alpha).unwrap()["tasks"][1]["id"].clone();
        command(
            &store,
            &task_action("stop", "pause-before-delete", &current, None),
        )
        .unwrap();
        history::delete_history(&store, "alpha").unwrap().unwrap();
        assert_eq!(page(&store, &alpha).unwrap()["tasks"], json!([]));
        assert_eq!(
            list_runs(&store, "alpha", &routine, 10).unwrap()[0]["status"],
            "cancelled"
        );
        assert!(
            command(
                &store,
                &task_action("resume", "deleted-task", &current, None)
            )
            .is_err()
        );
        assert!(store.queue(&lane).is_empty());
    }

    #[test]
    fn manual_test_uses_the_members_existing_fifo_and_records_success_without_scheduling() {
        let store = fixture();
        save_channel(
            &store,
            "alpha",
            "create",
            &["worker", "other"],
            Some("worker"),
        );
        let routine = seed_routine(&store, "alpha");
        let original = list(&store, "alpha").unwrap();
        command(&store, &json!({"type":"send", "channelId":"alpha", "operationId":"mention", "text":"Earlier mention",
            "recipientAgentId":"worker", "replyToMessageId":null, "attachmentDraftIds":[]})).unwrap();
        let (run, rev) = test_run(&store, "alpha", &routine, 1_000).unwrap();
        assert_eq!(run["kind"], "manual");
        assert_eq!(run["source"], "test");
        assert_eq!(run["triggerId"], Value::Null);
        assert_eq!(run["status"], "queued");
        assert!(rev.is_some());
        let lane = turns::ready_lanes(&store, "worker").unwrap()[0].clone();
        assert!(turns::ready_lanes(&store, "other").unwrap().is_empty());
        assert_eq!(store.queue(&lane).len(), 2);
        let first = turns::claim(&store, &lane).unwrap().unwrap();
        assert!(job_channel(&store, first.id).unwrap().is_none());
        turns::run(
            &store,
            &first,
            &Cancel::default(),
            |_| {},
            |input, emit, _| {
                assert_eq!(input.prompt, "Earlier mention");
                emit(Ev::Session("test-channel-session".into()));
                Ok("Earlier reply".into())
            },
        )
        .unwrap()
        .unwrap();
        let item = turns::claim(&store, &lane).unwrap().unwrap();
        assert_eq!(status(&store, "alpha", &routine), "running");
        turns::run(
            &store,
            &item,
            &Cancel::default(),
            |_| {},
            |input, _, _| {
                assert_eq!(input.agent.id, "worker");
                assert_eq!(
                    input.agent.session_id.as_deref(),
                    Some("test-channel-session")
                );
                assert_eq!(input.prompt, "Simulated instruction");
                assert!(input.mcp_exe.is_some());
                Ok("Simulated reply".into())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(status(&store, "alpha", &routine), "succeeded");
        assert!(job_channel(&store, item.id).unwrap().is_none());
        assert_eq!(list(&store, "alpha").unwrap(), original);
        let history = page(&store, &json!({"channelId":"alpha"})).unwrap();
        assert_eq!(history["messages"][1]["id"], run["requestMessageId"]);
        assert_eq!(history["messages"][1]["message"]["source"], "routine");
        assert_eq!(
            history["messages"][3]["message"]["replyToMessageId"],
            run["requestMessageId"]
        );
    }

    #[test]
    fn an_isolated_routine_can_compact_its_own_session_without_enabling_agent_memory() {
        let store = fixture();
        command(
            &store,
            &json!({
                "type":"save","channelId":"alpha","operationId":"create-isolated",
                "draft":{"name":"alpha","title":"","instructions":"","isolated":true,
                    "members":[{"agentId":"worker"}],"leadAgentId":null},
            }),
        )
        .unwrap();
        let routine = seed_routine(&store, "alpha");
        test_run(&store, "alpha", &routine, 1_000).unwrap();
        let lane = turns::ready_lanes(&store, "worker").unwrap().remove(0);
        let item = turns::claim(&store, &lane).unwrap().unwrap();
        turns::run(
            &store,
            &item,
            &Cancel::default(),
            |_| {},
            |input, emit, _| {
                assert!(input.prompt.starts_with("This channel is isolated."));
                let tools = super::super::history_tool::handle(
                    &store,
                    "worker",
                    &lane,
                    &input.turn_id,
                    "tools/list",
                    &Value::Null,
                )
                .unwrap();
                assert_eq!(tools["tools"].as_array().unwrap().len(), 1);
                let result = super::super::history_tool::handle(
                    &store,
                    "worker",
                    &lane,
                    &input.turn_id,
                    "tools/call",
                    &json!({"name":"remember"}),
                )
                .unwrap();
                assert_eq!(result["isError"], true);
                emit(Ev::Session("isolated-routine-session".into()));
                emit(Ev::Context {
                    used: 200_000.0,
                    window: 400_000.0,
                    estimated: false,
                });
                Ok("Fixture result".into())
            },
        )
        .unwrap()
        .unwrap();
        let auto = turns::reserve_compaction(&store, &lane).unwrap();
        auto.run(&store, |_, agent, provider_lane, _| {
            assert_eq!(
                agent.session_id.as_deref(),
                Some("isolated-routine-session")
            );
            assert_eq!(provider_lane.as_deref(), Some(lane.as_str()));
            Ok(())
        })
        .unwrap();
        assert_eq!(status(&store, "alpha", &routine), "succeeded");
        let page = page(&store, &json!({"channelId":"alpha"})).unwrap();
        assert_eq!(page["tasks"][0]["state"], "completed");
        assert_eq!(page["messages"][1]["taskId"], page["tasks"][0]["id"]);
    }

    #[test]
    fn records_refusals_and_cancels_without_dispatch_on_membership_change() {
        let store = fixture();
        save_channel(&store, "alpha", "create", &["worker", "other"], None);
        save_channel(&store, "beta", "create-beta", &["worker"], None);
        let routine = seed_routine(&store, "alpha");
        assert_eq!(test_run(&store, "beta", &routine, 5).unwrap_err(), GONE);
        let (blocked, rev) = test_run(&store, "alpha", &routine, 10).unwrap();
        assert_eq!(blocked["status"], "failed");
        assert!(rev.is_none());
        assert!(turns::ready_lanes(&store, "worker").unwrap().is_empty());
        save_channel(&store, "alpha", "sole-member", &["worker"], None);
        test_run(&store, "alpha", &routine, 20).unwrap();
        let lane = turns::ready_lanes(&store, "worker").unwrap()[0].clone();
        let item = turns::claim(&store, &lane).unwrap().unwrap();
        assert_eq!(status(&store, "alpha", &routine), "running");
        store.recover_queue();
        assert_eq!(status(&store, "alpha", &routine), "queued");
        let recovered = turns::claim(&store, &lane).unwrap().unwrap();
        assert_eq!(recovered.id, item.id);
        save_channel(&store, "alpha", "remove", &[], None);
        assert!(
            turns::run(
                &store,
                &recovered,
                &Cancel::default(),
                |_| {},
                |_, _, _| { panic!("removed member's job reached the provider") }
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(status(&store, "alpha", &routine), "cancelled");
        assert_eq!(
            page(&store, &json!({"channelId":"alpha"})).unwrap()["tasks"][0]["state"],
            "cancelled"
        );
        assert_eq!(
            list_runs(&store, "alpha", &routine, 10)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    fn scheduled(store: &Store, channel: &str, schedule: Value, missed: &str) -> String {
        let routine = create(
            store,
            channel,
            &json!({
                "name":"Fixture", "instruction":"Simulated instruction", "active":true,
                "timezone":"UTC", "schedule":schedule, "missedPolicy":missed,
            }),
            0,
        )
        .unwrap();
        routine["id"].as_str().unwrap().to_owned()
    }

    const MINUTE: i64 = 60_000;

    #[test]
    fn scheduled_once_is_atomic_and_recovers_the_same_run_and_queue_entry() {
        let store = fixture();
        save_channel(
            &store,
            "alpha",
            "create",
            &["worker", "other"],
            Some("worker"),
        );
        let routine = scheduled(
            &store,
            "alpha",
            json!({"kind":"once", "date":"1970-01-01", "time":"00:03"}),
            "run-once",
        );
        let due = 3 * MINUTE;
        assert_eq!(next_due_at(&store), Some(due));
        assert!(due_channels(&store, due - 1).unwrap().is_empty());
        assert_eq!(
            due_channels(&store, due).unwrap(),
            [("alpha".to_owned(), routine.clone())]
        );
        let update = fire_due(&store, "alpha", &routine, 0, due)
            .unwrap()
            .unwrap();
        assert!(update.revision.is_some());
        assert!(
            fire_due(&store, "alpha", &routine, 0, due)
                .unwrap()
                .is_none()
        );
        assert!(!get(&store.db(), "alpha", &routine).unwrap().active);
        assert_eq!(next_due_at(&store), None);

        let lane = turns::ready_lanes(&store, "worker").unwrap().remove(0);
        assert!(turns::ready_lanes(&store, "other").unwrap().is_empty());
        let item = turns::claim(&store, &lane).unwrap().unwrap();
        store.recover_queue();
        assert_eq!(status(&store, "alpha", &routine), "queued");
        let recovered = turns::claim(&store, &lane).unwrap().unwrap();
        assert_eq!(item.id, recovered.id);
        turns::run(
            &store,
            &recovered,
            &Cancel::default(),
            |_| {},
            |input, _, _| {
                assert_eq!(input.agent.id, "worker");
                assert_eq!(input.prompt, "Simulated instruction");
                assert!(input.mcp_exe.is_some());
                Ok("Simulated scheduled reply".into())
            },
        )
        .unwrap()
        .unwrap();
        let runs = list_runs(&store, "alpha", &routine, 10).unwrap();
        assert_eq!(runs.as_array().unwrap().len(), 1);
        assert_eq!(runs[0]["kind"], "scheduled");
        assert!(runs[0].get("source").is_none());
        assert_eq!(runs[0]["scheduledFor"], schedule::iso(due));
        assert_eq!(runs[0]["status"], "succeeded");
        let history = page(&store, &json!({"channelId":"alpha"})).unwrap();
        assert_eq!(history["tasks"][0]["state"], "completed");
        assert_eq!(
            history["tasks"][0]["requestMessageId"],
            runs[0]["requestMessageId"]
        );
        assert_eq!(history["messages"][0]["id"], runs[0]["requestMessageId"]);
        assert_eq!(
            history["messages"][1]["message"]["replyToMessageId"],
            runs[0]["requestMessageId"]
        );
    }

    #[test]
    fn recurring_recovery_records_missed_runs_and_coalesces_overlapping_occurrences() {
        let store = fixture();
        save_channel(&store, "alpha", "create", &["worker"], None);
        save_channel(&store, "beta", "create-beta", &["other"], None);
        let interval =
            json!({"kind":"interval", "amount":3, "unit":"minutes", "anchorAt":schedule::iso(0)});
        let catch_up = scheduled(&store, "alpha", interval.clone(), "run-once");
        let skip = scheduled(&store, "beta", interval, "skip");
        let startup = 10 * MINUTE;
        fire_due(&store, "alpha", &catch_up, startup, startup)
            .unwrap()
            .unwrap();
        fire_due(&store, "beta", &skip, startup, startup)
            .unwrap()
            .unwrap();
        let runs = list_runs(&store, "alpha", &catch_up, 10).unwrap();
        let rows = runs.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let queued = rows
            .iter()
            .find(|entry| entry["status"] == "queued")
            .unwrap();
        assert_eq!(queued["scheduledFor"], schedule::iso(9 * MINUTE));
        let missed = rows
            .iter()
            .find(|entry| entry["status"] == "cancelled")
            .unwrap();
        assert_eq!(
            missed["missed"],
            json!({"count":2, "until":schedule::iso(6 * MINUTE)})
        );
        let skipped = list_runs(&store, "beta", &skip, 10).unwrap();
        assert_eq!(skipped[0]["missed"]["count"], 3);
        assert_eq!(skipped[0]["requestMessageId"], Value::Null);
        assert!(turns::ready_lanes(&store, "other").unwrap().is_empty());
        for now in [12 * MINUTE, 15 * MINUTE] {
            let update = fire_due(&store, "alpha", &catch_up, startup, now)
                .unwrap()
                .unwrap();
            assert!(update.revision.is_none());
        }
        let runs = list_runs(&store, "alpha", &catch_up, 10).unwrap();
        assert_eq!(runs.as_array().unwrap().len(), 3);
        assert_eq!(
            runs[0]["missed"],
            json!({"count":2, "until":schedule::iso(15 * MINUTE)})
        );
        assert_eq!(runs[0]["error"], SKIPPED_RUN_OPEN);
        let lane = turns::ready_lanes(&store, "worker").unwrap().remove(0);
        assert_eq!(store.queue(&lane).len(), 1);
    }

    #[test]
    fn due_routines_recheck_archival_and_membership_before_creating_a_request() {
        let store = fixture();
        save_channel(&store, "alpha", "create", &["worker"], None);
        let interval =
            json!({"kind":"interval", "amount":3, "unit":"minutes", "anchorAt":schedule::iso(0)});
        let routine = scheduled(&store, "alpha", interval, "skip");
        let due = 3 * MINUTE;
        assert_eq!(due_channels(&store, due).unwrap().len(), 1);
        command(
            &store,
            &json!({"type":"archive", "channelId":"alpha", "operationId":"archive"}),
        )
        .unwrap();
        assert!(
            fire_due(&store, "alpha", &routine, 0, due)
                .unwrap()
                .is_none()
        );
        assert_eq!(next_due_at(&store), None);
        command(
            &store,
            &json!({"type":"restore", "channelId":"alpha", "operationId":"restore"}),
        )
        .unwrap();
        save_channel(&store, "alpha", "remove", &[], None);
        assert!(
            fire_due(&store, "alpha", &routine, 0, due)
                .unwrap()
                .unwrap()
                .revision
                .is_none()
        );
        assert_eq!(status(&store, "alpha", &routine), "failed");
        assert!(turns::ready_lanes(&store, "worker").unwrap().is_empty());
        assert_eq!(
            page(&store, &json!({"channelId":"alpha"})).unwrap()["messages"],
            json!([])
        );
    }

    #[test]
    fn failed_dispatch_leaves_the_occurrence_due_for_retry() {
        let store = fixture();
        save_channel(&store, "alpha", "create", &["worker"], None);
        let routine = scheduled(
            &store,
            "alpha",
            json!({"kind":"once", "date":"1970-01-01", "time":"00:03"}),
            "skip",
        );
        let due = 3 * MINUTE;
        store
            .db()
            .execute_batch(
                "CREATE TEMP TRIGGER fixture_block_link BEFORE INSERT ON channel_routine_jobs
             BEGIN SELECT RAISE(ABORT, 'simulated link failure'); END;",
            )
            .unwrap();
        assert!(fire_due(&store, "alpha", &routine, 0, due).is_err());
        assert_eq!(next_due_at(&store), Some(due));
        assert!(turns::ready_lanes(&store, "worker").unwrap().is_empty());
        assert_eq!(list_runs(&store, "alpha", &routine, 10).unwrap(), json!([]));
        assert_eq!(
            page(&store, &json!({"channelId":"alpha"})).unwrap()["messages"],
            json!([])
        );
        store
            .db()
            .execute_batch("DROP TRIGGER fixture_block_link")
            .unwrap();
        // On restart, the configured skip policy settles the same occurrence without a request.
        fire_due(&store, "alpha", &routine, due, due)
            .unwrap()
            .unwrap();
        let runs = list_runs(&store, "alpha", &routine, 10).unwrap();
        assert_eq!(runs[0]["missed"], json!({"count":1, "until":null}));
        assert_eq!(runs[0]["status"], "cancelled");
        assert_eq!(next_due_at(&store), None);
    }

    #[test]
    fn routine_task_and_result_keep_their_channel_identity_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("routine-task.sqlite");
        let store = Store::open(&path).unwrap();
        seed_agents(&store);
        save_channel(&store, "alpha", "create-alpha", &["worker"], None);
        save_channel(&store, "beta", "create-beta", &["worker"], None);
        let routine = seed_routine(&store, "alpha");
        let (run, _) = test_run(&store, "alpha", &routine, 1_000).unwrap();
        let alpha = json!({"channelId":"alpha"});
        let beta = json!({"channelId":"beta"});
        let initial = page(&store, &alpha).unwrap();
        let task_id = initial["tasks"][0]["id"].clone();
        assert_eq!(initial["tasks"][0]["state"], "queued");
        assert_eq!(initial["messages"][0]["taskId"], task_id);
        assert_eq!(
            initial["tasks"][0]["requestMessageId"],
            run["requestMessageId"]
        );
        assert_eq!(
            super::super::routine_tasks::counts(&store.db(), "alpha").unwrap(),
            (0, 1)
        );
        let lane = turns::ready_lanes(&store, "worker").unwrap().remove(0);
        let item = turns::claim(&store, &lane).unwrap().unwrap();
        assert_eq!(
            page(&store, &alpha).unwrap()["tasks"][0]["state"],
            "running"
        );
        drop(store);

        let store = Store::open(&path).unwrap();
        store.recover_queue();
        let recovered = page(&store, &alpha).unwrap();
        assert_eq!(recovered["tasks"][0]["id"], task_id);
        assert_eq!(recovered["tasks"][0]["state"], "queued");
        let retry = turns::claim(&store, &lane).unwrap().unwrap();
        assert_eq!(retry.id, item.id);
        let result = turns::run(
            &store,
            &retry,
            &Cancel::default(),
            |(channel, _)| assert_eq!(channel, "alpha"),
            |input, emit, _| {
                assert_eq!(input.agent.id, "worker");
                assert_eq!(input.prompt, "Simulated instruction");
                assert_eq!(input.lane.as_deref(), Some(lane.as_str()));
                assert!(input.mcp_exe.is_some());
                emit(Ev::Text("Simulated".into()));
                Ok("Simulated task result".into())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.0, "alpha");
        drop(store);

        let store = Store::open(&path).unwrap();
        let finished = page(&store, &alpha).unwrap();
        assert_eq!(finished["tasks"][0]["id"], task_id);
        assert_eq!(finished["tasks"][0]["state"], "completed");
        assert_eq!(finished["tasks"][0]["assignmentCount"], 2);
        assert_eq!(finished["messages"][1]["taskId"], task_id);
        assert_eq!(
            finished["messages"][1]["message"]["text"],
            "Simulated task result"
        );
        assert_eq!(status(&store, "alpha", &routine), "succeeded");
        assert_eq!(page(&store, &beta).unwrap()["tasks"], json!([]));
        assert_eq!(
            super::super::routine_tasks::counts(&store.db(), "alpha").unwrap(),
            (0, 0)
        );
        assert!(
            !turns::ready_lanes(&store, "worker")
                .unwrap()
                .contains(&lane)
        );
    }

    #[test]
    fn request_discriminant_can_only_bind_the_original_local_delivery_once() {
        let store = fixture();
        save_channel(
            &store,
            "alpha",
            "create-alpha",
            &["worker", "other"],
            Some("worker"),
        );
        save_channel(&store, "beta", "create-beta", &["worker"], None);
        let routine = seed_routine(&store, "alpha");
        let (run, _) = test_run(&store, "alpha", &routine, 1_000).unwrap();
        // Simulate a queued delivery created before the task projection was installed.
        store
            .db()
            .execute(
                "DELETE FROM channel_routine_tasks WHERE run_id = ?1",
                [run["id"].as_str().unwrap()],
            )
            .unwrap();
        let request = json!({
            "type":"request", "channelId":"alpha",
            "operationId":format!("channel-routine-run:{}", run["id"].as_str().unwrap()),
            "text":run["instruction"], "recipientAgentId":null, "requestMessageId":run["requestMessageId"],
            "origin":{"kind":"routine", "runId":run["id"], "routineId":routine, "routineName":run["routineName"]},
        });
        for (key, value) in [
            ("channelId", "beta"),
            ("text", "Modified"),
            ("recipientAgentId", "other"),
            ("requestMessageId", "other-request"),
        ] {
            let mut tampered = request.clone();
            tampered[key] = json!(value);
            assert!(command(&store, &tampered).is_err());
        }
        let mut forged = request.clone();
        forged["origin"]["runId"] = json!("other-run");
        assert!(command(&store, &forged).is_err());
        let lane = turns::ready_lanes(&store, "worker").unwrap().remove(0);
        let job = store.queue(&lane);
        let (_, linked) = command(&store, &request).unwrap();
        let (_, replayed) = command(&store, &request).unwrap();
        assert_eq!(replayed, linked);
        assert_eq!(store.queue(&lane), job);
        let page = page(&store, &json!({"channelId":"alpha"})).unwrap();
        assert_eq!(page["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(page["tasks"][0]["ownerAgentId"], "worker");
        assert_eq!(page["messages"][0]["taskId"], page["tasks"][0]["id"]);
    }

    #[test]
    fn routine_task_history_pages_match_desktop_ids_and_stay_in_the_members_channel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("routine-history.sqlite");
        let store = Store::open(&path).unwrap();
        seed_agents(&store);
        save_channel(
            &store,
            "alpha",
            "save-alpha",
            &["worker", "other"],
            Some("worker"),
        );
        save_channel(&store, "beta", "save-beta", &["worker"], None);
        let routine = seed_routine(&store, "alpha");
        let beta_routine = seed_routine(&store, "beta");
        let (older_run, _) = test_run(&store, "alpha", &routine, 1_000).unwrap();
        let alpha_lane = turns::threads(&store.db(), "alpha").unwrap()[0]["threadId"]
            .as_str()
            .unwrap()
            .to_string();
        let older_item = turns::claim(&store, &alpha_lane).unwrap().unwrap();
        turns::run(
            &store,
            &older_item,
            &Cancel::default(),
            |_| {},
            |_, _, _| Ok("Earlier fixture result".into()),
        )
        .unwrap();
        for index in 0..100 {
            command(&store, &json!({"type":"send", "channelId":"alpha", "operationId":format!("filler-{index}"),
                "text":format!("Fixture message {index}"), "recipientAgentId":null, "replyToMessageId":null,
                "attachmentDraftIds":[]})).unwrap();
        }
        let (beta_run, _) = test_run(&store, "beta", &beta_routine, 2_000).unwrap();
        let beta_lane = turns::threads(&store.db(), "beta").unwrap()[0]["threadId"]
            .as_str()
            .unwrap()
            .to_string();
        let beta_item = turns::claim(&store, &beta_lane).unwrap().unwrap();
        let beta_turn = format!("turn-{}", beta_item.id);
        let (recent_run, _) = test_run(&store, "alpha", &routine, 3_000).unwrap();
        drop(store);

        let store = Store::open(&path).unwrap();
        let alpha_item = turns::claim(&store, &alpha_lane).unwrap().unwrap();
        turns::run(
            &store,
            &alpha_item,
            &Cancel::default(),
            |_| {},
            |input, _, _| {
                let mcp = |agent, lane, turn, method, params: Value| {
                    crate::mcp::handle_turn(&store, agent, Some(lane), turn, method, &params)
                        .unwrap()
                };
                let alpha_call = |args| {
                    mcp(
                        "worker",
                        &alpha_lane,
                        &input.turn_id,
                        "tools/call",
                        json!({"name":"channel_history", "arguments":args}),
                    )
                };
                let list = mcp(
                    "worker",
                    &alpha_lane,
                    &input.turn_id,
                    "tools/list",
                    json!({}),
                );
                assert_eq!(list["tools"].as_array().unwrap().len(), 1);
                assert_eq!(list["tools"][0]["name"], "channel_history");
                assert_eq!(crate::mcp_servers::for_codex(input).len(), 1);
                let newest = page(&store, &json!({"channelId":"alpha"})).unwrap();
                assert_eq!(newest["messages"].as_array().unwrap().len(), 100);
                assert_eq!(
                    newest["tasks"][0]["requestMessageId"],
                    recent_run["requestMessageId"]
                );
                let desktop_older = page(
                    &store,
                    &json!({"channelId":"alpha", "beforeSequence":newest["olderCursor"]}),
                )
                .unwrap();
                let previous = desktop_older["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|task| task["requestMessageId"] == older_run["requestMessageId"])
                    .unwrap();
                let current = mcp(
                    "worker",
                    &alpha_lane,
                    &input.turn_id,
                    "tools/call",
                    json!({"name":"channel_history"}),
                );
                assert_eq!(current["isError"], false);
                let current: Value =
                    serde_json::from_str(current["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(current["tasks"][0]["id"], newest["tasks"][0]["id"]);
                let older = alpha_call(json!({"beforeSequence":current["olderCursor"]}));
                assert_eq!(older["isError"], false);
                let older: Value =
                    serde_json::from_str(older["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(older["olderCursor"], Value::Null);
                assert_eq!(older["throughSequence"], newest["throughSequence"]);
                assert_eq!(older["messages"][0]["taskId"], previous["id"]);
                assert_eq!(older["messages"][1]["taskId"], previous["id"]);
                assert_eq!(older["tasks"][0]["id"], previous["id"]);
                assert_eq!(
                    older["messages"].as_array().unwrap().last().unwrap()["sequence"]
                        .as_i64()
                        .unwrap()
                        + 1,
                    current["olderCursor"].as_i64().unwrap()
                );
                assert_eq!(
                    alpha_call(json!({"messageId": beta_run["requestMessageId"]}))["isError"],
                    true
                );
                assert_eq!(alpha_call(json!({"channelId":"beta"}))["isError"], true);
                assert_eq!(
                    mcp(
                        "worker",
                        &beta_lane,
                        &input.turn_id,
                        "tools/list",
                        json!({})
                    )["tools"],
                    json!([])
                );
                assert_eq!(
                    mcp(
                        "worker",
                        &beta_lane,
                        &beta_turn,
                        "tools/list",
                        json!({})
                    )["tools"][0]["name"],
                    "channel_history"
                );
                assert_eq!(
                    mcp(
                        "other",
                        &alpha_lane,
                        &input.turn_id,
                        "tools/list",
                        json!({})
                    )["tools"],
                    json!([])
                );
                assert_eq!(
                    mcp(
                        "worker",
                        &alpha_lane,
                        &input.turn_id,
                        "tools/call",
                        json!({"name":"send_message"})
                    )["isError"],
                    true
                );
                Ok("Recent fixture result".into())
            },
        )
        .unwrap();
        let scope = crate::mcp::handle_turn(
            &store,
            "worker",
            Some(&alpha_lane),
            &format!("turn-{}", alpha_item.id),
            "tools/list",
            &json!({}),
        )
        .unwrap();
        assert_eq!(scope["tools"], json!([]));
    }

    #[test]
    fn routine_task_history_honors_context_reset_and_rechecks_removed_members() {
        let store = fixture();
        save_channel(
            &store,
            "alpha",
            "save-alpha",
            &["worker", "other"],
            Some("worker"),
        );
        let alpha = json!({"channelId":"alpha"});
        let send = |id: &str, text: &str| {
            command(
                &store,
                &json!({"type":"send", "channelId":"alpha",
            "operationId":id, "text":text, "recipientAgentId":null, "replyToMessageId":null,
            "attachmentDraftIds":[]}),
            )
            .unwrap()
        };
        send("before-reset", "Old context");
        let hidden = page(&store, &alpha).unwrap()["messages"][0]["id"].clone();
        history::clear_context(&store, "alpha").unwrap();
        let long = format!("{}🌿{}", "a".repeat(15_999), "b".repeat(12_000));
        send("after-reset", &long);
        let message = page(&store, &alpha).unwrap()["messages"][2]["id"].clone();
        let routine = seed_routine(&store, "alpha");
        test_run(&store, "alpha", &routine, 1_000).unwrap();
        let lane = turns::ready_lanes(&store, "worker").unwrap().remove(0);
        let item = turns::claim(&store, &lane).unwrap().unwrap();
        turns::run(
            &store,
            &item,
            &Cancel::default(),
            |_| {},
            |input, _, _| {
                let call = |args| {
                    crate::mcp::handle_turn(
                        &store,
                        "worker",
                        Some(&lane),
                        &input.turn_id,
                        "tools/call",
                        &json!({"name":"channel_history", "arguments":args}),
                    )
                    .unwrap()
                };
                assert_eq!(call(json!({"messageId":hidden}))["isError"], true);
                let reply = call(json!({}));
                let history: Value =
                    serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(history["messages"][0]["id"], message);
                assert_eq!(history["olderCursor"], Value::Null);
                assert_eq!(history["cutMessages"][0]["totalCharacters"], 28_001);
                let reply = call(json!({"messageId":message}));
                let part: Value =
                    serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(part["nextOffset"], 15_999);
                let reply = call(json!({"messageId":message, "offset":part["nextOffset"]}));
                let tail: Value =
                    serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(tail["nextOffset"], Value::Null);
                assert_eq!(
                    format!(
                        "{}{}",
                        part["text"].as_str().unwrap(),
                        tail["text"].as_str().unwrap()
                    ),
                    long
                );
                save_channel(&store, "alpha", "remove-worker", &["other"], None);
                assert_eq!(call(json!({}))["isError"], true);
                Ok("Discarded result".into())
            },
        )
        .unwrap();
        assert_eq!(page(&store, &alpha).unwrap()["messages"][0]["id"], hidden);
    }
}
