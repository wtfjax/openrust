//! The root channel task for an authorized routine request. The linked run owns its state.

use super::{ARCHIVED, db_error, turns};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const UNAVAILABLE: &str = "This channel routine request is unavailable.";
const TASKS: &str = "
    FROM channel_routine_tasks AS task JOIN channel_routine_runs AS run
        ON run.id = task.run_id AND run.channel_id = task.channel_id
    WHERE task.channel_id = ?1";
const STATUS: &str = "json_extract(run.document, '$.status')";

pub(super) fn link(
    db: &Connection,
    channel: &str,
    run: &str,
    request: &str,
    agent: &str,
    assigned: bool,
) -> Result<(), String> {
    db.execute(
        "INSERT INTO channel_routine_tasks (id, run_id, channel_id, request_id, agent_id, assignment_count)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![uuid::Uuid::new_v4().to_string(), run, channel, request, agent, assigned],
    ).map_err(db_error)?;
    Ok(())
}

// `request` with a routine origin can restore a missing task for an already authorized
// delivery. It cannot forge a run, substitute the prompt, or schedule another delivery.
pub(super) fn bind_request(
    db: &Connection,
    settings: &Map<String, Value>,
    channel: &str,
    operation: &str,
    payload: &Value,
) -> Result<bool, String> {
    let origin = &payload["origin"];
    let run = origin["runId"].as_str().ok_or(UNAVAILABLE)?;
    let routine = origin["routineId"].as_str().ok_or(UNAVAILABLE)?;
    let request = payload["requestMessageId"].as_str().ok_or(UNAVAILABLE)?;
    if operation != format!("channel-routine-run:{run}") || turns::is_isolated(settings) {
        return Err(UNAVAILABLE.into());
    }
    if settings.get("archived").and_then(Value::as_bool) == Some(true) {
        return Err(ARCHIVED.into());
    }

    let row = db.query_row(
        "SELECT COALESCE(task.agent_id, thread.agent_id), task.id IS NOT NULL, queue.state = 'running'
         FROM channel_routine_runs AS run
         JOIN channel_commands AS receipt ON receipt.channel_id = run.channel_id AND receipt.operation_id = ?5
         JOIN channel_messages AS request ON request.channel_id = run.channel_id AND request.id = ?4
         LEFT JOIN channel_routine_tasks AS task ON task.run_id = run.id AND task.channel_id = run.channel_id
              AND task.request_id = request.id
         LEFT JOIN channel_routine_jobs AS job ON job.run_id = run.id
         LEFT JOIN queue ON queue.id = job.queue_id AND queue.state IN ('pending', 'running')
         LEFT JOIN channel_turns AS turn ON turn.queue_id = queue.id AND turn.request_id = request.id
              AND turn.operation_id = receipt.operation_id
         LEFT JOIN channel_threads AS thread ON thread.id = turn.thread_id AND thread.channel_id = run.channel_id
         WHERE run.channel_id = ?1 AND run.routine_id = ?2 AND run.id = ?3
           AND json_extract(run.document, '$.requestMessageId') IS request.id
           AND json_extract(run.document, '$.routineName') IS ?6
           AND json_extract(run.document, '$.instruction') IS ?7",
        params![channel, routine, run, request, operation, origin["routineName"].as_str(), payload["text"].as_str()],
        |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, bool>(1)?, row.get::<_, Option<bool>>(2)?)),
    ).optional().map_err(db_error)?;
    let Some((Some(agent), linked, assigned)) = row else {
        return Err(UNAVAILABLE.into());
    };
    if !turns::contains_member(settings, &agent)
        || payload["recipientAgentId"]
            .as_str()
            .is_some_and(|recipient| recipient != agent)
        || crate::store::Store::agent_in(db, &agent)
            .map_err(db_error)?
            .is_none()
    {
        return Err(UNAVAILABLE.into());
    }
    if linked {
        return Ok(false);
    }
    link(
        db,
        channel,
        run,
        request,
        &agent,
        assigned.unwrap_or_default(),
    )?;
    Ok(true)
}

pub(super) fn counts(db: &Connection, channel: &str) -> Result<(i64, i64), String> {
    db.query_row(
        &format!(
            "SELECT COUNT(*) FILTER (WHERE {STATUS} = 'running'),
                    COUNT(*) FILTER (WHERE {STATUS} NOT IN ('succeeded', 'cancelled')) {TASKS}"
        ),
        [channel],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .map_err(db_error)
}

pub(super) fn for_page(
    db: &Connection,
    channel: &str,
    messages: &mut [Value],
    include_open: bool,
) -> Result<Vec<Value>, String> {
    let requests = messages.iter().filter_map(request_id).collect::<Vec<_>>();
    let mut statement = db.prepare(&format!(
        "SELECT task.id, task.request_id, task.agent_id, task.revision, task.assignment_count,
                {STATUS}, json_extract(run.document, '$.error'), json_extract(run.document, '$.instruction')
         {TASKS}
         AND ((?3 AND {STATUS} NOT IN ('succeeded', 'cancelled')) OR task.request_id IN (SELECT value FROM json_each(?2)))
         ORDER BY run.created_at, task.id"
    )).map_err(db_error)?;
    let rows = statement.query_map(params![channel, json!(requests).to_string(), include_open], |row| {
        let id: String = row.get(0)?;
        let request: String = row.get(1)?;
        let status: String = row.get(5)?;
        let state = match status.as_str() {
            "succeeded" => "completed",
            "needs-attention" => "paused",
            _ => status.as_str(),
        };
        Ok((request.clone(), id.clone(), json!({
            "id":id, "channelId":channel, "requestMessageId":request,
            "rootTaskId":id, "parentTaskId":null, "ownerAgentId":row.get::<_, String>(2)?,
            "instruction":row.get::<_, String>(7)?, "expectedResult":"Complete the requested work and report the result.",
            "sourceMessageIds":[request], "attachmentDraftIds":[], "dependencies":[], "resources":[],
            "state":state, "revision":row.get::<_, i64>(3)?, "assignmentCount":row.get::<_, i64>(4)?,
            "error":row.get::<_, Option<String>>(6)?,
        })))
    }).map_err(db_error)?;
    let mut ids = HashMap::new();
    let mut tasks = Vec::new();
    for row in rows {
        let (request, id, task) = row.map_err(db_error)?;
        ids.insert(request, id);
        tasks.push(task);
    }
    for message in messages {
        if let Some(id) = request_id(message).and_then(|request| ids.get(request)) {
            message["taskId"] = json!(id);
        }
    }
    Ok(tasks)
}

fn request_id(message: &Value) -> Option<&str> {
    let id = message["id"].as_str()?;
    Some(
        message["message"]["replyToMessageId"]
            .as_str()
            .filter(|request| id.strip_prefix("channel-reply-") == Some(*request))
            .unwrap_or(id),
    )
}
