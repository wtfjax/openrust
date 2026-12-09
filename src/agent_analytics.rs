//! Agent and host activity from saved local main conversations.

use crate::store::Store;
use chrono::{DateTime, Days, FixedOffset, NaiveDate, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const INVALID_REQUEST: &str = "Invalid analytics request.";
const INVALID_DATE: &str = "Invalid analytics date.";
const INVALID_ZONE: &str = "Invalid analytics time zone.";
const INVALID_FILTER: &str = "Invalid analytics agent filter.";
const READ_ERROR: &str = "Local analytics could not be read.";
const WORKFLOWS_USAGE_ID: &str = "openbot:workflows";

#[derive(Clone, Copy)]
pub enum Kind {
    Agent,
    Host,
}

pub fn get(
    store: &Store,
    value: &Value,
    server: Option<&Value>,
    kind: Kind,
) -> Result<Value, String> {
    let server = server
        .and_then(Value::as_str)
        .filter(|id| !crate::js::trim(id).is_empty())
        .ok_or("serverId is required.")?;
    let input = Input::parse(value, kind)?;
    if server != crate::ob::LOCAL_SERVER {
        return Ok(Value::Null);
    }
    read(&store.db(), &input)
}

struct Input<'a> {
    scope: Scope<'a>,
    start: NaiveDate,
    end: NaiveDate,
    zone_name: &'a str,
    zone: Zone,
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    Agent(&'a str),
    Host(Option<&'a str>),
}

impl<'a> Input<'a> {
    fn parse(value: &'a Value, kind: Kind) -> Result<Self, &'static str> {
        let agent_id = |value: &'a Value| {
            value
                .as_str()
                .filter(|id| !id.is_empty() && crate::js::len(id) <= 256)
        };
        let agent = match kind {
            Kind::Agent => Some(agent_id(&value["agentId"]).ok_or(INVALID_REQUEST)?),
            Kind::Host => None,
        };
        let zone_name = value["timeZone"]
            .as_str()
            .filter(|zone| crate::js::len(zone) <= 100)
            .ok_or(INVALID_REQUEST)?;
        let date = |value: &Value| {
            let raw = value.as_str().ok_or(INVALID_DATE)?;
            if raw.len() != 10
                || !raw.bytes().enumerate().all(|(index, byte)| match index {
                    4 | 7 => byte == b'-',
                    _ => byte.is_ascii_digit(),
                })
            {
                return Err(INVALID_DATE);
            }
            crate::schedule::parse_date(value).ok_or(INVALID_DATE)
        };
        let start = date(&value["startDate"])?;
        let end = date(&value["endDate"])?;
        if !(0..=366).contains(&(end - start).num_days()) {
            return Err("Choose an analytics range of at most 367 days.");
        }
        let zone = crate::schedule::timezone(zone_name)
            .map(Zone::Named)
            .ok()
            .or_else(|| fixed_offset(zone_name).map(Zone::Fixed))
            .ok_or(INVALID_ZONE)?;
        let scope = if let Some(agent) = agent {
            Scope::Agent(agent)
        } else {
            Scope::Host(
                value
                    .get("agentId")
                    .map(|value| agent_id(value).ok_or(INVALID_FILTER))
                    .transpose()?,
            )
        };
        Ok(Self {
            scope,
            start,
            end,
            zone_name,
            zone,
        })
    }
}

enum Zone {
    Named(Tz),
    Fixed(FixedOffset),
}

impl Zone {
    fn date(&self, time: DateTime<Utc>) -> NaiveDate {
        match self {
            Self::Named(zone) => time.with_timezone(zone).date_naive(),
            Self::Fixed(zone) => time.with_timezone(zone).date_naive(),
        }
    }
}

fn fixed_offset(value: &str) -> Option<FixedOffset> {
    fn two(a: u8, b: u8) -> Option<i32> {
        (a.is_ascii_digit() && b.is_ascii_digit())
            .then(|| i32::from(a - b'0') * 10 + i32::from(b - b'0'))
    }
    let [sign, h1, h2, tail @ ..] = value.as_bytes() else {
        return None;
    };
    let hours = two(*h1, *h2)?;
    let minutes = match tail {
        [] => 0,
        [m1, m2] | [b':', m1, m2] => two(*m1, *m2)?,
        _ => return None,
    };
    if hours >= 24 || minutes >= 60 {
        return None;
    }
    let seconds = (hours * 60 + minutes) * 60;
    match *sign {
        b'+' => FixedOffset::east_opt(seconds),
        b'-' => FixedOffset::west_opt(seconds),
        _ => None,
    }
}

#[derive(Default)]
struct Totals {
    user_messages: u64,
    assistant_messages: u64,
    turns: u64,
    sessions: u64,
    last_session: Option<u64>,
}

impl Totals {
    fn add(&mut self, activity: Activity, session: u64) {
        self.user_messages += u64::from(activity.user);
        self.assistant_messages += u64::from(activity.assistant);
        if activity.turn {
            self.turns += 1;
            if self.last_session != Some(session) {
                self.last_session = Some(session);
                self.sessions += 1;
            }
        }
    }

    fn wire(&self) -> Value {
        json!({
            "uncachedInput": null, "cachedInput": null, "cacheCreation": null, "output": null,
            "processedTokens": 0, "estimatedCostUsd": null, "sessions": self.sessions,
            "userMessages": self.user_messages, "assistantMessages": self.assistant_messages,
            "turns": self.turns, "missingUsageTurns": self.turns,
            "unpricedRecords": 0, "incompleteRecords": 0,
        })
    }
}

#[derive(Clone, Copy)]
struct Activity {
    user: bool,
    assistant: bool,
    turn: bool,
}

impl Activity {
    fn from_message(role: &str, external_id: Option<&str>) -> Self {
        // The queue writes one q<id> message when a turn is first claimed and reuses it on retry.
        // Older CLI chats write the user's prompt directly just before running a turn.
        let claimed = external_id
            .and_then(|id| id.strip_prefix('q'))
            .is_some_and(|id| {
                !id.starts_with('0')
                    && id.bytes().all(|byte| byte.is_ascii_digit())
                    && id.parse::<i64>().is_ok_and(|id| id > 0)
            });
        Self {
            user: matches!(role, "user" | crate::routines::ROUTINE_ROLE),
            assistant: role == "assistant",
            turn: (role == "user" && external_id.is_none()) || (role != "assistant" && claimed),
        }
    }

    fn is_empty(self) -> bool {
        !self.user && !self.assistant && !self.turn
    }
}

fn agents_in_scope(db: &Connection, scope: Scope<'_>) -> Result<Vec<(String, i64)>, String> {
    let agents: Vec<_> = match scope {
        Scope::Host(Some(WORKFLOWS_USAGE_ID)) => return Ok(Vec::new()),
        Scope::Agent(agent) | Scope::Host(Some(agent)) => {
            let mut query = db
                .prepare("SELECT id, created_at FROM agents WHERE id = ?1")
                .map_err(read_error)?;
            read_agents(&mut query, [agent])?
        }
        Scope::Host(None) => {
            let mut query = db
                .prepare("SELECT id, created_at FROM agents ORDER BY id")
                .map_err(read_error)?;
            return read_agents(&mut query, []);
        }
    };
    if agents.is_empty() {
        return Err("Agent not found.".into());
    }
    Ok(agents)
}

fn read_agents(
    query: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<(String, i64)>, String> {
    query
        .query_map(params, |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(read_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(read_error)
}

fn read_error(_: rusqlite::Error) -> String {
    READ_ERROR.into()
}

fn read(db: &Connection, input: &Input<'_>) -> Result<Value, String> {
    let agents = agents_in_scope(db, input.scope)?;
    let earliest_agent = if matches!(input.scope, Scope::Host(Some(WORKFLOWS_USAGE_ID))) {
        db.query_row("SELECT MIN(created_at) FROM agents", [], |row| row.get(0))
            .map_err(read_error)?
    } else {
        agents.iter().map(|(_, created)| *created).min()
    };
    let mut first_message = db
        .prepare("SELECT MIN(created_at) FROM messages WHERE agent_id = ?1")
        .map_err(read_error)?;

    // Select a padded UTC range, then bucket by the requested civil date. This avoids assuming
    // a local midnight exists or that daylight-saving days have 24 hours.
    let midnight = |date: NaiveDate| {
        date.and_time(chrono::NaiveTime::MIN)
            .and_utc()
            .timestamp_millis()
    };
    const DAY_MS: i64 = 86_400_000;
    let from = midnight(input.start) - DAY_MS;
    let until = midnight(input.end) + 2 * DAY_MS;
    let mut query = db
        .prepare(
            "SELECT created_at, role, ext_id FROM messages
         WHERE agent_id = ?1 AND created_at >= ?2 AND created_at < ?3
           AND (role IN ('user', 'assistant', 'agent', 'routine', 'task-report', 'routine-wait')
                OR (role = 'system' AND content = ?4))
         ORDER BY created_at, id",
        )
        .map_err(read_error)?;

    let day_count = (input.end - input.start).num_days() as usize + 1;
    let mut days: Vec<Totals> = (0..day_count).map(|_| Totals::default()).collect();
    let mut totals = Totals::default();
    let mut agent_rows = Vec::new();
    let mut collected_since = None;
    let mut updated_at = None;
    let mut session = 0;
    for (agent, _) in agents {
        let first: Option<i64> = first_message
            .query_row([&agent], |row| row.get(0))
            .map_err(read_error)?;
        if let Some(first) = first.and_then(DateTime::from_timestamp_millis) {
            collected_since = Some(collected_since.map_or(first, |earliest| first.min(earliest)));
        }
        let mut rows = query
            .query(params![&agent, from, until, crate::ob::CONTEXT_RESET])
            .map_err(read_error)?;
        let mut agent_totals = Totals::default();
        let mut has_activity = false;
        // A new agent or context reset starts a separate session. The monotonic number keeps
        // sessions distinct in the shared daily and overall buckets.
        session += 1;
        while let Some(row) = rows.next().map_err(read_error)? {
            let role: String = row.get(1).map_err(read_error)?;
            if role == "system" {
                session += 1;
                continue;
            }
            let timestamp: i64 = row.get(0).map_err(read_error)?;
            let external_id: Option<String> = row.get(2).map_err(read_error)?;
            let activity = Activity::from_message(&role, external_id.as_deref());
            let Some(time) = DateTime::from_timestamp_millis(timestamp) else {
                continue;
            };
            let date = input.zone.date(time);
            if activity.is_empty() || date < input.start || date > input.end {
                continue;
            }
            let index = (date - input.start).num_days() as usize;
            days[index].add(activity, session);
            totals.add(activity, session);
            agent_totals.add(activity, session);
            has_activity = true;
            updated_at = Some(updated_at.map_or(timestamp, |latest| timestamp.max(latest)));
        }
        if has_activity && matches!(input.scope, Scope::Host(_)) {
            let mut row = agent_totals.wire();
            row["agentId"] = json!(agent);
            row["share"] = json!(0);
            agent_rows.push(row);
        }
    }
    let daily: Vec<Value> = days
        .iter()
        .enumerate()
        .map(|(index, day)| {
            let mut value = day.wire();
            value["date"] = json!((input.start + Days::new(index as u64)).to_string());
            value
        })
        .collect();
    let collection_started_at = collected_since
        .or_else(|| earliest_agent.and_then(DateTime::from_timestamp_millis))
        .unwrap_or(DateTime::UNIX_EPOCH);
    let mut report = json!({
        "startDate": input.start.to_string(),
        "endDate": input.end.to_string(),
        "timeZone": input.zone_name,
        "collectionStartedAt": crate::schedule::iso(collection_started_at.timestamp_millis()),
        "updatedAt": updated_at.map(crate::schedule::iso),
        "totals": totals.wire(),
        "daily": daily,
        "models": [],
    });
    if let Scope::Agent(agent) | Scope::Host(Some(agent)) = input.scope {
        report["agentId"] = json!(agent);
    }
    if matches!(input.scope, Scope::Host(_)) {
        report["agents"] = json!(agent_rows);
        report["providerDaily"] = json!([]);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(zone: &str) -> Value {
        json!({
            "agentId": "fixture-a", "timeZone": zone,
            "startDate": "2026-03-08", "endDate": "2026-03-09",
        })
    }

    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE agents (id TEXT PRIMARY KEY, created_at INTEGER NOT NULL);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, agent_id TEXT, role TEXT,
                                    content TEXT, created_at INTEGER NOT NULL, ext_id TEXT);
             CREATE INDEX messages_agent_created ON messages(agent_id, created_at);",
        )
        .unwrap();
        for agent in ["fixture-a", "fixture-b"] {
            db.execute(
                "INSERT INTO agents VALUES (?1, ?2)",
                params![agent, ms("2026-01-01T00:00:00Z")],
            )
            .unwrap();
        }
        db
    }

    fn ms(time: &str) -> i64 {
        DateTime::parse_from_rfc3339(time)
            .unwrap()
            .timestamp_millis()
    }

    fn message(db: &Connection, agent: &str, role: &str, time: &str, ext_id: Option<&str>) {
        let content = if role == "system" {
            crate::ob::CONTEXT_RESET
        } else {
            "fixture"
        };
        db.execute(
            "INSERT INTO messages (agent_id, role, content, created_at, ext_id) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![agent, role, content, ms(time), ext_id],
        )
        .unwrap();
    }

    #[test]
    fn scopes_legacy_and_current_chat_history_by_agent_and_civil_day() {
        let db = fixture();
        for (role, time, external) in [
            ("user", "2026-03-08T04:59:59.999Z", None),
            ("user", "2026-03-08T05:00:00Z", None),
            ("assistant", "2026-03-08T06:30:00Z", None),
            ("tool", "2026-03-08T06:45:00Z", None),
            ("user", "2026-03-08T07:00:00Z", Some("q100")),
            ("error", "2026-03-08T08:00:00Z", None),
            ("system", "2026-03-08T12:00:00Z", None),
            ("agent", "2026-03-08T13:00:00Z", Some("q101")),
            ("assistant", "2026-03-09T03:59:59.999Z", None),
            ("routine", "2026-03-09T04:00:00Z", Some("q102")),
            ("assistant", "2026-03-10T04:00:00Z", None),
        ] {
            message(&db, "fixture-a", role, time, external);
        }
        message(
            &db,
            "fixture-b",
            "user",
            "2026-03-08T12:00:00Z",
            Some("q103"),
        );
        message(
            &db,
            "separate-task",
            "user",
            "2026-03-08T12:00:01Z",
            Some("q104"),
        );
        let input = request("America/New_York");
        let report = read(&db, &Input::parse(&input, Kind::Agent).unwrap()).unwrap();
        assert_eq!(report["agentId"], "fixture-a");
        assert_eq!(report["collectionStartedAt"], "2026-03-08T04:59:59.999Z");
        assert_eq!(report["updatedAt"], "2026-03-09T04:00:00.000Z");
        assert_eq!(report["daily"].as_array().unwrap().len(), 2);
        assert_eq!(report["daily"][0]["date"], "2026-03-08");
        assert_eq!(report["daily"][0]["sessions"], 2);
        assert_eq!(report["daily"][0]["turns"], 3);
        assert_eq!(report["daily"][0]["assistantMessages"], 2);
        assert_eq!(report["daily"][1]["date"], "2026-03-09");
        assert_eq!(report["daily"][1]["sessions"], 1);
        assert_eq!(report["daily"][1]["turns"], 1);
        assert_eq!(report["totals"]["sessions"], 2);
        assert_eq!(report["totals"]["userMessages"], 3);
        assert_eq!(report["totals"]["assistantMessages"], 2);
        assert_eq!(report["totals"]["turns"], 4);
        assert_eq!(report["totals"]["missingUsageTurns"], 4);
        assert_eq!(report["totals"]["processedTokens"], 0);
        assert!(report["totals"]["estimatedCostUsd"].is_null());
        for key in ["uncachedInput", "cachedInput", "cacheCreation", "output"] {
            assert!(report["totals"][key].is_null());
        }
        assert_eq!(report["models"], json!([]));
    }

    #[test]
    fn supports_fixed_offsets_and_distinguishes_empty_history_from_unknown_agent() {
        let db = fixture();
        for zone in ["+05:30", "+0530", "+05", "-08"] {
            assert!(Input::parse(&request(zone), Kind::Agent).is_ok(), "{zone}");
        }
        let input = request("+05:30");
        let parsed = Input::parse(&input, Kind::Agent).unwrap();
        let empty = read(&db, &parsed).unwrap();
        assert!(empty["updatedAt"].is_null());
        assert_eq!(empty["collectionStartedAt"], "2026-01-01T00:00:00.000Z");
        assert_eq!(empty["daily"][0]["turns"], 0);
        message(&db, "fixture-a", "user", "2026-03-07T18:30:00Z", Some("q1"));
        let report = read(&db, &parsed).unwrap();
        assert_eq!(report["timeZone"], "+05:30");
        assert_eq!(report["daily"][0]["turns"], 1);
        assert_eq!(report["daily"][1]["turns"], 0);
        let mut unknown = input;
        unknown["agentId"] = json!("missing");
        assert_eq!(
            read(&db, &Input::parse(&unknown, Kind::Agent).unwrap()),
            Err("Agent not found.".into())
        );
    }

    #[test]
    fn host_aggregates_registered_agents_and_keeps_sessions_distinct() {
        let db = fixture();
        for (agent, role, time, id) in [
            ("fixture-a", "user", "2026-03-08T15:00:00Z", Some("q1")),
            ("fixture-a", "user", "2026-03-09T15:00:00Z", Some("q2")),
            ("fixture-b", "user", "2026-03-08T10:00:00Z", Some("q3")),
            ("fixture-b", "system", "2026-03-08T11:00:00Z", None),
            ("fixture-b", "user", "2026-03-08T12:00:00Z", Some("q4")),
            ("separate-task", "user", "2026-03-09T18:00:00Z", Some("q5")),
        ] {
            message(&db, agent, role, time, id);
        }

        let mut input = request("UTC");
        let agent_report = read(&db, &Input::parse(&input, Kind::Agent).unwrap()).unwrap();
        let filtered = read(&db, &Input::parse(&input, Kind::Host).unwrap()).unwrap();
        assert_eq!(filtered["agentId"], "fixture-a");
        assert_eq!(filtered["totals"], agent_report["totals"]);
        assert_eq!(filtered["agents"].as_array().unwrap().len(), 1);

        input.as_object_mut().unwrap().remove("agentId");
        let report = read(&db, &Input::parse(&input, Kind::Host).unwrap()).unwrap();
        assert!(report.get("agentId").is_none());
        assert_eq!(report["totals"]["turns"], 4);
        assert_eq!(report["totals"]["sessions"], 3);
        assert_eq!(report["totals"]["missingUsageTurns"], 4);
        assert_eq!(report["daily"][0]["sessions"], 3);
        assert_eq!(report["daily"][1]["sessions"], 1);
        assert_eq!(report["agents"][0]["agentId"], "fixture-a");
        assert_eq!(report["agents"][1]["sessions"], 2);
        assert_eq!(report["agents"][1]["share"], 0);
        assert_eq!(report["providerDaily"], json!([]));
        assert_eq!(report["collectionStartedAt"], "2026-03-08T10:00:00.000Z");
        assert_eq!(report["updatedAt"], "2026-03-09T15:00:00.000Z");
    }

    #[test]
    fn host_distinguishes_no_activity_invalid_filters_and_unknown_agents() {
        let db = fixture();
        let mut input = request("UTC");
        for value in [Value::Null, json!(""), json!(5)] {
            input["agentId"] = value;
            assert_eq!(Input::parse(&input, Kind::Host).err(), Some(INVALID_FILTER));
        }

        input["agentId"] = json!("missing");
        assert_eq!(
            read(&db, &Input::parse(&input, Kind::Host).unwrap()),
            Err("Agent not found.".into())
        );

        input["agentId"] = json!(WORKFLOWS_USAGE_ID);
        let workflows = read(&db, &Input::parse(&input, Kind::Host).unwrap()).unwrap();
        assert_eq!(workflows["agentId"], WORKFLOWS_USAGE_ID);
        assert_eq!(workflows["agents"], json!([]));
        assert!(workflows["updatedAt"].is_null());

        input.as_object_mut().unwrap().remove("agentId");
        let report = read(&db, &Input::parse(&input, Kind::Host).unwrap()).unwrap();
        assert_eq!(report["totals"]["turns"], 0);
        assert_eq!(report["agents"], json!([]));
        assert_eq!(report["collectionStartedAt"], "2026-01-01T00:00:00.000Z");
    }

    #[test]
    fn rejects_invalid_dates_zones_and_ranges() {
        for (field, value, error) in [
            ("agentId", "", INVALID_REQUEST),
            ("startDate", "2026-02-30", INVALID_DATE),
            ("startDate", "-001-01-01", INVALID_DATE),
            ("startDate", "2026-3-08", INVALID_DATE),
            (
                "endDate",
                "2026-03-07",
                "Choose an analytics range of at most 367 days.",
            ),
            (
                "endDate",
                "2027-03-10",
                "Choose an analytics range of at most 367 days.",
            ),
            ("timeZone", "Europe/Invented", INVALID_ZONE),
            ("timeZone", "+24:00", INVALID_ZONE),
            ("timeZone", "-05:60", INVALID_ZONE),
        ] {
            let mut input = request("UTC");
            input[field] = json!(value);
            assert_eq!(Input::parse(&input, Kind::Agent).err(), Some(error));
        }
        let mut max = request("america/new_york");
        max["endDate"] = json!("2027-03-09");
        assert!(Input::parse(&max, Kind::Agent).is_ok());
    }
}
