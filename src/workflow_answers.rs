//! Typed answers of workflow steps, ported from OpenBot's contracts
//! (packages/contracts/src/ipc-workflow-answers.ts, ipc-workflow-trigger-fields.ts) and its backend
//! helpers (src/backend/workflows/workflow-answers.ts). An answer is a JSON object whose values are
//! text, numbers, yes/no or lists of text, in the order of its fields.

use crate::js;
use crate::workflow_graph::{self as graph, Test};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub const ANSWER_FIELD: &str = "answer";
pub const CHECK_FIELD: &str = "check";
const MAX_FIELDS: usize = 20;

pub type Answer = Map<String, Value>;

/// `WorkflowAnswerField`, with the `path` of a trigger's built-in field.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    /// `text`, `number`, `integer`, `yes/no`, `list` or `choice`.
    pub kind: &'static str,
    pub labels: Vec<String>,
    pub optional: bool,
    pub path: Vec<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SpecProblem {
    Name(String),
    Type(String),
    Labels(String),
    Duplicate(String),
    Many,
}

/// `{ name, problem }`: `missing`, `empty`, `type`, `label`, `unknown` or `json`.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueProblem {
    pub name: String,
    pub problem: &'static str,
}

fn text_field<'a>(node: &'a Value, name: &str) -> &'a str {
    node["fields"][name].as_str().unwrap_or("")
}

// ---- the answer spec -------------------------------------------------------------

fn type_word(word: &str) -> Option<&'static str> {
    Some(match word {
        "text" | "string" => "text",
        "number" | "float" => "number",
        "integer" | "int" => "integer",
        "yes/no" | "yesno" | "boolean" | "bool" => "yes/no",
        "list" | "list of text" | "text[]" | "string[]" | "array" => "list",
        _ => return None,
    })
}

/// `answerType`.
fn answer_type(text: &str) -> Option<(&'static str, Vec<String>)> {
    let mut word = String::new();
    let mut space = false;
    for ch in text.to_lowercase().chars() {
        if js::is_space(ch) {
            space = true;
        } else {
            if space {
                word.push(' ');
            }
            space = false;
            word.push(ch);
        }
    }
    if space {
        word.push(' ');
    }
    if let Some(kind) = type_word(if word.is_empty() { "text" } else { &word }) {
        return Some((kind, Vec::new()));
    }
    let one_of = word.starts_with("one of ");
    let listed: String = if one_of {
        utf16_from(js::trim(text), 7)
    } else {
        text.to_string()
    };
    let separator = if listed.contains('|') {
        '|'
    } else if one_of {
        ','
    } else {
        return None;
    };
    let mut labels: Vec<String> = Vec::new();
    for label in listed.split(separator) {
        let label = js::trim(label);
        let label = label.strip_prefix(['"', '\'']).unwrap_or(label);
        let label = label.strip_suffix(['"', '\'']).unwrap_or(label);
        if !label.is_empty() && !labels.iter().any(|l| l == label) {
            labels.push(label.to_string());
        }
    }
    Some(("choice", labels))
}

fn utf16_from(s: &str, units: usize) -> String {
    let mut skipped = 0;
    s.chars()
        .skip_while(|ch| {
            let skip = skipped < units;
            skipped += ch.len_utf16();
            skip
        })
        .collect()
}

fn is_field_name(name: &str) -> bool {
    let mut chars = name.chars();
    let first = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    first
        && !name.starts_with("__")
        && name.len() <= 40
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `parseWorkflowAnswerSpec`.
pub fn parse_spec(text: &str) -> (Vec<Field>, Vec<SpecProblem>) {
    let mut fields: Vec<Field> = Vec::new();
    let mut problems = Vec::new();
    for line in text
        .split(['\n', ';'])
        .map(js::trim)
        .filter(|l| !l.is_empty())
    {
        let colon = line.find(':');
        let raw = js::trim(colon.map_or(line, |c| &line[..c]));
        let optional = raw.ends_with('?');
        let name = if optional {
            js::trim(&raw[..raw.len() - 1])
        } else {
            raw
        };
        if !is_field_name(name) {
            problems.push(SpecProblem::Name(line.to_string()));
            continue;
        }
        if fields.iter().any(|f| f.name == name) {
            problems.push(SpecProblem::Duplicate(name.to_string()));
            continue;
        }
        let type_text = colon.map_or("text", |c| js::trim(&line[c + 1..]));
        let Some((kind, labels)) = answer_type(type_text) else {
            problems.push(SpecProblem::Type(name.to_string()));
            continue;
        };
        if kind == "choice" && labels.len() < 2 {
            problems.push(SpecProblem::Labels(name.to_string()));
            continue;
        }
        fields.push(Field {
            name: name.to_string(),
            kind,
            labels,
            optional,
            path: Vec::new(),
        });
    }
    if fields.len() > MAX_FIELDS {
        problems.push(SpecProblem::Many);
    }
    fields.truncate(MAX_FIELDS);
    (fields, problems)
}

/// `canGiveWorkflowAnswer`.
fn can_give(node: &Value) -> bool {
    matches!(node["kind"].as_str(), Some("agent" | "llm"))
        || (node["kind"] == "trigger" && node["fields"]["trigger"] == "webhook")
}

/// `workflowAnswerFieldsOf`.
pub fn fields_of(node: &Value) -> Vec<Field> {
    let spec = text_field(node, ANSWER_FIELD);
    if can_give(node) && !js::trim(spec).is_empty() {
        parse_spec(spec).0
    } else {
        Vec::new()
    }
}

/// `answerFields`: the fields of a step's saved settings.
pub fn settings_fields(settings: &Value) -> Vec<Field> {
    match settings[ANSWER_FIELD].as_str() {
        Some(spec) if !js::trim(spec).is_empty() => parse_spec(spec).0,
        _ => Vec::new(),
    }
}

/// `workflowAnswerInstruction`.
pub fn instruction(fields: &[Field]) -> String {
    fields
        .iter()
        .map(|f| {
            let hint = match f.kind {
                "choice" => format!(
                    "one of {}",
                    f.labels
                        .iter()
                        .map(|l| Value::from(l.as_str()).to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                "yes/no" => "true or false".into(),
                "list" => "list of text".into(),
                other => other.into(),
            };
            format!(
                "- {}: {hint}{}",
                f.name,
                if f.optional { ", optional" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---- checking an answer -----------------------------------------------------------

/// JavaScript's `String(number)`.
pub fn number_text(n: f64) -> String {
    if n == n.trunc() && n.abs() < 1e21 {
        format!("{}", n as i128)
    } else {
        format!("{n}")
    }
}

fn number_value(n: f64) -> Value {
    if n == n.trunc() && n.abs() < 9.007_199_254_740_992e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// The `DECIMAL` pattern of the contracts.
fn is_decimal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    let digits = |i: &mut usize| {
        let start = *i;
        while b.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i > start
    };
    let whole = digits(&mut i);
    if b.get(i) == Some(&b'.') {
        i += 1;
        let fraction = digits(&mut i);
        if !whole && !fraction {
            return false;
        }
    } else if !whole {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !digits(&mut i) {
            return false;
        }
    }
    i == b.len()
}

/// `Number(text)` for a string.
pub fn js_number(text: &str) -> f64 {
    let t = js::trim(text);
    if t.is_empty() {
        return 0.0;
    }
    let parse_radix = |digits: &str, radix: u32| {
        u64::from_str_radix(digits, radix)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN)
    };
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return parse_radix(hex, 16);
    }
    if let Some(oct) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        return parse_radix(oct, 8);
    }
    if let Some(bin) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        return parse_radix(bin, 2);
    }
    match t {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if is_decimal(t) => t.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// `answerValue`: the value of a field, or the problem with it.
fn answer_value(field: &Field, raw: &Value) -> Result<Value, &'static str> {
    match field.kind {
        "text" => match raw {
            Value::String(s) => Ok(json!(js::trim(s))),
            Value::Number(n) => Ok(json!(number_text(n.as_f64().unwrap_or(0.0)))),
            Value::Bool(b) => Ok(json!(b.to_string())),
            _ => Err("type"),
        },
        "number" | "integer" => {
            let n = match raw {
                Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
                Value::String(s) if is_decimal(js::trim(s)) => js_number(s),
                _ => f64::NAN,
            };
            let fits = if field.kind == "integer" {
                n.is_finite() && n == n.trunc() && n.abs() <= 9_007_199_254_740_991.0
            } else {
                n.is_finite()
            };
            if fits {
                Ok(number_value(n))
            } else {
                Err("type")
            }
        }
        "yes/no" => match raw {
            Value::Bool(b) => Ok(json!(b)),
            Value::String(s) => match js::trim(s).to_lowercase().as_str() {
                "true" | "yes" => Ok(json!(true)),
                "false" | "no" => Ok(json!(false)),
                _ => Err("type"),
            },
            _ => Err("type"),
        },
        "list" => {
            let Value::Array(items) = raw else {
                return Err("type");
            };
            let mut texts = Vec::new();
            for item in items {
                match item {
                    Value::String(s) => texts.push(js::trim(s).to_string()),
                    Value::Number(n) => texts.push(number_text(n.as_f64().unwrap_or(0.0))),
                    _ => return Err("type"),
                }
            }
            Ok(json!(
                texts
                    .into_iter()
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
            ))
        }
        _ => {
            let Value::String(s) = raw else {
                return Err("type");
            };
            let word = js::trim(s).to_lowercase();
            field
                .labels
                .iter()
                .find(|l| l.to_lowercase() == word)
                .map(|l| json!(l))
                .ok_or("label")
        }
    }
}

fn is_blank(v: &Value) -> bool {
    v.as_str() == Some("") || v.as_array().is_some_and(Vec::is_empty)
}

/// `checkWorkflowAnswer`. `extra` is `refuse`, `refuseMiscased` or `ignore`; `empty_list_given`
/// keeps a required list that came empty.
pub fn check(
    fields: &[Field],
    value: &Value,
    extra: &str,
    empty_list_given: bool,
) -> (Answer, Vec<ValueProblem>) {
    let empty = Map::new();
    let record = value.as_object().unwrap_or(&empty);
    let mut problems = Vec::new();
    if extra != "ignore" {
        let names: HashSet<&str> = fields.iter().map(|f| f.name.as_str()).collect();
        let folded: HashSet<String> = fields.iter().map(|f| f.name.to_lowercase()).collect();
        for key in record.keys() {
            if !names.contains(key.as_str())
                && (extra == "refuse" || folded.contains(&key.to_lowercase()))
            {
                problems.push(ValueProblem {
                    name: key.clone(),
                    problem: "unknown",
                });
            }
        }
    }
    let mut answer = Map::new();
    for field in fields {
        let raw = record.get(&field.name);
        let absent = raw.is_none_or(Value::is_null);
        let checked = match raw {
            Some(r) if !absent && r.as_str() != Some("") => Some(answer_value(field, r)),
            _ => None,
        };
        match checked {
            Some(Err(problem)) => problems.push(ValueProblem {
                name: field.name.clone(),
                problem,
            }),
            Some(Ok(v)) if !is_blank(&v) => {
                answer.insert(field.name.clone(), v);
            }
            _ if field.optional => {}
            Some(Ok(v))
                if empty_list_given
                    && raw.is_some_and(|r| r.as_array().is_some_and(Vec::is_empty))
                    && v.is_array() =>
            {
                answer.insert(field.name.clone(), v);
            }
            _ => problems.push(ValueProblem {
                name: field.name.clone(),
                problem: if absent { "missing" } else { "empty" },
            }),
        }
    }
    (answer, problems)
}

/// `workflowAnswerFixText`.
pub fn fix_text(problems: &[ValueProblem]) -> String {
    problems
        .iter()
        .map(|p| match p.problem {
            "missing" => format!("{} is missing", p.name),
            "empty" => format!("{} is empty", p.name),
            "label" => format!("{} is not one of the labels", p.name),
            "unknown" => format!(
                "{} is not one of the fields (names are case-sensitive)",
                p.name
            ),
            "json" => "the reply has no JSON object".to_string(),
            _ => format!("{} has the wrong type", p.name),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `lastJsonObject`: the last balanced `{…}` in the text that parses as an object.
pub fn last_json_object(text: &str) -> Option<Map<String, Value>> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let find = |from: usize| {
        units[from.min(units.len())..]
            .iter()
            .position(|&u| u == u16::from(b'{'))
            .map(|i| i + from)
    };
    let balanced_end = |start: usize| -> Option<usize> {
        let (mut depth, mut in_string, mut escaped) = (0i64, false, false);
        for (index, &u) in units.iter().enumerate().skip(start) {
            if in_string {
                if escaped {
                    escaped = false;
                } else if u == u16::from(b'\\') {
                    escaped = true;
                } else if u == u16::from(b'"') {
                    in_string = false;
                }
            } else if u == u16::from(b'"') {
                in_string = true;
            } else if u == u16::from(b'{') {
                depth += 1;
            } else if u == u16::from(b'}') {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
        }
        None
    };
    let mut found = None;
    let mut start = find(0);
    while let Some(s) = start {
        let Some(end) = balanced_end(s) else {
            start = find(s + 1);
            continue;
        };
        let parsed = serde_json::from_str::<Value>(&String::from_utf16_lossy(&units[s..=end]))
            .ok()
            .and_then(|v| match v {
                Value::Object(o) => Some(o),
                _ => None,
            });
        let next = if parsed.is_some() { end + 1 } else { s + 1 };
        if parsed.is_some() {
            found = parsed;
        }
        start = find(next);
    }
    found
}

// ---- answer text -------------------------------------------------------------------

/// `workflowAnswerValueText`.
pub fn value_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(b)) => (if *b { "yes" } else { "no" }).into(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| i.as_str().map_or_else(|| i.to_string(), String::from))
            .collect::<Vec<_>>()
            .join(", "),
        Some(Value::Number(n)) => number_text(n.as_f64().unwrap_or(0.0)),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// `workflowAnswerTemplateText`.
fn template_text(field: &Field, value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(v) if field.kind == "text" || field.kind == "list" => v.to_string(),
        Some(v) => value_text(Some(v)),
    }
}

/// `workflowAnswerLines`.
pub fn answer_lines(answer: &Answer) -> String {
    answer
        .iter()
        .map(|(name, value)| format!("{name}: {}", value_text(Some(value))))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `fillWorkflowTemplate`: `{{ name }}` becomes its value; an unknown name stays as written.
pub fn fill_template(text: &str, values: &HashMap<String, String>) -> String {
    if !text.contains("{{") {
        return text.to_string();
    }
    let c: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < c.len() {
        if let Some((name, end)) = graph::template_at(&c, i) {
            match values.get(&name) {
                Some(value) => out.push_str(value),
                None => out.extend(&c[i..end]),
            }
            i = end;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

// ---- checks ------------------------------------------------------------------------

fn is_set(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::String(s)) => !js::trim(s).is_empty(),
        Some(_) => true,
    }
}

fn compare(operator: &str, left: f64, right: f64) -> bool {
    if !left.is_finite() || !right.is_finite() {
        return false;
    }
    match operator {
        "=" => left == right,
        "!=" => left != right,
        ">" => left > right,
        ">=" => left >= right,
        "<" => left < right,
        "<=" => left <= right,
        _ => false,
    }
}

/// `testPasses`.
fn test_passes(test: &Test, value: Option<&Value>) -> bool {
    match test.operator {
        "set" => return is_set(value),
        "unset" => return !is_set(value),
        _ => {}
    }
    let Some(value) = value else { return false };
    let wanted = js::trim(&test.value);
    let word = wanted.to_lowercase();
    match value {
        Value::Array(items) => {
            let items: Vec<String> = items
                .iter()
                .map(|i| i.as_str().unwrap_or("").to_lowercase())
                .collect();
            match test.operator {
                "contains" => items.iter().any(|i| i.contains(&word)),
                "=" => items.contains(&word),
                "!=" => !items.contains(&word),
                op => compare(op, items.len() as f64, js_number(wanted)),
            }
        }
        Value::Number(n) => {
            let n = n.as_f64().unwrap_or(f64::NAN);
            if test.operator == "contains" {
                number_text(n).contains(wanted)
            } else {
                compare(test.operator, n, js_number(wanted))
            }
        }
        Value::Bool(b) => {
            let flag = word == "true" || word == "yes";
            match test.operator {
                "=" => *b == flag,
                "!=" => *b != flag,
                _ => false,
            }
        }
        Value::String(s) => {
            let text = js::trim(s).to_lowercase();
            match test.operator {
                "contains" => text.contains(&word),
                "=" => text == word,
                "!=" => text != word,
                op => compare(op, js_number(s), js_number(wanted)),
            }
        }
        _ => false,
    }
}

/// `workflowCheckPasses`.
pub fn check_passes(check: &[Vec<Test>], answer: &Answer) -> bool {
    check
        .iter()
        .any(|group| group.iter().all(|t| test_passes(t, answer.get(&t.name))))
}

// ---- where answers come from ---------------------------------------------------------

/// `workflowTriggerFields`.
pub fn trigger_fields(node: &Value) -> Vec<Field> {
    fn f(name: &str, kind: &'static str, path: &[&'static str], optional: bool) -> Field {
        Field {
            name: name.into(),
            kind,
            labels: Vec::new(),
            optional,
            path: path.to_vec(),
        }
    }
    if node["kind"] != "trigger" {
        return Vec::new();
    }
    let message = || {
        vec![
            f("text", "text", &["data", "text"], false),
            f("author", "text", &["data", "author"], false),
            f("author_id", "text", &["data", "authorId"], false),
            f("message_id", "text", &["data", "messageId"], false),
        ]
    };
    match node["fields"]["trigger"].as_str() {
        Some("schedule") => vec![
            f("run_time", "text", &["runTime"], false),
            f("local_date", "text", &["localDate"], true),
            f("local_time", "text", &["localTime"], true),
            f("weekday", "text", &["weekday"], true),
        ],
        Some("github") => {
            let o = true;
            vec![
                f("repository", "text", &["data", "repository"], false),
                f("actor", "text", &["data", "actor"], false),
                f("action", "text", &["data", "action"], o),
                f("number", "integer", &["data", "number"], false),
                f("pull_request", "yes/no", &["data", "pullRequest"], false),
                f("url", "text", &["data", "url"], false),
                f("title", "text", &["data", "title"], o),
                f("body", "text", &["data", "body"], o),
                f("author", "text", &["data", "author"], o),
                f("state", "text", &["data", "state"], o),
                f("labels", "list", &["data", "labels"], o),
                f("label", "text", &["data", "label"], o),
                f("assignee", "text", &["data", "assignee"], o),
                f("reviewer", "text", &["data", "reviewer"], o),
                f("comment_author", "text", &["data", "comment", "author"], o),
                f("comment_body", "text", &["data", "comment", "body"], o),
                f("comment_url", "text", &["data", "comment", "url"], o),
                f("review_author", "text", &["data", "review", "author"], o),
                f("review_state", "text", &["data", "review", "state"], o),
                f("review_body", "text", &["data", "review", "body"], o),
                f("review_url", "text", &["data", "review", "url"], o),
                f(
                    "check_conclusion",
                    "text",
                    &["data", "checks", "conclusion"],
                    o,
                ),
                f("check_app", "text", &["data", "checks", "app"], o),
                f("head_branch", "text", &["data", "checks", "headBranch"], o),
            ]
        }
        Some("discord") => [
            message(),
            vec![
                f("channel", "text", &["data", "channel"], false),
                f("channel_id", "text", &["data", "channelId"], false),
                f("server", "text", &["data", "server"], false),
            ],
        ]
        .concat(),
        Some("telegram") => [
            message(),
            vec![
                f("chat", "text", &["data", "chat"], false),
                f("chat_id", "text", &["data", "chatId"], false),
            ],
        ]
        .concat(),
        Some("slack") => [
            message(),
            vec![
                f("channel", "text", &["data", "channel"], false),
                f("channel_id", "text", &["data", "channelId"], false),
                f("workspace", "text", &["data", "workspace"], false),
                f("thread_id", "text", &["data", "threadId"], true),
            ],
        ]
        .concat(),
        _ => Vec::new(),
    }
}

/// `workflowTriggerRecord`.
fn trigger_record(fields: &[Field], record: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for field in fields {
        let mut at = Some(Value::Object(record.clone()));
        for key in &field.path {
            at = at.and_then(|v| v.get(*key).cloned());
        }
        match at {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.is_empty() => {}
            Some(v) => {
                out.insert(field.name.clone(), v);
            }
        }
    }
    Value::Object(out)
}

/// `workflowScheduleRecord`: the run time and local time that a schedule trigger wrote.
pub fn schedule_record(output: &str) -> Option<Map<String, Value>> {
    let lines: Vec<&str> = output.split(['\n', '\r', '\u{2028}', '\u{2029}']).collect();
    let run_time = lines.iter().find_map(|l| {
        let rest = l.strip_prefix("Run time: ")?;
        (!rest.is_empty() && !rest.chars().any(js::is_space)).then(|| rest.to_string())
    })?;
    let mut record = Map::new();
    record.insert("runTime".into(), json!(run_time));
    let local = lines.iter().find_map(|l| {
        let rest = l.strip_prefix("Local time of this run: ")?;
        let (weekday, rest) = rest.split_once(", ")?;
        if weekday.is_empty() || !weekday.chars().all(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        let date = rest.get(..10)?;
        let time = rest.get(11..16)?;
        let shape = |s: &str, pattern: &str| {
            s.len() == pattern.len()
                && s.chars()
                    .zip(pattern.chars())
                    .all(|(c, p)| if p == 'd' { c.is_ascii_digit() } else { c == p })
        };
        (shape(date, "dddd-dd-dd")
            && rest.get(10..11) == Some(" ")
            && shape(time, "dd:dd")
            && rest.get(16..).is_some_and(|r| r.starts_with(" in ")))
        .then(|| (weekday.to_string(), date.to_string(), time.to_string()))
    });
    if let Some((weekday, date, time)) = local {
        record.insert("weekday".into(), json!(weekday));
        record.insert("localDate".into(), json!(date));
        record.insert("localTime".into(), json!(time));
    }
    Some(record)
}

/// `WorkflowAnswerSource`.
pub struct Source<'a> {
    pub node: &'a Value,
    pub fields: Vec<Field>,
    pub built_in: bool,
}

/// `workflowAnswerSources` with the host scope.
pub fn sources<'a>(g: &'a Value, node_id: &str) -> Vec<Source<'a>> {
    fn visit<'a>(g: &'a Value, id: &str, seen: &mut HashSet<String>, out: &mut Vec<Source<'a>>) {
        for edge in g["edges"].as_array().into_iter().flatten() {
            let from = edge["from"].as_str().unwrap_or("");
            if edge["to"] != id || edge["type"] != "text" || seen.contains(from) {
                continue;
            }
            seen.insert(from.to_string());
            let Some(node) = graph::nodes(g).iter().find(|n| n["id"] == from) else {
                continue;
            };
            let fields = fields_of(node);
            if !fields.is_empty() {
                out.push(Source {
                    node,
                    fields,
                    built_in: false,
                });
                continue;
            }
            let built_in = trigger_fields(node);
            if !built_in.is_empty() {
                out.push(Source {
                    node,
                    fields: built_in,
                    built_in: true,
                });
            } else if matches!(node["kind"].as_str(), Some("condition" | "approval")) {
                visit(g, from, seen, out);
            }
        }
    }
    let mut seen = HashSet::from([node_id.to_string()]);
    let mut out = Vec::new();
    visit(g, node_id, &mut seen, &mut out);
    out
}

fn template_fields(kind: &str) -> &'static [&'static str] {
    match kind {
        "llm" => &["prompt", "system"],
        "agent" => &["task"],
        "approval" => &["question"],
        "output" => &["labels", "person", "title", "message"],
        _ => &[],
    }
}

fn number_kind(kind: &str) -> &str {
    if kind == "integer" { "number" } else { kind }
}

/// `testFits`.
fn test_fits(test: &Test, field: &Field) -> bool {
    if test.operator == "set" || test.operator == "unset" {
        return true;
    }
    let ordered = matches!(test.operator, ">" | ">=" | "<" | "<=");
    let value = js::trim(&test.value).to_lowercase();
    let equality = test.operator == "=" || test.operator == "!=";
    match field.kind {
        "number" | "integer" => {
            js_number(&value).is_finite() || (test.operator == "contains" && !value.is_empty())
        }
        "yes/no" => equality && ["yes", "no", "true", "false"].contains(&value.as_str()),
        "choice" => equality && field.labels.iter().any(|l| l.to_lowercase() == value),
        "list" => {
            if ordered {
                js_number(&value).is_finite()
            } else {
                !value.is_empty()
            }
        }
        _ => !ordered && !value.is_empty(),
    }
}

/// `nodeAnswerProblemsWithoutPaths`, as the names that `workflowAnswerProblemName` gives, with
/// whether the problem is a check that does not parse.
fn problem_names(g: &Value, node: &Value) -> Vec<(String, bool)> {
    let mut problems: Vec<(String, bool)> = Vec::new();
    let spec = text_field(node, ANSWER_FIELD);
    if !js::trim(spec).is_empty() && can_give(node) {
        for problem in parse_spec(spec).1 {
            problems.push((
                match problem {
                    SpecProblem::Name(line) => line,
                    SpecProblem::Many => ANSWER_FIELD.to_string(),
                    SpecProblem::Type(n) | SpecProblem::Labels(n) | SpecProblem::Duplicate(n) => n,
                },
                false,
            ));
        }
    }
    let kind = node["kind"].as_str().unwrap_or("");
    let check = if kind == "condition" {
        js::trim(text_field(node, CHECK_FIELD)).to_string()
    } else {
        String::new()
    };
    let names: Vec<String> = template_fields(kind)
        .iter()
        .flat_map(|f| graph::template_names(text_field(node, f)))
        .collect();
    if check.is_empty() && names.is_empty() {
        return problems;
    }
    let mut available: Vec<(String, Vec<Field>)> = Vec::new();
    for source in sources(g, node["id"].as_str().unwrap_or("")) {
        for field in source.fields {
            match available.iter_mut().find(|(n, _)| *n == field.name) {
                Some((_, list)) => list.push(field),
                None => available.push((field.name.clone(), vec![field])),
            }
        }
    }
    let options = |name: &str| available.iter().find(|(n, _)| n == name).map(|(_, l)| l);
    let mut conflicts: HashSet<String> = HashSet::new();
    let mut known = |name: &str, problems: &mut Vec<(String, bool)>| -> Option<Field> {
        let list = options(name)?;
        let kinds: HashSet<String> = list
            .iter()
            .map(|o| format!("{}:{}", number_kind(o.kind), o.labels.join("|")))
            .collect();
        if kinds.len() == 1 {
            return list.first().cloned();
        }
        if conflicts.insert(name.to_string()) {
            problems.push((name.to_string(), false));
        }
        None
    };
    for name in &names {
        if options(name).is_none() {
            problems.push((name.clone(), false));
        } else {
            known(name, &mut problems);
        }
    }
    let parsed = if check.is_empty() {
        None
    } else {
        graph::parse_check(&check)
    };
    if !check.is_empty() && parsed.is_none() {
        problems.push((CHECK_FIELD.to_string(), true));
    }
    for test in parsed.into_iter().flatten().flatten() {
        if options(&test.name).is_none() {
            problems.push((test.name.clone(), false));
            continue;
        }
        if let Some(field) = known(&test.name, &mut problems) {
            if !test_fits(&test, &field) {
                problems.push((test.name.clone(), false));
            }
        }
    }
    problems
}

/// `workflowNodeAnswerNames`.
fn node_answer_names(node: &Value) -> Vec<String> {
    let kind = node["kind"].as_str().unwrap_or("");
    let mut names: Vec<String> = Vec::new();
    let checked = if kind == "condition" {
        graph::parse_check(text_field(node, CHECK_FIELD)).unwrap_or_default()
    } else {
        Vec::new()
    };
    let templated = template_fields(kind)
        .iter()
        .flat_map(|f| graph::template_names(text_field(node, f)));
    for name in templated.chain(checked.into_iter().flatten().map(|t| t.name)) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

// ---- answers of a run (workflow-answers.ts) --------------------------------------------

/// A done step's `sequence` and output, by node.
pub trait Latest {
    fn done_output(&self, node_id: &str) -> Option<(i64, &str)>;
    fn output(&self, node_id: &str) -> Option<&str>;
}

/// `givenAnswer`.
fn given_answer(source: &Source, output: &str) -> Answer {
    if source.built_in {
        let fields = trigger_fields(source.node);
        let record = if source.node["fields"]["trigger"] == "schedule" {
            schedule_record(output)
        } else {
            last_json_object(output)
        };
        return record
            .map(|r| check(&fields, &trigger_record(&fields, &r), "ignore", false).0)
            .unwrap_or_default();
    }
    let Some(record) = last_json_object(output) else {
        return Answer::new();
    };
    let given = if source.node["kind"] == "trigger" && record.contains_key("data") {
        record["data"].clone()
    } else {
        Value::Object(record)
    };
    check(&source.fields, &given, "ignore", true).0
}

fn given_answers<'a>(
    g: &'a Value,
    node_id: &str,
    latest: &impl Latest,
) -> Vec<(Source<'a>, Answer)> {
    let mut found: Vec<(Source, i64, String)> = sources(g, node_id)
        .into_iter()
        .filter_map(|s| {
            let (sequence, output) = latest.done_output(s.node["id"].as_str().unwrap_or(""))?;
            (!output.is_empty()).then(|| (s, sequence, output.to_string()))
        })
        .collect();
    found.sort_by_key(|(_, sequence, _)| *sequence);
    found
        .into_iter()
        .map(|(s, _, output)| {
            let answer = given_answer(&s, &output);
            (s, answer)
        })
        .collect()
}

/// `stepAnswer`.
pub fn step_answer(g: &Value, node_id: &str, latest: &impl Latest) -> Answer {
    let mut answer = Answer::new();
    for (_, given) in given_answers(g, node_id, latest) {
        for (name, value) in given {
            answer.insert(name, value);
        }
    }
    answer
}

/// `templateValues`. `reader` is `model`, `person` or `lines`.
pub fn template_values(
    g: &Value,
    node_id: &str,
    latest: &impl Latest,
    reader: &str,
) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for source in sources(g, node_id) {
        for field in source.fields {
            values.insert(field.name, String::new());
        }
    }
    for (source, answer) in given_answers(g, node_id, latest) {
        for field in &source.fields {
            let Some(value) = answer.get(&field.name) else {
                continue;
            };
            let text = match reader {
                "model" => template_text(field, Some(value)),
                "lines" if value.is_array() => value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| v.as_str().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => value_text(Some(value)),
            };
            values.insert(field.name.clone(), text);
        }
    }
    values
}

/// `stepAnswerGap`: `(setup, names)` when a step cannot get the answer fields it uses.
pub fn step_answer_gap(
    g: &Value,
    node: &Value,
    ended_without_answer: impl Fn(&str) -> bool,
) -> Option<(bool, String)> {
    let found = sources(g, node["id"].as_str().unwrap_or(""));
    let typed = found.iter().any(|s| !s.built_in);
    let mut names: Vec<String> = Vec::new();
    if typed {
        for (name, is_check) in problem_names(g, node) {
            if !is_check && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    if !names.is_empty() {
        return Some((true, names.join(", ")));
    }
    let lost: Vec<String> = node_answer_names(node)
        .into_iter()
        .filter(|name| {
            let giving: Vec<(&Source, &Field)> = found
                .iter()
                .filter_map(|s| s.fields.iter().find(|f| &f.name == name).map(|f| (s, f)))
                .collect();
            !giving.is_empty()
                && giving.iter().any(|(_, f)| !f.optional)
                && giving
                    .iter()
                    .all(|(s, _)| ended_without_answer(s.node["id"].as_str().unwrap_or("")))
        })
        .collect();
    (!lost.is_empty()).then(|| (false, lost.join(", ")))
}

/// `readableAnswerInputs`: an input that is a typed answer reads as `name: value` lines.
pub fn readable_inputs(
    g: &Value,
    node_id: &str,
    latest: &impl Latest,
    inputs: &[String],
) -> Vec<String> {
    let given: Vec<(String, Answer)> = sources(g, node_id)
        .iter()
        .filter_map(|s| {
            let output = latest.output(s.node["id"].as_str().unwrap_or(""))?;
            (!output.is_empty() && s.node["kind"] != "trigger")
                .then(|| (js::trim(output).to_string(), given_answer(s, output)))
        })
        .collect();
    if given.is_empty() {
        return inputs.to_vec();
    }
    inputs
        .iter()
        .map(|input| {
            let key = js::trim(input);
            match given.iter().rev().find(|(k, _)| k == key) {
                Some((_, answer)) => answer_lines(answer),
                None => input.clone(),
            }
        })
        .collect()
}

/// `modelAnswerAsk`.
pub fn model_answer_ask(fields: &[Field]) -> String {
    format!(
        "Answer with only one JSON object, with no other text, with these fields:\n{}",
        instruction(fields)
    )
}

/// `agentAnswerAsk`.
pub fn agent_answer_ask(fields: &[Field]) -> String {
    format!(
        "Give your answer with the openbot.workflow_answer tool, as {{\"answer\":{{…}}}}, with these fields:\n{}\nWhen it is not in your tool list, run it with openbot.tool_call. It checks the fields at once; when it tells you a problem, correct the answer and call it again. When you cannot call it, end your reply with the same JSON object.",
        instruction(fields)
    )
}

/// `answerFixAsk`.
pub fn answer_fix_ask(fields: &[Field], problems: &[ValueProblem]) -> String {
    format!(
        "Your answer did not fit: {}. Send only the corrected JSON object with these fields:\n{}",
        fix_text(problems),
        instruction(fields)
    )
}

/// `readGivenAnswer`: the answer as JSON, or its problems.
pub fn read_given(fields: &[Field], value: &Value) -> Result<String, Vec<ValueProblem>> {
    let (answer, problems) = check(fields, value, "refuse", true);
    if problems.is_empty() {
        Ok(Value::Object(answer).to_string())
    } else {
        Err(problems)
    }
}

/// `readAnswer`.
pub fn read_answer(fields: &[Field], text: &str) -> Result<String, Vec<ValueProblem>> {
    let Some(record) = last_json_object(text) else {
        return Err(vec![ValueProblem {
            name: fields
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            problem: "json",
        }]);
    };
    let unwrapped = match record.get("answer") {
        Some(Value::Object(inner))
            if record.len() == 1 && !fields.iter().any(|f| f.name == "answer") =>
        {
            Value::Object(inner.clone())
        }
        _ => Value::Object(record),
    };
    read_given(fields, &unwrapped)
}

/// Apply the trigger's answer schema to authenticated webhook data.
pub(crate) fn webhook_data(trigger: &Value, data: Value) -> Option<Value> {
    let fields = fields_of(trigger);
    if fields.is_empty() {
        return Some(data);
    }
    let (answer, problems) = check(&fields, &data, "refuseMiscased", false);
    problems.is_empty().then_some(Value::Object(answer))
}

/// `runInputProblems`.
pub fn run_input_problems(trigger: &Value, input: &str) -> Vec<ValueProblem> {
    let fields = fields_of(trigger);
    if fields.is_empty() {
        return Vec::new();
    }
    let Some(record) = last_json_object(input) else {
        return vec![ValueProblem {
            name: fields
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            problem: "json",
        }];
    };
    let given = if record.contains_key("data") {
        record["data"].clone()
    } else {
        Value::Object(record)
    };
    check(&fields, &given, "refuseMiscased", false).1
}

/// `withRunAnswerSpec`: the current node with the answer spec it had in the run.
pub fn with_run_answer_spec(node: &Value, run_node: Option<&Value>) -> Value {
    let Some(run_node) = run_node.filter(|r| r["kind"] == node["kind"]) else {
        return node.clone();
    };
    let mut out = node.clone();
    if let Some(fields) = out["fields"].as_object_mut() {
        fields.remove(ANSWER_FIELD);
        if let Some(spec) = run_node["fields"].get(ANSWER_FIELD) {
            fields.insert(ANSWER_FIELD.into(), spec.clone());
        }
    }
    out
}

/// `answerProblemNames`.
pub fn problem_list(problems: &[ValueProblem]) -> String {
    problems
        .iter()
        .map(|p| p.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_and_check() {
        let (fields, problems) =
            parse_spec("priority: high|normal|low; count: integer\ndone?: yes/no\n__x");
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0].labels, ["high", "normal", "low"]);
        assert!(fields[2].optional);
        assert_eq!(problems, [SpecProblem::Name("__x".into())]);
        let (answer, problems) = check(
            &fields,
            &json!({ "priority": "HIGH", "count": "3" }),
            "refuse",
            true,
        );
        assert!(problems.is_empty());
        assert_eq!(
            Value::Object(answer.clone()).to_string(),
            r#"{"priority":"high","count":3}"#
        );
        let parsed = graph::parse_check("priority = high and count > 2 or not done").unwrap();
        assert!(check_passes(&parsed, &answer));
        let parsed = graph::parse_check("title contains \"refund\"").unwrap();
        assert_eq!(parsed[0][0].value, "refund");
    }

    #[test]
    fn json_and_templates() {
        assert_eq!(
            last_json_object("a {\"x\": 1} b {\"y\": \"}\"} {bad").unwrap()["y"],
            "}"
        );
        let values = HashMap::from([("name".to_string(), "Ana".to_string())]);
        assert_eq!(
            fill_template("Hi {{ name }} {{other}}", &values),
            "Hi Ana {{other}}"
        );
        let read = read_answer(&parse_spec("answer: text").0, "{\"answer\": {\"x\": 1}}");
        assert!(read.is_err());
        assert_eq!(
            read_answer(&parse_spec("x: number").0, "ok {\"answer\": {\"x\": 1.5}}").unwrap(),
            r#"{"x":1.5}"#
        );
        let schedule = schedule_record("Run time: 2026-01-01T08:00:00.000Z\nLocal time of this run: Thursday, 2026-01-01 05:00 in America/Sao_Paulo (GMT-03:00)").unwrap();
        assert_eq!(schedule["weekday"], "Thursday");
        assert_eq!(schedule["localTime"], "05:00");
    }
}
