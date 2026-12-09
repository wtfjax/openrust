//! Workflow graph checks, ported from OpenBot's contracts: `isWorkflowGraph` and
//! `workflowGraphProblem` (packages/contracts/src/ipc-workflows.ts), `workflowUnknownFields`
//! (ipc-workflow-nodes.ts), `workflowGraphFormat` (ipc-workflow-format.ts) and the answer and
//! template names it reads (ipc-workflow-answers.ts, ipc-workflow-trigger-fields.ts).
//! A graph stays a JSON value, as OpenBot keeps it.

use crate::js;
use serde_json::{Map, Value};
use std::collections::HashSet;

pub const NODE_KINDS: [&str; 12] = [
    "text",
    "prompt",
    "asset",
    "llm",
    "agent",
    "image",
    "trigger",
    "condition",
    "approval",
    "output",
    "note",
    "shape",
];
pub const RUN_STATUSES: [&str; 6] = [
    "running", "approval", "stopping", "done", "failed", "stopped",
];
/// `WORKFLOW_FORMAT`: the newest graph format this OpenRust reads.
pub const FORMAT: i64 = 4;
pub const TITLE_LIMIT: usize = 160;
pub const GRAPH_BYTES: usize = 1024 * 1024;

const IDENTIFIER: usize = 128;
const MAX_COORDINATE: f64 = 1_000_000.0;
const MAX_SIZE: f64 = 100_000.0;
const FIELD_NAME: usize = 64;
const NODES: usize = 200;
const EDGES: usize = 400;
const NODE_FIELDS: usize = 32;
const NODE_TEXT: usize = 20_000;
const STROKES: usize = 500;
const STROKE_POINTS: usize = 2_000;
const PORT_TYPES: [&str; 3] = ["text", "image", "file"];
const BRANCHES: [&str; 2] = ["yes", "no"];

fn record(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}

fn one_of(list: &[&str], v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| list.contains(&s))
}

/// `isIdentifier`.
pub fn is_identifier(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty() && js::len(s) <= IDENTIFIER)
}

fn is_coordinate(v: Option<&Value>) -> bool {
    v.and_then(Value::as_f64)
        .is_some_and(|n| n.abs() <= MAX_COORDINATE)
}

fn is_point(v: &Value) -> bool {
    record(v).is_some_and(|p| is_coordinate(p.get("x")) && is_coordinate(p.get("y")))
}

fn is_optional_size(v: Option<&Value>) -> bool {
    v.is_none_or(|v| v.as_f64().is_some_and(|n| n > 0.0 && n <= MAX_SIZE))
}

fn is_field_value(v: &Value) -> bool {
    match v {
        Value::Bool(_) | Value::Number(_) => true,
        Value::String(s) => js::len(s) <= NODE_TEXT,
        _ => false,
    }
}

/// `isWorkflowFields`.
pub fn is_fields(v: &Value) -> bool {
    record(v).is_some_and(|f| {
        f.len() <= NODE_FIELDS
            && f.iter().all(|(name, value)| {
                !name.is_empty() && js::len(name) <= FIELD_NAME && is_field_value(value)
            })
    })
}

/// `isWorkflowNode`.
pub fn is_node(v: &Value) -> bool {
    let Some(n) = record(v) else { return false };
    is_identifier(n.get("id"))
        && one_of(&NODE_KINDS, n.get("kind"))
        && n.get("at").is_some_and(is_point)
        && n.get("size").is_none_or(|s| {
            record(s).is_some_and(|s| {
                is_optional_size(s.get("width"))
                    && is_optional_size(s.get("height"))
                    && is_optional_size(s.get("font"))
            })
        })
        && n.get("locked").is_none_or(Value::is_boolean)
        && n.get("fields").is_some_and(is_fields)
        && n.get("schedule")
            .is_none_or(|s| n["kind"] == "trigger" && crate::schedule::Schedule::parse(s).is_some())
}

/// `isWorkflowEdge`.
pub fn is_edge(v: &Value) -> bool {
    let Some(e) = record(v) else { return false };
    is_identifier(e.get("id"))
        && is_identifier(e.get("from"))
        && is_identifier(e.get("to"))
        && e.get("from") != e.get("to")
        && one_of(&PORT_TYPES, e.get("type"))
        && e.get("branch").is_none_or(|b| one_of(&BRANCHES, Some(b)))
}

fn is_stroke(v: &Value) -> bool {
    let Some(s) = record(v) else { return false };
    is_identifier(s.get("id"))
        && is_identifier(s.get("brush"))
        && is_identifier(s.get("color"))
        && s.get("width")
            .and_then(Value::as_f64)
            .is_some_and(|w| w > 0.0 && w <= MAX_SIZE)
        && s.get("points")
            .and_then(Value::as_array)
            .is_some_and(|p| p.len() <= STROKE_POINTS && p.iter().all(is_point))
}

fn list<'a>(
    g: &'a Map<String, Value>,
    key: &str,
    max: usize,
    each: fn(&Value) -> bool,
) -> Option<&'a Vec<Value>> {
    g.get(key)
        .and_then(Value::as_array)
        .filter(|items| items.len() <= max && items.iter().all(each))
}

fn unique_ids(items: &[Value]) -> bool {
    items.iter().map(|i| &i["id"]).collect::<HashSet<_>>().len() == items.len()
}

/// `isWorkflowGraph`.
pub fn is_graph(v: &Value) -> bool {
    let Some(g) = record(v) else { return false };
    let (Some(nodes), Some(edges), Some(strokes)) = (
        list(g, "nodes", NODES, is_node),
        list(g, "edges", EDGES, is_edge),
        list(g, "strokes", STROKES, is_stroke),
    ) else {
        return false;
    };
    let ids: HashSet<&str> = nodes.iter().filter_map(|n| n["id"].as_str()).collect();
    ids.len() == nodes.len()
        && unique_ids(edges)
        && unique_ids(strokes)
        && edges.iter().all(|e| {
            e["from"].as_str().is_some_and(|f| ids.contains(f))
                && e["to"].as_str().is_some_and(|t| ids.contains(t))
        })
}

/// `isTitle`: at most 160 UTF-16 units and not blank.
pub fn is_title(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| js::len(s) <= TITLE_LIMIT && !js::trim(s).is_empty())
}

pub fn empty() -> Value {
    serde_json::json!({ "nodes": [], "edges": [], "strokes": [] })
}

// ---- problems -----------------------------------------------------------------

fn is_step_kind(kind: &str) -> bool {
    !matches!(kind, "text" | "note" | "shape")
}

/// `WORKFLOW_PORTS`: the input and output types of each kind.
fn ports(kind: &str) -> (&'static [&'static str], &'static [&'static str]) {
    const ALL: &[&str] = &PORT_TYPES;
    match kind {
        "trigger" | "prompt" => (&[], &["text"]),
        "asset" => (&[], ALL),
        "llm" | "agent" => (ALL, &["text"]),
        "image" => (ALL, &["image", "file"]),
        "condition" | "approval" => (&["text"], &["text"]),
        "output" => (ALL, &[]),
        _ => (&[], &[]),
    }
}

fn edge_problem(from: &Value, to: &Value, edge: &Value) -> Option<&'static str> {
    let (fk, tk) = (
        from["kind"].as_str().unwrap_or(""),
        to["kind"].as_str().unwrap_or(""),
    );
    if !is_step_kind(fk) || !is_step_kind(tk) {
        return Some("annotation");
    }
    let t = edge["type"].as_str().unwrap_or("");
    if !ports(fk).1.contains(&t) || !ports(tk).0.contains(&t) {
        return Some("port");
    }
    let has_branch = edge.get("branch").is_some();
    match (fk == "condition", has_branch) {
        (true, false) => Some("condition-branch"),
        (false, true) => Some("branch"),
        _ => None,
    }
}

/// `workflowGraphProblem` of a graph that `is_graph` accepted.
pub fn graph_problem(graph: &Value) -> Option<&'static str> {
    let nodes = nodes(graph);
    let find = |id: &Value| nodes.iter().find(|n| &n["id"] == id);
    let mut seen = HashSet::new();
    for edge in graph["edges"].as_array().into_iter().flatten() {
        let (Some(from), Some(to)) = (find(&edge["from"]), find(&edge["to"])) else {
            return Some("port");
        };
        if let Some(problem) = edge_problem(from, to, edge) {
            return Some(problem);
        }
        let key = (
            edge["from"].clone(),
            edge["to"].clone(),
            edge["type"].clone(),
            edge.get("branch").cloned(),
        );
        if !seen.insert(key.clone()) {
            return Some("duplicate");
        }
    }
    None
}

pub fn nodes(graph: &Value) -> &[Value] {
    graph["nodes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn text_field<'a>(node: &'a Value, name: &str) -> &'a str {
    node["fields"][name].as_str().unwrap_or("")
}

/// `nodeAgentId`.
pub fn node_agent_id(node: &Value) -> Option<String> {
    let id = text_field(node, "agentId");
    (node["kind"] == "agent" && !id.is_empty()).then(|| id.to_string())
}

/// `nodeTimezone`.
pub fn node_timezone(node: &Value) -> Option<String> {
    let tz = text_field(node, "timezone");
    (!tz.is_empty()).then(|| tz.to_string())
}

// ---- known values -------------------------------------------------------------

pub(crate) const GITHUB_EVENTS: &[&str] = &[
    "issue.opened",
    "issue.closed",
    "issue.labeled",
    "pr.opened",
    "pr.updated",
    "pr.reviewRequested",
    "pr.reviewSubmitted",
    "pr.checksFailed",
    "pr.merged",
    "comment",
    "mention",
    "assigned",
];
const GITHUB_ACTIONS: &[&str] = &[
    "comment",
    "label.add",
    "label.remove",
    "assign",
    "review.request",
    "review.approve",
    "review.changes",
    "close",
    "reopen",
    "issue.create",
    "reply",
    "post",
    "react",
];
const EFFORTS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
const EMOJI: &[&str] = &["✅", "👀", "🎉", "❌", "👍", "👌"];

/// The fields of `WORKFLOW_NODE_REGISTRY` that only take listed values, and whether a field is a
/// list of lines.
fn value_fields(kind: &str) -> &'static [(&'static str, &'static [&'static str], bool)] {
    match kind {
        "trigger" => &[
            (
                "trigger",
                &[
                    "manual", "schedule", "webhook", "message", "github", "discord", "telegram",
                    "slack",
                ],
                false,
            ),
            ("event", GITHUB_EVENTS, false),
            ("filters", &["notBot", "firstTime", "title", "branch"], true),
        ],
        "llm" | "condition" => &[("effort", EFFORTS, false)],
        "output" => &[
            (
                "target",
                &[
                    "notify",
                    "channel",
                    "file",
                    "github",
                    "discord",
                    "telegram",
                    "slack",
                    "chat-channel",
                ],
                false,
            ),
            ("item", &["event", "input"], false),
            ("action", GITHUB_ACTIONS, false),
            ("labelsFrom", &["agent", "list"], false),
            ("reason", &["completed", "notPlanned"], false),
            ("emoji", EMOJI, false),
        ],
        "asset" => &[("media", &["video", "audio"], false)],
        "image" => &[
            ("media", &["image", "video"], false),
            (
                "aspect",
                &[
                    "1:1", "4:3", "16:9", "9:16", "4:5", "5:4", "21:9", "3:4", "custom",
                ],
                false,
            ),
            ("background", &["solid", "transparent"], false),
            ("voice", &["ara", "eve", "leo", "rex"], false),
        ],
        _ => &[],
    }
}

/// `workflowListField`.
pub fn list_field(v: &str) -> Vec<&str> {
    v.split('\n')
        .map(js::trim)
        .filter(|l| !l.is_empty())
        .collect()
}

/// `workflowUnknownFields`: the names of fields whose value this OpenRust does not know.
pub fn unknown_fields(node: &Value) -> Vec<&'static str> {
    let kind = node["kind"].as_str().unwrap_or("");
    value_fields(kind)
        .iter()
        .filter(
            |(name, values, is_list)| match node["fields"][*name].as_str() {
                Some(v) if !v.is_empty() => {
                    if *is_list {
                        !list_field(v).iter().all(|i| values.contains(i))
                    } else {
                        !values.contains(&v)
                    }
                }
                _ => false,
            },
        )
        .map(|(name, ..)| *name)
        .collect()
}

// ---- names in templates, answers and checks -------------------------------------

/// `[A-Za-z_][A-Za-z0-9_]{0,39}` at `i`, as a maximal run: the end, or `None`. With `fold`
/// (a regex with the `i` and `u` flags) "ſ" and the Kelvin sign also match, as in JavaScript.
fn name_end(c: &[char], i: usize, fold: bool) -> Option<usize> {
    let folds = |ch: char| fold && matches!(ch, 'ſ' | '\u{212A}');
    let first = c
        .get(i)
        .is_some_and(|&ch| ch.is_ascii_alphabetic() || ch == '_' || folds(ch));
    if !first {
        return None;
    }
    let end = (i..c.len())
        .find(|&j| !(c[j].is_ascii_alphanumeric() || c[j] == '_' || folds(c[j])))
        .unwrap_or(c.len());
    (end - i <= 40).then_some(end)
}

fn skip_space(c: &[char], mut i: usize) -> usize {
    while c.get(i).is_some_and(|&ch| js::is_space(ch)) {
        i += 1;
    }
    i
}

/// `\{\{\s*(NAME)\s*\}\}` at `i`: the name and the end of the match.
pub(crate) fn template_at(c: &[char], i: usize) -> Option<(String, usize)> {
    if c.get(i) != Some(&'{') || c.get(i + 1) != Some(&'{') {
        return None;
    }
    let start = skip_space(c, i + 2);
    let end = name_end(c, start, false)?;
    let close = skip_space(c, end);
    (c.get(close) == Some(&'}') && c.get(close + 1) == Some(&'}'))
        .then(|| (c[start..end].iter().collect(), close + 2))
}

/// `workflowTemplateNames`.
pub fn template_names(text: &str) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    let mut names = Vec::new();
    let mut i = 0;
    while i < c.len() {
        match template_at(&c, i) {
            Some((name, end)) => {
                if !names.contains(&name) {
                    names.push(name);
                }
                i = end;
            }
            None => i += 1,
        }
    }
    names
}

fn has_template(text: &str) -> bool {
    let c: Vec<char> = text.chars().collect();
    (0..c.len()).any(|i| template_at(&c, i).is_some())
}

fn type_word(word: &str) -> bool {
    matches!(
        word,
        "text"
            | "string"
            | "number"
            | "integer"
            | "int"
            | "float"
            | "yes/no"
            | "yesno"
            | "boolean"
            | "bool"
            | "list"
            | "list of text"
            | "text[]"
            | "string[]"
            | "array"
    )
}

/// `answerType`: `None` for an unknown type, else whether it is a choice with fewer than two labels.
fn answer_type_refused(text: &str) -> Option<bool> {
    let mut word = String::new();
    for ch in text.to_lowercase().chars() {
        if js::is_space(ch) {
            if !word.ends_with(' ') || word.is_empty() {
                word.push(' ');
            }
        } else {
            word.push(ch);
        }
    }
    if type_word(if word.is_empty() { "text" } else { &word }) {
        return Some(false);
    }
    let one_of = word.starts_with("one of ");
    let trimmed = js::trim(text);
    let listed: String = if one_of {
        utf16_from(trimmed, 7)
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
    let mut labels: Vec<&str> = Vec::new();
    for label in listed.split(separator) {
        let label = js::trim(label);
        let label = label.strip_prefix(['"', '\'']).unwrap_or(label);
        let label = label.strip_suffix(['"', '\'']).unwrap_or(label);
        if !label.is_empty() && !labels.contains(&label) {
            labels.push(label);
        }
    }
    Some(labels.len() < 2)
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
    let c: Vec<char> = name.chars().collect();
    !name.starts_with("__") && name_end(&c, 0, false) == Some(c.len())
}

/// The field names of `parseWorkflowAnswerSpec`.
fn answer_spec_names(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in text
        .split(['\n', ';'])
        .map(js::trim)
        .filter(|l| !l.is_empty())
    {
        let colon = line.find(':');
        let raw = js::trim(colon.map_or(line, |c| &line[..c]));
        let name = raw.strip_suffix('?').map_or(raw, js::trim);
        if !is_field_name(name) || names.iter().any(|n| n == name) {
            continue;
        }
        let type_text = colon.map_or("text", |c| js::trim(&line[c + 1..]));
        if answer_type_refused(type_text) == Some(false) {
            names.push(name.to_string());
        }
    }
    names.truncate(20);
    names
}

/// The names of `workflowAnswerFieldsOf`.
fn answer_names_of(node: &Value) -> Vec<String> {
    let kind = node["kind"].as_str().unwrap_or("");
    let can = kind == "agent"
        || kind == "llm"
        || (kind == "trigger" && node["fields"]["trigger"] == "webhook");
    let answer = text_field(node, "answer");
    if can && !js::trim(answer).is_empty() {
        answer_spec_names(answer)
    } else {
        Vec::new()
    }
}

/// The names of `workflowTriggerFields`.
fn trigger_field_names(node: &Value) -> &'static [&'static str] {
    const MESSAGE: [&str; 4] = ["text", "author", "author_id", "message_id"];
    if node["kind"] != "trigger" {
        return &[];
    }
    match node["fields"]["trigger"].as_str() {
        Some("schedule") => &["run_time", "local_date", "local_time", "weekday"],
        Some("github") => &[
            "repository",
            "actor",
            "action",
            "number",
            "pull_request",
            "url",
            "title",
            "body",
            "author",
            "state",
            "labels",
            "label",
            "assignee",
            "reviewer",
            "comment_author",
            "comment_body",
            "comment_url",
            "review_author",
            "review_state",
            "review_body",
            "review_url",
            "check_conclusion",
            "check_app",
            "head_branch",
        ],
        Some("discord") => &[
            MESSAGE[0],
            MESSAGE[1],
            MESSAGE[2],
            MESSAGE[3],
            "channel",
            "channel_id",
            "server",
        ],
        Some("telegram") => &[
            MESSAGE[0], MESSAGE[1], MESSAGE[2], MESSAGE[3], "chat", "chat_id",
        ],
        Some("slack") => &[
            MESSAGE[0],
            MESSAGE[1],
            MESSAGE[2],
            MESSAGE[3],
            "channel",
            "channel_id",
            "workspace",
            "thread_id",
        ],
        _ => &[],
    }
}

fn lower_fold(ch: char) -> char {
    match ch {
        'ſ' => 's',
        '\u{212A}' => 'k',
        _ => ch.to_ascii_lowercase(),
    }
}

/// `word` at `i`, ignoring case as a JavaScript `iu` regex does.
fn word_at(c: &[char], i: usize, word: &str) -> Option<usize> {
    let mut j = i;
    for w in word.chars() {
        if c.get(j).map(|&ch| lower_fold(ch)) != Some(w) {
            return None;
        }
        j += 1;
    }
    Some(j)
}

/// `splitWords`: splits on ` and ` or ` or ` outside quotes; empty when a part is empty.
fn split_words(text: &[char], word: &str) -> Vec<Vec<char>> {
    let mut parts: Vec<Vec<char>> = Vec::new();
    let mut quote: Option<char> = None;
    let mut start = 0;
    let mut i = 0;
    let trimmed =
        |s: &[char]| -> Vec<char> { js::trim(&s.iter().collect::<String>()).chars().collect() };
    while i < text.len() {
        let ch = text[i];
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if (ch == '"' || ch == '\'')
            && (i == 0 || js::is_space(text[i - 1]) || "=<>!".contains(text[i - 1]))
        {
            quote = Some(ch);
            i += 1;
            continue;
        }
        let spaced = skip_space(text, i);
        if spaced > i {
            if let Some(after) = word_at(text, spaced, word) {
                let end = skip_space(text, after);
                if end > after {
                    parts.push(trimmed(&text[start..i]));
                    start = end;
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    parts.push(trimmed(&text[start..]));
    if parts.iter().all(|p| !p.is_empty()) {
        parts
    } else {
        Vec::new()
    }
}

fn rest_is_line(c: &[char], from: usize) -> bool {
    !c[from..].iter().any(|&ch| js::is_line_end(ch))
}

/// One test of a check (`WorkflowCheckTest`).
#[derive(Clone, Debug, PartialEq)]
pub struct Test {
    pub name: String,
    /// `=`, `!=`, `>`, `>=`, `<`, `<=`, `contains`, `set` or `unset`.
    pub operator: &'static str,
    pub value: String,
}

/// `unquote`.
fn unquote(text: &[char]) -> String {
    let value: Vec<char> = js::trim(&text.iter().collect::<String>()).chars().collect();
    let quoted = value.len() >= 2
        && (value[0] == '"' || value[0] == '\'')
        && value[value.len() - 1] == value[0]
        && !value[1..value.len() - 1]
            .iter()
            .any(|&c| js::is_line_end(c));
    if quoted {
        value[1..value.len() - 1].iter().collect()
    } else {
        value.iter().collect()
    }
}

/// `parseTest`, or `None` when it is not a test.
fn parse_test(t: &[char]) -> Option<Test> {
    let name = |a: usize, b: usize| t[a..b].iter().collect::<String>();
    if let Some(after) = word_at(t, 0, "not") {
        let start = skip_space(t, after);
        if start > after && name_end(t, start, true) == Some(t.len()) {
            return Some(Test {
                name: name(start, t.len()),
                operator: "unset",
                value: String::new(),
            });
        }
    }
    if name_end(t, 0, true) == Some(t.len()) {
        return Some(Test {
            name: name(0, t.len()),
            operator: "set",
            value: String::new(),
        });
    }
    if let Some(end) = name_end(t, 0, false) {
        let op_at = skip_space(t, end);
        for op in ["!=", ">=", "<=", "==", "=", ">", "<"] {
            let Some(after) = word_at(t, op_at, op) else {
                continue;
            };
            let value = skip_space(t, after);
            if t.get(value)
                .is_some_and(|&ch| !js::is_space(ch) && !"=<>!".contains(ch))
                && rest_is_line(t, value + 1)
            {
                let operator = if op == "==" { "=" } else { op };
                return Some(Test {
                    name: name(0, end),
                    operator,
                    value: unquote(&t[value..]),
                });
            }
        }
    }
    let end = name_end(t, 0, true)?;
    let word_start = skip_space(t, end);
    if word_start == end {
        return None;
    }
    for word in ["contains", "is not", "is"] {
        let Some(after) = word_at(t, word_start, word) else {
            continue;
        };
        let spaces = skip_space(t, after);
        if spaces == after {
            continue;
        }
        let (fits, value_at) = if spaces < t.len() {
            (rest_is_line(t, spaces), spaces)
        } else {
            (
                spaces - after >= 2 && !js::is_line_end(t[spaces - 1]),
                spaces - 1,
            )
        };
        if fits {
            let operator = match word {
                "contains" => "contains",
                "is" => "=",
                _ => "!=",
            };
            return Some(Test {
                name: name(0, end),
                operator,
                value: unquote(&t[value_at..]),
            });
        }
    }
    None
}

/// `parseWorkflowCheck`: groups joined with `or`, each a list of tests joined with `and`.
pub fn parse_check(text: &str) -> Option<Vec<Vec<Test>>> {
    let text: Vec<char> = js::trim(text).chars().collect();
    let groups: Vec<Vec<Vec<char>>> = split_words(&text, "or")
        .iter()
        .map(|g| split_words(g, "and"))
        .collect();
    if groups.is_empty() || groups.iter().any(Vec::is_empty) {
        return None;
    }
    groups
        .iter()
        .map(|g| g.iter().map(|t| parse_test(t)).collect())
        .collect()
}

/// The names of `parseWorkflowCheck`, or `None` when the check does not parse.
fn check_names(text: &str) -> Option<Vec<String>> {
    Some(
        parse_check(text)?
            .into_iter()
            .flatten()
            .map(|t| t.name)
            .collect(),
    )
}

/// `workflowNodeAnswerNames`.
fn node_answer_names(node: &Value) -> Vec<String> {
    let templated: &[&str] = match node["kind"].as_str().unwrap_or("") {
        "agent" => &["task"],
        "llm" => &["prompt", "system"],
        "approval" => &["question"],
        "output" => &["labels", "person", "title", "message"],
        _ => &[],
    };
    let mut names: Vec<String> = Vec::new();
    let checked = if node["kind"] == "condition" {
        check_names(text_field(node, "check")).unwrap_or_default()
    } else {
        Vec::new()
    };
    for name in templated
        .iter()
        .flat_map(|f| template_names(text_field(node, f)))
        .chain(checked)
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// `workflowAnswerSources` with the host scope: for each source, its names and whether they are
/// the trigger's built-in fields.
fn answer_sources(graph: &Value, node_id: &str) -> Vec<(Vec<String>, bool)> {
    fn visit(
        graph: &Value,
        id: &str,
        seen: &mut HashSet<String>,
        out: &mut Vec<(Vec<String>, bool)>,
    ) {
        for edge in graph["edges"].as_array().into_iter().flatten() {
            let from = edge["from"].as_str().unwrap_or("");
            if edge["to"] != id || edge["type"] != "text" || seen.contains(from) {
                continue;
            }
            seen.insert(from.to_string());
            let Some(node) = nodes(graph).iter().find(|n| n["id"] == from) else {
                continue;
            };
            let fields = answer_names_of(node);
            let built_in = trigger_field_names(node);
            if !fields.is_empty() {
                out.push((fields, false));
            } else if !built_in.is_empty() {
                out.push((built_in.iter().map(|s| s.to_string()).collect(), true));
            } else if matches!(node["kind"].as_str(), Some("condition" | "approval")) {
                visit(graph, from, seen, out);
            }
        }
    }
    let mut seen = HashSet::from([node_id.to_string()]);
    let mut out = Vec::new();
    visit(graph, node_id, &mut seen, &mut out);
    out
}

fn output_uses_names(node: &Value) -> bool {
    node["kind"] == "output"
        && (!js::trim(text_field(node, "message")).is_empty()
            || ["title", "labels", "person"]
                .iter()
                .any(|f| node["fields"][*f].as_str().is_some_and(has_template)))
}

fn reads_trigger_fields(graph: &Value, node: &Value) -> bool {
    let used = node_answer_names(node);
    if node["kind"] == "trigger" || used.is_empty() {
        return false;
    }
    let sources = answer_sources(graph, node["id"].as_str().unwrap_or(""));
    let names = |built_in: bool| -> HashSet<&String> {
        sources
            .iter()
            .filter(|(_, b)| *b == built_in)
            .flat_map(|(n, _)| n)
            .collect()
    };
    let (declared, built_in) = (names(false), names(true));
    used.iter()
        .any(|n| built_in.contains(n) && !declared.contains(n))
}

/// `workflowGraphFormat`: the oldest format that can read this graph.
pub fn graph_format(graph: &Value) -> i64 {
    let n = nodes(graph);
    let mut format = 1;
    if n.iter().any(output_uses_names) {
        format = 2;
    }
    if n.iter().any(|node| reads_trigger_fields(graph, node)) {
        format = format.max(3);
    }
    if n.iter().any(|node| {
        node["kind"] == "asset" && one_of(&["video", "audio"], node["fields"].get("media"))
    }) {
        format = format.max(4);
    }
    format
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str, kind: &str, fields: Value) -> Value {
        json!({ "id": id, "kind": kind, "at": { "x": 0, "y": 0 }, "fields": fields })
    }

    #[test]
    fn graphs_and_problems() {
        let g = json!({
            "nodes": [node("a", "prompt", json!({ "text": "hi" })), node("b", "agent", json!({ "agentId": "x" }))],
            "edges": [{ "id": "e", "from": "a", "to": "b", "type": "text" }],
            "strokes": []
        });
        assert!(is_graph(&g));
        assert_eq!(graph_problem(&g), None);
        let mut bad = g.clone();
        bad["edges"][0]["branch"] = json!("yes");
        assert_eq!(graph_problem(&bad), Some("branch"));
        bad["edges"][0]["from"] = json!("b");
        assert!(!is_graph(&bad));
        assert!(!is_graph(&json!({ "nodes": [], "edges": [] })));
    }

    #[test]
    fn names_and_format() {
        assert_eq!(
            template_names("{{ a }} {{b}} {{{c}} {{a}} {{1x}}"),
            ["a", "b", "c"]
        );
        assert_eq!(
            check_names("score >= 3 and not done or status is 'open'"),
            Some(vec!["score".into(), "done".into(), "status".into()])
        );
        assert_eq!(check_names("a and"), None);
        assert_eq!(
            answer_spec_names("score: number; tag: one of a, b; bad: one of a; x"),
            ["score", "tag", "x"]
        );
        let trigger = node("t", "trigger", json!({ "trigger": "github" }));
        let agent = node("s", "agent", json!({ "task": "Look at {{title}}" }));
        let g = json!({ "nodes": [trigger, agent], "edges": [{ "id": "e", "from": "t", "to": "s", "type": "text" }], "strokes": [] });
        assert_eq!(graph_format(&g), 3);
        assert_eq!(
            unknown_fields(&node("o", "output", json!({ "target": "fax" }))),
            ["target"]
        );
    }
}
