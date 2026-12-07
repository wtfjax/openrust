//! Claude Code over `claude -p --output-format stream-json`.

use super::{Ev, TurnInput, TurnResult, drain_stderr, for_each_json_line, short};
use crate::proc::{self, Cancel};
use serde_json::{Value, json};
use std::io::Write;

pub fn run(input: &TurnInput, sink: &mut dyn FnMut(Ev), cancel: &Cancel) -> TurnResult {
    let first = attempt(input, input.agent.session_id.as_deref(), sink, cancel);
    match first {
        Err(e) if input.agent.session_id.is_some() && is_missing_session(&e) && !cancel.is_cancelled() => {
            sink(Ev::Note("Sessão anterior não encontrada; iniciando uma nova.".into()));
            attempt(input, None, sink, cancel)
        }
        other => other,
    }
}

fn is_missing_session(e: &str) -> bool {
    let e = e.to_lowercase();
    e.contains("no conversation found") || e.contains("session") && e.contains("not found")
}

fn attempt(input: &TurnInput, resume: Option<&str>, sink: &mut dyn FnMut(Ev), cancel: &Cancel) -> TurnResult {
    let exe = super::resolve_exe(super::def("claude"))?;
    let agent = input.agent;
    let mut cmd = proc::command(&exe);
    cmd.current_dir(&agent.workspace).args(["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages"]);
    if super::workspace_only(agent) {
        // Workspace only (claudeWorkspaceSandbox): edits go only to the writable roots, and commands run
        // in Claude's sandbox, which refuses to start where it is not available.
        cmd.args(["--permission-mode", "acceptEdits"]);
        let roots: Vec<String> = super::writable_roots(agent).into_iter().chain(super::temporary_paths()).collect();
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
        cmd.arg("--settings").arg(json!({ "sandbox": sandbox }).to_string());
    } else {
        cmd.arg("--dangerously-skip-permissions");
    }
    let system = format!("{}\n{}", super::system_preamble(agent), agent.instructions.trim());
    cmd.arg("--append-system-prompt").arg(system);
    if !agent.model.trim().is_empty() {
        cmd.arg("--model").arg(agent.model.trim());
    }
    if let Some(sid) = resume {
        cmd.arg("--resume").arg(sid);
    }
    if let Some(exe) = &input.mcp_exe {
        let cfg = json!({"mcpServers": {"openrust": {"command": exe, "args": input.mcp_args()}}});
        cmd.arg("--mcp-config").arg(cfg.to_string());
    }
    let mut child = proc::piped(cmd)
        .spawn()
        .map_err(|e| format!("Falha ao iniciar o Claude Code: {e}"))?;
    cancel.attach(child.id());
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.prompt.as_bytes());
    }
    let err_tail = drain_stderr(child.stderr.take().unwrap());
    let stdout = child.stdout.take().unwrap();

    let mut text = String::new();
    let mut delta_in_message = false;
    let mut result: Option<Value> = None;
    for_each_json_line(stdout, |v| {
        match v["type"].as_str().unwrap_or("") {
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
            "assistant" => {
                if let Some(blocks) = v["message"]["content"].as_array() {
                    for b in blocks {
                        match b["type"].as_str().unwrap_or("") {
                            "tool_use" => {
                                let name = b["name"].as_str().unwrap_or("tool");
                                sink(Ev::Tool(format!("{name} {}", short(&tool_summary(&b["input"]), 140))));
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
    let _ = child.wait();
    let tail = err_tail.join().unwrap_or_default();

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
    if let Some(sid) = res["session_id"].as_str() {
        sink(Ev::Session(sid.to_string()));
    }
    if let Some(cost) = res["total_cost_usd"].as_f64() {
        let turns = res["num_turns"].as_u64().unwrap_or(0);
        sink(Ev::Note(format!("passos: {turns} · US$ {cost:.4}")));
    }
    if res["is_error"].as_bool().unwrap_or(false) {
        let msg = res["result"].as_str().unwrap_or("Erro no Claude Code.").to_string();
        return Err(msg);
    }
    if text.trim().is_empty() {
        text = res["result"].as_str().unwrap_or("").to_string();
    }
    Ok(text)
}

/// One readable line for a tool input: command, path, pattern, url…
pub fn tool_summary(input: &Value) -> String {
    for key in ["command", "file_path", "path", "pattern", "url", "query", "description", "prompt"] {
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
