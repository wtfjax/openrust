//! The Rust port of `packages/contracts/src/ipc-hidden-agents.ts`.
//!
//! `isHiddenAt` calls JS `Date.parse`, so this file also ports the part of V8's date parser
//! (src/date/dateparser-inl.h) that decides whether a string is a date: the ES5 ISO form
//! first, then the legacy fallback with its keywords and day/month/year guesses.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

const HOST_AGENTS: usize = 500;
const IDENTIFIER_LIMIT: usize = 128;
const HIDDEN_AT_LIMIT: usize = 64;

fn record(value: &Value) -> Option<&Map<String, Value>> {
    let o = value.as_object()?;
    let marker = o.len() == 1
        && o.keys()
            .next()
            .is_some_and(|k| ["$undefined", "$num", "$utf16"].contains(&k.as_str()));
    (!marker).then_some(o)
}

fn is_identifier(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= IDENTIFIER_LIMIT)
}

fn only_keys(o: &Map<String, Value>, allowed: &[&str]) -> bool {
    o.keys().all(|k| allowed.contains(&k.as_str()))
}

fn hidden_at(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        let units: Vec<u16> = s.encode_utf16().collect();
        !units.is_empty() && units.len() <= HIDDEN_AT_LIMIT && date_parse_is_valid(&units)
    })
}

/// Port of `isHiddenAt` (`packages/contracts/src/ipc-hidden-agents.ts:19`).
pub fn is_hidden_at(value: serde_json::Value) -> Result<bool, String> {
    Ok(hidden_at(&value))
}

fn hidden_agent(value: &Value) -> bool {
    record(value).is_some_and(|o| {
        only_keys(o, &["agentId", "hiddenAt"])
            && o.get("agentId").is_some_and(is_identifier)
            && o.get("hiddenAt").is_some_and(hidden_at)
    })
}

/// Port of `isHiddenAgent` (`packages/contracts/src/ipc-hidden-agents.ts:23`).
pub fn is_hidden_agent(value: serde_json::Value) -> Result<bool, String> {
    Ok(hidden_agent(&value))
}

/// Port of `isHiddenAgentsSnapshot` (`packages/contracts/src/ipc-hidden-agents.ts:32`).
pub fn is_hidden_agents_snapshot(value: serde_json::Value) -> Result<bool, String> {
    let Some(agents) = record(&value)
        .and_then(|o| o.get("agents"))
        .and_then(Value::as_array)
    else {
        return Ok(false);
    };
    if agents.len() > HOST_AGENTS || !agents.iter().all(hidden_agent) {
        return Ok(false);
    }
    let mut ids: Vec<&str> = agents
        .iter()
        .filter_map(|a| a["agentId"].as_str())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids.len() == agents.len())
}

/// Port of `parseSetAgentHiddenInput` (`packages/contracts/src/ipc-hidden-agents.ts:42`).
pub fn parse_set_agent_hidden_input(value: serde_json::Value) -> Result<serde_json::Value, String> {
    let valid = record(&value).is_some_and(|o| {
        only_keys(o, &["agentId", "hidden"])
            && o.get("agentId").is_some_and(is_identifier)
            && o.get("hidden").is_some_and(Value::is_boolean)
    });
    if !valid {
        return Err("Invalid hidden agent request.".into());
    }
    Ok(json!({ "agentId": value["agentId"], "hidden": value["hidden"] }))
}

// ---- V8's date parser -------------------------------------------------------------------------

const NONE: i64 = i64::MIN;
const MAX_SIGNIFICANT_DIGITS: usize = 9;
const MAX_TIME_MS: f64 = 8.64e15;
const MAX_TIME_BEFORE_UTC_MS: f64 = 8.64e15 + 864_000_000.0;

#[derive(Clone, Copy, PartialEq)]
enum Kw {
    Month,
    AmPm,
    Zone,
    TimeSeparator,
    Invalid,
}

#[derive(Clone, Copy, PartialEq)]
enum Tok {
    End,
    Number { value: i64, len: usize },
    Symbol(u16),
    Word { kind: Kw, value: i64, len: usize },
    Space,
    Unknown,
}

impl Tok {
    fn fixed(self, n: usize) -> Option<i64> {
        match self {
            Tok::Number { value, len } if len == n => Some(value),
            _ => None,
        }
    }
    fn sign(self) -> Option<i64> {
        match self {
            Tok::Symbol(0x2B) => Some(1),
            Tok::Symbol(0x2D) => Some(-1),
            _ => None,
        }
    }
    fn is_z(self) -> bool {
        matches!(
            self,
            Tok::Word {
                kind: Kw::Zone,
                value: 0,
                len: 1
            }
        )
    }
}

fn is_digit(c: u16) -> bool {
    (0x30..=0x39).contains(&c)
}

fn is_space(c: u16) -> bool {
    matches!(c, 9..=13 | 0x20 | 0xA0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF)
}

const KEYWORDS: [(&[u8; 3], Kw, i64); 27] = [
    (b"jan", Kw::Month, 1),
    (b"feb", Kw::Month, 2),
    (b"mar", Kw::Month, 3),
    (b"apr", Kw::Month, 4),
    (b"may", Kw::Month, 5),
    (b"jun", Kw::Month, 6),
    (b"jul", Kw::Month, 7),
    (b"aug", Kw::Month, 8),
    (b"sep", Kw::Month, 9),
    (b"oct", Kw::Month, 10),
    (b"nov", Kw::Month, 11),
    (b"dec", Kw::Month, 12),
    (b"am\0", Kw::AmPm, 0),
    (b"pm\0", Kw::AmPm, 12),
    (b"ut\0", Kw::Zone, 0),
    (b"utc", Kw::Zone, 0),
    (b"z\0\0", Kw::Zone, 0),
    (b"gmt", Kw::Zone, 0),
    (b"cdt", Kw::Zone, -5),
    (b"cst", Kw::Zone, -6),
    (b"edt", Kw::Zone, -4),
    (b"est", Kw::Zone, -5),
    (b"mdt", Kw::Zone, -6),
    (b"mst", Kw::Zone, -7),
    (b"pdt", Kw::Zone, -7),
    (b"pst", Kw::Zone, -8),
    (b"t\0\0", Kw::TimeSeparator, 0),
];

/// The tokenizer with one token of lookahead (`DateStringTokenizer`).
struct Scanner<'a> {
    s: &'a [u16],
    at: usize,
    next: Tok,
}

impl<'a> Scanner<'a> {
    fn new(s: &'a [u16]) -> Self {
        let mut sc = Scanner {
            s,
            at: 0,
            next: Tok::End,
        };
        sc.next = sc.scan();
        sc
    }
    fn ch(&self) -> u16 {
        self.s.get(self.at).copied().unwrap_or(0)
    }
    fn scan(&mut self) -> Tok {
        let start = self.at;
        let c = self.ch();
        if self.at >= self.s.len() {
            return Tok::End;
        }
        if is_digit(c) {
            while self.ch() == u16::from(b'0') {
                self.at += 1;
            }
            let (mut value, mut digits) = (0i64, 0usize);
            while is_digit(self.ch()) {
                if digits < MAX_SIGNIFICANT_DIGITS {
                    value = value * 10 + i64::from(self.ch() - u16::from(b'0'));
                }
                digits += 1;
                self.at += 1;
            }
            return Tok::Number {
                value,
                len: self.at - start,
            };
        }
        if b":-+.)".iter().any(|&b| c == u16::from(b)) {
            self.at += 1;
            return Tok::Symbol(c);
        }
        if c >= u16::from(b'A') && !is_space(c) {
            let mut prefix = [0u16; 3];
            let mut len = 0;
            while self.at < self.s.len() && self.ch() >= u16::from(b'A') && !is_space(self.ch()) {
                if len < 3 {
                    prefix[len] = self.ch() | 0x20;
                }
                len += 1;
                self.at += 1;
            }
            let (kind, value) = KEYWORDS
                .iter()
                .find(|(word, kind, _)| {
                    word.iter().zip(prefix).all(|(&w, p)| u16::from(w) == p)
                        && (len <= 3 || *kind == Kw::Month)
                })
                .map_or((Kw::Invalid, 0), |(_, kind, value)| (*kind, *value));
            return Tok::Word { kind, value, len };
        }
        if is_space(c) {
            while self.at < self.s.len() && is_space(self.ch()) {
                self.at += 1;
            }
            return Tok::Space;
        }
        if c == u16::from(b'(') {
            let mut balance = 0;
            loop {
                match self.ch() {
                    0x29 => balance -= 1,
                    0x28 => balance += 1,
                    _ => {}
                }
                self.at += 1;
                if balance <= 0 || self.ch() == 0 {
                    break;
                }
            }
            return Tok::Unknown;
        }
        self.at += 1;
        Tok::Unknown
    }
    fn next(&mut self) -> Tok {
        let t = self.next;
        self.next = self.scan();
        t
    }
    fn peek(&self) -> Tok {
        self.next
    }
    fn skip(&mut self, c: u8) -> bool {
        if self.next == Tok::Symbol(u16::from(c)) {
            self.next();
            return true;
        }
        false
    }
}

fn between(x: i64, lo: i64, hi: i64) -> bool {
    (lo..=hi).contains(&x)
}

fn read_ms(t: Tok) -> i64 {
    let Tok::Number { value, len } = t else {
        return 0;
    };
    match len {
        1 => value * 100,
        2 => value * 10,
        3 => value,
        _ => value / 10i64.pow((len.min(MAX_SIGNIFICANT_DIGITS) - 3) as u32),
    }
}

#[derive(Default)]
struct Day {
    comp: Vec<i64>,
    named_month: Option<i64>,
    iso: bool,
}

impl Day {
    fn add(&mut self, n: i64) -> bool {
        self.comp.len() < 3 && {
            self.comp.push(n);
            true
        }
    }
    /// `DayComposer::Write`: the year, the 0-based month and the day.
    fn write(&mut self) -> Option<(i64, i64, i64)> {
        if self.comp.is_empty() {
            return None;
        }
        self.comp.resize(3, 1);
        let c = &self.comp;
        let is_day = |x: i64| between(x, 1, 31);
        let (mut year, month, day) = match self.named_month {
            None if self.iso || !is_day(c[0]) => (c[0], c[1], c[2]),
            None => (c[2], c[0], c[1]),
            Some(m) if !is_day(c[0]) => (c[0], m, c[1]),
            Some(m) => (c[1], m, c[0]),
        };
        if !self.iso {
            if between(year, 0, 49) {
                year += 2000;
            } else if between(year, 50, 99) {
                year += 1900;
            }
        }
        let smi = between(year, -(1 << 30), (1 << 30) - 1);
        (smi && between(month, 1, 12) && is_day(day)).then_some((year, month - 1, day))
    }
}

struct Time {
    comp: Vec<i64>,
    hour_offset: Option<i64>,
}

impl Time {
    fn expecting(&self, n: i64) -> bool {
        match self.comp.len() {
            1 | 2 => between(n, 0, 59),
            3 => between(n, 0, 999),
            _ => false,
        }
    }
    fn add(&mut self, n: i64) -> bool {
        self.comp.len() < 4 && {
            self.comp.push(n);
            true
        }
    }
    fn add_final(&mut self, n: i64) -> bool {
        self.add(n) && {
            self.comp.resize(4, 0);
            true
        }
    }
    fn write(&mut self) -> Option<[i64; 4]> {
        self.comp.resize(4, 0);
        let [mut h, m, s, ms] = [self.comp[0], self.comp[1], self.comp[2], self.comp[3]];
        if let Some(off) = self.hour_offset {
            if !between(h, 0, 12) {
                return None;
            }
            h = h % 12 + off;
        }
        let ok = between(h, 0, 23) && between(m, 0, 59) && between(s, 0, 59) && between(ms, 0, 999);
        (ok || (h == 24 && m == 0 && s == 0 && ms == 0)).then_some([h, m, s, ms])
    }
}

struct Zone {
    sign: i64,
    hour: i64,
    minute: i64,
}

impl Zone {
    fn set(&mut self, hours: i64) {
        self.sign = if hours < 0 { -1 } else { 1 };
        self.hour = hours * self.sign;
        self.minute = 0;
    }
    fn expecting(&self, n: i64) -> bool {
        self.hour != NONE && self.minute == NONE && between(n, 0, 59)
    }
    fn is_utc(&self) -> bool {
        self.hour == 0 && self.minute == 0
    }
    /// The UTC offset in seconds, `Some(None)` for local time, `None` when invalid.
    fn write(&self) -> Option<Option<f64>> {
        if self.sign == NONE {
            return Some(None);
        }
        let hour = if self.hour == NONE { 0 } else { self.hour };
        let minute = if self.minute == NONE { 0 } else { self.minute };
        let total = hour * 3600 + minute * 60;
        (total < (1 << 30)).then_some(Some((self.sign * total) as f64))
    }
}

/// `ParseES5DateTime`: `Err(())` = invalid; `Ok(token)` = the first token left for the
/// legacy parser (`End` when the whole string was an ES5 date).
fn parse_es5(sc: &mut Scanner, day: &mut Day, time: &mut Time, tz: &mut Zone) -> Result<Tok, ()> {
    if let Some(sign) = sc.peek().sign() {
        let sign_token = sc.next();
        let Some(year) = sc.peek().fixed(6) else {
            return Ok(sign_token);
        };
        if sign < 0 && year == 0 {
            return Ok(sign_token);
        }
        sc.next();
        day.add(sign * year);
    } else if let Some(year) = sc.peek().fixed(4) {
        sc.next();
        day.add(year);
    } else {
        return Ok(sc.next());
    }
    if sc.skip(b'-') {
        match sc.peek().fixed(2) {
            Some(m) if between(m, 1, 12) => day.add(m),
            _ => return Ok(sc.next()),
        };
        sc.next();
        if sc.skip(b'-') {
            match sc.peek().fixed(2) {
                Some(d) if between(d, 1, 31) => day.add(d),
                _ => return Ok(sc.next()),
            };
            sc.next();
        }
    }
    if !matches!(
        sc.peek(),
        Tok::Word {
            kind: Kw::TimeSeparator,
            ..
        }
    ) {
        if sc.peek() != Tok::End {
            return Ok(sc.next());
        }
    } else {
        sc.next();
        let hour = sc
            .peek()
            .fixed(2)
            .filter(|h| between(*h, 0, 24))
            .ok_or(())?;
        let is24 = hour == 24;
        sc.next();
        time.add(hour);
        if !sc.skip(b':') {
            return Err(());
        }
        let m = sc
            .peek()
            .fixed(2)
            .filter(|m| between(*m, 0, 59) && !(is24 && *m > 0))
            .ok_or(())?;
        time.add(sc.next().fixed(2).unwrap_or(m));
        if sc.skip(b':') {
            let s = sc
                .peek()
                .fixed(2)
                .filter(|s| between(*s, 0, 59) && !(is24 && *s > 0))
                .ok_or(())?;
            time.add(sc.next().fixed(2).unwrap_or(s));
            if sc.skip(b'.') {
                match sc.peek() {
                    Tok::Number { value, .. } if !(is24 && value > 0) => {}
                    _ => return Err(()),
                }
                time.add(read_ms(sc.next()));
            }
        }
        if sc.peek().is_z() {
            sc.next();
            tz.set(0);
        } else if let Some(sign) = sc.peek().sign() {
            sc.next();
            tz.sign = sign;
            if let Some(hm) = sc.peek().fixed(4) {
                sc.next();
                if !between(hm / 100, 0, 23) || !between(hm % 100, 0, 59) {
                    return Err(());
                }
                tz.hour = hm / 100;
                tz.minute = hm % 100;
            } else {
                tz.hour = sc
                    .peek()
                    .fixed(2)
                    .filter(|h| between(*h, 0, 23))
                    .ok_or(())?;
                sc.next();
                if !sc.skip(b':') {
                    return Err(());
                }
                tz.minute = sc
                    .peek()
                    .fixed(2)
                    .filter(|m| between(*m, 0, 59))
                    .ok_or(())?;
                sc.next();
            }
        }
        if sc.peek() != Tok::End {
            return Err(());
        }
    }
    if tz.hour == NONE && time.comp.is_empty() {
        tz.set(0);
    }
    day.iso = true;
    Ok(Tok::End)
}

/// `!Number.isNaN(Date.parse(s))` as V8 computes it.
fn date_parse_is_valid(s: &[u16]) -> bool {
    let mut sc = Scanner::new(s);
    let mut day = Day::default();
    let mut time = Time {
        comp: Vec::new(),
        hour_offset: None,
    };
    let mut tz = Zone {
        sign: NONE,
        hour: NONE,
        minute: NONE,
    };
    let Ok(mut token) = parse_es5(&mut sc, &mut day, &mut time, &mut tz) else {
        return false;
    };
    let mut has_number = !day.comp.is_empty();
    while token != Tok::End {
        match token {
            Tok::Number { value: n, .. } => {
                has_number = true;
                if sc.skip(b':') {
                    if sc.skip(b':') {
                        if !time.comp.is_empty() {
                            return false;
                        }
                        time.add(n);
                        time.add(0);
                    } else {
                        if !time.add(n) {
                            return false;
                        }
                        if sc.peek() == Tok::Symbol(u16::from(b'.')) {
                            sc.next();
                        }
                    }
                } else if sc.skip(b'.') && time.expecting(n) {
                    // V8's `SkipSymbol('.')` consumes the dot before checking the time.
                    time.add(n);
                    if !matches!(sc.peek(), Tok::Number { .. }) {
                        return false;
                    }
                    time.add_final(read_ms(sc.next()));
                } else if tz.expecting(n) {
                    tz.minute = n;
                } else if time.expecting(n) {
                    time.add_final(n);
                    let p = sc.peek();
                    if p != Tok::End && p != Tok::Space && !p.is_z() && p.sign().is_none() {
                        return false;
                    }
                } else {
                    if !day.add(n) {
                        return false;
                    }
                    sc.skip(b'-');
                }
            }
            Tok::Word { kind, value, .. } => {
                if kind == Kw::AmPm && !time.comp.is_empty() {
                    time.hour_offset = Some(value);
                } else if kind == Kw::Month {
                    day.named_month = Some(value);
                    sc.skip(b'-');
                } else if kind == Kw::Zone && has_number {
                    tz.set(value);
                } else if has_number || matches!(sc.peek(), Tok::Number { .. }) {
                    return false;
                }
            }
            Tok::Symbol(_) if token.sign().is_some() && (tz.is_utc() || !time.comp.is_empty()) => {
                tz.sign = token.sign().unwrap_or(1);
                let (mut n, mut len) = (0, 0);
                if let Tok::Number { value, len: l } = sc.peek() {
                    sc.next();
                    n = value;
                    len = l;
                }
                has_number = true;
                if sc.peek() == Tok::Symbol(u16::from(b':')) {
                    tz.hour = n;
                    tz.minute = NONE;
                } else if len == 1 || len == 2 {
                    tz.hour = n;
                    tz.minute = 0;
                } else if len == 3 || len == 4 {
                    tz.hour = n / 100;
                    tz.minute = n % 100;
                } else {
                    return false;
                }
            }
            Tok::Symbol(c) if (token.sign().is_some() || c == 0x29) && has_number => return false,
            _ => {}
        }
        token = sc.next();
    }
    let (Some((year, month, mday)), Some(t), Some(offset)) =
        (day.write(), time.write(), tz.write())
    else {
        return false;
    };
    let date = make_day(year, month, mday) * 86_400_000.0
        + (t[0] * 3_600_000 + t[1] * 60_000 + t[2] * 1000 + t[3]) as f64;
    match offset {
        // Local time: V8 subtracts this computer's UTC offset, which moves the result by
        // hours; that only decides the outcome within hours of the ±8.64e15 ms limit.
        None => date.abs() <= MAX_TIME_BEFORE_UTC_MS && date.abs() <= MAX_TIME_MS,
        Some(seconds) => (date - seconds * 1000.0).abs() <= MAX_TIME_MS,
    }
}

/// ES `MakeDay` for a valid month: days from 1970-01-01.
fn make_day(year: i64, month: i64, day: i64) -> f64 {
    let y = year + month.div_euclid(12);
    let m = month.rem_euclid(12);
    let (yy, mm) = if m < 2 { (y - 1, m + 13) } else { (y, m + 1) };
    // Days from civil (Howard Hinnant), in f64 so huge years stay finite.
    let era = (yy as f64 / 400.0).floor();
    let yoe = yy as f64 - era * 400.0;
    let mp = (mm + 9) % 12;
    let doy = ((153 * mp + 2) / 5) as f64 + day as f64 - 1.0;
    let doe = yoe * 365.0 + (yoe / 4.0).floor() - (yoe / 100.0).floor() + doy;
    era * 146_097.0 + doe - 719_468.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(s: &str) -> bool {
        date_parse_is_valid(&s.encode_utf16().collect::<Vec<_>>())
    }

    #[test]
    fn v8_date_shapes() {
        for s in [
            "2026-12-07T05:46:27.529Z",
            "2026",
            "1",
            "32",
            "0",
            "-1",
            "a 1",
            "Dec 7, 2026",
            "12/07/2026",
        ] {
            assert!(valid(s), "{s}");
        }
        for s in ["13", "hello", "2026-13-07", "2026-12-07T25:00:00Z", "a1"] {
            assert!(!valid(s), "{s}");
        }
        assert_eq!(make_day(1970, 0, 1), 0.0);
        assert_eq!(make_day(2000, 2, 1), 11_017.0);
    }

    #[test]
    fn hidden_rules() {
        let ok = json!({ "agents": [{ "agentId": "a", "hiddenAt": "2026-12-07T05:46:27.529Z" }] });
        assert_eq!(is_hidden_agents_snapshot(ok), Ok(true));
        assert_eq!(
            is_hidden_agent(json!({ "agentId": "a", "hiddenAt": "nope" })),
            Ok(false)
        );
        assert!(parse_set_agent_hidden_input(json!({ "agentId": "a" })).is_err());
    }
}
