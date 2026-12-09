//! Claude Code over `claude -p --input-format stream-json --output-format stream-json`, with the SDK
//! control protocol (`--permission-prompt-tool stdio`): Claude asks before each tool, and the answer
//! follows OpenBot's `canUseTool` (claude-client.ts): questions and plan approvals go to the person,
//! writes outside a workspace-only agent's folders need an approval, and everything else runs.

use super::{Ev, TurnInput, TurnResult, drain_stderr, for_each_json_line, short};
use crate::proc::{self, Cancel};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn run(
    input: &TurnInput,
    api_key: Option<&str>,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
) -> TurnResult {
    let exe = super::resolve_turn_exe(input.store, super::def("claude"))?;
    let first = attempt(
        &exe,
        input,
        api_key,
        input.agent.session_id.as_deref(),
        sink,
        cancel,
    );
    match first {
        Err(e)
            if !input.compact
                && input.agent.session_id.is_some()
                && is_missing_session(&e)
                && !cancel.is_cancelled() =>
        {
            sink(Ev::Note(
                "Sessão anterior não encontrada; iniciando uma nova.".into(),
            ));
            attempt(&exe, input, api_key, None, sink, cancel)
        }
        other => other,
    }
}

fn is_missing_session(e: &str) -> bool {
    let e = e.to_lowercase();
    e.contains("no conversation found") || e.contains("session") && e.contains("not found")
}

fn long_cache_write_from_usage(usage: &Value) -> Option<bool> {
    let written = &usage["cache_creation"];
    let has_tokens = |key: &str| written[key].as_f64().is_some_and(|tokens| tokens > 0.0);
    if has_tokens("ephemeral_5m_input_tokens") {
        Some(false)
    } else {
        has_tokens("ephemeral_1h_input_tokens").then_some(true)
    }
}

fn attempt(
    exe: &Path,
    input: &TurnInput,
    api_key: Option<&str>,
    resume: Option<&str>,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
) -> TurnResult {
    let agent = input.agent;
    let mut cmd = proc::command(exe);
    cmd.current_dir(&agent.workspace).args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
    ]);
    if input.text_only {
        cmd.args([
            "--permission-mode",
            "default",
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--disable-slash-commands",
            "--no-session-persistence",
            "--settings",
            r#"{"disableAllHooks":true}"#,
        ]);
    } else if super::workspace_only(agent) {
        // Workspace only (claudeWorkspaceSandbox): edits go only to the writable roots, and commands run
        // in Claude's sandbox, which refuses to start where it is not available.
        cmd.args(["--permission-mode", "acceptEdits"]);
        let roots: Vec<String> = super::writable_roots(agent)
            .into_iter()
            .chain(super::temporary_paths())
            .collect();
        for root in roots.iter().filter(|r| **r != agent.workspace) {
            cmd.arg("--add-dir").arg(root);
        }
        let excluded = super::excluded_folders(agent);
        let mut filesystem = json!({ "allowWrite": roots });
        if !excluded.is_empty() {
            filesystem["denyWrite"] = json!(excluded);
        }
        let sandbox = json!({
            "enabled": true,
            "failIfUnavailable": true,
            "autoAllowBashIfSandboxed": true,
            "allowUnsandboxedCommands": false,
            "enableWeakerNetworkIsolation": true,
            "filesystem": filesystem,
        });
        cmd.arg("--settings")
            .arg(json!({ "sandbox": sandbox }).to_string());
    } else {
        // permissionMode "default": every tool asks, and `can_use_tool` lets it run.
        cmd.args(["--permission-mode", "default"]);
    }
    if input.text_only {
        cmd.arg("--system-prompt").arg(super::TEXT_ONLY_SYSTEM);
        if let Some(effort @ ("low" | "medium" | "high" | "xhigh" | "max")) =
            crate::ob::meta(agent)["reasoningEffort"].as_str()
        {
            cmd.arg("--effort").arg(effort);
        }
    } else {
        let system = format!(
            "{}\n{}",
            super::system_preamble(agent),
            agent.instructions.trim()
        );
        cmd.arg("--append-system-prompt").arg(system);
    }
    if !agent.model.trim().is_empty() {
        cmd.arg("--model").arg(agent.model.trim());
    }
    if let Some(sid) = resume {
        cmd.arg("--resume").arg(sid);
    }
    let setting_sources = if input.text_only {
        String::new()
    } else {
        crate::host_settings::claude_setting_sources(super::workspace_only(agent))
    };
    cmd.arg("--setting-sources").arg(setting_sources);
    cmd.envs(crate::host_settings::claude_environment());
    cmd.envs(crate::host_settings::provider_variables("claude"));
    if let Some(key) = api_key {
        cmd.env_remove("ANTHROPIC_AUTH_TOKEN")
            .env("ANTHROPIC_API_KEY", key)
            .env("CLAUDE_CODE_ENTRYPOINT", "sdk-ts");
    }
    let _mcp = if input.text_only {
        None
    } else {
        crate::mcp_servers::for_claude(input, &mut cmd)?
    };
    let owner = (!input.text_only && !input.compact).then_some(agent.id.as_str());
    let mut process = proc::AgentProcess::spawn(proc::piped(cmd), owner, cancel)
        .map_err(|e| format!("Falha ao iniciar o Claude Code: {e}"))?;
    let child = &mut process.child;
    let mut stdin = child.stdin.take();
    if let Some(pipe) = stdin.as_mut() {
        let message = if input.compact {
            json!({ "type": "user", "message": { "role": "user", "content": "/compact" },
                "parent_tool_use_id": null, "uuid": uuid::Uuid::new_v4().to_string(), "session_id": resume })
        } else {
            json!({ "type": "user", "message": { "role": "user", "content": input.prompt } })
        };
        let _ = writeln!(pipe, "{message}");
        let _ = pipe.flush();
    }
    let gate = Gate::new(agent);
    let err_tail = drain_stderr(child.stderr.take().unwrap());
    let stdout = child.stdout.take().unwrap();

    let mut text = String::new();
    let mut delta_in_message = false;
    let mut result: Option<Value> = None;
    // turn.usageLimit: the reset (seconds) and the limit text Claude gave.
    let mut usage_limit: Option<(Option<f64>, Option<String>)> = None;
    // The context the last top-level model call filled (#emitContextUsage estimates it).
    let mut context: Option<(f64, Option<f64>)> = None;
    let mut compacted = false;
    let mut long_cache_write = None;
    for_each_json_line(stdout, |v| {
        if input.compact {
            if v["session_id"]
                .as_str()
                .is_some_and(|id| Some(id) != resume)
                || v["type"] == "control_request"
            {
                cancel.cancel();
                return false;
            }
        }
        if v["parent_tool_use_id"].is_null() {
            if v["type"] == "assistant" {
                if let Some(long) = long_cache_write_from_usage(&v["message"]["usage"]) {
                    long_cache_write = Some(long);
                }
            }
            if let Some(c) = v["context_usage"].as_object() {
                if let Some(used) = c.get("total_tokens").and_then(Value::as_f64) {
                    context = Some((used, c.get("raw_max_tokens").and_then(Value::as_f64)));
                }
            } else if v["type"] == "assistant" {
                if let Some(used) = context_tokens(&v["message"]["usage"]) {
                    context = Some((used, None));
                }
            }
        }
        match v["type"].as_str().unwrap_or("") {
            "control_request" if input.text_only => {
                sink(Ev::Tool(
                    "Unsupported request during profile generation.".into(),
                ));
                return false;
            }
            "control_request" => {
                let reply = control_reply(&gate, &v, cancel);
                if let Some(pipe) = stdin.as_mut() {
                    for line in reply {
                        let _ = writeln!(pipe, "{line}");
                    }
                    let _ = pipe.flush();
                }
            }
            "system" if v["subtype"] == "compact_boundary" => {
                compacted = true;
                sink(Ev::Compaction {
                    status: "completed",
                    compare: false,
                });
            }
            "system" => {
                if let Some(sid) = v["session_id"].as_str() {
                    sink(Ev::Session(sid.to_string()));
                }
            }
            "stream_event" => {
                let ev = &v["event"];
                match ev["type"].as_str().unwrap_or("") {
                    "message_start" => {
                        delta_in_message = false;
                        if !text.is_empty() && !text.ends_with("\n\n") {
                            text.push_str("\n\n");
                            sink(Ev::Text("\n\n".into()));
                        }
                    }
                    "content_block_delta" => {
                        let d = &ev["delta"];
                        if let Some(t) = d["text"].as_str() {
                            delta_in_message = true;
                            text.push_str(t);
                            sink(Ev::Text(t.to_string()));
                        } else if let Some(t) = d["thinking"].as_str() {
                            sink(Ev::Thought(t.to_string()));
                        }
                    }
                    _ => {}
                }
            }
            "rate_limit_event" => {
                let info = &v["rate_limit_info"];
                if info["status"] == "rejected" {
                    let text = usage_limit.take().and_then(|(_, t)| t);
                    usage_limit = Some((claude_reset_seconds(&info["resetsAt"]), text));
                }
            }
            "assistant" if v["error"] == "rate_limit" && v["parent_tool_use_id"].is_null() => {
                let said = message_text(&v["message"]);
                let refusal = claude_usage_limit_refusal(&v);
                if crate::usage_limits::is_spent_balance_diagnostic(&said) {
                    usage_limit = None;
                } else if usage_limit.is_some()
                    || refusal.is_some()
                    || crate::usage_limits::is_plan_limit_diagnostic(&said)
                {
                    let resets = refusal
                        .flatten()
                        .or_else(|| usage_limit.as_ref().and_then(|(r, _)| *r));
                    usage_limit = Some((resets, (!said.is_empty()).then_some(said)));
                    return true;
                }
            }
            "assistant" => {
                if let Some(blocks) = v["message"]["content"].as_array() {
                    for b in blocks {
                        match b["type"].as_str().unwrap_or("") {
                            "tool_use" => {
                                let name = b["name"].as_str().unwrap_or("tool");
                                sink(Ev::Tool(format!(
                                    "{name} {}",
                                    short(&tool_summary(&b["input"]), 140)
                                )));
                            }
                            "text" if !delta_in_message => {
                                if let Some(t) = b["text"].as_str() {
                                    if !text.is_empty() && !text.ends_with("\n\n") {
                                        text.push_str("\n\n");
                                    }
                                    text.push_str(t);
                                    sink(Ev::Text(t.to_string()));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "result" => {
                result = Some(v);
                return false;
            }
            _ => {}
        }
        true
    });
    // The turn is over: closing the input lets Claude exit.
    drop(stdin);
    let reaped = child.wait().is_ok();
    let background = process.finish(reaped && result.is_some());
    let tail = super::provider_stderr(err_tail, background);

    if cancel.is_cancelled() {
        return Err("Cancelado.".into());
    }
    let Some(res) = result else {
        return Err(if tail.is_empty() {
            "O Claude Code terminou sem resposta.".into()
        } else {
            tail
        });
    };
    if input.compact && (!compacted || res["subtype"] != "success" || res["is_error"] == true) {
        return Err("Claude did not complete context compaction.".into());
    }
    if let Some(sid) = res["session_id"].as_str() {
        sink(Ev::Session(sid.to_string()));
    }
    if let Some((used, window)) = context {
        if let Some(window) = window.or_else(|| context_window(&res["modelUsage"])) {
            sink(Ev::Context {
                used,
                window,
                estimated: true,
            });
        }
    }
    if let Some(long) = long_cache_write {
        sink(Ev::ClaudeCacheWrite { long });
    }
    if input.compact {
        return Ok(String::new());
    }
    if let Some(cost) = res["total_cost_usd"].as_f64() {
        let turns = res["num_turns"].as_u64().unwrap_or(0);
        sink(Ev::Note(format!("passos: {turns} · US$ {cost:.4}")));
    }
    // A turn stopped at the usage limit (USAGE_LIMIT_METHOD).
    let api_error = res["subtype"] == "success" && res["is_error"] == true;
    let limit_error =
        api_error && (res["api_error_status"].is_null() || res["api_error_status"] == 429);
    if let Some((resets_at, limit_text)) = usage_limit {
        let errors: Vec<&str> = res["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let fallback = if res["subtype"] == "success" {
            res["result"].as_str().unwrap_or("")
        } else {
            ""
        };
        let reported = limit_text.clone().unwrap_or_else(|| {
            format!(
                "{}
{fallback}",
                errors.join(
                    "
"
                )
            )
        });
        if (limit_text.is_some() || limit_error)
            && !crate::usage_limits::is_spent_balance_diagnostic(&reported)
        {
            sink(Ev::UsageLimit(resets_at));
            let joined = errors.join(
                "
",
            );
            return Err(limit_text
                .or_else(|| (!joined.is_empty()).then_some(joined))
                .or_else(|| (!fallback.is_empty()).then(|| fallback.to_string()))
                .unwrap_or_else(|| crate::usage_limits::USAGE_LIMIT_TEXT.into()));
        }
    }
    if res["is_error"].as_bool().unwrap_or(false) {
        let msg = res["result"]
            .as_str()
            .filter(|r| !r.trim().is_empty())
            .map(String::from);
        let msg = msg.or_else(|| (!tail.trim().is_empty()).then(|| tail.trim().to_string()));
        return Err(turn_error(
            msg.unwrap_or_else(|| "Erro no Claude Code.".into()),
        ));
    }
    if text.trim().is_empty() {
        text = res["result"].as_str().unwrap_or("").to_string();
    }
    Ok(text)
}

/// claudeResetSeconds: Claude names resets in seconds, some builds in milliseconds.
fn claude_reset_seconds(value: &Value) -> Option<f64> {
    let v = value.as_f64().filter(|v| v.is_finite() && *v > 0.0)?;
    Some(if v > 100_000_000_000.0 { v / 1000.0 } else { v })
}

/// The tokens one model call held: its input, cached input and output.
fn context_tokens(usage: &Value) -> Option<f64> {
    let input = usage["input_tokens"].as_f64()?;
    Some(
        input
            + usage["cache_creation_input_tokens"].as_f64().unwrap_or(0.0)
            + usage["cache_read_input_tokens"].as_f64().unwrap_or(0.0)
            + usage["output_tokens"].as_f64().unwrap_or(0.0),
    )
}

/// The largest context window among the models the turn used (`modelUsage[*].contextWindow`).
fn context_window(models: &Value) -> Option<f64> {
    models
        .as_object()?
        .values()
        .filter_map(|m| m["contextWindow"].as_f64())
        .filter(|w| *w > 0.0)
        .reduce(f64::max)
}

/// claudeUsageLimitRefusal: `Some(reset)` when the API refused the turn for the usage limit.
fn claude_usage_limit_refusal(message: &Value) -> Option<Option<f64>> {
    let info = &message["api_error_params"]["rate_limit_info"];
    if message["api_error"] != "usage_limit_reached" && info["status"] != "rejected" {
        return None;
    }
    Some(claude_reset_seconds(&info["resetsAt"]))
}

/// messageText: the text blocks of an assistant message.
fn message_text(message: &Value) -> String {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("")
        .trim()
        .to_string()
}

/// claudeTurnError: a refused sandbox reads as OpenBot's "claudeNoSandbox" (both wordings of the
/// Claude CLI: "Sandbox required but unavailable: … Set sandbox.failIfUnavailable=false" and the newer
/// "sandbox required but unavailable: … refusing to start").
fn turn_error(text: String) -> String {
    if text
        .to_lowercase()
        .contains("sandbox required but unavailable")
    {
        return "Claude cannot use a sandbox on this computer, so Workspace only does not work for it. Choose Full access or another provider in the agent settings.".into();
    }
    text
}

// ---- canUseTool -----------------------------------------------------------------------------------

/// The plan approval answers (plan-approval.ts).
const PLAN_APPROVE: &str = "Approve";
const PLAN_STOP: &str = "Stop planning";
const PLAN_MODE_OFF: &str = "Plan mode is off. Do not edit files until the user approves the plan.";
const PLAN_STOPPED: &str = "The user stopped planning, so plan mode is off. Do not edit files yet. Wait for the user's next message.";
const PLAN_UNANSWERED: &str = "The user did not answer the plan approval, so plan mode is off. Do not edit files yet. Show the plan to the user and wait for their reply.";
const WRITE_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];
const PROMPT_QUESTION: usize = 2_000;

/// What `canUseTool` needs to know about the agent.
struct Gate {
    agent_id: String,
    cwd: PathBuf,
    workspace_only: bool,
    roots: Vec<String>,
    excluded: Vec<String>,
}

impl Gate {
    fn new(agent: &crate::store::Agent) -> Gate {
        let workspace_only = super::workspace_only(agent);
        Gate {
            agent_id: agent.id.clone(),
            cwd: PathBuf::from(&agent.workspace),
            workspace_only,
            roots: if workspace_only {
                super::writable_roots(agent)
            } else {
                Vec::new()
            },
            excluded: super::excluded_folders(agent),
        }
    }
}

enum Permission {
    Allow(Value),
    Deny(String),
}

/// The control protocol answer to one `control_request` line, plus any request of ours to send
/// after it (the plan approval turns plan mode off).
fn control_reply(gate: &Gate, v: &Value, cancel: &Cancel) -> Vec<Value> {
    let id = v["request_id"].clone();
    let request = &v["request"];
    if request["subtype"] != "can_use_tool" {
        return vec![
            json!({ "type": "control_response", "response": { "subtype": "error", "request_id": id, "error": "Unsupported control request." } }),
        ];
    }
    let tool = request["tool_name"].as_str().unwrap_or_default();
    let input = request["input"].clone();
    let mut extra = Vec::new();
    let permission = can_use_tool(gate, tool, input, cancel, &mut extra);
    let response = match permission {
        Permission::Allow(updated) => json!({ "behavior": "allow", "updatedInput": updated }),
        Permission::Deny(message) => json!({ "behavior": "deny", "message": message }),
    };
    let mut out = vec![
        json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": response } }),
    ];
    out.extend(extra);
    out
}

fn can_use_tool(
    gate: &Gate,
    tool: &str,
    input: Value,
    cancel: &Cancel,
    extra: &mut Vec<Value>,
) -> Permission {
    if gate.workspace_only {
        if let Some(path) = write_in_excluded(tool, &input, &gate.cwd, &gate.excluded) {
            return Permission::Deny(format!(
                "Workspace only: the user excluded the folder that holds {path}. Do not write there."
            ));
        }
        if let Some(path) = write_outside_roots(tool, &input, &gate.cwd, &gate.roots) {
            // requestWriteApproval: `item/fileChange/requestApproval`.
            let reason = format!(
                "Write {path}, outside the agent's workspace, the shared folder and the temporary folders."
            );
            let decision = crate::attention::approve(
                &gate.agent_id,
                "file-change",
                json!({ "reason": reason }),
                cancel,
            );
            return if decision == "accept" {
                Permission::Allow(input)
            } else {
                Permission::Deny("The user did not allow this write outside the workspace.".into())
            };
        }
    }
    match tool {
        "ExitPlanMode" => plan_approval(gate, input, cancel, extra),
        "AskUserQuestion" => user_input(gate, input, cancel),
        _ => Permission::Allow(input),
    }
}

/// requestUserInput: Claude's questions become the chat's question card.
fn user_input(gate: &Gate, input: Value, cancel: &Cancel) -> Permission {
    let raw: Vec<Value> = input["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|q| q.is_object())
        .cloned()
        .collect();
    let questions: Vec<Value> = raw
        .iter()
        .enumerate()
        .map(|(index, q)| {
            let mut out = json!({
                "id": format!("question-{index}"),
                "header": q["header"].as_str().unwrap_or("Question"),
                "question": q["question"].as_str().unwrap_or("Claude needs more information."),
            });
            if q["options"].is_array() {
                out["options"] = q["options"].clone();
            }
            if q["multiSelect"] == true {
                out["multiSelect"] = json!(true);
            }
            out
        })
        .collect();
    let result = crate::attention::ask(&gate.agent_id, &json!({ "questions": questions }), cancel);
    let note = result["note"].as_str().unwrap_or_default();
    let mut answers = serde_json::Map::new();
    for q in &questions {
        let given: Vec<&str> = result["answers"][q["id"].as_str().unwrap_or_default()]["answers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let text = if given.is_empty() {
            note.to_string()
        } else {
            given.join(", ")
        };
        answers.insert(
            q["question"].as_str().unwrap_or_default().to_string(),
            json!(text),
        );
    }
    Permission::Allow(json!({ "questions": input["questions"], "answers": answers }))
}

/// planApprovalQuestion.
fn plan_question(plan: &Value) -> Value {
    let plan = plan.as_str().map(crate::js::trim).unwrap_or_default();
    let question = if plan.is_empty() {
        "The agent did not write a plan.".to_string()
    } else if crate::js::len(plan) > PROMPT_QUESTION {
        format!("{}…", crate::js::slice(plan, PROMPT_QUESTION - 1))
    } else {
        plan.to_string()
    };
    json!({
        "id": "question-0",
        "header": "Plan approval",
        "question": question,
        "detail": "Approve the plan to let the agent build it. To change it, write what to change.",
        "options": [
            { "label": PLAN_APPROVE, "description": "The agent starts to build the plan." },
            { "label": PLAN_STOP, "description": "Plan mode turns off, and the agent waits for your next message." },
        ],
    })
}

/// requestPlanApproval.
fn plan_approval(gate: &Gate, input: Value, cancel: &Cancel, extra: &mut Vec<Value>) -> Permission {
    let question = plan_question(&input["plan"]);
    let result = crate::attention::ask(&gate.agent_id, &json!({ "questions": [question] }), cancel);
    let chosen = result["answers"]["question-0"]["answers"]
        .as_array()
        .and_then(|l| l.iter().find_map(Value::as_str));
    let answer = chosen.map(crate::js::trim).unwrap_or_default().to_string();
    let note = result["note"].as_str().unwrap_or_default();
    if answer == PLAN_APPROVE {
        return Permission::Allow(input);
    }
    if !answer.is_empty() && answer != PLAN_STOP {
        return Permission::Deny(format!("The user wants changes to the plan: {answer}"));
    }
    extra.push(json!({
        "type": "control_request",
        "request_id": uuid::Uuid::new_v4().to_string(),
        "request": { "subtype": "set_permission_mode", "mode": "default" },
    }));
    Permission::Deny(if !answer.is_empty() {
        PLAN_STOPPED.into()
    } else if !note.is_empty() {
        format!("{PLAN_MODE_OFF} {note}")
    } else {
        PLAN_UNANSWERED.into()
    })
}

fn write_path(input: &Value) -> Option<String> {
    let v = if input["file_path"].is_null() {
        &input["notebook_path"]
    } else {
        &input["file_path"]
    };
    v.as_str().filter(|s| !s.is_empty()).map(String::from)
}

/// resolveExisting: the real path of the deepest part that exists, with the rest joined back.
fn resolve_existing(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return plain_path(real);
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent != path => resolve_existing(parent).join(name),
        _ => path.to_path_buf(),
    }
}

/// Drops Windows' `\\?\` verbatim prefix, which `canonicalize` adds.
fn plain_path(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => PathBuf::from(format!(r"\\{rest}")),
        None => s
            .strip_prefix(r"\\?\")
            .map(PathBuf::from)
            .unwrap_or(p.clone()),
    }
}

/// isPathInside (Windows paths compare without case, as `path.relative` does there).
fn inside(root: &Path, target: &Path) -> bool {
    if cfg!(windows) {
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        lower(target).starts_with(lower(root))
    } else {
        target.starts_with(root)
    }
}

/// isClaudeSettingsFile.
fn claude_settings_file(path: &Path) -> bool {
    let dir = path
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned());
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    dir.as_deref() == Some(".claude") && (name == "settings.json" || name == "settings.local.json")
}

/// claudeWriteOutsideRoots.
fn write_outside_roots(tool: &str, input: &Value, cwd: &Path, roots: &[String]) -> Option<String> {
    if !WRITE_TOOLS.contains(&tool) {
        return None;
    }
    let Some(path) = write_path(input) else {
        return Some("an unknown path".into());
    };
    let target = resolve_existing(&cwd.join(&path));
    if claude_settings_file(&target) {
        return Some(path);
    }
    let given: Vec<PathBuf> = roots
        .iter()
        .cloned()
        .chain(super::temporary_paths())
        .map(PathBuf::from)
        .collect();
    let allowed = given
        .iter()
        .flat_map(|root| [root.clone(), resolve_existing(root)]);
    for root in allowed {
        if inside(&root, &target) {
            return None;
        }
    }
    Some(path)
}

/// claudeWriteInExcluded.
fn write_in_excluded(tool: &str, input: &Value, cwd: &Path, excluded: &[String]) -> Option<String> {
    if excluded.is_empty() || !WRITE_TOOLS.contains(&tool) {
        return None;
    }
    let path = write_path(input)?;
    let target = resolve_existing(&cwd.join(&path));
    excluded
        .iter()
        .any(|folder| inside(&resolve_existing(Path::new(folder)), &target))
        .then_some(path)
}

/// One readable line for a tool input: command, path, pattern, url…
pub fn tool_summary(input: &Value) -> String {
    for key in [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
    ] {
        if let Some(s) = input[key].as_str() {
            return s.to_string();
        }
    }
    if input.is_null() {
        String::new()
    } else {
        input.to_string()
    }
}
