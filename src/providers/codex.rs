//! Codex over `codex exec --json` (JSONL events), resuming the thread each turn.

use super::{Ev, TurnInput, TurnResult, drain_stderr, for_each_json_line, short};
use crate::proc::{self, Cancel};
use serde_json::Value;
use std::io::Write;

pub fn run(input: &TurnInput, sink: &mut dyn FnMut(Ev), cancel: &Cancel) -> TurnResult {
    match attempt(input, input.agent.session_id.as_deref(), sink, cancel) {
        Err(e) if input.agent.session_id.is_some() && !cancel.is_cancelled() && e.to_lowercase().contains("not found") => {
            sink(Ev::Note("Sessão anterior não encontrada; iniciando uma nova.".into()));
            attempt(input, None, sink, cancel)
        }
        other => other,
    }
}

fn toml_literal(s: &str) -> String {
    if s.contains('\'') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("'{s}'")
    }
}

fn attempt(input: &TurnInput, resume: Option<&str>, sink: &mut dyn FnMut(Ev), cancel: &Cancel) -> TurnResult {
    let exe = super::resolve_exe(super::def("codex"))?;
    let agent = input.agent;
    let mut cmd = proc::command(&exe);
    cmd.current_dir(&agent.workspace).arg("exec");
    if let Some(sid) = resume {
        cmd.arg("resume").arg(sid);
    }
    cmd.args(["--json", "--skip-git-repo-check"]);
    if super::workspace_only(agent) {
        // codexSandboxMode / CodexSandboxPolicy: writes only to the writable roots, network allowed.
        let roots: Vec<serde_json::Value> = super::writable_roots(agent).into_iter().map(serde_json::Value::from).collect();
        cmd.arg("-c").arg("sandbox_mode=\"workspace-write\"");
        cmd.arg("-c").arg(format!("sandbox_workspace_write.writable_roots={}", serde_json::Value::Array(roots)));
        cmd.arg("-c").arg("sandbox_workspace_write.network_access=true");
    } else {
        cmd.arg("--dangerously-bypass-approvals-and-sandbox");
    }
    if !agent.model.trim().is_empty() {
        cmd.arg("-m").arg(agent.model.trim());
    }
    // The system text goes in as developer instructions; Codex reads the agent's AGENTS.md itself.
    let system = format!("{}\n{}", super::system_preamble(agent), agent.instructions.trim());
    cmd.arg("-c").arg(format!("developer_instructions={}", serde_json::Value::from(system.trim_end())));
    if let Some(exe) = &input.mcp_exe {
        let args = input
            .mcp_args()
            .iter()
            .map(|a| toml_literal(a))
            .collect::<Vec<_>>()
            .join(",");
        cmd.arg("-c").arg(format!(
            "mcp_servers.openrust.command={}",
            toml_literal(&exe.to_string_lossy())
        ));
        cmd.arg("-c").arg(format!("mcp_servers.openrust.args=[{args}]"));
    }
    cmd.arg("-");
    let mut child = proc::piped(cmd)
        .spawn()
        .map_err(|e| format!("Falha ao iniciar o Codex: {e}"))?;
    cancel.attach(child.id());
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.prompt.as_bytes());
    }
    let err_tail = drain_stderr(child.stderr.take().unwrap());
    let stdout = child.stdout.take().unwrap();

    let mut text = String::new();
    let mut failure: Option<String> = None;
    let mut completed = false;
    for_each_json_line(stdout, |v| {
        match v["type"].as_str().unwrap_or("") {
            "thread.started" => {
                if let Some(id) = v["thread_id"].as_str() {
                    sink(Ev::Session(id.to_string()));
                }
            }
            "item.started" => {
                if let Some(line) = tool_line(&v["item"]) {
                    sink(Ev::Tool(line));
                }
            }
            "item.completed" => {
                let item = &v["item"];
                match item["type"].as_str().unwrap_or("") {
                    "agent_message" => {
                        let t = item["text"].as_str().unwrap_or("");
                        let piece = if text.is_empty() { t.to_string() } else { format!("\n\n{t}") };
                        text.push_str(&piece);
                        sink(Ev::Text(piece));
                    }
                    "reasoning" => {
                        if let Some(t) = item["text"].as_str() {
                            sink(Ev::Thought(format!("{t}\n")));
                        }
                    }
                    "file_change" => {
                        if let Some(line) = tool_line(item) {
                            sink(Ev::Tool(line));
                        }
                    }
                    "error" => {
                        if let Some(m) = item["message"].as_str() {
                            sink(Ev::Note(m.to_string()));
                        }
                    }
                    _ => {}
                }
            }
            "turn.completed" => {
                completed = true;
                let u = &v["usage"];
                if let (Some(i), Some(o)) = (u["input_tokens"].as_u64(), u["output_tokens"].as_u64()) {
                    sink(Ev::Note(format!("{i} tokens de entrada · {o} de saída")));
                }
            }
            "turn.failed" => {
                failure = Some(v["error"]["message"].as_str().unwrap_or("Falha no turno.").to_string());
            }
            "error" => {
                failure = Some(v["message"].as_str().unwrap_or("Erro no Codex.").to_string());
            }
            _ => {}
        }
        true
    });
    let status = child.wait();
    let tail = err_tail.join().unwrap_or_default();
    if cancel.is_cancelled() {
        return Err("Cancelado.".into());
    }
    if let Some(f) = failure {
        if text.is_empty() {
            return Err(f);
        }
    }
    if !completed && text.is_empty() {
        let code = status.map(|s| s.to_string()).unwrap_or_default();
        return Err(if tail.is_empty() { format!("O Codex terminou sem resposta ({code}).") } else { tail });
    }
    Ok(text)
}

fn tool_line(item: &Value) -> Option<String> {
    match item["type"].as_str()? {
        "command_execution" => Some(format!("shell {}", short(item["command"].as_str().unwrap_or(""), 140))),
        "file_change" => {
            let files = item["changes"]
                .as_array()
                .map(|c| {
                    c.iter()
                        .filter_map(|x| x["path"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            Some(format!("edit {}", short(&files, 140)))
        }
        "mcp_tool_call" => Some(format!(
            "{}.{}",
            item["server"].as_str().unwrap_or("mcp"),
            item["tool"].as_str().unwrap_or("tool")
        )),
        "web_search" => Some(format!("web_search {}", short(item["query"].as_str().unwrap_or(""), 120))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_literals_handle_windows_paths() {
        assert_eq!(toml_literal(r"C:\a\b.exe"), r"'C:\a\b.exe'");
        assert_eq!(toml_literal("it's"), "\"it's\"");
    }

    #[test]
    fn tool_lines() {
        let v: Value = serde_json::json!({"type":"command_execution","command":"ls -la"});
        assert_eq!(tool_line(&v).unwrap(), "shell ls -la");
        let v: Value = serde_json::json!({"type":"file_change","changes":[{"path":"a.rs"},{"path":"b.rs"}]});
        assert_eq!(tool_line(&v).unwrap(), "edit a.rs, b.rs");
        assert!(tool_line(&serde_json::json!({"type":"agent_message"})).is_none());
    }
}
