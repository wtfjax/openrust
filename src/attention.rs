//! Questions and approvals an agent waits on: a port of OpenBot's attention-registry.ts (prompts and
//! approvals) and prompts.ts. A provider asks from its turn thread and blocks until the person answers
//! in the chat, the turn stops, a new message of the person closes the question, or the answer limit
//! passes. A question then detaches: the turn goes on, the question stays open, and a late answer
//! arrives as the person's next message.

use crate::ob::Ob;
use crate::proc::Cancel;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// USER_ANSWER_LIMIT_MS.
const USER_ANSWER_LIMIT: Duration = Duration::from_secs(10 * 60);
const IDENTIFIER: usize = 128;
const PROMPT_QUESTIONS: usize = 32;
const PROMPT_OPTIONS: usize = 5;
const PROMPT_HEADER: usize = 120;
const PROMPT_QUESTION: usize = 2_000;
const PROMPT_OPTION_LABEL: usize = 120;
const PROMPT_OPTION_DESCRIPTION: usize = 2_000;
const PROMPT_ANSWERS_PER_QUESTION: usize = 32;
const PROMPT_ANSWER_TEXT: usize = 100_000;
const PROMPT_ANSWERS_TOTAL_TEXT: usize = 100_000;
/// AGENT_RUNTIME_* limits of the runtime snapshot.
const RUNTIME_TEXT: usize = 240;
const RUNTIME_HEADER: usize = 80;
const RUNTIME_DESCRIPTION: usize = 120;
const ATTENTION_LIMIT: usize = 4;

pub const PROMPT_ROLE: &str = "prompt";

const DETACHED_PROMPT_NOTE: &str = "The user has not answered yet. The question stays open in the chat, and the answer arrives as the user's next message, which quotes the question. Do not ask it again. End your turn unless other work does not need the answer.";
const USER_MESSAGE_NOTE: &str = "The user wrote a new message in this chat instead of answering. Follow that message. If it is not in your input, end your turn: it starts next. Ask again only if you still need the answer.";

struct Prompt {
    id: String,
    agent_id: String,
    thread_id: String,
    turn_id: String,
    message_id: String,
    questions: Vec<Value>,
    /// The waiting provider; gone once the question detached.
    reply: Option<Sender<Value>>,
    detached: bool,
}

struct Approval {
    approval: Value,
    reply: Sender<&'static str>,
}

#[derive(Default)]
struct State {
    prompts: BTreeMap<u64, Prompt>,
    approvals: BTreeMap<u64, (String, Approval)>,
    order: u64,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

static OB: OnceLock<Arc<Ob>> = OnceLock::new();

pub fn init(ob: Arc<Ob>) {
    expire_orphans(&ob.store);
    let _ = OB.set(ob);
}

/// Questions live with the turn that asked them: a question still open when the app closed has no
/// one waiting for it any more, so it opens as expired.
fn expire_orphans(store: &crate::store::Store) {
    let db = store.db();
    let rows: Vec<(i64, String)> = db
        .prepare("SELECT id, content FROM messages WHERE role = ?1")
        .and_then(|mut st| {
            st.query_map([PROMPT_ROLE], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default();
    for (id, content) in rows {
        let Ok(mut saved) = serde_json::from_str::<Value>(&content) else {
            continue;
        };
        if saved["resolution"].is_null() {
            saved["resolution"] = json!({ "status": "expired" });
            let _ = db.execute(
                "UPDATE messages SET content = ?2 WHERE id = ?1",
                rusqlite::params![id, saved.to_string()],
            );
        }
    }
}

fn ob() -> Option<&'static Arc<Ob>> {
    OB.get()
}

/// "Ask first": the agent's approvals wait for the person (approval automation off).
pub fn asks_first(agent_id: &str) -> bool {
    ob().is_some_and(|ob| !crate::agent_admin::auto_approves_agent(&ob.store, agent_id))
}

fn thread(ob: &Ob, agent_id: &str) -> String {
    ob.store
        .agent(agent_id)
        .map(|a| crate::ob::public_thread(&a))
        .unwrap_or_else(|| format!("thread-{agent_id}"))
}

fn chars(s: &str) -> usize {
    crate::js::len(s)
}

fn cut(s: &str, n: usize) -> String {
    crate::js::slice(s, n)
}

// ---- prompts.ts ---------------------------------------------------------------------------------

/// promptQuestions.
pub fn prompt_questions(params: &Value) -> Vec<Value> {
    let Some(list) = params.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter(|q| q.is_object())
        .map(|q| {
            let s = |k: &str| q.get(k).and_then(Value::as_str);
            let mut out = json!({
                "id": s("id").map(String::from).unwrap_or_else(uuid),
                "header": s("header").unwrap_or("Question"),
                "question": s("question").unwrap_or("The agent needs more information."),
            });
            if let Some(detail) = s("detail").map(crate::js::trim).filter(|d| !d.is_empty()) {
                out["detail"] = json!(cut(detail, PROMPT_QUESTION));
            }
            out["isSecret"] = json!(q.get("isSecret") == Some(&Value::Bool(true)));
            out["options"] = match q.get("options").and_then(Value::as_array) {
                Some(options) => Value::Array(
                    options
                        .iter()
                        .filter(|o| o.is_object())
                        .map(|o| {
                            json!({
                                "label": o.get("label").and_then(Value::as_str).unwrap_or("Option"),
                                "description": o.get("description").and_then(Value::as_str).unwrap_or(""),
                            })
                        })
                        .collect(),
                ),
                None => Value::Null,
            };
            if q.get("multiSelect") == Some(&Value::Bool(true)) {
                out["multiSelect"] = json!(true);
            }
            out
        })
        .collect()
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// promptQuestionsProblem.
pub fn questions_problem(questions: &[Value]) -> Option<String> {
    if questions.is_empty() {
        return Some("questions must be a non-empty array of question objects, not text.".into());
    }
    if questions.len() > PROMPT_QUESTIONS {
        return Some(format!(
            "questions has {} items; the limit is {PROMPT_QUESTIONS}.",
            questions.len()
        ));
    }
    let mut ids = std::collections::HashSet::new();
    for (index, q) in questions.iter().enumerate() {
        let at = format!("questions[{index}]");
        let id = text(q, "id");
        if id.is_empty() || chars(&id) > IDENTIFIER {
            return Some(format!(
                "{at}.id must have 1 to {IDENTIFIER} characters. Leave id out to get one."
            ));
        }
        if !ids.insert(id) {
            return Some(format!(
                "{at}.id is the id of an earlier question. Give each question a different id, or leave id out."
            ));
        }
        let header = text(q, "header");
        if chars(&header) > PROMPT_HEADER {
            return Some(format!(
                "{at}.header has {} characters; the limit is {PROMPT_HEADER}.",
                chars(&header)
            ));
        }
        let question = text(q, "question");
        if question.is_empty() || chars(&question) > PROMPT_QUESTION {
            return Some(format!(
                "{at}.question must have 1 to {PROMPT_QUESTION} characters."
            ));
        }
        let Some(options) = q.get("options").and_then(Value::as_array) else {
            continue;
        };
        if options.len() > PROMPT_OPTIONS {
            return Some(format!(
                "{at}.options has {} options; the limit is {PROMPT_OPTIONS}. Keep the most likely options: the user can also type an answer.",
                options.len()
            ));
        }
        for (position, o) in options.iter().enumerate() {
            let label = text(o, "label");
            if label.is_empty() || chars(&label) > PROMPT_OPTION_LABEL {
                return Some(format!(
                    "{at}.options[{position}].label must have 1 to {PROMPT_OPTION_LABEL} characters."
                ));
            }
            let description = text(o, "description");
            if chars(&description) > PROMPT_OPTION_DESCRIPTION {
                return Some(format!(
                    "{at}.options[{position}].description has {} characters; the limit is {PROMPT_OPTION_DESCRIPTION}.",
                    chars(&description)
                ));
            }
        }
    }
    None
}

/// questionPromptText.
pub fn question_prompt_text(questions: &[Value], resolution: &Value) -> String {
    let responses = (resolution["status"] == "answered").then(|| &resolution["responses"]);
    questions
        .iter()
        .map(|q| {
            let mut lines = vec![format!("Question: {}", text(q, "question"))];
            if let Some(responses) = responses {
                let response = &responses[text(q, "id")];
                if response.is_null() || response["status"] == "skipped" {
                    lines.push("Answer: Skipped".into());
                } else if q["isSecret"] == true || !response["answers"].is_array() {
                    lines.push("Answer: Private answer".into());
                } else {
                    let values: Vec<&str> = response["answers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    lines.push(format!("Answer: {}", values.join(", ")));
                }
            }
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub type Answers = Map<String, Value>;

fn values(answers: &Answers, id: &str) -> Vec<String> {
    answers
        .get(id)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect()
}

/// promptResolution.
pub fn prompt_resolution(questions: &[Value], answers: &Answers) -> Value {
    if answers.is_empty() {
        return json!({ "status": "cancelled" });
    }
    let mut responses = Map::new();
    for q in questions {
        let id = text(q, "id");
        let given = values(answers, &id);
        let response = if given.is_empty() {
            json!({ "status": "skipped" })
        } else if q["isSecret"] == true {
            json!({ "status": "answered" })
        } else {
            json!({ "status": "answered", "answers": given })
        };
        responses.insert(id, response);
    }
    json!({ "status": "answered", "responses": responses })
}

fn quoted(text: &str) -> String {
    text.split('\n')
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// lateAnswerText.
pub fn late_answer_text(questions: &[Value], answers: &Answers) -> String {
    questions
        .iter()
        .filter_map(|q| {
            let given = values(answers, &text(q, "id"));
            (!given.is_empty())
                .then(|| format!("{}\n\n{}", quoted(&text(q, "question")), given.join(", ")))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// compactRuntimeQuestion.
fn compact_question(q: &Value) -> Value {
    let mut out = json!({
        "id": q["id"],
        "header": cut(&text(q, "header"), RUNTIME_HEADER),
        "question": cut(&text(q, "question"), RUNTIME_TEXT),
    });
    if let Some(detail) = q
        .get("detail")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
    {
        out["detail"] = json!(cut(detail, RUNTIME_TEXT));
    }
    out["isSecret"] = q["isSecret"].clone();
    out["options"] = match q["options"].as_array() {
        Some(options) => Value::Array(
            options
                .iter()
                .map(|o| json!({ "label": o["label"], "description": cut(&text(o, "description"), RUNTIME_DESCRIPTION) }))
                .collect(),
        ),
        None => Value::Null,
    };
    if q["multiSelect"] == true {
        out["multiSelect"] = json!(true);
    }
    out
}

/// compactRuntimeApproval.
fn compact_approval(approval: &Value) -> Value {
    let mut out = approval.clone();
    let long = ["command", "cwd", "reason", "grantRoot"].iter().any(|k| {
        approval[*k]
            .as_str()
            .is_some_and(|s| chars(s) > RUNTIME_TEXT)
    });
    for k in ["command", "cwd", "reason", "grantRoot"] {
        if let Some(s) = approval[k].as_str() {
            out[k] = json!(cut(s, RUNTIME_TEXT));
        }
    }
    out["truncated"] = json!(long);
    out
}

// ---- conversation lines -------------------------------------------------------------------------

/// The question line in the chat (`question_prompt` item), as `ob.convert` shows it.
pub fn message_json(id: &str, content: &str, created: &str) -> Option<Value> {
    let saved: Value = serde_json::from_str(content).ok()?;
    let questions = saved["questions"].as_array().cloned().unwrap_or_default();
    Some(json!({
        "id": id,
        "turnId": saved["turnId"],
        "author": "assistant",
        "source": "assistant",
        "text": question_prompt_text(&questions, &saved["resolution"]),
        "createdAt": created,
        "status": "completed",
        "itemType": "question_prompt",
        "questionPrompt": { "requestId": saved["requestId"], "questions": questions, "resolution": saved["resolution"] },
    }))
}

/// The text a stored line reads as: the question text for a question line, else the line itself.
pub fn plain(m: &crate::store::Message) -> String {
    if m.role != PROMPT_ROLE {
        return m.content.clone();
    }
    let saved: Value = serde_json::from_str(&m.content).unwrap_or(Value::Null);
    let questions = saved["questions"].as_array().cloned().unwrap_or_default();
    question_prompt_text(&questions, &saved["resolution"])
}

/// #persistQuestionPrompt.
fn persist(
    ob: &Ob,
    agent_id: &str,
    turn_id: &str,
    request_id: &str,
    questions: &[Value],
) -> String {
    let message_id = format!("question-prompt:{turn_id}:{request_id}");
    let content = json!({ "requestId": request_id, "turnId": turn_id, "questions": questions, "resolution": Value::Null });
    ob.store.add_message_ext(
        agent_id,
        PROMPT_ROLE,
        "",
        &content.to_string(),
        Some(&message_id),
    );
    ob.event(json!({ "type": "conversation", "snapshot": ob.snapshot(agent_id) }));
    message_id
}

/// #resolvePersistedPrompt.
fn resolve_persisted(ob: &Ob, agent_id: &str, message_id: &str, resolution: Value) {
    let db = ob.store.db();
    let saved: Option<String> = db
        .query_row(
            "SELECT content FROM messages WHERE agent_id = ?1 AND ext_id = ?2",
            rusqlite::params![agent_id, message_id],
            |r| r.get(0),
        )
        .ok();
    let Some(mut saved) = saved.and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
        return;
    };
    if !saved["resolution"].is_null() {
        return;
    }
    saved["resolution"] = resolution;
    let _ = db.execute(
        "UPDATE messages SET content = ?3 WHERE agent_id = ?1 AND ext_id = ?2",
        rusqlite::params![agent_id, message_id, saved.to_string()],
    );
    drop(db);
    ob.event(json!({ "type": "conversation", "snapshot": ob.snapshot(agent_id) }));
}

fn resolved(ob: &Ob, kind: &str, request_id: &str, agent_id: &str) {
    ob.event(json!({ "type": "agent-input-resolved", "kind": kind, "requestId": request_id, "agentId": agent_id }));
}

// ---- asking (provider side) ---------------------------------------------------------------------

fn wait<T>(rx: &Receiver<T>, cancel: &Cancel, until: Instant) -> Result<T, bool> {
    loop {
        if cancel.is_cancelled() {
            return Err(false);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(true);
        }
        match rx.recv_timeout(left.min(Duration::from_millis(200))) {
            Ok(v) => return Ok(v),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(false),
        }
    }
}

/// surfacePrompt + the wait of the provider (`item/tool/requestUserInput`). Returns the app-server
/// result: `{ answers: { id: { answers: [..] } }, note? }`.
pub fn ask(agent_id: &str, params: &Value, cancel: &Cancel) -> Value {
    let Some(ob) = ob() else {
        return json!({ "answers": {} });
    };
    let Some(turn_id) = ob.rt.live(agent_id).map(|l| l.turn_id) else {
        return json!({ "answers": {} });
    };
    let questions = prompt_questions(params);
    if questions_problem(&questions).is_some() {
        return json!({ "answers": {} });
    }
    let request_id = uuid();
    let message_id = persist(ob, agent_id, &turn_id, &request_id, &questions);
    expire_detached_in_chat(ob, agent_id);
    let (tx, rx) = channel();
    let key = {
        let mut s = state();
        s.order += 1;
        let key = s.order;
        s.prompts.insert(
            key,
            Prompt {
                id: request_id.clone(),
                agent_id: agent_id.into(),
                thread_id: thread(ob, agent_id),
                turn_id: turn_id.clone(),
                message_id,
                questions: questions.clone(),
                reply: Some(tx),
                detached: false,
            },
        );
        key
    };
    ob.event(json!({
        "type": "prompt", "requestId": request_id, "agentId": agent_id,
        "threadId": thread(ob, agent_id), "turnId": turn_id, "questions": questions,
    }));
    crate::turn_state::emit(ob);
    let secret = questions.iter().any(|q| q["isSecret"] == true);
    match wait(&rx, cancel, Instant::now() + USER_ANSWER_LIMIT) {
        Ok(result) => result,
        // #detachPrompt: the question stays open and the turn goes on.
        Err(true) if !secret => {
            let mut s = state();
            if let Some(p) = s.prompts.get_mut(&key) {
                p.reply = None;
                p.detached = true;
            }
            drop(s);
            crate::turn_state::emit(ob);
            json!({ "answers": {}, "note": DETACHED_PROMPT_NOTE })
        }
        // #expireUnanswered, or the turn stopped.
        Err(_) => {
            let pending = state().prompts.remove(&key);
            if let Some(p) = pending {
                close(ob, &p, json!({ "status": "expired" }));
                crate::turn_state::emit(ob);
            }
            json!({ "answers": {} })
        }
    }
}

/// surfaceApproval + the wait of the provider. Returns `accept`, `decline` or `cancel`.
pub fn approve(agent_id: &str, kind: &str, fields: Value, cancel: &Cancel) -> &'static str {
    let Some(ob) = ob() else { return "cancel" };
    let Some(turn_id) = ob.rt.live(agent_id).map(|l| l.turn_id) else {
        return "cancel";
    };
    let request_id = uuid();
    let s = |k: &str| fields.get(k).cloned().unwrap_or(Value::Null);
    let approval = json!({
        "requestId": request_id, "agentId": agent_id, "threadId": thread(ob, agent_id), "turnId": turn_id,
        "kind": kind, "command": s("command"), "cwd": s("cwd"), "reason": s("reason"), "grantRoot": s("grantRoot"),
        "permissions": s("permissions"),
    });
    let (tx, rx) = channel();
    let key = {
        let mut st = state();
        st.order += 1;
        let key = st.order;
        st.approvals.insert(
            key,
            (
                request_id.clone(),
                Approval {
                    approval: approval.clone(),
                    reply: tx,
                },
            ),
        );
        key
    };
    ob.event(json!({ "type": "approval", "approval": approval }));
    crate::turn_state::emit(ob);
    // Approvals wait for the person as long as the turn runs (no answer limit in OpenBot).
    let far = Instant::now() + Duration::from_secs(365 * 24 * 3600);
    let decision = wait(&rx, cancel, far).unwrap_or("cancel");
    if state().approvals.remove(&key).is_some() {
        resolved(ob, "approval", &request_id, agent_id);
        crate::turn_state::emit(ob);
    }
    decision
}

/// #closePrompt: answer a waiting provider and freeze the chat line.
fn close(ob: &Ob, p: &Prompt, resolution: Value) {
    resolved(ob, "prompt", &p.id, &p.agent_id);
    resolve_persisted(ob, &p.agent_id, &p.message_id, resolution);
}

/// #expireDetachedInChat: a new question of the agent closes its detached ones.
fn expire_detached_in_chat(ob: &Ob, agent_id: &str) {
    let gone: Vec<Prompt> = {
        let mut s = state();
        let keys: Vec<u64> = s
            .prompts
            .iter()
            .filter(|(_, p)| p.detached && p.agent_id == agent_id)
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|k| s.prompts.remove(&k))
            .collect()
    };
    for p in &gone {
        close(ob, p, json!({ "status": "expired" }));
    }
}

/// A new message of the person: closeDetachedForUserMessage, then releaseForUserMessage for the
/// question of the running turn (the agent is told the person wrote instead of answering).
pub fn user_message(ob: &Ob, agent_id: &str) {
    let turn = ob.rt.live(agent_id).map(|l| l.turn_id);
    let gone: Vec<Prompt> = {
        let mut s = state();
        let keys: Vec<u64> = s
            .prompts
            .iter()
            .filter(|(_, p)| {
                p.agent_id == agent_id && (p.detached || Some(&p.turn_id) == turn.as_ref())
            })
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|k| s.prompts.remove(&k))
            .collect()
    };
    if gone.is_empty() {
        return;
    }
    for p in &gone {
        if let Some(tx) = &p.reply {
            let _ = tx.send(json!({ "answers": {}, "note": USER_MESSAGE_NOTE }));
        }
        close(ob, p, json!({ "status": "cancelled" }));
    }
    crate::turn_state::emit(ob);
}

/// clearForTurn: a finished or stopped turn expires its open questions (detached ones outlive a
/// completed turn) and cancels its approvals.
pub fn clear_for_turn(ob: &Ob, agent_id: &str, turn_id: &str, completed: bool) {
    let (prompts, approvals): (Vec<Prompt>, Vec<(String, Approval)>) = {
        let mut s = state();
        let keys: Vec<u64> = s
            .prompts
            .iter()
            .filter(|(_, p)| {
                p.agent_id == agent_id && p.turn_id == turn_id && !(completed && p.detached)
            })
            .map(|(k, _)| *k)
            .collect();
        let prompts = keys
            .into_iter()
            .filter_map(|k| s.prompts.remove(&k))
            .collect();
        let keys: Vec<u64> = s
            .approvals
            .iter()
            .filter(|(_, (_, a))| {
                a.approval["agentId"] == agent_id && a.approval["turnId"] == turn_id
            })
            .map(|(k, _)| *k)
            .collect();
        let approvals = keys
            .into_iter()
            .filter_map(|k| s.approvals.remove(&k))
            .collect();
        (prompts, approvals)
    };
    for p in &prompts {
        close(ob, p, json!({ "status": "expired" }));
    }
    for (id, a) in &approvals {
        let _ = a.reply.send("cancel");
        resolved(ob, "approval", id, agent_id);
    }
}

/// answerGrantedRequests: once an agent's approvals answer themselves (full access with automatic
/// approval), its waiting approvals are accepted.
pub fn answer_granted_requests(ob: &Ob) {
    let answers_itself = |agent_id: &str| {
        ob.store
            .agent(agent_id)
            .is_some_and(|a| !crate::providers::workspace_only(&a))
            && crate::agent_admin::auto_approves_agent(&ob.store, agent_id)
    };
    let waiting: Vec<(u64, String)> = state()
        .approvals
        .iter()
        .map(|(k, (_, a))| {
            (
                *k,
                a.approval["agentId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect();
    let keys: Vec<u64> = waiting
        .into_iter()
        .filter(|(_, agent)| answers_itself(agent))
        .map(|(k, _)| k)
        .collect();
    let granted: Vec<(String, Approval)> = {
        let mut s = state();
        keys.into_iter()
            .filter_map(|k| s.approvals.remove(&k))
            .collect()
    };
    if granted.is_empty() {
        return;
    }
    for (id, a) in &granted {
        let _ = a.reply.send("accept");
        resolved(
            ob,
            "approval",
            id,
            a.approval["agentId"].as_str().unwrap_or_default(),
        );
    }
    crate::turn_state::emit(ob);
}

/// expireDetached for a deleted agent or a cleared chat.
pub fn forget_agent(ob: &Ob, agent_id: &str) {
    let gone: Vec<Prompt> = {
        let mut s = state();
        let keys: Vec<u64> = s
            .prompts
            .iter()
            .filter(|(_, p)| p.agent_id == agent_id)
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|k| s.prompts.remove(&k))
            .collect()
    };
    for p in &gone {
        if let Some(tx) = &p.reply {
            let _ = tx.send(json!({ "answers": {} }));
        }
        resolved(ob, "prompt", &p.id, &p.agent_id);
    }
}

// ---- snapshot -----------------------------------------------------------------------------------

pub fn has_detached_questions() -> bool {
    state().prompts.values().any(|prompt| prompt.detached)
}

/// runtimeAttention: `(attentionComplete, pendingPrompts, pendingApprovals)`.
pub fn runtime_attention() -> (bool, Vec<Value>, Vec<Value>) {
    let s = state();
    let complete = s.prompts.len() + s.approvals.len() <= ATTENTION_LIMIT;
    let prompts: Vec<Value> = s
        .prompts
        .values()
        .take(ATTENTION_LIMIT)
        .map(prompt_json)
        .collect();
    let approvals: Vec<Value> = s
        .approvals
        .values()
        .take(ATTENTION_LIMIT - prompts.len())
        .map(|(_, a)| compact_approval(&a.approval))
        .collect();
    (complete, prompts, approvals)
}

fn prompt_json(p: &Prompt) -> Value {
    let mut v = json!({
        "requestId": p.id, "agentId": p.agent_id, "threadId": p.thread_id, "turnId": p.turn_id,
        "questions": p.questions.iter().map(compact_question).collect::<Vec<_>>(),
    });
    if p.detached {
        v["detached"] = json!(true);
    }
    v
}

// ---- channels -----------------------------------------------------------------------------------

fn request_id(p: &Value, invalid: &str) -> Result<String, String> {
    match &p["requestId"] {
        Value::String(s) if !s.is_empty() && chars(s) <= IDENTIFIER => Ok(s.clone()),
        Value::Number(n)
            if n.as_i64()
                .is_some_and(|n| n.unsigned_abs() <= (1 << 53) - 1) =>
        {
            Ok(n.to_string())
        }
        _ => Err(invalid.into()),
    }
}

/// parsePromptResponse.
fn parse_prompt_response(p: &Value) -> Result<(String, Answers), String> {
    if !p.is_object() {
        return Err("Invalid prompt response.".into());
    }
    let id = request_id(p, "Invalid prompt response.")?;
    let Some(given) = p.get("answers").and_then(Value::as_object) else {
        return Err("Prompt answers are required.".into());
    };
    if given.len() > PROMPT_QUESTIONS {
        return Err("Too many prompt answers.".into());
    }
    let mut total = 0;
    let mut answers = Answers::new();
    for (key, answer) in given {
        let list = answer.as_array().filter(|l| {
            l.len() <= PROMPT_ANSWERS_PER_QUESTION
                && l.iter()
                    .all(|i| i.as_str().is_some_and(|s| chars(s) <= PROMPT_ANSWER_TEXT))
        });
        let Some(list) = list.filter(|_| chars(key) <= IDENTIFIER) else {
            return Err("Invalid prompt answer.".into());
        };
        total += list
            .iter()
            .filter_map(Value::as_str)
            .map(chars)
            .sum::<usize>();
        if total > PROMPT_ANSWERS_TOTAL_TEXT {
            return Err("Prompt answers are too long.".into());
        }
        answers.insert(key.clone(), answer.clone());
    }
    Ok((id, answers))
}

/// respondToPrompt.
fn respond_to_prompt(ob: &Ob, p: &Value, island_agent: Option<&str>) -> Result<Value, String> {
    let (id, answers) = parse_prompt_response(p)?;
    let pending = {
        let mut s = state();
        let key = s
            .prompts
            .iter()
            .find(|(_, p)| {
                p.id == id
                    && island_agent.is_none_or(|agent| {
                        p.agent_id == agent && p.questions.iter().all(|q| q["isSecret"] != true)
                    })
            })
            .map(|(key, _)| *key);
        let Some(key) = key else {
            return Err("This prompt is no longer active.".into());
        };
        let ids: Vec<String> = s.prompts[&key]
            .questions
            .iter()
            .map(|q| text(q, "id"))
            .collect();
        if answers.keys().any(|k| !ids.contains(k)) {
            return Err("A prompt answer does not match an active question.".into());
        }
        s.prompts.remove(&key).expect("present")
    };
    if let Some(tx) = &pending.reply {
        let result: Map<String, Value> = answers
            .iter()
            .map(|(k, v)| (k.clone(), json!({ "answers": v })))
            .collect();
        let _ = tx.send(json!({ "answers": result }));
    }
    close(
        ob,
        &pending,
        prompt_resolution(&pending.questions, &answers),
    );
    if pending.detached {
        let late = late_answer_text(&pending.questions, &answers);
        if !late.is_empty() {
            let qid = ob.store.enqueue(&pending.agent_id, "Você", "user", &late);
            let _ = qid;
            ob.event(json!({ "type": "queue-changed", "snapshot": ob.queue(&pending.agent_id) }));
            ob.rt.notify();
        }
    }
    crate::turn_state::emit(ob);
    Ok(Value::Null)
}

/// parseApprovalResponse + respondToApproval.
fn respond_to_approval(ob: &Ob, p: &Value, island_agent: Option<&str>) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid approval response.".into());
    }
    let id = request_id(p, "Invalid approval response.")?;
    let decision = match p["decision"].as_str() {
        Some("accept") => "accept",
        Some("decline") => "decline",
        _ => return Err("Invalid approval decision.".into()),
    };
    let pending = {
        let mut s = state();
        let key = s
            .approvals
            .iter()
            .find(|(_, (rid, pending))| {
                *rid == id && island_agent.is_none_or(|agent| pending.approval["agentId"] == agent)
            })
            .map(|(k, _)| *k);
        let Some(key) = key else {
            return Err("This approval is no longer active.".into());
        };
        s.approvals.remove(&key).expect("present")
    };
    let _ = pending.1.reply.send(decision);
    resolved(
        ob,
        "approval",
        &id,
        pending.1.approval["agentId"].as_str().unwrap_or_default(),
    );
    crate::turn_state::emit(ob);
    Ok(Value::Null)
}

/// parseReadPendingApprovalInput + readPendingApproval.
fn read_pending_approval(p: &Value) -> Result<Value, String> {
    let invalid = || "Invalid pending approval request.".to_string();
    let agent = p["agentId"]
        .as_str()
        .filter(|a| !a.is_empty() && chars(a) <= IDENTIFIER)
        .ok_or_else(invalid)?;
    let id = match &p["requestId"] {
        Value::String(s) if !s.is_empty() && chars(s) <= IDENTIFIER => s.clone(),
        Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => n.to_string(),
        _ => return Err(invalid()),
    };
    let s = state();
    Ok(s.approvals
        .values()
        .find(|(rid, a)| *rid == id && a.approval["agentId"] == agent)
        .map(|(_, a)| a.approval.clone())
        .unwrap_or(Value::Null))
}

#[cfg(windows)]
pub(crate) fn respond_from_island(ob: &Ob, action: &Value, agent: &str) -> Result<Value, String> {
    match action["type"].as_str() {
        Some("answer-prompt") => respond_to_prompt(ob, action, Some(agent)),
        Some("respond-approval") => respond_to_approval(ob, action, Some(agent)),
        _ => Err("Invalid Dynamic Island attention response.".into()),
    }
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:respond-to-prompt" => respond_to_prompt(ob, p, None),
        "agent:respond-to-approval" => respond_to_approval(ob, p, None),
        "agent:read-pending-approval" => read_pending_approval(p),
        // pendingPromptsWithinLimits.
        "agent:list-pending-prompts" => {
            let s = state();
            Ok(Value::Array(
                s.prompts
                    .values()
                    .take(ATTENTION_LIMIT)
                    .map(prompt_json)
                    .collect(),
            ))
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_and_resolution_match_openbot() {
        let qs = prompt_questions(&json!({"questions": [
            {"id": "question-0", "header": "Color", "question": "Favorite color?", "options": [{"label": "Red"}, {"label": "Blue", "description": "b"}]},
            {"id": "question-1", "question": "Why?", "isSecret": true},
        ]}));
        assert_eq!(
            qs[0]["options"][0],
            json!({"label": "Red", "description": ""})
        );
        assert_eq!(qs[1]["header"], "Question");
        assert!(questions_problem(&qs).is_none());
        let mut answers = Answers::new();
        answers.insert("question-0".into(), json!(["Blue"]));
        answers.insert("question-1".into(), json!(["secret"]));
        let resolution = prompt_resolution(&qs, &answers);
        assert_eq!(
            question_prompt_text(&qs, &resolution),
            "Question: Favorite color?\nAnswer: Blue\n\nQuestion: Why?\nAnswer: Private answer"
        );
        assert_eq!(
            question_prompt_text(&qs, &Value::Null),
            "Question: Favorite color?\n\nQuestion: Why?"
        );
        assert_eq!(
            late_answer_text(&qs[..1], &answers),
            "> Favorite color?\n\nBlue"
        );
        assert_eq!(
            prompt_resolution(&qs, &Answers::new()),
            json!({"status": "cancelled"})
        );
        let dup = prompt_questions(
            &json!({"questions": [{"id": "a", "question": "x"}, {"id": "a", "question": "y"}]}),
        );
        assert!(
            questions_problem(&dup)
                .unwrap()
                .contains("earlier question")
        );
        assert!(questions_problem(&[]).unwrap().contains("non-empty"));
    }

    #[test]
    fn responses_are_validated() {
        assert_eq!(
            parse_prompt_response(&json!({"requestId": ""})).unwrap_err(),
            "Invalid prompt response."
        );
        assert_eq!(
            parse_prompt_response(&json!({"requestId": "r"})).unwrap_err(),
            "Prompt answers are required."
        );
        assert_eq!(
            parse_prompt_response(&json!({"requestId": "r", "answers": {"a": "x"}})).unwrap_err(),
            "Invalid prompt answer."
        );
        assert!(parse_prompt_response(&json!({"requestId": 7, "answers": {"a": ["x"]}})).is_ok());
        assert_eq!(
            read_pending_approval(&json!({"agentId": "a"})).unwrap_err(),
            "Invalid pending approval request."
        );
        assert_eq!(
            read_pending_approval(&json!({"agentId": "a", "requestId": "r"})).unwrap(),
            Value::Null
        );
    }
}
