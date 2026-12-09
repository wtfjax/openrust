//! Persistent routine settings and run history for local shared channels.
// coverage-partial: agent:channel-routines:create — salva o agendamento, sem disparo automático no canal.
// coverage-partial: agent:channel-routines:update — altera o agendamento, sem disparo automático no canal.
// coverage-partial: agent:channel-routines:test — executa testes locais pelo responsável ou único membro; faltam roteamento por tarefas e remoto.

use super::{
    ARCHIVED, db_error, history, require, require_exists, required, revision, turns, write,
};
use crate::ipc::Backend;
use crate::schedule::{self, Schedule};
use crate::store::{Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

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

enum TestTarget {
    Queue(String),
    Skip,
    Refuse(&'static str),
}

fn test_target(
    db: &Connection,
    channel: &Map<String, Value>,
    routine: &Routine,
) -> Result<TestTarget, String> {
    if channel.get("archived").and_then(Value::as_bool) == Some(true) {
        return Ok(TestTarget::Refuse(ARCHIVED));
    }
    if turns::is_isolated(channel) {
        return Ok(TestTarget::Refuse(
            "Routine tests in isolated channels are not yet available in OpenRust.",
        ));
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
        return Ok(TestTarget::Refuse(if members.is_empty() {
            "A channel member is unavailable."
        } else {
            "Choose a lead agent for this channel, then test the routine again."
        }));
    };
    if routine.limit_policy == "skip" && !crate::usage_limits::may_drain(agent) {
        return Ok(TestTarget::Skip);
    }
    Ok(TestTarget::Queue(agent.id.clone()))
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
    let run_id = uuid::Uuid::new_v4().to_string();
    let request = uuid::Uuid::new_v4().to_string();
    let started = schedule::iso(now);
    let (status, error, queue) = match test_target(&tx, &channel, &routine)? {
        TestTarget::Skip => ("cancelled", None, None),
        TestTarget::Refuse(error) => ("failed", Some(error), None),
        TestTarget::Queue(agent) => {
            history::append(
                &tx,
                channel_id,
                &request,
                json!({"kind":"member", "id":format!("routine:{id}"), "name":routine.name}),
                json!({"id":request, "author":"user", "source":"routine", "text":routine.instruction,
                    "createdAt":started, "status":"completed"}),
            )?;
            let operation = format!("channel-routine-run:{run_id}");
            let item = turns::enqueue(&tx, &channel, channel_id, &agent, &request, &operation)?;
            tx.execute(
                "INSERT INTO channel_commands (operation_id, channel_id) VALUES (?1, ?2)",
                params![operation, channel_id],
            )
            .map_err(db_error)?;
            write(&tx, channel_id, &mut channel)?;
            ("queued", None, Some(item))
        }
    };
    let run = json!({
        "id": run_id, "routineId": id, "channelId": channel_id, "triggerId": null,
        "kind": "manual", "source": "test", "scheduledFor": started,
        "routineName": routine.name, "instruction": routine.instruction,
        "requestMessageId": (status != "cancelled").then_some(&request), "status": status, "error": error,
        "createdAt": started, "updatedAt": started,
    });
    tx.execute(
        "INSERT INTO channel_routine_runs(id, channel_id, routine_id, created_at, document) VALUES (?1,?2,?3,?4,?5)",
        params![run_id, channel_id, id, now, run.to_string()],
    ).map_err(db_error)?;
    if let Some(item) = queue {
        tx.execute(
            "INSERT INTO channel_routine_jobs (queue_id, run_id) VALUES (?1, ?2)",
            params![item, run_id],
        )
        .map_err(db_error)?;
    }
    tx.commit().map_err(db_error)?;
    Ok((run, queue.map(|_| revision(&channel))))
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
            let revision = delete(&b.store, channel_id, id)?;
            super::changed(b, channel_id, revision);
            Ok(changed(b, channel_id, Value::Null))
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
        store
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
                assert!(input.mcp_exe.is_none());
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
            list_runs(&store, "alpha", &routine, 10)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}
