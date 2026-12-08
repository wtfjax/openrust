//! Validate the chart block format before a card is saved.

use chrono::{DateTime, NaiveDate, NaiveDateTime};
use regex::Regex;
use std::sync::LazyLock;

pub fn source(text: &str) -> &str {
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)^\s*```chart[^\n]*\n(.*?)\n?```\s*$").unwrap());
    FENCE
        .captures(text)
        .and_then(|matched| matched.get(1))
        .map_or(text, |body| body.as_str())
}

const TYPES: &[&str] = &[
    "line",
    "area",
    "bar",
    "pie",
    "radar",
    "funnel",
    "scatter",
    "heatmap",
    "sankey",
    "gauge",
    "candlestick",
    "gantt",
];

#[derive(Clone, Copy)]
enum Column {
    Label,
    Number,
    OptionalNumber,
    Date,
}

fn columns(kind: &str, count: usize) -> Option<Vec<Column>> {
    use Column::*;
    let (required, optional): (&[Column], &[Column]) = match kind {
        "line" | "area" | "bar" | "radar" if (2..=9).contains(&count) => {
            let mut result = vec![OptionalNumber; count];
            result[0] = Label;
            return Some(result);
        }
        "pie" | "funnel" => (&[Label, Number], &[]),
        "scatter" => (&[Number, Number], &[Label]),
        "heatmap" => (&[Date, Number], &[]),
        "sankey" => (&[Label, Label, Number], &[]),
        "gauge" => (&[Number], &[Number]),
        "candlestick" => (&[Label, Number, Number, Number, Number], &[Number]),
        "gantt" => (&[Label, Date, Date], &[Label]),
        _ => return None,
    };
    (required.len()..=required.len() + optional.len())
        .contains(&count)
        .then(|| {
            required
                .iter()
                .chain(optional)
                .copied()
                .take(count)
                .collect()
        })
}

fn csv(line: &str) -> Option<Vec<String>> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut in_quote = false;
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if in_quote && chars.next_if_eq(&'"').is_some() => cell.push('"'),
            '"' if in_quote => in_quote = false,
            _ if in_quote => cell.push(ch),
            '"' if !quoted && cell.trim().is_empty() => {
                in_quote = true;
                quoted = true;
                cell.clear();
            }
            ',' => {
                cells.push(if quoted {
                    std::mem::take(&mut cell)
                } else {
                    cell.trim().into()
                });
                cell.clear();
                quoted = false;
            }
            _ if !quoted => cell.push(ch),
            _ if !ch.is_whitespace() => return None,
            _ => {}
        }
    }
    if in_quote {
        return None;
    }
    cells.push(if quoted { cell } else { cell.trim().into() });
    Some(cells)
}

// Outer None is invalid, inner None is an empty data cell.
fn number(text: &str) -> Option<Option<f64>> {
    static GROUPED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[-+]?\d{1,3}(,\d{3})+(\.\d+)?$").unwrap());
    if matches!(
        text.to_ascii_lowercase().as_str(),
        "" | "-" | "—" | "na" | "n/a" | "null" | "none"
    ) {
        return Some(None);
    }
    let mut plain: String = text
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '_')
        .collect();
    let sign_len = usize::from(plain.starts_with(['+', '-']));
    if let Some(currency) = plain[sign_len..]
        .chars()
        .next()
        .filter(|ch| "$€£¥".contains(*ch))
    {
        plain.drain(sign_len..sign_len + currency.len_utf8());
    }
    if plain.ends_with('%') {
        plain.pop();
    }
    if plain.contains(',') {
        if !GROUPED.is_match(&plain) {
            return None;
        }
        plain.retain(|ch| ch != ',');
    }
    let lower = plain.to_ascii_lowercase();
    let value = if let Some((digits, radix)) = lower
        .strip_prefix("0x")
        .map(|d| (d, 16))
        .or_else(|| lower.strip_prefix("0o").map(|d| (d, 8)))
        .or_else(|| lower.strip_prefix("0b").map(|d| (d, 2)))
    {
        if digits.is_empty() {
            return None;
        }
        digits.chars().try_fold(0.0, |n, ch| {
            Some(n * f64::from(radix) + f64::from(ch.to_digit(radix)?))
        })?
    } else {
        plain.parse::<f64>().ok()?
    };
    value.is_finite().then_some(Some(value))
}

fn date(text: &str) -> Option<i64> {
    static FORM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]{4}-[0-9]{2})(?:-([0-9]{2})(?:[T ]([0-9]{2}:[0-9]{2})(:[0-9]{2}(?:\.[0-9]+)?)?(Z|[+-][0-9]{2}:[0-9]{2})?)?)?$").unwrap()
    });
    let parts = FORM.captures(text)?;
    let day = parts.get(2).map_or("01", |part| part.as_str());
    let month = NaiveDate::parse_from_str(&format!("{}-01", &parts[1]), "%Y-%m-%d").ok()?;
    let day: u64 = day.parse().ok()?;
    if !(1..=31).contains(&day) {
        return None;
    }
    let date = month.checked_add_days(chrono::Days::new(day - 1))?;
    let Some(time) = parts.get(3) else {
        return Some(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
    };
    let (time, next_day) = match time.as_str() {
        "24:00"
            if parts
                .get(4)
                .is_none_or(|s| s.as_str().chars().all(|ch| matches!(ch, ':' | '.' | '0'))) =>
        {
            ("00:00", true)
        }
        time => (time, false),
    };
    let date = date.checked_add_days(chrono::Days::new(u64::from(next_day)))?;
    let seconds = parts.get(4).map_or(":00", |part| part.as_str());
    let value = format!("{date}T{time}{seconds}");
    if let Some(zone) = parts.get(5) {
        return DateTime::parse_from_rfc3339(&format!("{value}{}", zone.as_str()))
            .ok()
            .map(|time| time.timestamp_millis());
    }
    NaiveDateTime::parse_from_str(&value, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|time| time.and_utc().timestamp_millis())
}

fn data_row(row: &[String], columns: &[Column]) -> bool {
    row.len() == columns.len()
        && row.iter().zip(columns).all(|(cell, kind)| match kind {
            Column::Label => !cell.is_empty(),
            Column::Number => number(cell).flatten().is_some(),
            Column::OptionalNumber => number(cell).is_some(),
            Column::Date => date(cell).is_some(),
        })
}

pub fn chart_type(source: &str) -> Option<&'static str> {
    static OPTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(type|title|unit|stacked|horizontal)\s*:\s*(.*)$").unwrap()
    });
    static UNKNOWN_OPTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9_ -]*:[^,]*$").unwrap());
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .peekable();
    let mut kind = None;
    while let Some(line) = lines.peek() {
        if let Some(option) = OPTION.captures(line) {
            if option[1].eq_ignore_ascii_case("type") {
                kind = Some(
                    *TYPES
                        .iter()
                        .find(|k| k.eq_ignore_ascii_case(option[2].trim()))?,
                );
            }
        } else if !UNKNOWN_OPTION.is_match(line) {
            break;
        }
        lines.next();
    }
    let kind = kind?;
    let mut table: Vec<Vec<String>> = lines.take(5002).map(csv).collect::<Option<_>>()?;
    if kind == "gauge" && table.len() == 2 && table[1].len() >= 2 && number(&table[1][0]).is_none()
    {
        let label = table[1].remove(0);
        if !table[0].is_empty() {
            table[0].remove(0);
        }
        if table[0].is_empty() {
            table[0].push(label);
        } else {
            table[0][0] = label;
        }
    }
    let first = table.first()?;
    let columns = columns(kind, first.len())?;
    let headerless = matches!(
        kind,
        "scatter" | "heatmap" | "sankey" | "candlestick" | "gantt"
    ) && data_row(first, &columns);
    if !headerless && first.iter().any(String::is_empty) {
        return None;
    }
    let rows = &table[usize::from(!headerless)..];
    let minimum = if kind == "radar" { 3 } else { 1 };
    if !(minimum..=5000).contains(&rows.len())
        || (kind == "gauge" && rows.len() != 1)
        || !rows.iter().all(|row| data_row(row, &columns))
    {
        return None;
    }
    let mut dates = rows
        .iter()
        .flat_map(|row| row.iter().zip(&columns))
        .filter_map(|(cell, column)| matches!(column, Column::Date).then(|| date(cell)).flatten());
    if let Some(first) = dates.next() {
        let (min, max) = dates.fold((first, first), |(min, max), time| {
            (min.min(time), max.max(time))
        });
        if max - min > 3660 * 86_400_000 {
            return None;
        }
    }
    Some(kind)
}
