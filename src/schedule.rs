//! Routine schedule math, ported from OpenBot's
//! packages/team-client/src/routine-schedule.ts: the next occurrence of every
//! schedule kind in an IANA timezone, cron parsing and the save-time checks.
//! Instants are UTC milliseconds. Errors are OpenBot's English source texts,
//! which the renderer translates.

use chrono::{Datelike, LocalResult, NaiveDate, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use serde_json::Value;
use std::collections::BTreeSet;

pub const MINIMUM_INTERVAL_MINUTES: i64 = 3;
const MINIMUM_INTERVAL_MS: i64 = MINIMUM_INTERVAL_MINUTES * 60_000;
const MAX_SEARCH_DAYS: i64 = 366 * 5;
const MAX_GAP_MINUTES: i64 = 3 * 60;
const DAY_MS: i64 = 86_400_000;
pub const CRON_LIMIT: usize = 255;

pub type Error = String;

fn err(text: &str) -> Error {
    text.to_string()
}

fn too_short(fixed: bool) -> Error {
    let m = MINIMUM_INTERVAL_MINUTES;
    if fixed {
        format!(
            "Routine intervals must be at least {m} minutes. Use {m} minutes or more, or a fixed time."
        )
    } else {
        format!(
            "Routine intervals must be at least {m} minutes. Use {m} minutes or more, or a daily, weekly, or cron schedule."
        )
    }
}

const SCHEDULE_INVALID: &str = "The routine schedule is invalid.";
const NO_OCCURRENCE: &str = "The schedule has no occurrence within the next five years.";
const ONCE_PASSED: &str =
    "The time of this one-time routine is in the past. Choose a later date or time.";
const TIMEZONE_INVALID: &str = "The routine timezone is invalid.";
const ANCHOR_INVALID: &str = "The routine interval anchor is invalid.";
const CRON_FIELDS: &str = "Custom schedules must use five cron fields.";

fn cron_value_invalid(field: &str) -> Error {
    format!("The cron {field} value is invalid.")
}

// ---- parsing the schedule JSON (contracts' isRoutineSchedule) -----------------

#[derive(Clone, Debug, PartialEq)]
pub enum Days {
    EveryDay,
    OfWeek(Vec<u32>),
    OfMonth(Vec<u32>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum TimeSel {
    At(u32, u32),
    Every { amount: i64, hours: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Schedule {
    Hourly {
        minute: u32,
    },
    Daily {
        hour: u32,
        minute: u32,
    },
    Weekdays {
        hour: u32,
        minute: u32,
    },
    Weekly {
        weekday: u32,
        hour: u32,
        minute: u32,
    },
    Monthly {
        day: u32,
        hour: u32,
        minute: u32,
    },
    Interval {
        amount: i64,
        unit_ms: i64,
        anchor: Option<i64>,
    },
    Advanced {
        months: Vec<u32>,
        days: Days,
        time: TimeSel,
    },
    Custom {
        expression: String,
    },
    Once {
        date: NaiveDate,
        hour: u32,
        minute: u32,
    },
}

fn int_in(v: &Value, lo: i64, hi: i64) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n >= lo as f64 && n <= hi as f64).then_some(n as i64)
}

/// `HH:MM`, 00:00–23:59.
pub fn parse_time(v: &Value) -> Option<(u32, u32)> {
    let s = v.as_str()?;
    let b = s.as_bytes();
    if b.len() != 5
        || b[2] != b':'
        || !b
            .iter()
            .enumerate()
            .all(|(i, c)| i == 2 || c.is_ascii_digit())
    {
        return None;
    }
    let h: u32 = s[..2].parse().ok()?;
    let m: u32 = s[3..].parse().ok()?;
    (h <= 23 && m <= 59).then_some((h, m))
}

pub fn parse_date(v: &Value) -> Option<NaiveDate> {
    let s = v.as_str()?;
    if s.len() != 10 || s.as_bytes()[4] != b'-' || s.as_bytes()[7] != b'-' {
        return None;
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

/// JavaScript's `Date.parse` for the ISO strings OpenBot stores.
pub fn parse_instant(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.timestamp_millis())
        .or_else(|| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .ok()
                .map(|d| d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis())
        })
}

pub fn iso(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

fn int_list(v: &Value, lo: i64, hi: i64) -> Option<Vec<u32>> {
    let a = v.as_array()?;
    if a.is_empty() {
        return None;
    }
    a.iter()
        .map(|x| int_in(x, lo, hi).map(|n| n as u32))
        .collect()
}

impl Schedule {
    /// The contract's `isRoutineSchedule`. An interval's anchor must parse.
    pub fn parse(v: &Value) -> Option<Schedule> {
        let time = |key: &str| parse_time(&v[key]);
        Some(match v["kind"].as_str()? {
            "hourly" => Schedule::Hourly {
                minute: int_in(&v["minute"], 0, 59)? as u32,
            },
            "daily" => {
                let (hour, minute) = time("time")?;
                Schedule::Daily { hour, minute }
            }
            "weekdays" => {
                let (hour, minute) = time("time")?;
                Schedule::Weekdays { hour, minute }
            }
            "weekly" => {
                let weekday = int_in(&v["weekday"], 0, 6)? as u32;
                let (hour, minute) = time("time")?;
                Schedule::Weekly {
                    weekday,
                    hour,
                    minute,
                }
            }
            "monthly" => {
                let day = int_in(&v["day"], 1, 31)? as u32;
                let (hour, minute) = time("time")?;
                Schedule::Monthly { day, hour, minute }
            }
            "interval" => {
                let amount = int_in(&v["amount"], 1, 100_000)?;
                let unit_ms = match v["unit"].as_str()? {
                    "minutes" => 60_000,
                    "hours" => 3_600_000,
                    "days" => DAY_MS,
                    _ => return None,
                };
                let anchor = parse_instant(v["anchorAt"].as_str()?);
                anchor?;
                Schedule::Interval {
                    amount,
                    unit_ms,
                    anchor,
                }
            }
            "advanced" => {
                let months = int_list(&v["months"], 1, 12)?;
                let d = &v["days"];
                let days = match d["kind"].as_str()? {
                    "every-day" => Days::EveryDay,
                    "days-of-week" => Days::OfWeek(int_list(&d["days"], 0, 6)?),
                    "days-of-month" => Days::OfMonth(int_list(&d["days"], 1, 31)?),
                    _ => return None,
                };
                let t = &v["time"];
                let time = match t["kind"].as_str()? {
                    "at-time" => {
                        let (h, m) = parse_time(&t["time"])?;
                        TimeSel::At(h, m)
                    }
                    "every" => TimeSel::Every {
                        amount: int_in(&t["amount"], 1, 100_000)?,
                        hours: match t["unit"].as_str()? {
                            "minutes" => false,
                            "hours" => true,
                            _ => return None,
                        },
                    },
                    _ => return None,
                };
                Schedule::Advanced { months, days, time }
            }
            "custom" => {
                let expression = v["expression"].as_str()?;
                if expression.is_empty() || expression.encode_utf16().count() > CRON_LIMIT {
                    return None;
                }
                Schedule::Custom {
                    expression: expression.to_string(),
                }
            }
            "once" => {
                let date = parse_date(&v["date"])?;
                let (hour, minute) = time("time")?;
                Schedule::Once { date, hour, minute }
            }
            _ => return None,
        })
    }

    pub fn is_once(&self) -> bool {
        matches!(self, Schedule::Once { .. })
    }
}

/// `normalizeRoutineSchedule`: an interval without a valid anchor starts now.
pub fn normalize(v: &Value, now: i64) -> Value {
    let mut out = v.clone();
    if v["kind"] == "interval" && v["anchorAt"].as_str().and_then(parse_instant).is_none() {
        out["anchorAt"] = Value::String(iso(now));
    }
    out
}

pub fn timezone(name: &str) -> Result<Tz, Error> {
    Tz::from_str_insensitive(name).map_err(|_| err(TIMEZONE_INVALID))
}

// ---- validation ------------------------------------------------------------

/// `validateStoredRoutineSchedule`.
pub fn validate_stored(v: &Value, tz_name: &str) -> Result<(Schedule, Tz), Error> {
    let schedule = Schedule::parse(v).ok_or_else(|| err(SCHEDULE_INVALID))?;
    let tz = timezone(tz_name)?;
    match &schedule {
        Schedule::Interval {
            amount, unit_ms, ..
        } => {
            if amount * unit_ms < MINIMUM_INTERVAL_MS {
                return Err(too_short(false));
            }
        }
        Schedule::Advanced {
            time: TimeSel::Every { amount, hours },
            ..
        } => {
            if amount * if *hours { 3_600_000 } else { 60_000 } < MINIMUM_INTERVAL_MS {
                return Err(too_short(true));
            }
        }
        Schedule::Custom { expression } => {
            if runs_too_close(&parse_cron(expression)?, tz) {
                return Err(format!(
                    "Custom schedules must run no more often than every {MINIMUM_INTERVAL_MINUTES} minutes."
                ));
            }
        }
        _ => {}
    }
    Ok((schedule, tz))
}

/// `validateRoutineSchedule`: the stored checks plus the save-time ones.
pub fn validate(v: &Value, tz_name: &str) -> Result<(Schedule, Tz), Error> {
    let (schedule, tz) = validate_stored(v, tz_name)?;
    if let Schedule::Custom { expression } = &schedule {
        validate_cron_save_syntax(expression)?;
    }
    if let Schedule::Advanced {
        time: TimeSel::Every { .. },
        ..
    } = &schedule
    {
        if runs_too_close(&cron_spec(&schedule)?, tz) {
            return Err(too_short(true));
        }
    }
    Ok((schedule, tz))
}

fn runs_too_close(spec: &CronSpec, tz: Tz) -> bool {
    let reference = parse_instant("2026-01-01T00:00:00.000Z").unwrap_or(0);
    let Ok(mut previous) = next_cron(spec, tz, reference) else {
        return false;
    };
    for _ in 0..200 {
        let Ok(next) = next_cron(spec, tz, previous) else {
            return false;
        };
        if next - previous < MINIMUM_INTERVAL_MS {
            return true;
        }
        previous = next;
    }
    false
}

// ---- occurrences -------------------------------------------------------------

/// `nextRoutineOccurrence`: validates, then the first occurrence after `after`.
pub fn next_occurrence(v: &Value, tz_name: &str, after: i64) -> Result<i64, Error> {
    let (schedule, tz) = validate_stored(v, tz_name)?;
    next_valid(&schedule, tz, after)
}

/// `nextValidRoutineOccurrence`.
pub fn next_valid(schedule: &Schedule, tz: Tz, after: i64) -> Result<i64, Error> {
    match schedule {
        Schedule::Once { .. } => {
            let due = once_instant(schedule, tz)?;
            if after < due {
                Ok(due)
            } else {
                Err(err(ONCE_PASSED))
            }
        }
        Schedule::Interval {
            amount,
            unit_ms,
            anchor,
        } => {
            let duration = amount * unit_ms;
            let anchor = anchor.ok_or_else(|| err(ANCHOR_INVALID))?;
            if after < anchor {
                return Ok(anchor);
            }
            let elapsed = after - anchor;
            Ok(anchor + (elapsed.div_euclid(duration) + 1) * duration)
        }
        _ => next_cron(&cron_spec(schedule)?, tz, after),
    }
}

/// `routineOnceInstant`: the date and time in the zone, moved past a DST gap.
pub fn once_instant(schedule: &Schedule, tz: Tz) -> Result<i64, Error> {
    let Schedule::Once { date, hour, minute } = schedule else {
        return Err(err(SCHEDULE_INVALID));
    };
    let start = date
        .and_hms_opt(*hour, *minute, 0)
        .ok_or_else(|| err(SCHEDULE_INVALID))?;
    for step in 0..=MAX_GAP_MINUTES {
        let local = start + chrono::Duration::minutes(step);
        if let Some(first) = candidates_naive(local, tz).first() {
            return Ok(*first);
        }
    }
    Err(err(NO_OCCURRENCE))
}

/// `collapseMissedOccurrences`.
pub fn collapse_missed(v: &Value, tz_name: &str, from: i64, now: i64) -> Result<(i64, i64), Error> {
    let mut scheduled_for = from;
    let mut next = next_occurrence(v, tz_name, scheduled_for)?;
    while next <= now {
        scheduled_for = next;
        next = next_occurrence(v, tz_name, scheduled_for)?;
    }
    Ok((scheduled_for, next))
}

// ---- cron ---------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Field {
    values: Vec<u32>,
    wildcard: bool,
}

#[derive(Clone, Debug)]
struct CronSpec {
    minute: Field,
    hour: Field,
    day: Field,
    month: Field,
    weekday: Field,
    exact: Option<BTreeSet<(u32, u32)>>,
}

fn field(values: impl IntoIterator<Item = u32>) -> Field {
    let set: BTreeSet<u32> = values.into_iter().collect();
    Field {
        values: set.into_iter().collect(),
        wildcard: false,
    }
}

fn wildcard(lo: u32, hi: u32) -> Field {
    Field {
        values: (lo..=hi).collect(),
        wildcard: true,
    }
}

fn stepped(lo: u32, hi: u32, step: i64) -> Vec<u32> {
    (lo..=hi).step_by(step.max(1) as usize).collect()
}

fn cron_spec(schedule: &Schedule) -> Result<CronSpec, Error> {
    let spec = |minute, hour, day, month, weekday| CronSpec {
        minute,
        hour,
        day,
        month,
        weekday,
        exact: None,
    };
    Ok(match schedule {
        Schedule::Hourly { minute } => spec(
            field([*minute]),
            wildcard(0, 23),
            wildcard(1, 31),
            wildcard(1, 12),
            wildcard(0, 6),
        ),
        Schedule::Daily { hour, minute } => spec(
            field([*minute]),
            field([*hour]),
            wildcard(1, 31),
            wildcard(1, 12),
            wildcard(0, 6),
        ),
        Schedule::Weekdays { hour, minute } => spec(
            field([*minute]),
            field([*hour]),
            wildcard(1, 31),
            wildcard(1, 12),
            field([1, 2, 3, 4, 5]),
        ),
        Schedule::Weekly {
            weekday,
            hour,
            minute,
        } => spec(
            field([*minute]),
            field([*hour]),
            wildcard(1, 31),
            wildcard(1, 12),
            field([*weekday]),
        ),
        Schedule::Monthly { day, hour, minute } => spec(
            field([*minute]),
            field([*hour]),
            field([*day]),
            wildcard(1, 12),
            wildcard(0, 6),
        ),
        Schedule::Advanced { months, days, time } => {
            let day = match days {
                Days::OfMonth(d) => field(d.iter().copied()),
                _ => wildcard(1, 31),
            };
            let weekday = match days {
                Days::OfWeek(d) => field(d.iter().copied()),
                _ => wildcard(0, 6),
            };
            match time {
                TimeSel::Every { amount, hours } => {
                    let minutes = if *hours {
                        vec![0]
                    } else {
                        stepped(0, 59, *amount)
                    };
                    let hrs = if *hours {
                        stepped(0, 23, *amount)
                    } else {
                        stepped(0, 23, 1)
                    };
                    spec(
                        field(minutes),
                        field(hrs),
                        day,
                        field(months.iter().copied()),
                        weekday,
                    )
                }
                TimeSel::At(h, m) => CronSpec {
                    minute: field([*m]),
                    hour: field([*h]),
                    day,
                    month: field(months.iter().copied()),
                    weekday,
                    exact: Some([(*h, *m)].into_iter().collect()),
                },
            }
        }
        Schedule::Custom { expression } => parse_cron(expression)?,
        Schedule::Interval { .. } | Schedule::Once { .. } => return Err(err(SCHEDULE_INVALID)),
    })
}

fn five_fields(expression: &str) -> Result<Vec<&str>, Error> {
    let values: Vec<&str> = expression.split_whitespace().collect();
    if values.len() != 5 {
        Err(err(CRON_FIELDS))
    } else {
        Ok(values)
    }
}

fn parse_cron(expression: &str) -> Result<CronSpec, Error> {
    let v = five_fields(expression)?;
    Ok(CronSpec {
        minute: parse_cron_field(v[0], 0, 59, "minute", false)?,
        hour: parse_cron_field(v[1], 0, 23, "hour", false)?,
        day: parse_cron_field(v[2], 1, 31, "day", false)?,
        month: parse_cron_field(v[3], 1, 12, "month", false)?,
        weekday: parse_cron_field(v[4], 0, 6, "weekday", true)?,
        exact: None,
    })
}

fn decimal(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn validate_cron_save_syntax(expression: &str) -> Result<(), Error> {
    let v = five_fields(expression)?;
    for (source, label) in v.iter().zip(["minute", "hour", "day", "month", "weekday"]) {
        for segment in source.split(',') {
            let mut parts = segment.split('/');
            let range = parts.next().unwrap_or("");
            let step = parts.next();
            let extra = parts.next().is_some();
            let bounds: Vec<&str> = if range == "*" {
                vec![]
            } else {
                range.split('-').collect()
            };
            if extra || !bounds.iter().chain(step.iter()).all(|x| decimal(x)) {
                return Err(cron_value_invalid(label));
            }
        }
    }
    Ok(())
}

/// JavaScript's `Number(text)` for cron parts: trimmed decimal, empty is 0.
fn js_number(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return Some(0.0);
    }
    t.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn js_int(s: &str) -> Option<i64> {
    js_number(s).filter(|n| n.fract() == 0.0).map(|n| n as i64)
}

fn parse_cron_field(
    source: &str,
    lo: i64,
    hi: i64,
    label: &str,
    sunday_alias: bool,
) -> Result<Field, Error> {
    let wildcard = source == "*";
    let mut result = BTreeSet::new();
    for segment in source.split(',') {
        let mut parts = segment.split('/');
        let range = parts.next().unwrap_or("");
        let step = match parts.next() {
            None => 1,
            Some(s) => match js_int(s) {
                Some(n) if n >= 1 => n,
                _ => return Err(format!("The cron {label} step is invalid.")),
            },
        };
        let (start, end) = if range == "*" {
            (Some(lo), Some(hi))
        } else if range.contains('-') {
            let bits: Vec<&str> = range.split('-').collect();
            if bits.len() != 2 {
                return Err(format!("The cron {label} range is invalid."));
            }
            (js_int(bits[0]), js_int(bits[1]))
        } else {
            let n = js_int(range);
            (n, n)
        };
        let max = if sunday_alias { 7 } else { hi };
        let (Some(start), Some(end)) = (start, end) else {
            return Err(cron_value_invalid(label));
        };
        if start < lo || end > max || end < start {
            return Err(cron_value_invalid(label));
        }
        let mut value = start;
        while value <= end {
            result.insert(if sunday_alias && value == 7 {
                0
            } else {
                value as u32
            });
            value += step;
        }
    }
    if result.is_empty() {
        return Err(format!("The cron {label} field is empty."));
    }
    Ok(Field {
        values: result.into_iter().collect(),
        wildcard,
    })
}

struct Parts {
    date: NaiveDate,
    hour: u32,
    minute: u32,
}

fn zoned(ms: i64, tz: Tz) -> Parts {
    let d = Utc
        .timestamp_millis_opt(ms)
        .single()
        .unwrap_or_default()
        .with_timezone(&tz);
    Parts {
        date: d.date_naive(),
        hour: d.hour(),
        minute: d.minute(),
    }
}

/// The instants that show this wall-clock minute in the zone, earliest first:
/// none in a DST gap, two in a repeated hour.
fn candidates_naive(local: chrono::NaiveDateTime, tz: Tz) -> Vec<i64> {
    match tz.from_local_datetime(&local) {
        LocalResult::Single(d) => vec![d.timestamp_millis()],
        LocalResult::Ambiguous(a, b) => {
            let (a, b) = (a.timestamp_millis(), b.timestamp_millis());
            vec![a.min(b), a.max(b)]
        }
        LocalResult::None => vec![],
    }
}

fn candidates(date: NaiveDate, hour: u32, minute: u32, tz: Tz) -> Vec<i64> {
    date.and_hms_opt(hour, minute, 0)
        .map(|l| candidates_naive(l, tz))
        .unwrap_or_default()
}

fn next_cron(spec: &CronSpec, tz: Tz, after: i64) -> Result<i64, Error> {
    let start = zoned(after, tz);
    let repeated_start = candidates(start.date, start.hour, start.minute, tz).len() > 1;
    for offset in 0..=MAX_SEARCH_DAYS {
        let Some(current) = start
            .date
            .checked_add_signed(chrono::Duration::days(offset))
        else {
            break;
        };
        let (month, day, weekday) = (
            current.month(),
            current.day(),
            current.weekday().num_days_from_sunday(),
        );
        if !spec.month.values.contains(&month) {
            continue;
        }
        let day_matches = spec.day.values.contains(&day);
        let weekday_matches = spec.weekday.values.contains(&weekday);
        let calendar_matches = match (spec.day.wildcard, spec.weekday.wildcard) {
            (true, true) => true,
            (true, false) => weekday_matches,
            (false, true) => day_matches,
            (false, false) => day_matches || weekday_matches,
        };
        if !calendar_matches {
            continue;
        }
        let mut repeated: Option<i64> = None;
        for &hour in &spec.hour.values {
            for &minute in &spec.minute.values {
                if spec
                    .exact
                    .as_ref()
                    .is_some_and(|e| !e.contains(&(hour, minute)))
                {
                    continue;
                }
                if offset == 0
                    && (hour < start.hour || (hour == start.hour && minute < start.minute))
                    && !repeated_start
                {
                    continue;
                }
                for (index, candidate) in candidates(current, hour, minute, tz)
                    .into_iter()
                    .enumerate()
                {
                    if candidate <= after {
                        continue;
                    }
                    if index == 0 {
                        return Ok(match repeated {
                            Some(r) if r < candidate => r,
                            _ => candidate,
                        });
                    }
                    if repeated.is_none_or(|r| candidate < r) {
                        repeated = Some(candidate);
                    }
                }
            }
        }
        if let Some(r) = repeated {
            return Ok(r);
        }
    }
    Err(err(NO_OCCURRENCE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(s: &str) -> i64 {
        parse_instant(s).unwrap()
    }

    #[test]
    fn daily_in_sao_paulo() {
        let s = json!({"kind": "daily", "time": "09:00"});
        let next =
            next_occurrence(&s, "America/Sao_Paulo", at("2026-03-10T13:00:00.000Z")).unwrap();
        assert_eq!(iso(next), "2026-03-11T12:00:00.000Z");
    }

    #[test]
    fn weekdays_skip_weekend() {
        let s = json!({"kind": "weekdays", "time": "08:30"});
        // Friday 2026-03-13 after 08:30 UTC -> Monday.
        let next = next_occurrence(&s, "UTC", at("2026-03-13T09:00:00.000Z")).unwrap();
        assert_eq!(iso(next), "2026-03-16T08:30:00.000Z");
    }

    #[test]
    fn interval_from_anchor() {
        let s = json!({"kind": "interval", "amount": 2, "unit": "hours", "anchorAt": "2026-01-01T00:00:00.000Z"});
        assert_eq!(
            iso(next_occurrence(&s, "UTC", at("2026-01-01T05:00:00.000Z")).unwrap()),
            "2026-01-01T06:00:00.000Z"
        );
        let short = json!({"kind": "interval", "amount": 2, "unit": "minutes", "anchorAt": "2026-01-01T00:00:00.000Z"});
        assert!(
            validate(&short, "UTC")
                .unwrap_err()
                .contains("at least 3 minutes")
        );
    }

    #[test]
    fn cron_and_dst() {
        // New York springs forward 2026-03-08 02:00 -> 03:00: 02:30 does not exist that day.
        let s = json!({"kind": "custom", "expression": "30 2 * * *"});
        let next = next_occurrence(&s, "America/New_York", at("2026-03-07T12:00:00.000Z")).unwrap();
        assert_eq!(iso(next), "2026-03-09T06:30:00.000Z");
        assert!(validate(&json!({"kind": "custom", "expression": "* * * * *"}), "UTC").is_err());
        assert_eq!(
            validate(&json!({"kind": "custom", "expression": "1 2 3"}), "UTC").unwrap_err(),
            CRON_FIELDS
        );
        // Day-of-month and weekday both set: either matches.
        let s = json!({"kind": "custom", "expression": "0 12 1 * 1"});
        assert_eq!(
            iso(next_occurrence(&s, "UTC", at("2026-03-03T00:00:00.000Z")).unwrap()),
            "2026-03-09T12:00:00.000Z"
        );
    }

    #[test]
    fn once_and_monthly() {
        let s = json!({"kind": "once", "date": "2026-05-01", "time": "10:00"});
        assert_eq!(
            iso(next_occurrence(&s, "UTC", at("2026-04-01T00:00:00.000Z")).unwrap()),
            "2026-05-01T10:00:00.000Z"
        );
        assert_eq!(
            next_occurrence(&s, "UTC", at("2026-06-01T00:00:00.000Z")).unwrap_err(),
            ONCE_PASSED
        );
        let m = json!({"kind": "monthly", "day": 31, "time": "07:00"});
        assert_eq!(
            iso(next_occurrence(&m, "UTC", at("2026-04-01T00:00:00.000Z")).unwrap()),
            "2026-05-31T07:00:00.000Z"
        );
    }

    #[test]
    fn advanced_every_hours() {
        let s = json!({"kind": "advanced", "months": [1,2,3,4,5,6,7,8,9,10,11,12], "days": {"kind": "days-of-week", "days": [2]}, "time": {"kind": "every", "amount": 6, "unit": "hours"}});
        // Tuesday 2026-03-10 07:00 UTC -> 12:00.
        assert_eq!(
            iso(next_occurrence(&s, "UTC", at("2026-03-10T07:00:00.000Z")).unwrap()),
            "2026-03-10T12:00:00.000Z"
        );
        assert!(validate(&json!({"kind": "daily", "time": "9:00"}), "UTC").is_err());
        assert_eq!(
            validate(&json!({"kind": "daily", "time": "09:00"}), "Mars/Base").unwrap_err(),
            TIMEZONE_INVALID
        );
    }
}

#[cfg(test)]
mod against_openbot {
    use super::*;

    /// Cases computed by OpenBot's own routine-schedule.ts (OPENRUST_SCHEDULE_CASES=<json>).
    #[test]
    fn matches_openbot() {
        let Ok(path) = std::env::var("OPENRUST_SCHEDULE_CASES") else {
            return;
        };
        let cases: Vec<Value> =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut bad = 0;
        for c in &cases {
            let after = parse_instant(c["after"].as_str().unwrap()).unwrap();
            let tz = c["tz"].as_str().unwrap();
            let got = validate(&c["s"], tz).and_then(|_| next_occurrence(&c["s"], tz, after));
            let (want_next, want_err) = (c["next"].as_str(), c["error"].as_str());
            let ok = match (&got, want_next, want_err) {
                (Ok(ms), Some(n), _) => iso(*ms) == n,
                (Err(e), None, Some(w)) => e == w,
                _ => false,
            };
            if !ok {
                bad += 1;
                eprintln!(
                    "{} {} {} -> {:?}, OpenBot {:?}/{:?}",
                    c["s"],
                    tz,
                    c["after"],
                    got.map(iso),
                    want_next,
                    want_err
                );
            }
        }
        assert_eq!(bad, 0, "{bad} of {} cases differ", cases.len());
    }
}
