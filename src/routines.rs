//! Agent routines, ported from OpenBot's routine store and scheduler
//! (src/backend/routine-store.ts, src/backend/agent/routine-scheduler.ts) and
//! their IPC handlers (src/main/ipc/routine-handlers.ts). A routine sends its
//! instruction to its agent on a schedule; each send is a run with a status
//! (queued, running, succeeded, failed, interrupted, cancelled) and a line in
//! the agent's chat. Missed occurrences while OpenRust was closed are recorded
//! as skipped runs, or run once, as the routine's missed policy says.

use crate::ob::Ob;
use crate::schedule::{self, iso, parse_instant};
use crate::store::{Store, now_ms};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const ROUTINE_LIMIT: i64 = 64;
const NAME_LIMIT: usize = 80;
const INSTRUCTION_LIMIT: usize = 100_000;
const RUNS_PAGE: i64 = 100;
const CALENDAR_DAYS: i64 = 44;
pub(crate) const MISSED_WALK_LIMIT: i64 = 999 + 1;
const HOUR_MS: i64 = 3_600_000;

const GONE: &str = "This routine no longer exists.";
const NAME_REQUIRED: &str = "A routine name is required.";
const NAME_TOO_LONG: &str = "The routine name is too long.";
const INSTRUCTION_REQUIRED: &str = "A routine instruction is required.";
const INSTRUCTION_TOO_LONG: &str = "The routine instruction is too long.";
const CHECK_SCRIPT_INVALID: &str =
    "The check script must be the name of a file in the agent's scripts folder.";
const FAILED_NO_REASON: &str = "The run stopped with an error, but no reason came with it. Open the run to see what the agent did.";
pub(crate) const SKIPPED_RUN_OPEN: &str = "Skipped: the last run had not finished";

const EVENT_ROLE: &str = "event";
pub const ROUTINE_ROLE: &str = "routine";
/// `isNoUpdateAnswer` (routine-quiet-runs.ts).
pub fn is_no_update(text: &str) -> bool {
    let answer = text.trim();
    answer == "[[no-update]]" || answer.to_lowercase() == "[silent]"
}

/// `quietRoutineRun`: scheduled, script and webhook runs may stay quiet; a Test run always reports.
pub fn quiet_run(store: &Store, run_id: &str) -> bool {
    run(store, run_id).is_some_and(|r| {
        r.kind == "scheduled" || matches!(r.source.as_deref(), Some("script" | "webhook"))
    })
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

// ---- rows --------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Routine {
    pub id: String,
    pub agent_id: String,
    pub name: String,
    pub instruction: String,
    pub active: bool,
    pub timezone: String,
    pub limit_policy: String,
    pub missed_policy: String,
    pub run_in: String,
    pub check_script: Option<String>,
    pub paused_by_run: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub trigger_id: String,
    pub schedule: Value,
    pub next_run_at: String,
    pub trigger_created_at: String,
    pub trigger_updated_at: String,
}

const ROUTINE_COLS: &str = "id, agent_id, name, instruction, active, timezone, limit_policy, missed_policy, run_in, \
    check_script, paused_by_run, created_at, updated_at, trigger_id, schedule_json, next_run_at, trigger_created_at, trigger_updated_at";

fn row_routine(r: &Row) -> rusqlite::Result<Routine> {
    Ok(Routine {
        id: r.get(0)?,
        agent_id: r.get(1)?,
        name: r.get(2)?,
        instruction: r.get(3)?,
        active: r.get::<_, i64>(4)? != 0,
        timezone: r.get(5)?,
        limit_policy: r.get(6)?,
        missed_policy: r.get(7)?,
        run_in: r.get(8)?,
        check_script: r.get(9)?,
        paused_by_run: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
        trigger_id: r.get(13)?,
        schedule: serde_json::from_str(&r.get::<_, String>(14)?).unwrap_or(Value::Null),
        next_run_at: r.get(15)?,
        trigger_created_at: r.get(16)?,
        trigger_updated_at: r.get(17)?,
    })
}

impl Routine {
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "id": self.id,
            "agentId": self.agent_id,
            "name": self.name,
            "instruction": self.instruction,
            "active": self.active,
            "timezone": self.timezone,
            "trigger": {
                "id": self.trigger_id,
                "routineId": self.id,
                "schedule": self.schedule,
                "nextRunAt": self.next_run_at,
                "createdAt": self.trigger_created_at,
                "updatedAt": self.trigger_updated_at,
            },
            "limitPolicy": self.limit_policy,
            "missedPolicy": self.missed_policy,
            "runIn": self.run_in,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        });
        if let Some(s) = &self.check_script {
            v["checkScript"] = json!(s);
        }
        if let Some(at) = &self.paused_by_run {
            v["pausedByRun"] = json!({ "scheduledFor": at });
        }
        v
    }
}

#[derive(Clone, Debug)]
pub struct Run {
    pub id: String,
    pub routine_id: String,
    pub agent_id: String,
    pub trigger_id: Option<String>,
    pub kind: String,
    pub source: Option<String>,
    pub scheduled_for: String,
    pub routine_name: String,
    pub instruction: String,
    pub status: String,
    pub error: Option<String>,
    pub missed_count: Option<i64>,
    pub missed_until: Option<String>,
    pub delivery_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

const RUN_COLS: &str = "id, routine_id, agent_id, trigger_id, kind, source, scheduled_for, routine_name, instruction, \
    status, error, missed_count, missed_until, delivery_id, created_at, updated_at";

fn row_run(r: &Row) -> rusqlite::Result<Run> {
    Ok(Run {
        id: r.get(0)?,
        routine_id: r.get(1)?,
        agent_id: r.get(2)?,
        trigger_id: r.get(3)?,
        kind: r.get(4)?,
        source: r.get(5)?,
        scheduled_for: r.get(6)?,
        routine_name: r.get(7)?,
        instruction: r.get(8)?,
        status: r.get(9)?,
        error: r.get(10)?,
        missed_count: r.get(11)?,
        missed_until: r.get(12)?,
        delivery_id: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
    })
}

impl Run {
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "id": self.id,
            "routineId": self.routine_id,
            "agentId": self.agent_id,
            "triggerId": self.trigger_id,
            "kind": self.kind,
            "scheduledFor": self.scheduled_for,
            "routineName": self.routine_name,
            "instruction": self.instruction,
            "status": self.status,
            "error": self.error,
            "deliveryId": self.delivery_id,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        });
        if let Some(s) = &self.source {
            v["source"] = json!(s);
        }
        if let Some(count) = self.missed_count {
            v["missed"] = json!({ "count": count, "until": self.missed_until });
        }
        v
    }

    fn active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "queued" | "running" | "needs-attention"
        )
    }
}

// ---- queries -----------------------------------------------------------------

pub fn list(store: &Store, agent_id: &str) -> Vec<Routine> {
    let db = store.db();
    let mut st = db
        .prepare(&format!(
            "SELECT {ROUTINE_COLS} FROM routines WHERE agent_id=?1 ORDER BY updated_at DESC, id"
        ))
        .unwrap();
    st.query_map([agent_id], row_routine)
        .map(|r| r.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

pub fn get(store: &Store, agent_id: &str, routine_id: &str) -> Option<Routine> {
    get_in(&store.db(), agent_id, routine_id).ok().flatten()
}

fn get_in(db: &Connection, agent_id: &str, routine_id: &str) -> rusqlite::Result<Option<Routine>> {
    db.query_row(
        &format!("SELECT {ROUTINE_COLS} FROM routines WHERE id=?1 AND agent_id=?2"),
        [routine_id, agent_id],
        row_routine,
    )
    .optional()
}

fn all_active(store: &Store) -> Vec<Routine> {
    let db = store.db();
    let mut st = db
        .prepare(&format!(
            "SELECT {ROUTINE_COLS} FROM routines WHERE active=1"
        ))
        .unwrap();
    st.query_map([], row_routine)
        .map(|r| r.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

fn runs_where(store: &Store, condition: &str, args: &[&dyn rusqlite::ToSql]) -> Vec<Run> {
    let db = store.db();
    let mut st = db
        .prepare(&format!(
            "SELECT {RUN_COLS} FROM routine_runs WHERE {condition}"
        ))
        .unwrap();
    st.query_map(args, row_run)
        .map(|r| r.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

pub fn list_runs(
    store: &Store,
    agent_id: &str,
    routine_id: &str,
    limit: i64,
    with_skipped: bool,
) -> Vec<Run> {
    let limit = limit.clamp(1, RUNS_PAGE);
    let skipped = if with_skipped {
        ""
    } else {
        " AND missed_count IS NULL"
    };
    runs_where(
        store,
        &format!(
            "routine_id=?1 AND agent_id=?2{skipped} ORDER BY created_at DESC, id DESC LIMIT ?3"
        ),
        &[&routine_id, &agent_id, &limit],
    )
}

fn active_runs(store: &Store, agent_id: &str, routine_id: &str) -> Vec<Run> {
    runs_where(
        store,
        "routine_id=?1 AND agent_id=?2 AND status IN ('queued','running','needs-attention') ORDER BY created_at, id",
        &[&routine_id, &agent_id],
    )
}

pub fn run_by_id(store: &Store, run_id: &str) -> Option<Run> {
    run(store, run_id)
}

fn run(store: &Store, run_id: &str) -> Option<Run> {
    runs_where(store, "id=?1", &[&run_id]).into_iter().next()
}

pub fn run_for_delivery(store: &Store, delivery_id: &str) -> Option<Run> {
    runs_where(
        store,
        "delivery_id=?1 ORDER BY created_at DESC LIMIT 1",
        &[&delivery_id],
    )
    .into_iter()
    .next()
}

/// `#latestScheduledRun`.
fn latest_scheduled_run(store: &Store, trigger_id: &str, from: &str) -> Option<String> {
    store
        .db()
        .query_row(
            "SELECT MAX(scheduled_for) FROM routine_runs WHERE trigger_id=?1 AND kind='scheduled' AND scheduled_for >= ?2",
            [trigger_id, from],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
}

// ---- writes ------------------------------------------------------------------

fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn create_run(
    store: &Store,
    r: &Routine,
    trigger_id: Option<&str>,
    start: &str,
    scheduled_for: &str,
    instruction: &str,
) -> Run {
    let id = new_uuid();
    let now = iso(now_ms());
    let (kind, source) = match start {
        "scheduled" => ("scheduled", None),
        other => ("manual", Some(other)),
    };
    let _ = store.db().execute(
        &format!("INSERT INTO routine_runs ({RUN_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'queued',NULL,NULL,NULL,NULL,?10,?10)"),
        params![id, r.id, r.agent_id, trigger_id, kind, source, scheduled_for, r.name, instruction, now],
    );
    run(store, &id).expect("routine run just inserted")
}

fn set_run_status(store: &Store, run_id: &str, status: &str, error: Option<&str>) -> Option<Run> {
    let _ = store.db().execute(
        "UPDATE routine_runs SET status=?1, error=?2, updated_at=?3 WHERE id=?4",
        params![status, error, iso(now_ms()), run_id],
    );
    run(store, run_id)
}

fn advance_trigger(store: &Store, routine_id: &str, next: &str) {
    let _ = store.db().execute(
        "UPDATE routines SET next_run_at=?1, trigger_updated_at=?2 WHERE id=?3",
        params![next, iso(now_ms()), routine_id],
    );
}

fn complete_trigger(store: &Store, routine_id: &str) {
    let _ = store.db().execute(
        "UPDATE routines SET active=0, updated_at=?1 WHERE id=?2",
        params![iso(now_ms()), routine_id],
    );
}

/// `#recordMissed`: one cancelled run row for `count` skipped occurrences.
fn record_missed(
    store: &Store,
    r: &Routine,
    first: i64,
    until: i64,
    count: i64,
    next: Option<i64>,
    reason: Option<&str>,
) {
    let now = iso(now_ms());
    let until = (count > 1).then(|| iso(until));
    let _ = store.db().execute(
        &format!("INSERT INTO routine_runs ({RUN_COLS}) VALUES (?1,?2,?3,?4,'scheduled',NULL,?5,?6,?7,'cancelled',?8,?9,?10,NULL,?11,?11)"),
        params![new_uuid(), r.id, r.agent_id, r.trigger_id, iso(first), r.name, r.instruction, reason, count, until, now],
    );
    match next {
        Some(n) => advance_trigger(store, &r.id, &iso(n)),
        None => complete_trigger(store, &r.id),
    }
}

pub(crate) struct Missed {
    pub count: i64,
    pub truncated: bool,
    pub last: i64,
    pub previous: Option<i64>,
    pub next: i64,
}

/// `missedOccurrences`: how many occurrences from `first` up to `now`.
pub(crate) fn missed_occurrences(
    schedule: &Value,
    timezone: &str,
    first: i64,
    now: i64,
) -> Result<Missed, String> {
    let (s, tz) = schedule::validate_stored(schedule, timezone)?;
    let step = |after: i64| schedule::next_valid(&s, tz, after);
    let (mut previous, mut last, mut count) = (None, first, 1);
    let mut next = step(last)?;
    while next <= now && count < MISSED_WALK_LIMIT {
        previous = Some(last);
        last = next;
        count += 1;
        next = step(last)?;
    }
    if next > now {
        return Ok(Missed {
            count,
            truncated: false,
            last,
            previous,
            next,
        });
    }
    for window in [
        HOUR_MS,
        24 * HOUR_MS,
        32 * 24 * HOUR_MS,
        400 * 24 * HOUR_MS,
        i64::MAX,
    ] {
        let start = last.max(now.saturating_sub(window));
        let mut newest = (start == last).then_some(last);
        let mut before = if start == last { previous } else { None };
        let mut cursor = step(start)?;
        while cursor <= now {
            before = newest;
            newest = Some(cursor);
            cursor = step(cursor)?;
        }
        if let (Some(newest), Some(before)) = (newest, before) {
            return Ok(Missed {
                count,
                truncated: true,
                last: newest,
                previous: Some(before),
                next: cursor,
            });
        }
    }
    Err("The missed routine occurrences could not be found.".into())
}

/// `skipOccurrenceRow`: an occurrence skipped while running; extends the last
/// skipped row when it directly precedes this one.
fn skip_occurrences(
    store: &Store,
    r: &Routine,
    due: i64,
    scheduled_for: i64,
    next: i64,
    reason: &str,
) {
    let Ok(missed) = missed_occurrences(&r.schedule, &r.timezone, due, scheduled_for) else {
        return;
    };
    let count = missed.count;
    let latest = runs_where(
        store,
        "routine_id=?1 AND agent_id=?2 ORDER BY created_at DESC, id DESC LIMIT 1",
        &[&r.id, &r.agent_id],
    )
    .into_iter()
    .next();
    if let Some(l) = latest {
        let from = l.missed_until.as_deref().unwrap_or(&l.scheduled_for);
        let adjacent = parse_instant(from)
            .and_then(|f| schedule::next_occurrence(&r.schedule, &r.timezone, f).ok())
            == Some(due);
        if l.trigger_id.as_deref() == Some(&r.trigger_id)
            && l.status == "cancelled"
            && l.error.as_deref() == Some(reason)
            && l.missed_count.is_some()
            && adjacent
        {
            let total = (l.missed_count.unwrap_or(0) + count).min(MISSED_WALK_LIMIT);
            let _ = store.db().execute(
                "UPDATE routine_runs SET missed_count=?1, missed_until=?2, updated_at=?3 WHERE id=?4",
                params![total, iso(scheduled_for), iso(now_ms()), l.id],
            );
            advance_trigger(store, &r.id, &iso(next));
            return;
        }
    }
    record_missed(
        store,
        r,
        due,
        scheduled_for,
        count,
        Some(next),
        Some(reason),
    );
}

/// `skipMissed`: occurrences that passed while OpenRust was closed.
fn skip_missed(store: &Store, now: i64) {
    for r in all_active(store) {
        let Some(due) = parse_instant(&r.next_run_at) else {
            continue;
        };
        let once = r.schedule["kind"] == "once";
        if once {
            if due <= now {
                if latest_scheduled_run(store, &r.trigger_id, &r.next_run_at).is_some() {
                    complete_trigger(store, &r.id);
                } else if r.missed_policy != "run-once" {
                    record_missed(store, &r, due, due, 1, None, None);
                }
            }
            continue;
        }
        if due > now {
            if let Ok(next) = schedule::next_occurrence(&r.schedule, &r.timezone, now) {
                advance_trigger(store, &r.id, &iso(next));
            }
            continue;
        }
        let ran = latest_scheduled_run(store, &r.trigger_id, &r.next_run_at);
        let first = match ran.as_deref().and_then(parse_instant) {
            Some(at) => match schedule::next_occurrence(&r.schedule, &r.timezone, at) {
                Ok(n) => n,
                Err(_) => continue,
            },
            None => due,
        };
        if first > now {
            advance_trigger(store, &r.id, &iso(first));
            continue;
        }
        let Ok(m) = missed_occurrences(&r.schedule, &r.timezone, first, now) else {
            continue;
        };
        if r.missed_policy == "run-once" {
            let Some(previous) = m.previous else { continue };
            let count = if m.truncated { m.count } else { m.count - 1 };
            record_missed(store, &r, first, previous, count, Some(m.last), None);
        } else {
            record_missed(store, &r, first, m.last, m.count, Some(m.next), None);
        }
    }
}

// ---- scheduler -----------------------------------------------------------------

static WAKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// `arm`: a routine changed, so the next due time may have moved.
pub fn arm() {
    *WAKE.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
    WAKE.1.notify_all();
}

pub fn start(ob: Arc<Ob>) {
    std::thread::Builder::new()
        .name("routines".into())
        .spawn(move || {
            let started_at = now_ms();
            skip_missed(&ob.store, started_at);
            // Runs that were queued but never reached the agent's queue.
            for run in runs_where(
                &ob.store,
                "status='queued' AND delivery_id IS NULL ORDER BY created_at",
                &[],
            ) {
                enqueue_run(&ob, &run);
            }
            loop {
                let now = now_ms();
                process_due(&ob, now);
                crate::channels::routines::tick(&ob, started_at, now);
                let next = ob
                    .store
                    .db()
                    .query_row(
                        "SELECT MIN(next_run_at) FROM routines WHERE active=1",
                        [],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .ok()
                    .flatten()
                    .and_then(|s| parse_instant(&s));
                let now = now_ms();
                let wait = next.map(|at| (at - now).clamp(0, 60_000)).unwrap_or(60_000);
                let channel_wait = crate::channels::routines::next_due_at(&ob.store)
                    .map(|at| (at - now).clamp(2_000, 60_000))
                    .unwrap_or(60_000);
                let wait = wait.min(channel_wait) as u64;
                let mut woke = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
                if !*woke {
                    woke = WAKE
                        .1
                        .wait_timeout(woke, Duration::from_millis(wait.max(50)))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                *woke = false;
            }
        })
        .expect("routines thread");
}

/// `processDue`: start every routine whose time has come.
fn process_due(ob: &Ob, now: i64) {
    let due: Vec<Routine> = {
        let db = ob.store.db();
        let mut st = db
            .prepare(&format!(
                "SELECT {ROUTINE_COLS} FROM routines WHERE active=1 AND next_run_at <= ?1 ORDER BY next_run_at, trigger_id"
            ))
            .unwrap();
        st.query_map([iso(now)], row_routine)
            .map(|r| r.filter_map(Result::ok).collect())
            .unwrap_or_default()
    };
    for r in due {
        if ob.store.agent(&r.agent_id).is_none() {
            continue;
        }
        let run = if r.schedule["kind"] == "once" {
            let run = create_run(
                &ob.store,
                &r,
                Some(&r.trigger_id),
                "scheduled",
                &r.next_run_at,
                &r.instruction,
            );
            complete_trigger(&ob.store, &r.id);
            Some(run)
        } else {
            let Some(from) = parse_instant(&r.next_run_at) else {
                continue;
            };
            let Ok((scheduled_for, next)) =
                schedule::collapse_missed(&r.schedule, &r.timezone, from, now)
            else {
                continue;
            };
            if has_live_run(&ob.store, &r) {
                skip_occurrences(&ob.store, &r, from, scheduled_for, next, SKIPPED_RUN_OPEN);
                None
            } else {
                let run = create_run(
                    &ob.store,
                    &r,
                    Some(&r.trigger_id),
                    "scheduled",
                    &iso(scheduled_for),
                    &r.instruction,
                );
                advance_trigger(&ob.store, &r.id, &iso(next));
                Some(run)
            }
        };
        if let Some(run) = run {
            enqueue_run(ob, &run);
        }
        changed(ob, &r.agent_id);
    }
}

fn has_live_run(store: &Store, r: &Routine) -> bool {
    active_runs(store, &r.agent_id, &r.id)
        .iter()
        .any(|run| run.delivery_id.is_some())
}

/// Puts a run's instruction in its agent's queue.
fn enqueue_run(ob: &Ob, run: &Run) {
    let result = (|| -> rusqlite::Result<Option<Vec<String>>> {
        let mut db = ob.store.db();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let qid = Store::enqueue_in(&tx, &run.agent_id, &run.id, ROUTINE_ROLE, &run.instruction)?;
        let assigned = tx.execute(
            "UPDATE routine_runs SET delivery_id=?1 WHERE id=?2 AND delivery_id IS NULL AND status='queued'",
            params![format!("q{qid}"), run.id],
        )?;
        if assigned == 0 {
            return Ok(None);
        }
        let side_lanes = crate::agent_waits::wake_for_run(&tx, run, qid)?;
        tx.commit()?;
        Ok(Some(side_lanes))
    })();
    match result {
        Ok(Some(side_lanes)) => {
            ob.queue_changed(&run.agent_id);
            for lane in side_lanes {
                ob.queue_changed(&lane);
            }
            crate::agent_waits::refresh_events(ob, Some(&run.agent_id));
            ob.rt.notify();
        }
        Ok(None) => {}
        Err(error) => transition(ob, run, "failed", Some(&error.to_string())),
    }
}

pub(crate) fn changed(ob: &Ob, agent_id: &str) {
    ob.event(json!({ "type": "routines-changed", "agentId": agent_id }));
}

/// A chat line for a routine or a run (`routine-event:` / `routine-run-event:`).
fn chat_event(ob: &Ob, agent_id: &str, item_type: &str, name: &str) {
    ob.store.add_message(agent_id, EVENT_ROLE, item_type, name);
}

/// `#transitionRunWithConversation`.
fn transition(ob: &Ob, run: &Run, status: &str, error: Option<&str>) {
    if run.status == status && run.error.as_deref() == error {
        return;
    }
    if set_run_status(&ob.store, &run.id, status, error).is_some() {
        chat_event(
            ob,
            &run.agent_id,
            &format!("routine-run-event:{status}:{}:{}", run.routine_id, run.id),
            &run.routine_name,
        );
    }
    changed(ob, &run.agent_id);
}

// ---- hooks from the agent runtime ------------------------------------------------

/// The agent's turn for a queued routine run started.
pub fn turn_started(ob: &Ob, item_id: i64) {
    if let Some(run) = run_for_delivery(&ob.store, &format!("q{item_id}")) {
        if run.status != "cancelled" {
            transition(ob, &run, "running", None);
        }
    }
}

/// The agent's turn for a routine run ended (`reconcileDelivery`).
pub fn turn_ended(
    ob: &Ob,
    item_id: i64,
    status: &str,
    error: Option<String>,
    answer: Option<&str>,
) {
    let Some(run) = run_for_delivery(&ob.store, &format!("q{item_id}")) else {
        return;
    };
    if run.status == "cancelled" {
        return;
    }
    if status == "completed" {
        let saved = (|| -> rusqlite::Result<bool> {
            let mut db = ob.store.db();
            let tx = db.transaction()?;
            let changed = tx.execute(
                "UPDATE routine_runs SET status = 'succeeded', error = NULL, updated_at = ?1
                 WHERE id = ?2 AND status NOT IN ('cancelled', 'succeeded')",
                params![iso(now_ms()), run.id],
            )?;
            if changed != 0 {
                crate::messaging::results::queue_routine(&tx, &run, answer)?;
            }
            tx.commit()?;
            Ok(changed != 0)
        })();
        match saved {
            Ok(true) => {
                chat_event(
                    ob,
                    &run.agent_id,
                    &format!("routine-run-event:succeeded:{}:{}", run.routine_id, run.id),
                    &run.routine_name,
                );
                changed(ob, &run.agent_id);
            }
            Ok(false) => (),
            Err(_) => transition(
                ob,
                &run,
                "failed",
                Some("Could not record the routine result."),
            ),
        }
        return;
    }
    let (status, error) = match status {
        "interrupted" => ("interrupted", None),
        _ => {
            let reason = error.filter(|e| !e.trim().is_empty()).or_else(|| {
                if run.status == "failed" {
                    run.error.clone()
                } else {
                    Some(FAILED_NO_REASON.to_string())
                }
            });
            ("failed", reason)
        }
    };
    transition(ob, &run, status, error.as_deref());
}

/// A queued routine message was removed from the agent's queue.
pub fn delivery_cancelled(ob: &Ob, item_id: i64) {
    if let Some(run) = run_for_delivery(&ob.store, &format!("q{item_id}")) {
        if run.active() {
            transition(ob, &run, "cancelled", None);
        }
    }
}

/// What the agent reads for a routine run (delivery-content.ts). The lines
/// that name OpenBot's routine tools come with those tools.
pub fn prompt(store: &Store, run_id: &str, text: &str) -> String {
    let Some(run) = run(store, run_id) else {
        return text.to_string();
    };
    let timezone = store
        .db()
        .query_row(
            "SELECT timezone FROM routines WHERE id=?1",
            [&run.routine_id],
            |r| r.get::<_, String>(0),
        )
        .ok();
    let test = run.source.as_deref() == Some("test");
    let kind = if test {
        "manual Test run".to_string()
    } else if let Some(s) = &run.source {
        format!("{s} run")
    } else {
        "scheduled run".to_string()
    };
    let mut lines = vec![
        "Execute one run of an existing OpenBot routine now.".to_string(),
        format!("Routine name: {}", run.routine_name),
        format!("Run type: {kind}"),
        format!("Scheduled for: {}", run.scheduled_for),
    ];
    if let Some(local) = timezone
        .as_deref()
        .and_then(|tz| local_time(&run.scheduled_for, tz))
    {
        lines.push(local);
    }
    lines.extend(
        [
            "The routine already exists, and its schedule is already configured.",
            "Do not create, update, delete, or test routines during this run.",
            "Perform the task below now. Do not answer only that the routine or monitoring is active.",
            "Nobody answers you during this run. Do all of the task in this turn: do not stop after a step to report progress or to ask whether to continue.",
            "A task can tell you to remind the user or to send the user a message. When it names no other place, write that message as your final answer. OpenBot shows your final answer to the user in this chat.",
        ]
        .map(String::from),
    );
    if test {
        lines.push("This is a manual Test run. Report the action and result even when a normal scheduled run would suppress a notification because there is no change.".into());
    } else {
        // OpenBot names its routine_no_update tool here; its answer form is [[no-update]].
        lines.push(format!("This is a {kind}. Follow the notification conditions in the routine task. When they give nothing to report, answer only [[no-update]] and write no other text. A requested reminder or message is a report, also when there is no new information."));
    }
    lines.push("Write each line for the user, also the first one, in the language that the routine task names, else the language that your instructions name, else the language of the user's chat messages, else the language of the routine task. Do not use the language of this OpenBot note.".into());
    lines.push("--- routine task ---".into());
    lines.push(text.to_string());
    lines.join("\n")
}

/// `routineLocalTime`.
pub(crate) fn local_time(scheduled_for: &str, tz_name: &str) -> Option<String> {
    use chrono::TimeZone;
    let tz = schedule::timezone(tz_name).ok()?;
    let at = chrono::Utc
        .timestamp_millis_opt(parse_instant(scheduled_for)?)
        .single()?
        .with_timezone(&tz);
    let offset = at.format("%:z").to_string();
    let offset = if offset == "+00:00" {
        "GMT".to_string()
    } else {
        format!("GMT{offset}")
    };
    Some(format!(
        "Local time of this run: {} in {tz_name} ({offset}). Read dates such as today on this clock.",
        at.format("%A, %Y-%m-%d %H:%M")
    ))
}

// ---- channels ----------------------------------------------------------------

fn require_agent(ob: &Ob, id: &str) -> Result<(), String> {
    ob.store
        .agent(id)
        .map(|_| ())
        .ok_or_else(|| format!("Unknown agent: {id}"))
}

fn validate_fields(name: &str, instruction: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err(NAME_REQUIRED.into());
    }
    if utf16_len(name) > NAME_LIMIT {
        return Err(NAME_TOO_LONG.into());
    }
    if instruction.trim().is_empty() {
        return Err(INSTRUCTION_REQUIRED.into());
    }
    if utf16_len(instruction) > INSTRUCTION_LIMIT {
        return Err(INSTRUCTION_TOO_LONG.into());
    }
    Ok(())
}

fn check_script_name(v: &Value) -> Result<Option<String>, String> {
    match v {
        Value::Null => Ok(None),
        Value::String(s)
            if s.len() <= 128
                && !s.contains("..")
                && s.chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) =>
        {
            Ok(Some(s.clone()))
        }
        _ => Err(CHECK_SCRIPT_INVALID.into()),
    }
}

fn policy(v: &Value, allowed: &[&str]) -> Result<Option<String>, String> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) if allowed.contains(&s.as_str()) => Ok(Some(s.clone())),
        _ => Err("Invalid routine request.".into()),
    }
}

/// `#insertTrigger`'s first time: a once routine's own instant, else the next occurrence.
fn first_run(schedule_json: &Value, tz: &str, now: i64) -> Result<i64, String> {
    let (s, tz) = schedule::validate_stored(schedule_json, tz)?;
    if s.is_once() {
        schedule::once_instant(&s, tz)
    } else {
        schedule::next_valid(&s, tz, now)
    }
}

fn create(ob: &Ob, p: &Value) -> Result<Value, String> {
    let routine = insert(ob, p)?;
    mutated(ob, &routine, "created");
    Ok(routine.to_json())
}

/// Creates a routine without a chat line (`recordConversationEvent: false`).
pub fn create_quiet(ob: &Ob, p: &Value) -> Result<Routine, String> {
    let routine = insert(ob, p)?;
    arm();
    Ok(routine)
}

/// Deletes a routine without a chat line.
pub fn delete_quiet(ob: &Ob, agent_id: &str, routine_id: &str) -> Result<(), String> {
    get(&ob.store, agent_id, routine_id).ok_or(GONE)?;
    let db = ob.store.db();
    let _ = db.execute(
        "DELETE FROM routines WHERE id=?1 AND agent_id=?2",
        [routine_id, agent_id],
    );
    let _ = db.execute("DELETE FROM routine_runs WHERE routine_id=?1", [routine_id]);
    drop(db);
    arm();
    Ok(())
}

fn insert(ob: &Ob, p: &Value) -> Result<Routine, String> {
    let agent_id = p["agentId"].as_str().ok_or("Invalid routine request.")?;
    require_agent(ob, agent_id)?;
    insert_in(&ob.store.db(), p, now_ms())
}

/// Inserts a routine for an agent already checked by the caller.
pub(crate) fn insert_in(db: &Connection, p: &Value, now: i64) -> Result<Routine, String> {
    let agent_id = p["agentId"].as_str().ok_or("Invalid routine request.")?;
    let name = p["name"].as_str().unwrap_or("");
    let instruction = p["instruction"].as_str().unwrap_or("");
    let timezone = p["timezone"].as_str().unwrap_or("");
    let active = p["active"].as_bool().ok_or("Invalid routine request.")?;
    validate_fields(name, instruction)?;
    schedule::validate(&p["schedule"], timezone)?;
    let check_script = check_script_name(&p["checkScript"])?;
    let limit_policy = policy(&p["limitPolicy"], &["wait", "skip"])?;
    let missed_policy = policy(&p["missedPolicy"], &["skip", "run-once"])?;
    let run_in = policy(&p["runIn"], &["chat", "thread"])?.unwrap_or_else(|| "chat".into());
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM routines WHERE agent_id=?1",
            [agent_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if count >= ROUTINE_LIMIT {
        return Err(format!(
            "An agent can have at most {ROUTINE_LIMIT} routines."
        ));
    }
    let sched = schedule::normalize(&p["schedule"], now);
    let once = sched["kind"] == "once";
    if active && once {
        schedule::next_occurrence(&sched, timezone, now)?;
    }
    let next = first_run(&sched, timezone, now)?;
    let id = new_uuid();
    let stamp = iso(now);
    let limit_policy = if once {
        "wait".to_string()
    } else {
        limit_policy.unwrap_or_else(|| "wait".into())
    };
    let missed_policy =
        missed_policy.unwrap_or_else(|| if once { "run-once" } else { "skip" }.into());
    db.execute(
            &format!("INSERT INTO routines ({ROUTINE_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,NULL,?11,?11,?12,?13,?14,?11,?11)"),
            params![
                id,
                agent_id,
                name.trim(),
                instruction.trim(),
                active as i64,
                timezone,
                limit_policy,
                missed_policy,
                run_in,
                check_script,
                stamp,
                new_uuid(),
                sched.to_string(),
                iso(next),
            ],
        )
        .map_err(|e| e.to_string())?;
    get_in(db, agent_id, &id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| GONE.to_string())
}

fn update(ob: &Ob, p: &Value) -> Result<Value, String> {
    let agent_id = p["agentId"].as_str().ok_or("Invalid routine request.")?;
    let routine_id = p["routineId"].as_str().ok_or("Invalid routine request.")?;
    require_agent(ob, agent_id)?;
    let current = get(&ob.store, agent_id, routine_id).ok_or(GONE)?;
    let name = p["name"].as_str().unwrap_or(&current.name).to_string();
    let instruction = p["instruction"]
        .as_str()
        .unwrap_or(&current.instruction)
        .to_string();
    let now = now_ms();
    let new_schedule = !p["schedule"].is_null();
    let sched = schedule::normalize(
        if new_schedule {
            &p["schedule"]
        } else {
            &current.schedule
        },
        now,
    );
    validate_fields(&name, &instruction)?;
    if sched == current.schedule {
        schedule::validate_stored(&sched, &current.timezone)?;
    } else {
        schedule::validate(&sched, &current.timezone)?;
    }
    let check_script = if p.get("checkScript").is_some() {
        Some(check_script_name(&p["checkScript"])?)
    } else {
        None
    };
    let active = p["active"].as_bool().unwrap_or(current.active);
    let once = sched["kind"] == "once";
    let limit_policy = if once {
        "wait".to_string()
    } else {
        policy(&p["limitPolicy"], &["wait", "skip"])?
            .unwrap_or_else(|| current.limit_policy.clone())
    };
    let missed_policy = policy(&p["missedPolicy"], &["skip", "run-once"])?
        .unwrap_or_else(|| current.missed_policy.clone());
    let run_in = policy(&p["runIn"], &["chat", "thread"])?;
    let reactivating = !current.active && active;
    if active && (new_schedule || reactivating) && once {
        schedule::next_occurrence(&sched, &current.timezone, now)?;
    }
    let stamp = iso(now);
    let next = if new_schedule {
        Some(first_run(&sched, &current.timezone, now)?)
    } else if reactivating {
        Some(schedule::next_occurrence(&sched, &current.timezone, now)?)
    } else {
        None
    };
    {
        let db = ob.store.db();
        let _ = db.execute(
            "UPDATE routines SET name=?1, instruction=?2, active=?3, limit_policy=?4, missed_policy=?5, updated_at=?6 WHERE id=?7",
            params![name.trim(), instruction.trim(), active as i64, limit_policy, missed_policy, stamp, routine_id],
        );
        if active {
            let _ = db.execute(
                "UPDATE routines SET paused_by_run=NULL WHERE id=?1",
                [routine_id],
            );
        }
        if let Some(run_in) = run_in {
            let _ = db.execute(
                "UPDATE routines SET run_in=?1 WHERE id=?2",
                params![run_in, routine_id],
            );
        }
        if let Some(script) = check_script {
            let _ = db.execute(
                "UPDATE routines SET check_script=?1 WHERE id=?2",
                params![script, routine_id],
            );
        }
        if new_schedule {
            let _ = db.execute(
                "UPDATE routines SET trigger_id=?1, schedule_json=?2, next_run_at=?3, trigger_created_at=?4, trigger_updated_at=?4 WHERE id=?5",
                params![new_uuid(), sched.to_string(), iso(next.unwrap_or(now)), stamp, routine_id],
            );
        } else if let Some(n) = next {
            let _ = db.execute(
                "UPDATE routines SET next_run_at=?1, trigger_updated_at=?2 WHERE id=?3",
                params![iso(n), stamp, routine_id],
            );
        }
    }
    let routine = get(&ob.store, agent_id, routine_id).ok_or(GONE)?;
    mutated(ob, &routine, "updated");
    Ok(routine.to_json())
}

/// The chat line for a created, updated or deleted routine, then the events.
fn mutated(ob: &Ob, routine: &Routine, action: &str) {
    chat_event(
        ob,
        &routine.agent_id,
        &format!("routine-event:{action}:{}", routine.id),
        &routine.name,
    );
    ob.event(json!({"type": "conversation", "snapshot": ob.snapshot(&routine.agent_id)}));
    changed(ob, &routine.agent_id);
    arm();
}

fn delete(ob: &Ob, p: &Value) -> Result<Value, String> {
    let agent_id = p["agentId"].as_str().ok_or("Invalid routine request.")?;
    let routine_id = p["routineId"].as_str().ok_or("Invalid routine request.")?;
    require_agent(ob, agent_id)?;
    let routine = get(&ob.store, agent_id, routine_id).ok_or(GONE)?;
    for run in active_runs(&ob.store, agent_id, routine_id) {
        if let Some(qid) = run
            .delivery_id
            .as_deref()
            .and_then(|d| d.strip_prefix('q'))
            .and_then(|d| d.parse::<i64>().ok())
        {
            if ob.rt.live(agent_id).is_some_and(|l| l.item_id == qid) {
                ob.rt.cancel(agent_id);
            } else {
                ob.store.cancel_item(qid);
            }
        }
        transition(ob, &run, "cancelled", None);
    }
    {
        let db = ob.store.db();
        let _ = db.execute(
            "DELETE FROM routines WHERE id=?1 AND agent_id=?2",
            [routine_id, agent_id],
        );
        let _ = db.execute(
            "DELETE FROM routine_runs WHERE routine_id=?1 AND status NOT IN ('queued','running')",
            [routine_id],
        );
    }
    ob.event(json!({"type": "queue-changed", "snapshot": ob.queue(agent_id)}));
    mutated(ob, &routine, "deleted");
    Ok(Value::Null)
}

fn test(ob: &Ob, p: &Value) -> Result<Value, String> {
    let agent_id = p["agentId"].as_str().ok_or("Invalid routine request.")?;
    let routine_id = p["routineId"].as_str().ok_or("Invalid routine request.")?;
    require_agent(ob, agent_id)?;
    let routine = get(&ob.store, agent_id, routine_id).ok_or(GONE)?;
    let run = create_run(
        &ob.store,
        &routine,
        None,
        "test",
        &iso(now_ms()),
        &routine.instruction,
    );
    enqueue_run(ob, &run);
    changed(ob, agent_id);
    Ok(run_for_delivery_or(&ob.store, &run).to_json())
}

fn run_for_delivery_or(store: &Store, r: &Run) -> Run {
    run(store, &r.id).unwrap_or_else(|| r.clone())
}

fn calendar(ob: &Ob, p: &Value) -> Result<Value, String> {
    let bad = || "Invalid routine calendar range.".to_string();
    let from = p["from"].as_str().and_then(parse_instant).ok_or_else(bad)?;
    let to = p["to"].as_str().and_then(parse_instant).ok_or_else(bad)?;
    if to - from <= 0 || to - from > CALENDAR_DAYS * 86_400_000 {
        return Err(bad());
    }
    Ok(calendar_for(ob, from, to, now_ms(), None, false))
}

/// `buildRoutineCalendar` over this host's agents (or one agent), past runs
/// and the occurrences still to come in the range.
pub fn calendar_for(
    ob: &Ob,
    from: i64,
    to: i64,
    now: i64,
    only: Option<&str>,
    active_only: bool,
) -> Value {
    let mut routines = Vec::new();
    let mut runs = Vec::new();
    for agent in ob.store.agents() {
        if only.is_some_and(|id| id != agent.id) {
            continue;
        }
        for r in list(&ob.store, &agent.id) {
            if active_only && !r.active {
                continue;
            }
            routines.push(json!({
                "id": r.id, "name": r.name, "owner": {"kind": "agent", "agentId": agent.id},
                "active": r.active, "timezone": r.timezone, "schedule": r.schedule,
            }));
            let history = if from < now {
                list_runs(&ob.store, &agent.id, &r.id, RUNS_PAGE, false)
            } else {
                vec![]
            };
            let mut made = std::collections::HashSet::new();
            for run in history {
                let Some(at) = parse_instant(&run.scheduled_for) else {
                    continue;
                };
                if !(at >= from && at < to) {
                    continue;
                }
                made.insert(at);
                runs.push(
                    json!({"id": run.id, "routineId": r.id, "at": iso(at), "status": run.status}),
                );
            }
            let Ok((s, tz)) = schedule::validate_stored(&r.schedule, &r.timezone) else {
                continue;
            };
            let step = schedule::MINIMUM_INTERVAL_MINUTES * 60_000;
            let max = (to - from + step - 1) / step + 1;
            let mut cursor = (from - 1).max(now);
            for _ in 0..max {
                let Ok(next) = schedule::next_valid(&s, tz, cursor) else {
                    break;
                };
                if next >= to {
                    break;
                }
                if !made.contains(&next) {
                    runs.push(json!({"id": format!("{}@{}", r.id, iso(next)), "routineId": r.id, "at": iso(next), "status": "scheduled"}));
                }
                cursor = next;
            }
        }
    }
    json!({ "routines": routines, "runs": runs })
}

const EVENTS_UNAVAILABLE: &str = "Events are not available on this host.";

/// A routine in the shape of OpenBot's events API (`eventRoutine`).
fn event_routine(r: &Routine) -> Value {
    let mut v = json!({
        "id": r.id,
        "owner": {"kind": "agent", "id": r.agent_id},
        "name": r.name,
        "instruction": r.instruction,
        "active": r.active,
        "timezone": r.timezone,
        "trigger": {"kind": "schedule", "schedule": r.schedule},
        "limitPolicy": r.limit_policy,
        "missedPolicy": r.missed_policy,
        "runIn": r.run_in,
        "createdAt": r.created_at,
        "updatedAt": r.updated_at,
    });
    if let Some(at) = &r.paused_by_run {
        v["pausedByRun"] = json!({ "scheduledFor": at });
    }
    v
}

/// The agent an events request is about. Channel routines come with channels.
fn event_owner<'a>(ob: &Ob, owner: &'a Value) -> Result<&'a str, String> {
    match (owner["kind"].as_str(), owner["id"].as_str()) {
        (Some("agent"), Some(id)) => require_agent(ob, id).map(|_| id),
        _ => Err(EVENTS_UNAVAILABLE.into()),
    }
}

/// `RoutineStore.saveRecord` for a schedule trigger: creates or replaces a
/// routine from the whole form.
fn save_record(
    ob: &Ob,
    agent_id: &str,
    routine_id: Option<&str>,
    p: &Value,
) -> Result<Routine, String> {
    let name = p["name"].as_str().unwrap_or("");
    let instruction = p["instruction"].as_str().unwrap_or("");
    let timezone = p["timezone"].as_str().unwrap_or("");
    let active = p["active"].as_bool().ok_or("Invalid routine request.")?;
    validate_fields(name, instruction)?;
    let current = match routine_id {
        Some(id) => Some(get(&ob.store, agent_id, id).ok_or(GONE)?),
        None => None,
    };
    if current.is_none() {
        let count: i64 = ob
            .store
            .db()
            .query_row(
                "SELECT COUNT(*) FROM routines WHERE agent_id=?1",
                [agent_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if count >= ROUTINE_LIMIT {
            return Err(format!(
                "An agent can have at most {ROUTINE_LIMIT} routines."
            ));
        }
    }
    if p["trigger"]["kind"] != "schedule" {
        return Err(EVENTS_UNAVAILABLE.into());
    }
    let now = now_ms();
    let sched = schedule::normalize(&p["trigger"]["schedule"], now);
    match &current {
        Some(c) if c.schedule == sched => schedule::validate_stored(&sched, timezone)?,
        _ => schedule::validate(&sched, timezone)?,
    };
    let once = sched["kind"] == "once";
    let limit_policy = if once {
        "wait".to_string()
    } else {
        policy(&p["limitPolicy"], &["wait", "skip"])?
            .or_else(|| current.as_ref().map(|c| c.limit_policy.clone()))
            .unwrap_or_else(|| "wait".into())
    };
    let missed_policy = policy(&p["missedPolicy"], &["skip", "run-once"])?
        .or_else(|| current.as_ref().map(|c| c.missed_policy.clone()))
        .unwrap_or_else(|| if once { "run-once" } else { "skip" }.into());
    let run_in = policy(&p["runIn"], &["chat", "thread"])?
        .or_else(|| current.as_ref().map(|c| c.run_in.clone()))
        .unwrap_or_else(|| "chat".into());
    let unchanged = current
        .as_ref()
        .is_some_and(|c| c.timezone == timezone && c.schedule == sched);
    let running = current.as_ref().is_some_and(|c| c.active) && unchanged;
    if active && !running && once {
        schedule::next_occurrence(&sched, timezone, now)?;
    }
    let stamp = iso(now);
    let id = current
        .as_ref()
        .map(|c| c.id.clone())
        .unwrap_or_else(new_uuid);
    let next = if !unchanged {
        Some(first_run(&sched, timezone, now)?)
    } else if current.as_ref().is_some_and(|c| !c.active) && active {
        Some(schedule::next_occurrence(&sched, timezone, now)?)
    } else {
        None
    };
    {
        let db = ob.store.db();
        match &current {
            None => {
                db.execute(
                    &format!("INSERT INTO routines ({ROUTINE_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,NULL,NULL,?10,?10,?11,?12,?13,?10,?10)"),
                    params![
                        id, agent_id, name.trim(), instruction.trim(), active as i64, timezone, limit_policy,
                        missed_policy, run_in, stamp, new_uuid(), sched.to_string(), iso(next.unwrap_or(now)),
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            Some(_) => {
                let _ = db.execute(
                    "UPDATE routines SET name=?1, instruction=?2, active=?3, timezone=?4, limit_policy=?5, missed_policy=?6, run_in=?7, updated_at=?8 WHERE id=?9",
                    params![name.trim(), instruction.trim(), active as i64, timezone, limit_policy, missed_policy, run_in, stamp, id],
                );
                if !unchanged {
                    let _ = db.execute(
                        "UPDATE routines SET trigger_id=?1, schedule_json=?2, next_run_at=?3, trigger_created_at=?4, trigger_updated_at=?4 WHERE id=?5",
                        params![new_uuid(), sched.to_string(), iso(next.unwrap_or(now)), stamp, id],
                    );
                } else if let Some(n) = next {
                    let _ = db.execute(
                        "UPDATE routines SET next_run_at=?1, trigger_updated_at=?2 WHERE id=?3",
                        params![iso(n), stamp, id],
                    );
                }
                if active {
                    let _ = db.execute("UPDATE routines SET paused_by_run=NULL WHERE id=?1", [&id]);
                }
            }
        }
    }
    let routine = get(&ob.store, agent_id, &id).ok_or(GONE)?;
    mutated(
        ob,
        &routine,
        if current.is_some() {
            "updated"
        } else {
            "created"
        },
    );
    Ok(routine)
}

fn events(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    let reference = |p: &Value| -> Result<(String, String), String> {
        let agent = event_owner(ob, &p["owner"])?.to_string();
        let id = p["id"]
            .as_str()
            .or(p["routineId"].as_str())
            .ok_or("Invalid routine request.")?
            .to_string();
        get(&ob.store, &agent, &id).ok_or(GONE)?;
        Ok((agent, id))
    };
    Some(match channel {
        // Webhook routines reach a host through OpenBot's relay service, which OpenRust does not use.
        "events:get-status" => Ok(json!({ "supported": true, "connected": false })),
        "events:list-routines" => event_owner(ob, &p["owner"])
            .map(|id| Value::Array(list(&ob.store, id).iter().map(event_routine).collect())),
        "events:save-routine" => (|| {
            let agent = event_owner(ob, &p["owner"])?;
            let routine = save_record(ob, agent, p["id"].as_str(), p)?;
            Ok(json!({ "routine": event_routine(&routine), "secret": Value::Null }))
        })(),
        "events:delete-routine" => reference(p)
            .and_then(|(agent, id)| delete(ob, &json!({ "agentId": agent, "routineId": id }))),
        "events:test-routine" => reference(p)
            .and_then(|(agent, id)| test(ob, &json!({ "agentId": agent, "routineId": id })))
            .map(|_| Value::Null),
        "events:list-routine-runs" => reference(p).and_then(|(agent, id)| {
            let limit = p["limit"].as_i64().unwrap_or(10);
            Ok(Value::Array(
                list_runs(&ob.store, &agent, &id, limit, false)
                    .iter()
                    .map(Run::to_json)
                    .collect(),
            ))
        }),
        // Webhook deliveries only: a schedule routine has none.
        "events:list-activity" => reference(p).map(|_| json!([])),
        "events:rotate-secret"
        | "events:set-secret"
        | "events:give-secret-to-agent"
        | "events:send-test-event" => {
            reference(p).and_then(|_| Err("Check the webhook settings and try again.".to_string()))
        }
        _ => return None,
    })
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:list-routines" => {
            let id = p.as_str().unwrap_or("");
            require_agent(ob, id)
                .map(|_| Value::Array(list(&ob.store, id).iter().map(Routine::to_json).collect()))
        }
        "agent:create-routine" => create(ob, p),
        "agent:update-routine" => update(ob, p),
        "agent:delete-routine" => delete(ob, p),
        "agent:test-routine" => test(ob, p),
        "agent:list-routine-runs" => (|| {
            let agent_id = p["agentId"]
                .as_str()
                .ok_or("Invalid routine history request.")?;
            let routine_id = p["routineId"]
                .as_str()
                .ok_or("Invalid routine history request.")?;
            let limit = match &p["limit"] {
                Value::Null => 50,
                v => v
                    .as_i64()
                    .filter(|n| (1..=RUNS_PAGE).contains(n))
                    .ok_or("Invalid routine history limit.")?,
            };
            require_agent(ob, agent_id)?;
            get(&ob.store, agent_id, routine_id).ok_or(GONE)?;
            Ok(Value::Array(
                list_runs(&ob.store, agent_id, routine_id, limit, true)
                    .iter()
                    .map(Run::to_json)
                    .collect(),
            ))
        })(),
        "agent:routine-calendar" => calendar(ob, p),
        _ => return events(ob, channel, p),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_routine(schedule: Value, next_run_at: &str, missed: &str) -> (Store, Routine) {
        let store = Store::memory();
        let r = Routine {
            id: "r1".into(),
            agent_id: "a1".into(),
            name: "Daily".into(),
            instruction: "Do it".into(),
            active: true,
            timezone: "UTC".into(),
            limit_policy: "wait".into(),
            missed_policy: missed.into(),
            run_in: "chat".into(),
            check_script: None,
            paused_by_run: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            trigger_id: "t1".into(),
            schedule,
            next_run_at: next_run_at.into(),
            trigger_created_at: "2026-01-01T00:00:00.000Z".into(),
            trigger_updated_at: "2026-01-01T00:00:00.000Z".into(),
        };
        store
            .db()
            .execute(
                &format!("INSERT INTO routines ({ROUTINE_COLS}) VALUES (?1,?2,?3,?4,1,?5,?6,?7,'chat',NULL,NULL,?8,?8,?9,?10,?11,?8,?8)"),
                params![r.id, r.agent_id, r.name, r.instruction, r.timezone, r.limit_policy, r.missed_policy, r.created_at, r.trigger_id, r.schedule.to_string(), r.next_run_at],
            )
            .unwrap();
        (store, r)
    }

    #[test]
    fn missed_while_closed_are_one_skipped_row() {
        let (store, _) = store_with_routine(
            json!({"kind": "daily", "time": "09:00"}),
            "2026-03-01T09:00:00.000Z",
            "skip",
        );
        skip_missed(&store, parse_instant("2026-03-04T12:00:00.000Z").unwrap());
        let runs = list_runs(&store, "a1", "r1", 10, true);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "cancelled");
        assert_eq!(runs[0].missed_count, Some(4));
        assert_eq!(
            runs[0].missed_until.as_deref(),
            Some("2026-03-04T09:00:00.000Z")
        );
        assert_eq!(
            get(&store, "a1", "r1").unwrap().next_run_at,
            "2026-03-05T09:00:00.000Z"
        );
        // Skipped rows are hidden unless asked for.
        assert!(list_runs(&store, "a1", "r1", 10, false).is_empty());
    }

    #[test]
    fn run_once_policy_leaves_the_last_occurrence_due() {
        let (store, _) = store_with_routine(
            json!({"kind": "daily", "time": "09:00"}),
            "2026-03-01T09:00:00.000Z",
            "run-once",
        );
        skip_missed(&store, parse_instant("2026-03-04T12:00:00.000Z").unwrap());
        let runs = list_runs(&store, "a1", "r1", 10, true);
        assert_eq!(runs[0].missed_count, Some(3));
        assert_eq!(
            get(&store, "a1", "r1").unwrap().next_run_at,
            "2026-03-04T09:00:00.000Z"
        );
    }

    #[test]
    fn local_time_line() {
        assert_eq!(
            local_time("2026-03-10T12:00:00.000Z", "America/Sao_Paulo").unwrap(),
            "Local time of this run: Tuesday, 2026-03-10 09:00 in America/Sao_Paulo (GMT-03:00). Read dates such as today on this clock."
        );
    }
}
