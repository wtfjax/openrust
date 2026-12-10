//! A provider session and FIFO queue lane for each local channel member.

use super::{db_error, history, require, revision, write};
use crate::context::{self, Compaction, Trigger};
use crate::proc::Cancel;
use crate::providers::{Ev, TurnInput, TurnResult};
use crate::store::{Agent, QueueItem, Store};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

pub(crate) const KIND: &str = "channel-mention";
const THREAD_PREFIX: &str = "channel-";
const UNAVAILABLE: &str = "A channel member is unavailable.";
const ISOLATED_PROMPT: &str = "This channel is isolated. Keep what you learn here in the channel.";
const STREAM_INTERVAL: Duration = Duration::from_millis(120);
pub(crate) type ChannelUpdate = (String, u64);

pub(crate) fn is_thread_id(id: &str) -> bool {
    id.starts_with(THREAD_PREFIX)
}

pub(super) fn members(channel: &Map<String, Value>) -> &Value {
    channel.get("members").unwrap_or(&Value::Null)
}

pub(super) fn contains_member(channel: &Map<String, Value>, agent: &str) -> bool {
    members(channel)
        .as_array()
        .is_some_and(|members| members.iter().any(|member| member["agentId"] == agent))
}

pub(super) fn is_isolated(channel: &Map<String, Value>) -> bool {
    channel.get("isolated").and_then(Value::as_bool) == Some(true)
}

pub(super) fn retain_members(
    db: &Connection,
    channel: &str,
    settings: &Map<String, Value>,
    was_isolated: bool,
) -> Result<(), String> {
    if is_isolated(settings) != was_isolated && busy(db, channel, None, false)? {
        return Err("Wait until the work in this channel stops before changing isolation.".into());
    }
    db.execute(
        "DELETE FROM channel_threads WHERE channel_id = ?1 AND NOT EXISTS (
            SELECT 1 FROM json_each(?2) WHERE json_extract(value, '$.agentId') = channel_threads.agent_id
         )",
        params![channel, members(settings).to_string()],
    ).map_err(db_error)?;
    Ok(())
}

pub(super) fn enqueue(
    db: &Connection,
    settings: &Map<String, Value>,
    channel: &str,
    agent: &str,
    request: &str,
    operation: &str,
) -> Result<i64, String> {
    if !contains_member(settings, agent) || Store::agent_in(db, agent).map_err(db_error)?.is_none()
    {
        return Err(UNAVAILABLE.into());
    }
    let thread: String = db.query_row(
        "INSERT INTO channel_threads (id, channel_id, agent_id) VALUES (?1, ?2, ?3)
         ON CONFLICT (channel_id, agent_id) DO UPDATE SET agent_id = excluded.agent_id RETURNING id",
        params![format!("{THREAD_PREFIX}{}", uuid::Uuid::new_v4()), channel, agent],
        |row| row.get(0),
    ).map_err(db_error)?;
    // The request text lives in channel_messages. The queue holds only a reference to it.
    let item = Store::enqueue_in(db, &thread, "You", KIND, "").map_err(db_error)?;
    db.execute(
        "INSERT INTO channel_turns (queue_id, thread_id, request_id, operation_id) VALUES (?1, ?2, ?3, ?4)",
        params![item, thread, request, operation],
    ).map_err(db_error)?;
    set_delivery(db, item, "queued")?;
    Ok(item)
}

pub(super) fn retry(
    db: &Connection,
    channel: &str,
    operation: &str,
    payload: &Value,
) -> Result<bool, String> {
    let Some(agent) = payload["recipientAgentId"].as_str() else {
        return Ok(false);
    };
    if payload["attachmentDraftIds"]
        .as_array()
        .is_some_and(|ids| !ids.is_empty())
    {
        return Ok(false);
    }
    let item = db.query_row(
        "UPDATE queue SET state = 'pending' WHERE state = 'failed' AND id IN (
             SELECT turn.queue_id FROM channel_turns AS turn JOIN channel_threads AS thread ON thread.id = turn.thread_id
             JOIN channels AS channel ON channel.id = thread.channel_id
             JOIN channel_messages AS request ON request.channel_id = channel.id AND request.id = turn.request_id
             WHERE channel.id = ?1 AND turn.operation_id = ?2 AND thread.agent_id = ?3
               AND json_extract(request.document, '$.message.text') = ?4
               AND json_extract(request.document, '$.message.replyToMessageId') IS ?5
               AND json_extract(channel.document, '$.archived') IS NOT 1
         ) RETURNING id",
        params![channel, operation, agent, payload["text"].as_str(), payload["replyToMessageId"].as_str()],
        |row| row.get(0),
    ).optional().map_err(db_error)?;
    if let Some(item) = item {
        set_delivery(db, item, "queued")?;
    }
    Ok(item.is_some())
}

fn set_delivery(db: &Connection, id: i64, status: &str) -> Result<(), String> {
    db.execute(
        "UPDATE channel_messages SET document = json_set(document, '$.message.delivery',
            json_object('id', 'q' || ?1, 'status', ?2, 'position', NULL))
         WHERE (channel_id, id) = (SELECT thread.channel_id, turn.request_id FROM channel_turns AS turn
            JOIN channel_threads AS thread ON thread.id = turn.thread_id WHERE turn.queue_id = ?1)",
        params![id, status],
    ).map_err(db_error)?;
    Ok(())
}

pub(super) fn queue_positions(
    db: &Connection,
    channel: &str,
) -> Result<HashMap<String, i64>, String> {
    let mut rows = db.prepare(
        "SELECT 'q' || queue.id, ROW_NUMBER() OVER (PARTITION BY queue.agent_id ORDER BY COALESCE(queue.ord, queue.id), queue.id)
         FROM channel_turns AS turn JOIN channel_threads AS thread ON thread.id = turn.thread_id
         JOIN queue ON queue.id = turn.queue_id WHERE thread.channel_id = ?1 AND queue.state = 'pending'",
    ).map_err(db_error)?;
    let positions = rows
        .query_map([channel], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(db_error)?;
    positions.collect::<rusqlite::Result<_>>().map_err(db_error)
}

pub(super) fn threads(db: &Connection, channel: &str) -> Result<Value, String> {
    let mut statement = db
        .prepare("SELECT agent_id, id FROM channel_threads WHERE channel_id = ?1 ORDER BY agent_id")
        .map_err(db_error)?;
    let threads = statement
        .query_map([channel], |row| {
            Ok(json!({"agentId": row.get::<_, String>(0)?, "threadId": row.get::<_, String>(1)?}))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    Ok(json!(threads))
}

pub(super) fn busy(
    db: &Connection,
    channel: &str,
    message: Option<&str>,
    running_only: bool,
) -> Result<bool, String> {
    if message.is_none() && super::compaction::has_reserved_session(db, channel)? {
        return Ok(true);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM channel_turns AS turn JOIN channel_threads AS thread ON thread.id = turn.thread_id
         JOIN queue ON queue.id = turn.queue_id WHERE thread.channel_id = ?1
         AND (queue.state = 'running' OR (?3 = 0 AND queue.state = 'pending'))
         AND (?2 IS NULL OR turn.request_id = ?2 OR 'channel-reply-' || turn.request_id = ?2))",
        params![channel, message, running_only],
        |row| row.get(0),
    ).map_err(db_error)
}

pub(super) fn forget_failed(
    db: &Connection,
    channel: &str,
    message: Option<&str>,
) -> Result<(), String> {
    db.execute(
        "DELETE FROM queue WHERE state = 'failed' AND id IN (
             SELECT turn.queue_id FROM channel_turns AS turn JOIN channel_threads AS thread ON thread.id = turn.thread_id
             WHERE thread.channel_id = ?1 AND (?2 IS NULL OR turn.request_id = ?2 OR 'channel-reply-' || turn.request_id = ?2)
         )",
        params![channel, message],
    ).map_err(db_error)?;
    Ok(())
}

pub(super) fn reset(db: &Connection, channel: &str) -> Result<(), String> {
    db.execute(
        "UPDATE channel_threads SET session_id = NULL, provider = NULL WHERE channel_id = ?1",
        [channel],
    )
    .map_err(db_error)?;
    forget_failed(db, channel, None)
}

pub(crate) fn recover_interrupted(db: &Connection) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE channel_threads SET session_id = NULL, provider = NULL WHERE id IN (
            SELECT turn.thread_id FROM channel_turns AS turn JOIN queue ON queue.id = turn.queue_id
            WHERE queue.state = 'running'
         )",
        [],
    )?;
    db.execute(
        "UPDATE channel_messages AS message SET document = json_set(message.document, '$.message.status', 'interrupted')
         FROM channel_turns AS turn JOIN channel_threads AS thread ON thread.id = turn.thread_id
         JOIN queue ON queue.id = turn.queue_id WHERE queue.state = 'running' AND message.channel_id = thread.channel_id
         AND message.id = 'channel-reply-' || turn.request_id AND json_extract(message.document, '$.message.status') = 'streaming'",
        [],
    )?;
    db.execute(
        "UPDATE channel_messages AS message SET document = json_set(message.document, '$.message.delivery',
            json_object('id', 'q' || queue.id, 'status', CASE WHEN queue.state = 'failed' THEN 'failed' ELSE 'queued' END,
                'position', NULL))
         FROM channel_turns AS turn JOIN channel_threads AS thread ON thread.id = turn.thread_id
         JOIN queue ON queue.id = turn.queue_id WHERE message.channel_id = thread.channel_id AND message.id = turn.request_id
         AND (queue.state = 'running' OR json_extract(message.document, '$.message.delivery.id') IS NULL)",
        [],
    )?;
    super::routines::recover_running_jobs(db)
}

pub(crate) fn ready_lanes(store: &Store, agent: &str) -> rusqlite::Result<Vec<String>> {
    let db = store.db();
    let mut statement = db.prepare(
        "SELECT thread.id FROM channel_threads AS thread JOIN channels AS channel ON channel.id = thread.channel_id
         WHERE thread.agent_id = ?1 AND json_extract(channel.document, '$.archived') IS NOT 1
           AND EXISTS (SELECT 1 FROM queue WHERE agent_id = thread.id AND state = 'pending')
         ORDER BY thread.id",
    )?;
    let rows = statement.query_map([agent], |row| row.get(0))?;
    rows.collect()
}

pub(crate) fn claim(store: &Store, thread: &str) -> Result<Option<QueueItem>, String> {
    let Some(_admission) = store.admit_work() else {
        return Ok(None);
    };
    let mut db = store.db();
    if crate::context::is_compacting(thread) {
        return Ok(None);
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let Some(item) = Store::next_pending(&tx, thread).filter(|item| item.kind == KIND) else {
        return Ok(None);
    };
    let changed = tx.execute(
        "UPDATE queue SET state = 'running' WHERE id = ?1 AND NOT EXISTS (
             SELECT 1 FROM queue WHERE agent_id = ?2 AND state = 'running'
         ) AND EXISTS (
             SELECT 1 FROM channel_threads AS thread JOIN channels AS channel ON channel.id = thread.channel_id
             JOIN agents ON agents.id = thread.agent_id WHERE thread.id = ?2 AND agents.paused = 0
             AND json_extract(channel.document, '$.archived') IS NOT 1
             AND EXISTS (SELECT 1 FROM json_each(channel.document, '$.members')
                         WHERE json_extract(value, '$.agentId') = thread.agent_id)
         )",
        params![item.id, thread],
    ).map_err(db_error)?;
    if changed == 1 {
        set_delivery(&tx, item.id, "running")?;
        super::routines::set_job_status(&tx, item.id, "running", None)?;
    }
    tx.commit().map_err(db_error)?;
    Ok((changed == 1).then_some(item))
}

/// Reads only this lane's provider session while its owner is still a member.
pub(crate) fn compaction_agent(db: &Connection, lane: &str) -> Result<Option<Agent>, String> {
    let binding = db
        .query_row(
            "SELECT thread.agent_id, thread.provider, thread.session_id
         FROM channel_threads AS thread JOIN channels AS channel ON channel.id = thread.channel_id
         WHERE thread.id = ?1 AND thread.session_id != '' AND thread.provider IS NOT NULL
           AND json_extract(channel.document, '$.archived') IS NOT 1
           AND EXISTS (SELECT 1 FROM json_each(channel.document, '$.members')
                       WHERE json_extract(value, '$.agentId') = thread.agent_id)",
            [lane],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(db_error)?;
    let Some((id, provider, session)) = binding else {
        return Ok(None);
    };
    let mut agent = Store::agent_in(db, &id)
        .map_err(db_error)?
        .filter(|a| a.provider == provider);
    if let Some(agent) = &mut agent {
        agent.session_id = Some(session);
    }
    Ok(agent)
}

/// Called with the dispatch lock held. The queue only stores references to the
/// requests, so estimate the pending turn from the message in the channel.
pub(crate) fn reserve_compaction(store: &Store, lane: &str) -> Option<Compaction> {
    let (agent, input_characters) = {
        let db = store.db();
        let agent = compaction_agent(&db, lane).ok().flatten()?;
        if agent.paused || !context::compacts_on_request(&agent.provider) {
            return None;
        }
        let input_characters = match Store::next_pending(&db, lane) {
            Some(item) => {
                let (request, isolated): (String, bool) = db.query_row(
                    "SELECT json_extract(request.document, '$.message.text'),
                         json_extract(channel.document, '$.isolated') IS 1
                     FROM channel_turns AS turn JOIN channel_threads AS thread ON thread.id = turn.thread_id
                     JOIN channels AS channel ON channel.id = thread.channel_id
                     JOIN channel_messages AS request ON request.channel_id = channel.id AND request.id = turn.request_id
                     WHERE turn.queue_id = ?1 AND thread.id = ?2",
                    params![item.id, lane],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                ).ok()?;
                request.encode_utf16().count()
                    + if isolated {
                        ISOLATED_PROMPT.len() + 2
                    } else {
                        0
                    }
            }
            None => 0,
        };
        (agent, input_characters)
    };
    Compaction::reserve(
        store,
        lane,
        agent,
        Some(lane.to_owned()),
        Trigger::Size { input_characters },
    )
    .ok()
}

struct Delivery {
    channel: String,
    request: String,
    agent: Agent,
    isolated: bool,
}

fn delivery(db: &Connection, item: &QueueItem) -> Result<Option<Delivery>, String> {
    let entry = db.query_row(
        "SELECT thread.channel_id, thread.agent_id, turn.request_id, thread.provider, thread.session_id
         FROM channel_turns AS turn JOIN channel_threads AS thread ON thread.id = turn.thread_id
         JOIN queue ON queue.id = turn.queue_id WHERE queue.id = ?1 AND queue.state = 'running' AND thread.id = ?2",
        params![item.id, item.agent_id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?, row.get::<_, Option<String>>(4)?)),
    ).optional().map_err(db_error)?;
    let Some((channel, agent_id, request, provider, session)) = entry else {
        return Ok(None);
    };
    let settings = require(db, &channel)?;
    if !contains_member(&settings, &agent_id)
        || settings.get("archived").and_then(Value::as_bool) == Some(true)
    {
        return Ok(None);
    }
    if !super::routines::job_matches(db, item.id, &channel, &request)? {
        return Ok(None);
    }
    let Some(mut agent) = Store::agent_in(db, &agent_id).map_err(db_error)? else {
        return Ok(None);
    };
    agent.session_id = session.filter(|_| provider.as_deref() == Some(agent.provider.as_str()));
    if agent.model == "default" {
        agent.model.clear();
    }
    Ok(Some(Delivery {
        channel,
        request,
        agent,
        isolated: is_isolated(&settings),
    }))
}

pub(crate) fn run(
    store: &Store,
    item: &QueueItem,
    cancel: &Cancel,
    publish: impl Fn(ChannelUpdate) + Sync,
    run_provider: impl FnOnce(&TurnInput<'_>, &mut dyn FnMut(Ev), &Cancel) -> TurnResult,
) -> Result<Option<ChannelUpdate>, String> {
    let (prepared, started) = {
        let mut db = store.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let prepared = prepare(&tx, item)?;
        let started = if let Some((delivery, _, _)) = &prepared {
            Some(write_reply(&tx, item, delivery, "", "streaming")?)
        } else {
            tx.execute(
                "DELETE FROM queue WHERE id = ?1 AND state = 'running'",
                [item.id],
            )
            .map_err(db_error)?;
            None
        };
        tx.commit().map_err(db_error)?;
        (prepared, started)
    };
    let Some((delivery, prompt, history)) = prepared else {
        return Ok(None);
    };
    if let Some(started) = started {
        publish(started);
    }
    let still_member = self::delivery(&store.db(), item)?.is_some();
    if !still_member || cancel.is_cancelled() {
        return settle(store, item, "", None, "interrupted", "");
    }
    let mut session = delivery.agent.session_id.clone();
    let mut limit = None;
    let turn_id = format!("turn-{}", item.id);
    let mcp_exe =
        super::history_tool::available(store, &delivery.agent.id, &item.agent_id, &turn_id)
            .then(std::env::current_exe)
            .and_then(Result::ok);
    let input = TurnInput {
        agent: &delivery.agent,
        store: Some(store),
        prompt,
        history,
        mcp_exe,
        attachments: Vec::new(),
        lane: Some(item.agent_id.clone()),
        turn_id,
        compact: false,
        text_only: false,
    };
    let (answer, partial) = std::thread::scope(|scope| -> Result<_, String> {
        let (send, receive) = mpsc::sync_channel(64);
        let publish = &publish;
        let worker = scope.spawn(move || {
            stream_progress(receive, cancel, |text| {
                let Some(change) = write_progress(store, item, text)? else {
                    return Ok(false);
                };
                publish(change);
                Ok(true)
            })
        });
        let answer = run_provider(
            &input,
            &mut |event| match event {
                Ev::Text(delta) if !delta.is_empty() => {
                    let _ = send.send(delta);
                }
                Ev::Session(id) => {
                    context::bind(&item.agent_id, &id);
                    session = Some(id);
                }
                Ev::Context {
                    used,
                    window,
                    estimated,
                } => {
                    if let Some(id) = session.as_deref() {
                        context::bind(&item.agent_id, id);
                        context::observe_usage(
                            store,
                            &item.agent_id,
                            &delivery.agent.provider,
                            used,
                            window,
                            estimated,
                        );
                    }
                }
                Ev::Compaction { status, compare } => {
                    if let Some(id) = session.as_deref() {
                        context::bind(&item.agent_id, id);
                        context::observe_compaction(
                            store,
                            &item.agent_id,
                            &delivery.agent.provider,
                            status,
                            compare,
                        );
                    }
                }
                Ev::UsageLimit(resets) => limit = Some(resets),
                _ => {}
            },
            cancel,
        );
        drop(send);
        let partial = worker
            .join()
            .map_err(|_| "Channel progress worker stopped.")??;
        Ok((answer, partial))
    })?;
    context::finish_provider_turn(store, &item.agent_id, &delivery.agent.provider);
    let limit = answer.as_ref().err().and_then(|error| {
        limit.or_else(|| crate::usage_limits::limit_from_error(&delivery.agent.provider, error))
    });
    let partial = partial.trim();
    let (status, text) = match answer.as_deref().map(str::trim) {
        _ if cancel.is_cancelled() => ("interrupted", partial),
        Ok(text) if !text.is_empty() => ("completed", text),
        Ok(_) if !partial.is_empty() => ("completed", partial),
        _ => ("failed", partial),
    };
    let change = settle(store, item, &delivery.agent.provider, session, status, text)?;
    if change.is_some()
        && !cancel.is_cancelled()
        && store
            .agent(&delivery.agent.id)
            .is_some_and(|agent| agent.provider == delivery.agent.provider)
    {
        let model = Some(delivery.agent.model.as_str()).filter(|model| !model.is_empty());
        if let Some(resets) = limit {
            crate::usage_limits::reached(&delivery.agent.id, resets, model);
        } else if status == "completed" {
            crate::usage_limits::completed(&delivery.agent.id, model);
        }
    }
    Ok(change)
}

fn stream_progress(
    receive: Receiver<String>,
    cancel: &Cancel,
    mut publish: impl FnMut(&str) -> Result<bool, String>,
) -> Result<String, String> {
    let mut text = String::new();
    let mut published = 0;
    let mut next = Instant::now();
    loop {
        if cancel.is_cancelled() {
            break;
        }
        if text.len() > published && Instant::now() >= next {
            if !publish(&text)? {
                cancel.cancel();
                break;
            }
            published = text.len();
            next = Instant::now() + STREAM_INTERVAL;
        }
        let delta = if text.len() == published {
            receive.recv().ok()
        } else {
            match receive.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(delta) => Some(delta),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => None,
            }
        };
        let Some(delta) = delta else { break };
        text.push_str(&delta);
    }
    Ok(text)
}

fn write_progress(
    store: &Store,
    item: &QueueItem,
    text: &str,
) -> Result<Option<ChannelUpdate>, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let change = delivery(&tx, item)?
        .map(|delivery| write_reply(&tx, item, &delivery, text, "streaming"))
        .transpose()?;
    tx.commit().map_err(db_error)?;
    Ok(change)
}

fn write_reply(
    db: &Connection,
    item: &QueueItem,
    delivery: &Delivery,
    text: &str,
    status: &str,
) -> Result<ChannelUpdate, String> {
    history::answer(
        db,
        &delivery.channel,
        &delivery.agent,
        &delivery.request,
        item.id,
        text,
        status,
    )?;
    let mut channel = require(db, &delivery.channel)?;
    write(db, &delivery.channel, &mut channel)?;
    Ok((delivery.channel.clone(), revision(&channel)))
}

fn prepare(
    db: &Connection,
    item: &QueueItem,
) -> Result<Option<(Delivery, String, Vec<crate::store::Message>)>, String> {
    let Some(delivery) = delivery(db, item)? else {
        return Ok(None);
    };
    let Some(request) = history::message(db, &delivery.channel, &delivery.request)? else {
        return Ok(None);
    };
    let sequence = request["sequence"]
        .as_i64()
        .ok_or("Invalid channel message sequence.")?;
    let mut prompt = request["message"]["text"]
        .as_str()
        .ok_or("Invalid channel message text.")?
        .to_string();
    let history = history::recent_for_turn(db, &delivery.channel, &delivery.agent.id, sequence)?;
    if delivery.agent.session_id.is_none()
        && !history.is_empty()
        && crate::providers::def(&delivery.agent.provider).kind != crate::providers::Kind::OpenAi
    {
        let start = history.len().saturating_sub(12);
        let excerpt = history[start..]
            .iter()
            .map(|message| {
                format!(
                    "{}: {}",
                    message.author,
                    crate::js::slice(&message.content, 1000)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        prompt =
            format!("Earlier messages from this channel:\n{excerpt}\n\nCurrent request:\n{prompt}");
    }
    if delivery.isolated {
        prompt = format!("{ISOLATED_PROMPT}\n\n{prompt}");
    }
    Ok(Some((delivery, prompt, history)))
}

fn settle(
    store: &Store,
    item: &QueueItem,
    original_provider: &str,
    session: Option<String>,
    status: &str,
    text: &str,
) -> Result<Option<ChannelUpdate>, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut finish_item = status == "completed";
    let changed = if let Some(delivery) = delivery(&tx, item)? {
        let succeeded = status == "completed";
        let last = if text.is_empty() {
            history::message(
                &tx,
                &delivery.channel,
                &history::reply_id(&delivery.request),
            )?
        } else {
            None
        };
        let text = if text.is_empty() {
            last.as_ref()
                .filter(|entry| entry["message"]["status"] == "streaming")
                .and_then(|entry| entry["message"]["text"].as_str())
                .filter(|text| !text.trim().is_empty())
                .unwrap_or(if status == "interrupted" {
                    ""
                } else {
                    "The agent could not reply to this channel message."
                })
        } else {
            text
        };
        set_delivery(&tx, item.id, status)?;
        let (run_status, run_error) = match status {
            "completed" => ("succeeded", None),
            "interrupted" => ("cancelled", None),
            _ => (
                "failed",
                Some("The agent could not complete the channel routine."),
            ),
        };
        finish_item |= super::routines::set_job_status(&tx, item.id, run_status, run_error)?;
        let change = write_reply(&tx, item, &delivery, text, status)?;
        // Failed or crashed turns may have advanced the remote session before we could commit.
        let session =
            session.filter(|_| succeeded && original_provider == delivery.agent.provider.as_str());
        tx.execute(
            "UPDATE channel_threads SET provider = ?2, session_id = ?3 WHERE id = ?1",
            params![
                item.agent_id,
                session.as_ref().map(|_| original_provider),
                session
            ],
        )
        .map_err(db_error)?;
        if !finish_item {
            tx.execute(
                "UPDATE queue SET state = 'failed' WHERE id = ?1 AND state = 'running'",
                [item.id],
            )
            .map_err(db_error)?;
        }
        Some(change)
    } else {
        None
    };
    if finish_item || changed.is_none() {
        tx.execute(
            "DELETE FROM queue WHERE id = ?1 AND state = 'running'",
            [item.id],
        )
        .map_err(db_error)?;
    }
    tx.commit().map_err(db_error)?;
    Ok(changed)
}

pub(crate) fn fail(store: &Store, item: &QueueItem) -> Result<Option<ChannelUpdate>, String> {
    settle(store, item, "", None, "failed", "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{command, list, page};

    fn setup() -> Store {
        let store = Store::memory();
        store.db().execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        store
            .insert_agent(&Agent {
                id: "worker".into(),
                name: "Worker".into(),
                provider: "codex".into(),
                session_id: Some("private-chat".into()),
                ..Agent::default()
            })
            .unwrap();
        save(&store, "alpha", "create-alpha", true);
        save(&store, "beta", "create-beta", true);
        store
    }

    fn save(store: &Store, channel: &str, operation: &str, member: bool) {
        let members = if member {
            json!([{ "agentId": "worker" }])
        } else {
            json!([])
        };
        command(store, &json!({
            "type": "save", "channelId": channel, "operationId": operation,
            "draft": { "name": channel, "title": "", "instructions": "", "members": members, "leadAgentId": null },
        })).unwrap();
    }

    fn mention(channel: &str, operation: &str, text: &str) -> Value {
        json!({
            "type": "send", "channelId": channel, "operationId": operation,
            "recipientAgentId": "worker", "text": text, "replyToMessageId": null, "attachmentDraftIds": [],
        })
    }

    fn thread(store: &Store, channel: &str) -> String {
        list(store)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == channel)
            .unwrap()["threads"][0]["threadId"]
            .as_str()
            .unwrap()
            .into()
    }

    fn messages(store: &Store, channel: &str) -> Vec<Value> {
        page(store, &json!({"channelId": channel})).unwrap()["messages"]
            .as_array()
            .unwrap()
            .clone()
    }

    #[test]
    fn explicit_mentions_serialize_each_session_and_retry_one_response_in_place() {
        let store = setup();
        let first = mention("alpha", "a1", "First request");
        let second = mention("alpha", "a2", "Second request");
        command(&store, &first).unwrap();
        command(&store, &first).unwrap();
        command(&store, &second).unwrap();
        command(&store, &mention("beta", "b1", "Other request")).unwrap();
        let alpha = thread(&store, "alpha");
        let beta = thread(&store, "beta");
        assert_ne!(alpha, beta);
        assert_eq!(ready_lanes(&store, "worker").unwrap().len(), 2);
        let first_item = claim(&store, &alpha).unwrap().unwrap();
        assert!(claim(&store, &alpha).unwrap().is_none());
        assert!(history::clear_context(&store, "alpha").is_err());
        let beta_item = claim(&store, &beta).unwrap().unwrap();
        let cancel = Cancel::default();
        run(
            &store,
            &beta_item,
            &cancel,
            |_| {},
            |input, emit, _| {
                assert_eq!(input.prompt, "Other request");
                assert_eq!(input.agent.session_id, None);
                assert!(input.history.is_empty());
                emit(Ev::Session("beta-session".into()));
                Ok("Other reply".into())
            },
        )
        .unwrap()
        .unwrap();
        run(
            &store,
            &first_item,
            &cancel,
            |_| {},
            |input, emit, _| {
                assert_eq!(input.prompt, "First request");
                assert_eq!(input.agent.session_id, None);
                assert!(input.history.is_empty());
                assert!(input.mcp_exe.is_none());
                emit(Ev::Session("alpha-session".into()));
                Ok("First reply".into())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            store.agent("worker").unwrap().session_id.as_deref(),
            Some("private-chat")
        );
        assert!(
            run(
                &store,
                &first_item,
                &cancel,
                |_| {},
                |_, _, _| panic!("completed delivery")
            )
            .unwrap()
            .is_none()
        );

        let second_item = claim(&store, &alpha).unwrap().unwrap();
        run(
            &store,
            &second_item,
            &cancel,
            |_| {},
            |input, emit, _| {
                assert_eq!(input.prompt, "Second request");
                assert_eq!(input.agent.session_id.as_deref(), Some("alpha-session"));
                assert_eq!(
                    input
                        .history
                        .iter()
                        .map(|message| message.content.as_str())
                        .collect::<Vec<_>>(),
                    ["First request", "First reply"]
                );
                emit(Ev::Text("Partial reply before failure".into()));
                Err("fake provider failed".into())
            },
        )
        .unwrap()
        .unwrap();
        let before = messages(&store, "alpha");
        assert_eq!(before[1]["message"]["delivery"]["status"], "failed");
        assert_eq!(before[3]["message"]["status"], "failed");
        assert_eq!(before[3]["message"]["text"], "Partial reply before failure");
        command(&store, &mention("alpha", "a2", "Changed text")).unwrap();
        assert!(claim(&store, &alpha).unwrap().is_none());
        command(&store, &second).unwrap();
        command(&store, &second).unwrap();
        assert_eq!(
            messages(&store, "alpha")[1]["message"]["delivery"]["status"],
            "queued"
        );
        assert_eq!(claim(&store, &alpha).unwrap().unwrap().id, second_item.id);
        run(
            &store,
            &second_item,
            &cancel,
            |_| {},
            |input, emit, _| {
                assert_eq!(input.agent.session_id, None);
                emit(Ev::Session("fresh-alpha".into()));
                Ok("Second reply".into())
            },
        )
        .unwrap()
        .unwrap();
        let after = messages(&store, "alpha");
        assert_eq!(after.len(), 4);
        assert_eq!(after[3]["id"], before[3]["id"]);
        assert_eq!(after[3]["message"]["replyToMessageId"], after[1]["id"]);
        assert_eq!(after[3]["message"]["text"], "Second reply");
        assert_eq!(after[3]["author"]["id"], "worker");

        history::clear_context(&store, "alpha").unwrap().unwrap();
        command(&store, &mention("alpha", "a3", "After reset")).unwrap();
        let third = claim(&store, &alpha).unwrap().unwrap();
        run(
            &store,
            &third,
            &cancel,
            |_| {},
            |input, _, _| {
                assert_eq!(input.agent.session_id, None);
                assert!(input.history.is_empty());
                Ok("After reset reply".into())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(messages(&store, "alpha").len(), 7);
    }

    #[test]
    fn recovers_the_queue_and_discards_work_if_membership_changes_during_execution() {
        let store = setup();
        let cancel = Cancel::default();
        command(&store, &mention("alpha", "first", "First request")).unwrap();
        let lane = thread(&store, "alpha");
        let first = claim(&store, &lane).unwrap().unwrap();
        run(
            &store,
            &first,
            &cancel,
            |_| {},
            |_, emit, _| {
                emit(Ev::Session("old-session".into()));
                Ok("First reply".into())
            },
        )
        .unwrap()
        .unwrap();
        command(&store, &mention("alpha", "second", "Second request")).unwrap();
        let interrupted = claim(&store, &lane).unwrap().unwrap();
        store.recover_queue();
        let retried = claim(&store, &lane).unwrap().unwrap();
        assert_eq!(interrupted.id, retried.id);
        assert!(
            run(
                &store,
                &retried,
                &cancel,
                |_| {},
                |input, _, _| {
                    assert_eq!(input.agent.session_id, None);
                    save(&store, "alpha", "remove", false);
                    save(&store, "alpha", "add", true);
                    Ok("Discarded reply".into())
                }
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(messages(&store, "alpha").len(), 3);
        assert!(ready_lanes(&store, "worker").unwrap().is_empty());
        command(&store, &mention("alpha", "third", "Third request")).unwrap();
        assert_ne!(thread(&store, "alpha"), lane);
    }

    #[test]
    fn publishes_only_channel_updates_and_flushes_buffered_text_before_settlement() {
        let store = setup();
        command(&store, &mention("alpha", "first", "First request")).unwrap();
        command(&store, &mention("alpha", "second", "Second request")).unwrap();
        command(
            &store,
            &mention("beta", "independent", "Independent request"),
        )
        .unwrap();
        let queued = messages(&store, "alpha");
        assert_eq!(queued[0]["message"]["delivery"]["position"], 1);
        assert_eq!(queued[1]["message"]["delivery"]["position"], 2);
        let item = claim(&store, &thread(&store, "alpha")).unwrap().unwrap();
        let (updates, receive) = mpsc::channel();
        let finished = run(
            &store,
            &item,
            &Cancel::default(),
            |(channel, revision)| {
                assert_eq!(channel, "alpha");
                updates
                    .send((revision, messages(&store, &channel)))
                    .unwrap();
            },
            |_, emit, _| {
                let (started, page) = receive.recv_timeout(Duration::from_secs(3)).unwrap();
                assert_eq!(page[0]["message"]["delivery"]["status"], "running");
                assert_eq!(page[0]["message"]["delivery"]["position"], Value::Null);
                assert_eq!(page[1]["message"]["delivery"]["position"], 1);
                assert_eq!(page[2]["message"]["status"], "streaming");
                assert_eq!(page[2]["message"]["text"], "");
                emit(Ev::Text("First".into()));
                let (first, page) = receive.recv_timeout(Duration::from_secs(3)).unwrap();
                assert!(first > started);
                assert_eq!(page[2]["message"]["text"], "First");
                emit(Ev::Text(" chunk".into()));
                let (latest, page) = receive.recv_timeout(Duration::from_secs(3)).unwrap();
                assert!(latest > first);
                assert_eq!(page[2]["message"]["text"], "First chunk");
                assert_eq!(page[2]["message"]["status"], "streaming");
                assert_eq!(messages(&store, "beta").len(), 1);
                Ok("First chunk and final answer".into())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(finished.0, "alpha");
        let done = messages(&store, "alpha");
        assert_eq!(done.len(), 3);
        assert_eq!(done[0]["message"]["delivery"]["status"], "completed");
        assert_eq!(done[2]["message"]["status"], "completed");
        assert_eq!(done[2]["message"]["text"], "First chunk and final answer");
        assert_eq!(done[2]["message"]["turnId"], format!("turn-{}", item.id));
        assert_eq!(done[2]["message"]["replyToMessageId"], done[0]["id"]);
    }

    #[test]
    fn interrupted_stream_survives_recovery_and_late_deltas_from_removed_members_are_discarded() {
        let store = setup();
        command(&store, &mention("alpha", "first", "First request")).unwrap();
        let lane = thread(&store, "alpha");
        let item = claim(&store, &lane).unwrap().unwrap();
        {
            let db = store.db();
            let delivery = delivery(&db, &item).unwrap().unwrap();
            write_reply(&db, &item, &delivery, "Before restart", "streaming").unwrap();
        }
        store.recover_queue();
        let recovered = messages(&store, "alpha");
        assert_eq!(recovered[0]["message"]["delivery"]["status"], "queued");
        assert_eq!(recovered[1]["message"]["status"], "interrupted");
        assert_eq!(recovered[1]["message"]["text"], "Before restart");
        let retried = claim(&store, &lane).unwrap().unwrap();
        assert_eq!(retried.id, item.id);
        let (updates, receive) = mpsc::channel();
        let result = run(
            &store,
            &retried,
            &Cancel::default(),
            |change| updates.send(change).unwrap(),
            |_, emit, _| {
                receive.recv_timeout(Duration::from_secs(3)).unwrap();
                emit(Ev::Text("Before removal".into()));
                receive.recv_timeout(Duration::from_secs(3)).unwrap();
                save(&store, "alpha", "remove", false);
                emit(Ev::Text(" late delta".into()));
                Ok("Late answer".into())
            },
        )
        .unwrap();
        assert_eq!(result, None);
        assert!(receive.try_recv().is_err());
        let stopped = messages(&store, "alpha");
        assert_eq!(stopped.len(), 2);
        assert_eq!(stopped[0]["message"]["delivery"]["status"], "cancelled");
        assert_eq!(stopped[1]["id"], recovered[1]["id"]);
        assert_eq!(stopped[1]["message"]["status"], "interrupted");
        assert_eq!(stopped[1]["message"]["text"], "Before removal");
        assert!(history::clear_context(&store, "alpha").unwrap().is_some());
    }
}
