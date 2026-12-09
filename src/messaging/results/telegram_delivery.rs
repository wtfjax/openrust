//! Durable delivery of routine answers through the local Telegram connector.

use super::{CONNECTION_OFF, Run, Store, database_error, now_ms};
use crate::messaging::telegram::{
    replies::{Failure, Part, Transport, encode_parts},
    routine_destinations,
    transport::Loopback,
};
use crate::ob::Ob;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{sync::Arc, time::Duration};

const LIFETIME_MS: i64 = 24 * 60 * 60 * 1_000;
const PAUSE_POLL_MS: i64 = 2_000;
const UNCERTAIN: &str =
    "Telegram may already have received this result. Check the chat before posting it again.";

pub(super) fn queue(db: &Connection, run: &Run, text: &str, now: i64) -> rusqlite::Result<()> {
    let target = db
        .query_row(
            "SELECT d.chat_id, d.bot_id, d.chat_name
         FROM messaging_telegram_routine_destinations d JOIN routines r ON r.id = d.routine_id
         WHERE d.routine_id = ?1 AND r.agent_id = ?2
           AND NOT EXISTS (SELECT 1 FROM messaging_discord_results WHERE run_id = ?3)
           AND NOT EXISTS (SELECT 1 FROM messaging_telegram_results WHERE run_id = ?3)",
            params![run.routine_id, run.agent_id, run.id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((chat, bot, name)) = target else {
        return Ok(());
    };
    let parts = encode_parts(text)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    db.execute(
        "INSERT INTO messaging_telegram_results
           (run_id, routine_id, agent_id, chat_id, bot_id, chat_name, parts, status, retry_at, expires_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, ?8)
         ON CONFLICT(run_id) DO NOTHING",
        params![run.id, run.routine_id, run.agent_id, chat, bot, name, parts, now, now + LIFETIME_MS],
    )?;
    Ok(())
}

pub(super) fn stop_moved(db: &Connection, agent: &str, routine: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE messaging_telegram_results AS j SET status = 'failed', reason = 'stopped', updated_at = ?1
         WHERE routine_id = ?2 AND agent_id = ?3 AND status = 'pending'
           AND NOT EXISTS (
             SELECT 1 FROM messaging_telegram_routine_destinations d
             WHERE d.routine_id = j.routine_id AND d.chat_id = j.chat_id AND d.bot_id = j.bot_id)",
        params![now_ms(), routine, agent],
    )?;
    Ok(())
}

pub(in crate::messaging) fn stop_chat(db: &Connection, chat: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE messaging_telegram_results SET
           status = CASE WHEN status = 'sending' THEN 'uncertain' ELSE 'failed' END,
           reason = CASE WHEN status = 'sending' THEN 'stopped' ELSE 'connection-gone' END,
           updated_at = ?1
         WHERE chat_id = ?2 AND status IN ('pending', 'sending')",
        params![now_ms(), chat],
    )?;
    Ok(())
}

enum Availability {
    Ready,
    Paused,
    Unavailable(&'static str),
}

fn availability(
    db: &Connection,
    run: &str,
    chat: &str,
    bot: &str,
) -> rusqlite::Result<Availability> {
    let still_chosen = db.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM messaging_telegram_results j
            JOIN messaging_telegram_routine_destinations d USING (routine_id)
            JOIN routines r ON r.id = j.routine_id AND r.agent_id = j.agent_id
            JOIN routine_runs rr ON rr.id = j.run_id AND rr.routine_id = r.id AND rr.agent_id = r.agent_id
            WHERE j.run_id = ?1 AND d.bot_id = j.bot_id AND d.chat_id = j.chat_id
              AND rr.status <> 'cancelled'
         )",
        [run],
        |row| row.get::<_, bool>(0),
    )?;
    if !still_chosen {
        return Ok(Availability::Unavailable("stopped"));
    }
    Ok(match routine_destinations::enabled(db, chat, bot)? {
        Some(true) => Availability::Ready,
        Some(false) => Availability::Paused,
        None => Availability::Unavailable("connection-gone"),
    })
}

pub(super) fn resend(store: &Store, agent: &str, run: &str) -> Result<bool, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    let delivery = tx.query_row(
        "SELECT j.status, j.chat_id, j.bot_id FROM messaging_telegram_results j
         JOIN routine_runs rr ON rr.id = j.run_id AND rr.routine_id = j.routine_id AND rr.agent_id = j.agent_id
         WHERE j.run_id = ?1 AND j.agent_id = ?2",
        params![run, agent],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
    ).optional().map_err(database_error)?;
    let Some((status, chat, bot)) = delivery else {
        return Ok(false);
    };
    match status.as_str() {
        "uncertain" => return Err(UNCERTAIN.into()),
        "failed" => {
            if matches!(
                availability(&tx, run, &chat, &bot).map_err(database_error)?,
                Availability::Unavailable(_)
            ) {
                return Err(CONNECTION_OFF.into());
            }
            let now = now_ms();
            let changed = tx
                .execute(
                    "UPDATE messaging_telegram_results SET status = 'pending', reason = NULL,
                   attempts = 0, retry_at = ?1, updated_at = ?1, expires_at = ?2
                 WHERE run_id = ?3 AND status = 'failed' AND parts IS NOT NULL",
                    params![now, now + LIFETIME_MS, run],
                )
                .map_err(database_error)?;
            if changed == 0 {
                return Err(super::NO_DELIVERY.into());
            }
        }
        _ => (),
    }
    tx.commit().map_err(database_error)?;
    Ok(true)
}

struct Job {
    run: String,
    agent: String,
    chat: String,
    bot: String,
    parts: String,
    next: usize,
    attempts: u32,
    expires: i64,
}

fn finish(
    db: &Connection,
    run: &str,
    status: &str,
    reason: &str,
    now: i64,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE messaging_telegram_results SET status = ?1, reason = ?2, updated_at = ?3
         WHERE run_id = ?4 AND status IN ('pending', 'sending')",
        params![status, reason, now, run],
    )?;
    Ok(())
}

fn defer(db: &Connection, run: &str, until: i64) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE messaging_telegram_results SET status = 'pending', retry_at = ?1
         WHERE run_id = ?2 AND status IN ('pending', 'sending')",
        params![until, run],
    )?;
    Ok(())
}

fn prepare(db: &Connection, job: &Job, now: i64) -> rusqlite::Result<Availability> {
    let state = if job.expires <= now {
        Availability::Unavailable("expired")
    } else {
        availability(db, &job.run, &job.chat, &job.bot)?
    };
    match state {
        Availability::Ready => (),
        Availability::Paused => {
            defer(db, &job.run, now + PAUSE_POLL_MS)?;
        }
        Availability::Unavailable(reason) => {
            finish(db, &job.run, "failed", reason, now)?;
        }
    }
    Ok(state)
}

fn deliver_next(
    store: &Store,
    transport: Option<&dyn Transport>,
) -> rusqlite::Result<Option<String>> {
    let now = now_ms();
    let job = {
        let mut db = store.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = tx.query_row(
            "SELECT j.run_id, j.agent_id, j.chat_id, j.bot_id, j.parts, j.next_part, j.attempts, j.expires_at
             FROM messaging_telegram_results j
             WHERE j.status = 'pending' AND j.parts IS NOT NULL
               AND (j.expires_at <= ?1 OR (?2 AND j.retry_at <= ?1 AND NOT EXISTS (
                 SELECT 1 FROM messaging_telegram_results earlier
                 WHERE earlier.chat_id = j.chat_id AND earlier.bot_id = j.bot_id AND earlier.sequence < j.sequence
                   AND earlier.status IN ('pending', 'sending'))))
             ORDER BY j.sequence LIMIT 1",
            params![now, transport.is_some()],
            |row| Ok(Job {
                run: row.get(0)?, agent: row.get(1)?, chat: row.get(2)?, bot: row.get(3)?,
                parts: row.get(4)?, next: row.get::<_, u32>(5)? as usize,
                attempts: row.get(6)?, expires: row.get(7)?,
            }),
        ).optional()?;
        let Some(job) = job else {
            return Ok(None);
        };
        match prepare(&tx, &job, now)? {
            Availability::Ready => (),
            Availability::Paused => {
                tx.commit()?;
                return Ok(None);
            }
            Availability::Unavailable(_) => {
                tx.commit()?;
                return Ok(Some(job.agent));
            }
        }
        tx.execute(
            "UPDATE messaging_telegram_results SET status = 'sending', attempts = attempts + 1, updated_at = ?1
             WHERE run_id = ?2 AND status = 'pending'",
            params![now, job.run],
        )?;
        tx.commit()?;
        job
    };
    if let Some(transport) = transport {
        deliver(store, &job, transport)?;
    }
    Ok(Some(job.agent))
}

fn deliver(store: &Store, job: &Job, transport: &dyn Transport) -> rusqlite::Result<()> {
    let parts = serde_json::from_str::<Vec<String>>(&job.parts).unwrap_or_default();
    if job.next >= parts.len() {
        return finish(&store.db(), &job.run, "failed", "send-failed", now_ms());
    }
    for (index, text) in parts.iter().enumerate().skip(job.next) {
        {
            let db = store.db();
            let sending: bool = db.query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM messaging_telegram_results WHERE run_id = ? AND status = 'sending'
                 )",
                [&job.run],
                |row| row.get(0),
            )?;
            if !sending || !matches!(prepare(&db, job, now_ms())?, Availability::Ready) {
                return Ok(());
            }
        }
        let result = transport.send(&Part {
            idempotency_key: format!("telegram:routine:{}:{index}", job.run),
            chat_id: &job.chat,
            bot_id: &job.bot,
            reply_to_message_id: None,
            topic_id: None,
            text,
        });
        let now = now_ms();
        let db = store.db();
        match result {
            Ok(()) => {
                let done = index + 1 == parts.len();
                let changed = db.execute(
                    "UPDATE messaging_telegram_results SET
                       next_part = ?1, updated_at = ?2,
                       status = CASE WHEN ?3 THEN 'sent' ELSE 'sending' END,
                       sent_at = CASE WHEN ?3 THEN ?2 ELSE sent_at END,
                       parts = CASE WHEN ?3 THEN NULL ELSE parts END
                     WHERE run_id = ?4 AND status = 'sending' AND next_part = ?5",
                    params![index as i64 + 1, now, done, job.run, index as i64],
                )?;
                if changed != 1 {
                    return finish(&db, &job.run, "uncertain", "send-failed", now);
                }
            }
            Err(Failure::Retry) => {
                let delay = (60_000_i64 << job.attempts.min(4)).min(15 * 60_000);
                return if now + delay < job.expires {
                    defer(&db, &job.run, now + delay)
                } else {
                    finish(&db, &job.run, "failed", "expired", now)
                };
            }
            Err(Failure::Refused) => return finish(&db, &job.run, "failed", "refused", now),
            Err(Failure::Uncertain) => {
                return finish(&db, &job.run, "uncertain", "send-failed", now);
            }
        }
    }
    Ok(())
}

fn recover(store: &Store) -> rusqlite::Result<Vec<String>> {
    let db = store.db();
    let mut statement = db.prepare(
        "UPDATE messaging_telegram_results SET status = 'uncertain', reason = 'restart', updated_at = ?1
         WHERE status = 'sending' RETURNING agent_id",
    )?;
    statement.query_map([now_ms()], |row| row.get(0))?.collect()
}

pub(super) fn start(ob: Arc<Ob>) {
    let transport = Loopback::configured();
    std::thread::spawn(move || {
        let mut needs_recovery = true;
        loop {
            if needs_recovery {
                if let Ok(agents) = recover(&ob.store) {
                    for agent in agents {
                        crate::routines::changed(&ob, &agent);
                    }
                    needs_recovery = false;
                }
            }
            if !needs_recovery {
                match deliver_next(
                    &ob.store,
                    transport.as_ref().map(|port| port as &dyn Transport),
                ) {
                    Ok(Some(agent)) => crate::routines::changed(&ob, &agent),
                    Ok(None) => (),
                    Err(_) => needs_recovery = true,
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

#[cfg(test)]
mod tests;
