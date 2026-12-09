//! Durable delivery for routine results and Discord workflow outputs.

mod telegram_delivery;

use super::telegram::routine_destinations as telegram;
use super::{DISCORD_API, database_error, discord_get, places, post, snowflake};
use crate::{
    ob::Ob,
    routines::Run,
    schedule::iso,
    store::{Store, now_ms},
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

const CONNECTION_OFF: &str = "This messaging connection is off or removed. Choose another place.";
const NO_DELIVERY: &str = "This run has no answer to send again.";
const UNCERTAIN: &str =
    "Discord may already have received this result. Check the channel before posting it again.";
const INVALID: &str = "Invalid routine request.";
static SEND: Mutex<()> = Mutex::new(());

pub(super) use telegram_delivery::stop_chat as stop_telegram_chat;

#[derive(Clone)]
struct Destination {
    connection: String,
    bot: String,
    connection_name: String,
    place: String,
    place_name: String,
}

impl Destination {
    fn read(row: &Row<'_>, offset: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            connection: row.get(offset)?,
            bot: row.get(offset + 1)?,
            connection_name: row.get(offset + 2)?,
            place: row.get(offset + 3)?,
            place_name: row.get(offset + 4)?,
        })
    }

    fn value(&self) -> Value {
        self.value_for("discord")
    }

    fn value_for(&self, platform: &str) -> Value {
        json!({
            "connectionId": self.connection, "platform": platform, "connectionName": self.connection_name,
            "placeId": self.place, "placeName": self.place_name,
        })
    }
}

const ACTIVE_CONNECTION: &str =
    "SELECT w.name, w.bot_user_id, w.credential FROM messaging_discord_workspaces w
     LEFT JOIN messaging_discord_controls c USING(workspace_id)
     WHERE w.workspace_id = ? AND w.credential IS NOT NULL AND COALESCE(c.enabled, 1) = 1";

fn connection(store: &Store, id: &str) -> Option<(String, String, String)> {
    let (name, bot, encrypted): (String, String, String) = store
        .db()
        .query_row(ACTIVE_CONNECTION, [id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .ok()?;
    Some((name, bot, crate::secret::unprotect(&encrypted)?))
}

fn catalog_destination(
    store: &Store,
    api: &str,
    guild: &str,
    channel: &str,
) -> Option<Destination> {
    if !snowflake(guild) || !snowflake(channel) {
        return None;
    }
    let (connection_name, bot, token) = connection(store, guild)?;
    if !snowflake(&bot) {
        return None;
    }
    let place_name = places::fetch(api, guild, &bot, &token)?
        .into_iter()
        .find(|place| place["id"] == channel)?["name"]
        .as_str()?
        .to_string();
    Some(Destination {
        connection: guild.into(),
        bot,
        connection_name,
        place: channel.into(),
        place_name,
    })
}

fn chosen(db: &Connection, routine: &str) -> rusqlite::Result<Option<Destination>> {
    db.query_row(
        "SELECT connection_id, bot_id, connection_name, place_id, place_name
         FROM messaging_discord_routine_destinations WHERE routine_id = ?",
        [routine],
        |row| Destination::read(row, 0),
    )
    .optional()
}

fn options(store: &Store, api: &str) -> Result<Value, String> {
    let mut options = places::options(store, api)?;
    options.extend(telegram::options(&store.db()).map_err(database_error)?);
    Ok(Value::Array(options))
}

fn routine_destination(db: &Connection, routine: &str) -> rusqlite::Result<Value> {
    if let Some(destination) = telegram::chosen(db, routine)? {
        return Ok(destination);
    }
    Ok(chosen(db, routine)?.map_or(Value::Null, |target| target.value()))
}

enum Choice<'a> {
    Discord(&'a Destination),
    Telegram { connection: &'a str, place: &'a str },
}

fn save_destination(
    store: &Store,
    agent: &str,
    routine: &str,
    target: Option<Choice<'_>>,
) -> Result<Value, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    if !tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM routines WHERE id = ?1 AND agent_id = ?2)",
            params![routine, agent],
            |row| row.get::<_, bool>(0),
        )
        .map_err(database_error)?
    {
        return Err("This routine no longer exists.".into());
    }
    let telegram = match &target {
        Some(Choice::Telegram { connection, place }) => Some(
            telegram::save(&tx, routine, connection, place)
                .map_err(database_error)?
                .ok_or(CONNECTION_OFF)?,
        ),
        _ => {
            telegram::clear(&tx, routine).map_err(database_error)?;
            None
        }
    };
    let saved = if let Some(Choice::Discord(target)) = target {
        tx.execute(
            "INSERT INTO messaging_discord_routine_destinations
               (routine_id, connection_id, bot_id, connection_name, place_id, place_name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(routine_id) DO UPDATE SET
               connection_id = excluded.connection_id, bot_id = excluded.bot_id, connection_name = excluded.connection_name,
               place_id = excluded.place_id, place_name = excluded.place_name",
            params![routine, target.connection, target.bot, target.connection_name, target.place, target.place_name],
        ).map_err(database_error)?;
        target.value()
    } else {
        tx.execute(
            "DELETE FROM messaging_discord_routine_destinations WHERE routine_id = ?",
            [routine],
        )
        .map_err(database_error)?;
        telegram.unwrap_or(Value::Null)
    };
    tx.execute(
        "UPDATE messaging_discord_results SET status = 'failed', reason = 'stopped', updated_at = ?1
         WHERE routine_id = ?2 AND agent_id = ?3 AND status = 'pending'
           AND NOT EXISTS (SELECT 1 FROM messaging_discord_routine_destinations d
             WHERE d.routine_id = ?2 AND d.connection_id = messaging_discord_results.connection_id
                AND d.bot_id = messaging_discord_results.bot_id AND d.place_id = messaging_discord_results.place_id)",
        params![now_ms(), routine, agent],
    ).map_err(database_error)?;
    telegram_delivery::stop_moved(&tx, agent, routine).map_err(database_error)?;
    tx.commit().map_err(database_error)?;
    Ok(saved)
}

fn set_destination(
    store: &Store,
    api: &str,
    agent: &str,
    routine: &str,
    choice: &Value,
) -> Result<Value, String> {
    if choice.is_null() {
        return save_destination(store, agent, routine, None);
    }
    let connection = choice["connectionId"].as_str().ok_or(INVALID)?;
    let place = choice["placeId"].as_str().ok_or(INVALID)?;
    if connection.starts_with(telegram::CONNECTION_PREFIX) {
        choice["placeName"]
            .as_str()
            .filter(|name| crate::js::len(name) <= 256)
            .ok_or(INVALID)?;
        return save_destination(
            store,
            agent,
            routine,
            Some(Choice::Telegram { connection, place }),
        );
    }
    let target = catalog_destination(store, api, connection, place).ok_or(CONNECTION_OFF)?;
    save_destination(store, agent, routine, Some(Choice::Discord(&target)))
}

pub(crate) fn queue_routine(
    db: &Connection,
    run: &Run,
    answer: Option<&str>,
) -> rusqlite::Result<()> {
    let Some(answer) = answer
        .map(str::trim)
        .filter(|answer| !answer.is_empty() && !crate::routines::is_no_update(answer))
    else {
        return Ok(());
    };
    let now = now_ms();
    let body = format!("**{}**\n\n{answer}", run.routine_name);
    db.execute(
        "INSERT INTO messaging_discord_results
          (id, run_id, routine_id, agent_id, connection_id, bot_id, connection_name, place_id, place_name, body, status, updated_at)
         SELECT ?1, ?2, d.routine_id, ?3, d.connection_id, d.bot_id, d.connection_name, d.place_id, d.place_name, ?4, 'pending', ?5
         FROM messaging_discord_routine_destinations d JOIN routines r ON d.routine_id = r.id
         WHERE d.routine_id = ?6 AND r.agent_id = ?3
         AND NOT EXISTS (SELECT 1 FROM messaging_telegram_results WHERE run_id = ?2)
         ON CONFLICT(id) DO NOTHING",
        params![format!("routine:{}", run.id), run.id, run.agent_id, body, now, run.routine_id],
    )?;
    telegram_delivery::queue(db, run, &body, now)
}

fn deliveries(store: &Store, agent: &str, routine: &str) -> Result<Value, String> {
    let db = store.db();
    let mut statement = db
        .prepare(
            "SELECT run_id, status, reason, attempts, updated_at, sent_at,
                connection_id, bot_id, connection_name, place_id, place_name, 'discord' AS platform
             FROM messaging_discord_results WHERE agent_id = ?1 AND routine_id = ?2
             UNION ALL
             SELECT run_id, status, reason, attempts, updated_at, sent_at,
                ?3 || chat_id || ':' || bot_id, bot_id, chat_name, chat_id, chat_name, 'telegram'
             FROM messaging_telegram_results WHERE agent_id = ?1 AND routine_id = ?2
             ORDER BY updated_at DESC, run_id LIMIT 100",
        )
        .map_err(database_error)?;
    let rows = statement
        .query_map(
            params![agent, routine, telegram::CONNECTION_PREFIX],
            |row| {
                Ok(json!({
                    "runId": row.get::<_, String>(0)?, "status": row.get::<_, String>(1)?,
                    "reason": row.get::<_, Option<String>>(2)?, "attempts": row.get::<_, u32>(3)?,
                    "updatedAt": iso(row.get(4)?), "sentAt": row.get::<_, Option<i64>>(5)?.map(iso),
                    "destination": Destination::read(row, 6)?.value_for(&row.get::<_, String>(11)?),
                }))
            },
        )
        .map_err(database_error)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map(Value::Array)
        .map_err(database_error)
}

fn resend(store: &Store, agent: &str, run: &str) -> Result<Value, String> {
    if telegram_delivery::resend(store, agent, run)? {
        return Ok(Value::Null);
    }
    let db = store.db();
    let status = db.query_row(
        "SELECT d.status FROM messaging_discord_results d JOIN routine_runs r ON d.run_id = r.id
         WHERE d.run_id = ?1 AND d.agent_id = ?2 AND r.agent_id = ?2",
        params![run, agent], |row| row.get::<_, String>(0),
    ).optional().map_err(database_error)?.ok_or(NO_DELIVERY)?;
    match status.as_str() {
        "uncertain" => Err(UNCERTAIN.into()),
        "failed" => {
            let changed = db.execute(
                "UPDATE messaging_discord_results SET status = 'pending', reason = NULL, updated_at = ?1
                 WHERE run_id = ?2 AND agent_id = ?3 AND status = 'failed' AND body IS NOT NULL
                 AND EXISTS (SELECT 1 FROM messaging_discord_routine_destinations d
                   WHERE d.routine_id = messaging_discord_results.routine_id AND d.connection_id = messaging_discord_results.connection_id
                     AND d.place_id = messaging_discord_results.place_id AND d.bot_id = messaging_discord_results.bot_id)",
                params![now_ms(), run, agent],
            ).map_err(database_error)?;
            if changed == 0 {
                return Err(CONNECTION_OFF.into());
            }
            Ok(Value::Null)
        }
        _ => Ok(Value::Null),
    }
}

// coverage-partial: routine-results:options — lista canais de texto do Discord e chats verificados do Telegram no host local.
// coverage-partial: routine-results:destination — lê escolhas locais de Discord e Telegram, sem relay.
// coverage-partial: routine-results:set-destination — grava canais Discord e chats Telegram locais verificados, com entrega nesses destinos.
// coverage-partial: routine-results:resend — repete falhas confirmadas no Discord e no Telegram local, preservando as partes já aceitas.
pub(crate) fn handle(ob: &Ob, channel: &str, input: &Value) -> Option<Result<Value, String>> {
    match channel {
        "routine-results:options" => return Some(options(&ob.store, DISCORD_API)),
        "routine-results:destination"
        | "routine-results:set-destination"
        | "routine-results:deliveries"
        | "routine-results:resend" => (),
        _ => return None,
    }
    Some((|| {
        let agent = input["agentId"]
            .as_str()
            .filter(|agent| !agent.is_empty())
            .ok_or(INVALID)?;
        if channel == "routine-results:resend" {
            let run = input["runId"]
                .as_str()
                .filter(|run| !run.is_empty())
                .ok_or(INVALID)?;
            let result = resend(&ob.store, agent, run)?;
            crate::routines::changed(ob, agent);
            return Ok(result);
        }
        let routine = input["routineId"]
            .as_str()
            .filter(|routine| !routine.is_empty())
            .ok_or(INVALID)?;
        crate::routines::get(&ob.store, agent, routine).ok_or("This routine no longer exists.")?;
        match channel {
            "routine-results:destination" => {
                routine_destination(&ob.store.db(), routine).map_err(database_error)
            }
            "routine-results:deliveries" => deliveries(&ob.store, agent, routine),
            _ => {
                let choice = input.get("destination").ok_or(INVALID)?;
                let result = set_destination(&ob.store, DISCORD_API, agent, routine, choice)?;
                crate::routines::changed(ob, agent);
                Ok(result)
            }
        }
    })())
}

struct Job {
    id: String,
    destination: Destination,
    reply: Option<String>,
    body: String,
    next: usize,
    parent: Option<String>,
}

fn claim(store: &Store, id: &str) -> rusqlite::Result<Option<Job>> {
    store.db().query_row(
        "UPDATE messaging_discord_results SET status = 'sending', attempts = attempts + 1, updated_at = ?1
         WHERE id = ?2 AND status = 'pending' AND body IS NOT NULL
         RETURNING id, connection_id, bot_id, connection_name, place_id, place_name, reply_to, body, next_chunk, latest_post",
        params![now_ms(), id], |row| Ok(Job {
            id: row.get(0)?, destination: Destination::read(row, 1)?, reply: row.get(6)?, body: row.get(7)?,
            next: row.get::<_, u32>(8)? as usize, parent: row.get(9)?,
        }),
    ).optional()
}

fn token(store: &Store, id: &str) -> Option<String> {
    let encrypted: String = store.db().query_row(
        "SELECT w.credential FROM messaging_discord_results j
         JOIN messaging_discord_workspaces w ON w.workspace_id = j.connection_id AND w.bot_user_id = j.bot_id
         LEFT JOIN messaging_discord_controls c ON c.workspace_id = w.workspace_id
         WHERE j.id = ? AND j.status = 'sending' AND w.credential IS NOT NULL AND COALESCE(c.enabled, 1) = 1
           AND (j.routine_id IS NULL OR EXISTS (
             SELECT 1 FROM messaging_discord_routine_destinations d
             JOIN routines r ON r.id = d.routine_id
             JOIN routine_runs rr ON rr.id = j.run_id AND rr.routine_id = d.routine_id
             WHERE d.routine_id = j.routine_id AND r.agent_id = j.agent_id AND rr.agent_id = j.agent_id
               AND d.connection_id = j.connection_id AND d.place_id = j.place_id AND d.bot_id = j.bot_id
           ))",
        [id], |row| row.get(0),
    ).ok()?;
    crate::secret::unprotect(&encrypted)
}

fn finish(store: &Store, id: &str, status: &str, reason: Option<&str>) -> rusqlite::Result<()> {
    let now = now_ms();
    store.db().execute(
        "UPDATE messaging_discord_results SET status = ?1, reason = ?2, updated_at = ?3,
          sent_at = CASE WHEN ?1 = 'sent' THEN ?3 ELSE sent_at END,
          body = CASE WHEN ?1 = 'sent' THEN NULL ELSE body END
         WHERE id = ?4 AND status = 'sending'",
        params![status, reason, now, id],
    )?;
    Ok(())
}

fn send(store: &Store, api: &str, id: &str, stopped: impl Fn() -> bool) -> Result<(), String> {
    let Some(job) = claim(store, id).map_err(database_error)? else {
        return Ok(());
    };
    let mut parent = job.parent.or(job.reply);
    for (index, chunk) in post::chunks(&job.body).enumerate().skip(job.next) {
        let result = post::message(
            api,
            post::Target {
                workspace: &job.destination.connection,
                channel: &job.destination.place,
                parent: parent.as_deref(),
            },
            &job.id,
            index,
            chunk,
            || {
                if stopped() {
                    None
                } else {
                    token(store, &job.id)
                }
            },
        );
        match result {
            Ok(message) => {
                let updated = store.db().execute(
                    "UPDATE messaging_discord_results SET latest_post = ?1, next_chunk = ?2, updated_at = ?3
                     WHERE id = ?4 AND status = 'sending'",
                    params![message, index as i64 + 1, now_ms(), id],
                );
                if !matches!(updated, Ok(1)) {
                    let _ = finish(store, id, "uncertain", Some("send-failed"));
                    return Err(UNCERTAIN.into());
                }
                parent = Some(message);
            }
            Err(failure) => {
                let (state, reason, message) = match failure {
                    post::Failure::Connection if stopped() => {
                        ("failed", "stopped", "The Discord delivery was stopped.")
                    }
                    post::Failure::Connection => ("failed", "connection-gone", CONNECTION_OFF),
                    post::Failure::Refused => ("failed", "refused", "Discord refused the result."),
                    post::Failure::Uncertain => ("uncertain", "send-failed", UNCERTAIN),
                };
                finish(store, id, state, Some(reason)).map_err(database_error)?;
                return Err(message.into());
            }
        }
    }
    finish(store, id, "sent", None).map_err(database_error)
}

pub(crate) struct WorkflowDestination {
    pub connection: String,
    pub channel: String,
    pub reply: Option<String>,
}

pub(crate) fn protect_workflow_retry(store: &Store, id: &str) -> Result<(), String> {
    let unsafe_to_replace = store
        .db()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM messaging_discord_results WHERE id = ?
           AND (status IN ('sending', 'sent', 'uncertain') OR next_chunk > 0))",
            [id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(database_error)?;
    if unsafe_to_replace {
        Err(UNCERTAIN.into())
    } else {
        Ok(())
    }
}

pub(crate) fn workflow(
    store: &Store,
    id: &str,
    target: &WorkflowDestination,
    body: &str,
    cancel: &crate::proc::Cancel,
) -> Result<(), String> {
    workflow_with_api(store, DISCORD_API, id, target, body, || {
        cancel.is_cancelled()
    })
}

fn workflow_with_api(
    store: &Store,
    api: &str,
    id: &str,
    target: &WorkflowDestination,
    body: &str,
    stopped: impl Fn() -> bool,
) -> Result<(), String> {
    let _guard = SEND.lock().unwrap_or_else(|e| e.into_inner());
    if stopped() {
        return Err("The Discord delivery was stopped.".into());
    }
    let saved = store.db().query_row(
        "SELECT status, connection_id, place_id, reply_to FROM messaging_discord_results WHERE id = ?",
        [id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?)),
    ).optional().map_err(database_error)?;
    match saved {
        Some((status, guild, channel, reply)) => {
            if guild != target.connection || channel != target.channel || reply != target.reply {
                return Err("This workflow already recorded a Discord delivery for a different destination.".into());
            }
            match status.as_str() {
                "sent" => return Ok(()),
                "uncertain" | "sending" => return Err(UNCERTAIN.into()),
                "failed" => {
                    store.db().execute(
                        "UPDATE messaging_discord_results SET status = 'pending', reason = NULL, updated_at = ?1 WHERE id = ?2 AND status = 'failed'",
                        params![now_ms(), id],
                    ).map_err(database_error)?;
                }
                _ => (),
            }
        }
        None => {
            let destination =
                check_workflow_destination(store, api, target).ok_or(CONNECTION_OFF)?;
            store.db().execute(
                "INSERT INTO messaging_discord_results
                 (id, connection_id, bot_id, connection_name, place_id, place_name, reply_to, body, status, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9)",
                params![id, destination.connection, destination.bot, destination.connection_name,
                    destination.place, destination.place_name, target.reply, body, now_ms()],
            ).map_err(database_error)?;
        }
    }
    send(store, api, id, stopped)
}

fn check_workflow_destination(
    store: &Store,
    api: &str,
    output: &WorkflowDestination,
) -> Option<Destination> {
    let guild = &output.connection;
    let channel = &output.channel;
    if !snowflake(guild)
        || !snowflake(channel)
        || output.reply.as_deref().is_some_and(|id| !snowflake(id))
    {
        return None;
    }
    let (connection_name, bot, token) = connection(store, guild)?;
    let target = discord_get(api, &format!("/channels/{channel}"), &token)?;
    let kind = target["type"].as_u64()?;
    if target["id"] != *channel
        || target["guild_id"] != *guild
        || !(matches!(kind, 0 | 5) || (output.reply.is_some() && matches!(kind, 10..=12)))
    {
        return None;
    }
    Some(Destination {
        connection: guild.clone(),
        bot,
        connection_name,
        place: channel.clone(),
        place_name: crate::js::slice(target["name"].as_str()?, 256),
    })
}

fn recover(store: &Store) -> rusqlite::Result<()> {
    store.db().execute(
        "UPDATE messaging_discord_results SET status = 'uncertain', reason = 'restart', updated_at = ?
         WHERE status = 'sending'",
        [now_ms()],
    )?;
    Ok(())
}

pub(crate) fn start(ob: Arc<Ob>) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    telegram_delivery::start(ob.clone());
    let _ = recover(&ob.store);
    std::thread::spawn(move || {
        loop {
            let next = ob
                .store
                .db()
                .query_row(
                    "SELECT id, agent_id FROM messaging_discord_results
             WHERE status = 'pending' AND agent_id IS NOT NULL ORDER BY updated_at, id LIMIT 1",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional();
            if let Ok(Some((id, agent))) = next {
                {
                    let _guard = SEND.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = send(&ob.store, DISCORD_API, &id, || false);
                }
                crate::routines::changed(&ob, &agent);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn fixture() -> (Store, Run, Destination) {
        let store = Store::memory();
        let encrypted =
            crate::secret::protect("synthetic-result-token").unwrap_or_else(|| "fixture".into());
        store.db().execute(
            "INSERT INTO messaging_discord_workspaces VALUES ('42', 'Fixture guild', '31', ?, 0)",
            [encrypted],
        ).unwrap();
        store.db().execute_batch(
            "INSERT INTO routines
               (id, agent_id, name, instruction, active, timezone, limit_policy, missed_policy,
                created_at, updated_at, trigger_id, schedule_json, next_run_at, trigger_created_at, trigger_updated_at)
             VALUES ('routine', 'agent-a', 'Fixture', 'Run it', 1, 'UTC', 'skip', 'skip',
                     '2026-01-01', '2026-01-01', 'trigger', '{}', '2026-01-01', '2026-01-01', '2026-01-01');
             INSERT INTO routine_runs
               (id, routine_id, agent_id, kind, scheduled_for, routine_name, instruction, status, created_at, updated_at)
             VALUES ('run', 'routine', 'agent-a', 'test', '2026-01-01', 'Fixture', 'Run it',
                     'running', '2026-01-01', '2026-01-01');",
        ).unwrap();
        let run = crate::routines::run_by_id(&store, "run").unwrap();
        let target = Destination {
            connection: "42".into(),
            bot: "31".into(),
            connection_name: "Fixture guild".into(),
            place: "51".into(),
            place_name: "#results".into(),
        };
        (store, run, target)
    }

    #[test]
    fn persists_the_owned_choice_and_deduplicates_the_same_routine_run() {
        let (store, run, target) = fixture();
        assert!(
            save_destination(&store, "agent-b", "routine", Some(Choice::Discord(&target))).is_err()
        );
        assert!(chosen(&store.db(), "routine").unwrap().is_none());
        assert_eq!(
            save_destination(&store, "agent-a", "routine", Some(Choice::Discord(&target))).unwrap(),
            target.value()
        );
        assert_eq!(
            chosen(&store.db(), "routine").unwrap().unwrap().value(),
            target.value()
        );
        queue_routine(&store.db(), &run, Some("[[no-update]]")).unwrap();
        assert_eq!(deliveries(&store, "agent-a", "routine").unwrap(), json!([]));
        queue_routine(&store.db(), &run, Some("first answer")).unwrap();
        queue_routine(&store.db(), &run, Some("duplicate answer")).unwrap();
        assert_eq!(
            deliveries(&store, "agent-a", "routine")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(deliveries(&store, "agent-b", "routine").unwrap(), json!([]));
        assert!(resend(&store, "agent-b", "run").is_err());
        let first = claim(&store, "routine:run").unwrap().unwrap();
        assert_eq!(first.body, "**Fixture**\n\nfirst answer");
        assert!(claim(&store, "routine:run").unwrap().is_none());
        recover(&store).unwrap();
        assert_eq!(resend(&store, "agent-a", "run"), Err(UNCERTAIN.into()));
        assert_eq!(
            deliveries(&store, "agent-a", "routine").unwrap()[0]["reason"],
            "restart"
        );
    }

    #[test]
    fn changing_a_destination_cancels_the_pending_snapshot() {
        let (store, run, target) = fixture();
        save_destination(&store, "agent-a", "routine", Some(Choice::Discord(&target))).unwrap();
        queue_routine(&store.db(), &run, Some("one answer")).unwrap();
        save_destination(&store, "agent-a", "routine", None).unwrap();
        assert!(claim(&store, "routine:run").unwrap().is_none());
        assert_eq!(
            deliveries(&store, "agent-a", "routine").unwrap()[0]["reason"],
            "stopped"
        );
        assert!(resend(&store, "agent-a", "run").is_err());
    }

    const OFFLINE_API: &str = "http://127.0.0.1:1";

    pub(super) fn register_telegram(store: &Store) {
        store
            .db()
            .execute_batch(
                "INSERT INTO messaging_telegram_chats
                (workspace_id, name, bot_user_id, enabled, disconnected, created_at) VALUES
              ('-101', 'Fixture group', '31', 1, 0, 1),
              ('42', 'Fixture direct chat', '32', 1, 0, 2),
              ('-103', 'Paused group', '31', 0, 0, 3),
              ('-104', 'Disconnected group', '31', 0, 1, 4),
              ('-105', 'Unverified group', NULL, 1, 0, 5);",
            )
            .unwrap();
    }

    pub(super) fn telegram_choice(connection: &str, place: &str) -> Value {
        json!({"connectionId": connection, "placeId": place, "placeName": "Client label"})
    }

    #[test]
    fn options_offer_only_verified_telegram_chats_with_distinct_connection_ids() {
        let store = Store::memory();
        register_telegram(&store);
        assert_eq!(
            options(&store, OFFLINE_API).unwrap(),
            json!([
                {"connectionId": "telegram:-101:31", "platform": "telegram", "connectionName": "Fixture group",
                 "places": [{"id": "-101", "name": "Fixture group"}], "placesFailed": false},
                {"connectionId": "telegram:42:32", "platform": "telegram", "connectionName": "Fixture direct chat",
                 "places": [{"id": "42", "name": "Fixture direct chat"}], "placesFailed": false},
            ])
        );
    }

    #[test]
    fn telegram_choice_requires_the_owned_routine_and_the_active_chat_and_bot() {
        let (store, _, _) = fixture();
        register_telegram(&store);
        let set = |agent, choice| set_destination(&store, OFFLINE_API, agent, "routine", &choice);
        let group = telegram_choice("telegram:-101:31", "-101");
        assert!(set("agent-b", group.clone()).is_err());
        for (connection, place) in [
            ("telegram:-101:31", "42"),
            ("telegram:-101:31", "t7"),
            ("telegram:-101:32", "-101"),
            ("telegram:-103:31", "-103"),
            ("telegram:-104:31", "-104"),
            ("telegram:-105:31", "-105"),
        ] {
            assert_eq!(
                set("agent-a", telegram_choice(connection, place)),
                Err(CONNECTION_OFF.into())
            );
        }
        assert_eq!(
            routine_destination(&store.db(), "routine").unwrap(),
            Value::Null
        );
        let saved = set("agent-a", group.clone()).unwrap();
        assert_eq!(saved["placeName"], "Fixture group");
        assert_eq!(saved["connectionId"], "telegram:-101:31");
        assert_eq!(saved["placeId"], "-101");
        store.db().execute("UPDATE messaging_telegram_chats SET bot_user_id = '33' WHERE workspace_id = '-101'", []).unwrap();
        assert_eq!(set("agent-a", group), Err(CONNECTION_OFF.into()));
        assert_eq!(routine_destination(&store.db(), "routine").unwrap(), saved);
        assert_eq!(
            set("agent-a", telegram_choice("telegram:-101:33", "-101")).unwrap()["connectionId"],
            "telegram:-101:33"
        );
        assert_eq!(set("agent-a", Value::Null).unwrap(), Value::Null);
        assert_eq!(
            routine_destination(&store.db(), "routine").unwrap(),
            Value::Null
        );
    }

    #[test]
    fn switching_platforms_keeps_previous_runs_on_their_original_destination() {
        let (store, run, discord) = fixture();
        register_telegram(&store);
        store.db().execute_batch(
            "INSERT INTO messaging_telegram_messages (chat_id, bot_id, message_id, thread_key, lane_id)
             VALUES ('-101', '31', 87, 't7', 'fixture-lane');
             INSERT INTO messaging_telegram_replies (queue_id, chat_id, bot_id, message_id, state)
             VALUES (1, '-101', '31', 87, 'ready');",
        ).unwrap();
        let set_discord = || {
            save_destination(
                &store,
                "agent-a",
                "routine",
                Some(Choice::Discord(&discord)),
            )
        };
        let set_telegram =
            |choice| set_destination(&store, OFFLINE_API, "agent-a", "routine", &choice);
        set_discord().unwrap();
        queue_routine(&store.db(), &run, Some("Discord answer")).unwrap();
        assert!(set_telegram(telegram_choice("telegram:-101:31", "42")).is_err());
        assert_eq!(
            routine_destination(&store.db(), "routine").unwrap(),
            discord.value()
        );
        assert_eq!(
            deliveries(&store, "agent-a", "routine").unwrap()[0]["status"],
            "pending"
        );

        let saved = set_telegram(telegram_choice("telegram:42:32", "42")).unwrap();
        assert_eq!(routine_destination(&store.db(), "routine").unwrap(), saved);
        assert_eq!(
            deliveries(&store, "agent-a", "routine").unwrap()[0]["reason"],
            "stopped"
        );
        assert!(resend(&store, "agent-a", "run").is_err());
        queue_routine(&store.db(), &run, Some("Telegram answer")).unwrap();
        assert_eq!(
            deliveries(&store, "agent-a", "routine")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let telegram_run = another_run(&store, "telegram-run", "routine");
        queue_routine(&store.db(), &telegram_run, Some("Telegram answer")).unwrap();

        set_discord().unwrap();
        assert_eq!(
            routine_destination(&store.db(), "routine").unwrap(),
            discord.value()
        );
        assert!(telegram::chosen(&store.db(), "routine").unwrap().is_none());
        queue_routine(&store.db(), &telegram_run, Some("Duplicate Discord answer")).unwrap();
        let discord_run = another_run(&store, "discord-run", "routine");
        queue_routine(&store.db(), &discord_run, Some("New Discord answer")).unwrap();
        let history = deliveries(&store, "agent-a", "routine").unwrap();
        let history = history.as_array().unwrap();
        assert_eq!(history.len(), 3);
        assert!(history.iter().any(|item| item["runId"] == "telegram-run"
            && item["status"] == "failed"
            && item["reason"] == "stopped"
            && item["destination"]["platform"] == "telegram"));
        assert!(history.iter().any(|item| item["runId"] == "discord-run"
            && item["status"] == "pending"
            && item["destination"]["platform"] == "discord"));
        let origin: (String, String, i64, String, String) = store.db().query_row(
            "SELECT chat_id, bot_id, message_id, thread_key, state FROM messaging_telegram_messages
             JOIN messaging_telegram_replies USING (chat_id, bot_id, message_id)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        ).unwrap();
        assert_eq!(
            origin,
            ("-101".into(), "31".into(), 87, "t7".into(), "ready".into())
        );
    }

    pub(super) fn another_run(store: &Store, id: &str, routine: &str) -> Run {
        store.db().execute(
            "INSERT INTO routine_runs
               (id, routine_id, agent_id, kind, scheduled_for, routine_name, instruction, status, created_at, updated_at)
             SELECT ?1, id, agent_id, 'test', '2026-01-01', name, instruction, 'succeeded', '2026-01-01', '2026-01-01'
             FROM routines WHERE id = ?2",
            params![id, routine],
        ).unwrap();
        crate::routines::run_by_id(store, id).unwrap()
    }

    #[cfg(windows)]
    struct Request<'a> {
        method: &'a str,
        path: &'a str,
        parent: Option<&'a str>,
        status: u16,
        response: Value,
    }

    #[cfg(windows)]
    fn http_fixture(requests: Vec<Request<'static>>) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/api/v10", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for expected in requests {
                let deadline = std::time::Instant::now() + Duration::from_secs(8);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                std::time::Instant::now() < deadline,
                                "no request for {}",
                                expected.path
                            );
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("{error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(
                    line.trim_end(),
                    format!("{} /api/v10{} HTTP/1.1", expected.method, expected.path)
                );
                let mut length = 0;
                let mut authorized = false;
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        if key.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                        if key.eq_ignore_ascii_case("authorization") {
                            authorized = value.trim() == "Bot synthetic-result-token";
                        }
                    }
                }
                assert!(authorized);
                if expected.method == "POST" {
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(
                        body["message_reference"]["message_id"].as_str(),
                        expected.parent
                    );
                    assert_eq!(
                        body["allowed_mentions"],
                        json!({"parse": [], "replied_user": false})
                    );
                    assert_eq!(body["enforce_nonce"], true);
                    assert!(body["content"].as_str().unwrap().encode_utf16().count() <= 2_000);
                }
                let body = expected.response.to_string();
                write!(stream, "HTTP/1.1 {} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", expected.status, body.len()).unwrap();
            }
        });
        (url, server)
    }

    #[cfg(windows)]
    #[test]
    fn a_confirmed_partial_routine_result_resumes_after_the_last_post() {
        let (store, run, target) = fixture();
        save_destination(&store, "agent-a", "routine", Some(Choice::Discord(&target))).unwrap();
        queue_routine(&store.db(), &run, Some(&"x".repeat(2_100))).unwrap();
        let (api, server) = http_fixture(vec![
            Request {
                method: "POST",
                path: "/channels/51/messages",
                parent: None,
                status: 200,
                response: json!({"id": "101"}),
            },
            Request {
                method: "POST",
                path: "/channels/51/messages",
                parent: Some("101"),
                status: 403,
                response: json!({}),
            },
            Request {
                method: "POST",
                path: "/channels/51/messages",
                parent: Some("101"),
                status: 200,
                response: json!({"id": "102"}),
            },
        ]);
        assert!(send(&store, &api, "routine:run", || false).is_err());
        assert_eq!(
            deliveries(&store, "agent-a", "routine").unwrap()[0]["status"],
            "failed"
        );
        resend(&store, "agent-a", "run").unwrap();
        send(&store, &api, "routine:run", || false).unwrap();
        resend(&store, "agent-a", "run").unwrap();
        assert!(claim(&store, "routine:run").unwrap().is_none());
        assert_eq!(
            deliveries(&store, "agent-a", "routine").unwrap()[0]["status"],
            "sent"
        );
        server.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_workflow_reuses_a_posted_output_and_rejects_a_channel_from_another_guild() {
        let (store, _, _) = fixture();
        let (api, server) = http_fixture(vec![
            Request {
                method: "GET",
                path: "/channels/51",
                parent: None,
                status: 200,
                response: json!({"id": "51", "guild_id": "42", "type": 0, "name": "results"}),
            },
            Request {
                method: "POST",
                path: "/channels/51/messages",
                parent: Some("90"),
                status: 200,
                response: json!({"id": "101"}),
            },
            Request {
                method: "GET",
                path: "/channels/52",
                parent: None,
                status: 200,
                response: json!({"id": "52", "guild_id": "99", "type": 0, "name": "foreign"}),
            },
        ]);
        let mut target = WorkflowDestination {
            connection: "42".into(),
            channel: "51".into(),
            reply: Some("90".into()),
        };
        workflow_with_api(&store, &api, "workflow:one", &target, "first", || false).unwrap();
        workflow_with_api(&store, &api, "workflow:one", &target, "duplicate", || false).unwrap();
        target.channel = "52".into();
        assert!(
            workflow_with_api(&store, &api, "workflow:two", &target, "foreign", || false).is_err()
        );
        server.join().unwrap();
    }
}
