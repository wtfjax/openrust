//! Persistent routine settings and run history for local shared channels.
// coverage-partial: agent:channel-routines:create — salva o agendamento, sem disparo automático no canal.
// coverage-partial: agent:channel-routines:update — altera o agendamento, sem disparo automático no canal.
// coverage-partial: agent:channel-routines:test — registra o resultado da tentativa; o executor do canal continua pendente.

use super::{command, db_error, require_exists, required};
use crate::ipc::Backend;
use crate::schedule::{self, Schedule};
use crate::store::{Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const GONE: &str = "This routine no longer exists.";
const MAX_ROUTINES: i64 = 64;
const MAX_RUNS: i64 = 100;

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

fn delete(store: &Store, channel_id: &str, id: &str) -> Result<Value, String> {
    let db = store.db();
    require_exists(&db, channel_id)?;
    if db
        .execute(
            "DELETE FROM channel_routines WHERE channel_id=?1 AND id=?2",
            [channel_id, id],
        )
        .map_err(db_error)?
        == 0
    {
        return Err(GONE.into());
    }
    Ok(Value::Null)
}

fn test_run(store: &Store, channel_id: &str, id: &str, now: i64) -> Result<Value, String> {
    let routine = {
        let db = store.db();
        require_exists(&db, channel_id)?;
        get(&db, channel_id, id)?
    };
    let run_id = uuid::Uuid::new_v4().to_string();
    let request = uuid::Uuid::new_v4().to_string();
    let started = schedule::iso(now);
    let issued = command(
        store,
        &json!({
            "type": "request",
            "operationId": format!("channel-routine-run:{run_id}"),
            "channelId": channel_id,
            "text": routine.instruction,
            "recipientAgentId": null,
            "requestMessageId": request,
            "origin": {"kind": "routine", "routineId": id, "routineName": routine.name, "runId": run_id},
        }),
    );
    // Surface the executor's failure as the test result and keep the attempt in history.
    let (status, error) = match issued {
        Ok(_) => ("queued", None),
        Err(error) => ("failed", Some(error)),
    };
    let run = json!({
        "id": run_id, "routineId": id, "channelId": channel_id, "triggerId": null,
        "kind": "manual", "source": "test", "scheduledFor": started,
        "routineName": routine.name, "instruction": routine.instruction,
        "requestMessageId": request, "status": status, "error": error,
        "createdAt": started, "updatedAt": schedule::iso(now_ms()),
    });
    let db = store.db();
    db.execute(
        "INSERT INTO channel_routine_runs(id, channel_id, routine_id, created_at, document) VALUES (?1,?2,?3,?4,?5)",
        params![run_id, channel_id, id, now, run.to_string()],
    ).map_err(db_error)?;
    Ok(run)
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

pub(super) fn handle(b: &Backend, name: &str, payload: &Value) -> Option<Result<Value, String>> {
    Some(match name {
        "agent:channel-routines:list" => channel(payload).and_then(|id| list(&b.store, id)),
        "agent:channel-routines:create" => input_channel(payload, "creation").and_then(|id| {
            create(&b.store, id, payload, now_ms()).map(|routine| changed(b, id, routine))
        }),
        "agent:channel-routines:update" => input_channel(payload, "update").and_then(|id| {
            update(&b.store, id, payload, now_ms()).map(|routine| changed(b, id, routine))
        }),
        "agent:channel-routines:delete" => reference(payload).and_then(|(channel_id, id)| {
            delete(&b.store, channel_id, id).map(|result| changed(b, channel_id, result))
        }),
        "agent:channel-routines:test" => reference(payload).and_then(|(channel_id, id)| {
            test_run(&b.store, channel_id, id, now_ms()).map(|run| changed(b, channel_id, run))
        }),
        "agent:channel-routines:runs" => reference(payload)
            .and_then(|(channel_id, id)| list_runs(&b.store, channel_id, id, limit(payload)?)),
        _ => return None,
    })
}
