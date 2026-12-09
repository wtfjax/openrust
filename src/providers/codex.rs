//! Codex over `codex app-server` (JSON-RPC lines), as OpenBot drives it: the thread is started or
//! resumed with the agent's instructions and tools, each turn runs with OpenBot's approval policy and
//! sandbox policy, and the app-server's requests (command, file and permission approvals, questions)
//! go to the person through the attention registry.

use super::{Ev, TurnInput, TurnResult, short};
use crate::proc::{self, Cancel};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// How long the app-server may take to answer a request of ours (initialize, thread, turn).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// A compaction may take longer once its turn has started.
const COMPACTION_RUN_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Use the saved key for this app-server process without modifying the system
/// Codex login or putting the key on the command line.
fn key_config(cmd: &mut std::process::Command, key: &str, additional_account: bool) {
    cmd.env("OPENRUST_CODEX_API_KEY", key);
    for config in [
        r#"model_provider="openrust_api_key""#,
        r#"model_providers.openrust_api_key.name="OpenAI""#,
        r#"model_providers.openrust_api_key.base_url="https://api.openai.com/v1""#,
        r#"model_providers.openrust_api_key.env_key="OPENRUST_CODEX_API_KEY""#,
        r#"model_providers.openrust_api_key.wire_api="responses""#,
        "model_providers.openrust_api_key.requires_openai_auth=false",
    ] {
        cmd.arg("-c").arg(config);
    }
    if additional_account {
        cmd.arg("-c")
            .arg("shell_environment_policy.ignore_default_excludes=false")
            .arg("-c")
            .arg(r#"shell_environment_policy.filters.OPENRUST_CODEX_API_KEY="exclude""#);
    }
}

pub fn run(
    input: &TurnInput,
    api_key: Option<&str>,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
) -> TurnResult {
    let mut server = Server::start(input, api_key)?;
    cancel.attach(server.child.id());
    let result = if input.text_only {
        server.text_turn(input, sink, cancel)
    } else {
        server.turn(input, sink, cancel)
    };
    if cancel.is_cancelled() {
        return Err("Cancelado.".into());
    }
    result
}

/// codexApprovalPolicy: "untrusted" when the agent asks first (and is not workspace only), else
/// "on-request".
fn approval_policy(asks_first: bool, workspace_only: bool) -> &'static str {
    if asks_first && !workspace_only {
        "untrusted"
    } else {
        "on-request"
    }
}

/// codexSandboxPolicy.
fn sandbox_policy(agent: &crate::store::Agent) -> Value {
    if !super::workspace_only(agent) {
        return json!({ "type": "dangerFullAccess" });
    }
    json!({
        "type": "workspaceWrite",
        "writableRoots": super::writable_roots(agent),
        "networkAccess": true,
        "excludeTmpdirEnvVar": false,
        "excludeSlashTmp": false,
    })
}

/// approvalPermissions.
fn approval_permissions(params: &Value) -> Value {
    let list = |v: &Value| -> Vec<Value> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter(|p| p.is_string())
            .cloned()
            .collect()
    };
    let fs = &params["permissions"]["fileSystem"];
    json!({
        "fileSystem": { "read": list(&fs["read"]), "write": list(&fs["write"]) },
        "network": params["permissions"]["network"]["enabled"] == true,
    })
}

/// approvalReply.
fn approval_reply(method: &str, params: &Value, decision: &str) -> Value {
    let accept = decision == "accept";
    match method {
        "item/permissions/requestApproval" => json!({
            "permissions": if accept { params["permissions"].clone() } else { json!({}) },
            "scope": "turn",
        }),
        "applyPatchApproval" | "execCommandApproval" => json!({
            "decision": if accept { json!("approved") } else { json!({ "denied": { "rejection": "The user declined this action." } }) },
        }),
        _ => {
            json!({ "decision": if accept { "accept" } else if decision == "cancel" { "cancel" } else { "decline" } })
        }
    }
}

fn command_text(params: &Value) -> Value {
    match &params["command"] {
        Value::String(s) => json!(s),
        Value::Array(parts) if parts.iter().all(Value::is_string) => {
            json!(
                parts
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }
        _ => Value::Null,
    }
}

struct Server {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    lines: mpsc::Receiver<Value>,
    next_id: u64,
    stderr: std::thread::JoinHandle<String>,
    _cli: crate::installed_cli::Executable,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stdin.take();
        proc::kill_tree(self.child.id());
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(input: &TurnInput, api_key: Option<&str>) -> Result<Server, String> {
        let cli = super::resolve_launch_cli(input.store, super::def("codex"))?;
        let mut cmd = proc::piped(proc::command(cli.path()));
        // The server's Codex variables, and OPENAI_BASE_URL as a model provider (codexVariableOverrides).
        let variables = crate::host_settings::provider_variables("codex");
        cmd.current_dir(&input.agent.workspace).arg("app-server");
        for config in crate::server_admin::codex_overrides(&variables) {
            cmd.arg("-c").arg(config);
        }
        cmd.envs(variables);
        if let Some(key) = api_key {
            key_config(
                &mut cmd,
                key,
                crate::provider_admin::explicit_account(input.agent).is_some(),
            );
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Falha ao iniciar o Codex: {e}"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or("O Codex não abriu a saída.")?;
        let stderr = super::drain_stderr(
            child
                .stderr
                .take()
                .ok_or("O Codex não abriu a saída de erros.")?,
        );
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        Ok(Server {
            child,
            stdin,
            lines,
            next_id: 0,
            stderr,
            _cli: cli,
        })
    }

    fn send(&mut self, v: &Value) {
        if let Some(pipe) = self.stdin.as_mut() {
            let _ = writeln!(pipe, "{v}");
            let _ = pipe.flush();
        }
    }

    fn exited(&mut self) -> String {
        self.stdin.take();
        proc::kill_tree(self.child.id());
        let _ = self.child.wait();
        let handle = std::mem::replace(&mut self.stderr, std::thread::spawn(String::new));
        let tail = handle.join().unwrap_or_default();
        if tail.trim().is_empty() {
            "O Codex terminou sem resposta.".into()
        } else {
            tail
        }
    }

    /// Sends a request and waits for its answer; requests and notifications that arrive meanwhile
    /// go to `other`.
    fn request(
        &mut self,
        method: &str,
        params: Value,
        cancel: &Cancel,
        other: &mut dyn FnMut(&mut Server, Value),
    ) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "id": id, "method": method, "params": params }));
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        loop {
            if cancel.is_cancelled() {
                return Err("Cancelado.".into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("O Codex não respondeu a {method}."));
            }
            match self
                .lines
                .recv_timeout(left.min(Duration::from_millis(250)))
            {
                Ok(v) if v.get("method").is_none() && v["id"] == id => {
                    return match v.get("error") {
                        Some(e) => Err(e["message"]
                            .as_str()
                            .unwrap_or("Erro no Codex.")
                            .to_string()),
                        None => Ok(v["result"].clone()),
                    };
                }
                Ok(v) => other(self, v),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(self.exited()),
            }
        }
    }

    fn text_turn(
        &mut self,
        input: &TurnInput,
        sink: &mut dyn FnMut(Ev),
        cancel: &Cancel,
    ) -> TurnResult {
        let turn = std::cell::RefCell::new(Turn::default());
        let mut commentary = std::collections::HashSet::new();
        let mut final_text = None;
        let mut collect = |server: &mut Server, value: Value| {
            let method = value["method"].as_str().unwrap_or_default();
            let params = &value["params"];
            let item = &params["item"];
            if !method.is_empty() && !value["id"].is_null() {
                server.send(&json!({ "id": value["id"], "error": {
                    "code": -32601, "message": "Tools are unavailable during profile generation."
                } }));
                sink(Ev::Tool(
                    "Unsupported request during profile generation.".into(),
                ));
                return;
            }
            if matches!(method, "item/started" | "item/completed") && item["type"] == "agentMessage"
            {
                if item["phase"] == "commentary" {
                    commentary.insert(item["id"].as_str().unwrap_or_default().to_string());
                    return;
                }
                if method == "item/completed" {
                    final_text = item["text"].as_str().map(String::from);
                }
            }
            if method == "item/agentMessage/delta"
                && commentary.contains(params["itemId"].as_str().unwrap_or_default())
            {
                return;
            }
            if method == "item/started"
                && matches!(
                    item["type"].as_str(),
                    Some(
                        "dynamicToolCall" | "collabAgentToolCall" | "imageView" | "imageGeneration"
                    )
                )
            {
                sink(Ev::Tool(
                    "Unexpected tool during profile generation.".into(),
                ));
                return;
            }
            turn.borrow_mut().note(&value, sink);
        };
        self.request(
            "initialize",
            json!({
                "clientInfo": { "name": "openrust-profile", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "experimentalApi": true },
            }),
            cancel,
            &mut collect,
        )?;
        self.send(&json!({ "method": "initialized" }));
        let config = self.request(
            "config/read",
            json!({ "includeLayers": false }),
            cancel,
            &mut collect,
        )?;
        let model = input.agent.model.trim();
        let effort = crate::ob::meta(input.agent)["reasoningEffort"].clone();
        let mut params = json!({
            "cwd": input.agent.workspace, "model": model, "approvalPolicy": "never",
            "ephemeral": true, "persistExtendedHistory": false, "sandbox": "read-only",
            "baseInstructions": super::TEXT_ONLY_SYSTEM, "developerInstructions": super::TEXT_ONLY_SYSTEM,
            "dynamicTools": [], "environments": [], "config": text_only_config(&config),
        });
        if !effort.is_null() {
            params["config"]["model_reasoning_effort"] = effort.clone();
        }
        let thread = self.request("thread/start", params, cancel, &mut collect)?;
        let thread = thread["thread"]["id"]
            .as_str()
            .ok_or("The profile conversation did not start.")?;
        let mut params = json!({ "threadId": thread, "input": turn_input(input), "model": model });
        if !effort.is_null() {
            params["effort"] = effort;
        }
        self.request("turn/start", params, cancel, &mut collect)?;
        while turn.borrow().status.is_none() {
            if cancel.is_cancelled() {
                return Err("Cancelado.".into());
            }
            match self.lines.recv_timeout(Duration::from_millis(250)) {
                Ok(value) => collect(self, value),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(self.exited()),
            }
        }
        drop(collect);
        let turn = turn.into_inner();
        if turn.status.as_deref() == Some("completed") {
            Ok(final_text.unwrap_or(turn.text))
        } else {
            Err(turn
                .failure
                .unwrap_or_else(|| "Profile generation failed.".into()))
        }
    }

    fn turn(&mut self, input: &TurnInput, sink: &mut dyn FnMut(Ev), cancel: &Cancel) -> TurnResult {
        let agent = input.agent;
        let workspace_only = super::workspace_only(agent);
        let asks_first = crate::attention::asks_first(&agent.id);
        let gate = Gate {
            agent_id: agent.id.clone(),
            answers_itself: !workspace_only && !asks_first,
        };
        let policy = approval_policy(asks_first, workspace_only);
        let mut ignore = |s: &mut Server, v: Value| s.serve(&gate, v, cancel, &mut |_| {});

        self.request(
            "initialize",
            json!({ "clientInfo": { "name": "openrust", "version": env!("CARGO_PKG_VERSION") } }),
            cancel,
            &mut ignore,
        )?;
        self.send(&json!({ "method": "initialized" }));

        // The system text goes in as developer instructions; Codex reads the agent's AGENTS.md itself.
        let system = format!(
            "{}\n{}",
            super::system_preamble(agent),
            agent.instructions.trim()
        );
        let mut config = serde_json::Map::new();
        let servers = crate::mcp_servers::for_codex(input);
        if !servers.is_empty() {
            config.insert("mcp_servers".into(), Value::Object(servers));
        }
        let model = (!agent.model.trim().is_empty()).then(|| agent.model.trim().to_string());
        let thread_params = |thread: Option<&str>| {
            let mut p = json!({
                "cwd": agent.workspace,
                "approvalPolicy": policy,
                "approvalsReviewer": "user",
                "sandbox": if workspace_only { "workspace-write" } else { "danger-full-access" },
                "config": config,
                "developerInstructions": system.trim_end(),
            });
            if let Some(m) = &model {
                p["model"] = json!(m);
            }
            if let Some(t) = thread {
                p["threadId"] = json!(t);
            }
            p
        };
        let resumed = match agent.session_id.as_deref() {
            Some(sid) => match self.request(
                "thread/resume",
                thread_params(Some(sid)),
                cancel,
                &mut ignore,
            ) {
                Ok(v) => Some(v),
                Err(_) if cancel.is_cancelled() => return Err("Cancelado.".into()),
                Err(e) if input.compact => return Err(e),
                Err(_) => {
                    sink(Ev::Note(
                        "Sessão anterior não encontrada; iniciando uma nova.".into(),
                    ));
                    None
                }
            },
            None if input.compact => {
                return Err("This agent cannot compact its context now.".into());
            }
            None => None,
        };
        let thread = match resumed {
            Some(v) => v,
            None => self.request("thread/start", thread_params(None), cancel, &mut ignore)?,
        };
        let thread_id = thread["thread"]["id"]
            .as_str()
            .ok_or("O Codex não abriu a conversa.")?
            .to_string();
        if input.compact && agent.session_id.as_deref() != Some(thread_id.as_str()) {
            return Err("The Codex session changed before compaction.".into());
        }
        sink(Ev::Session(thread_id.clone()));

        let turn = std::cell::RefCell::new(Turn::default());
        let mut on_event = |ev: Ev| sink(ev);
        let mut collect = |s: &mut Server, v: Value| {
            s.serve(&gate, v, cancel, &mut |n| {
                turn.borrow_mut().note(n, &mut on_event)
            });
        };
        let mut compaction_deadline = None;
        if input.compact {
            // ContextCompaction.request: the compaction runs as a turn of the thread.
            self.request(
                "thread/compact/start",
                json!({ "threadId": thread_id }),
                cancel,
                &mut collect,
            )?;
            compaction_deadline = Some((Instant::now() + REQUEST_TIMEOUT, false));
        } else {
            let mut params = json!({
                    "threadId": thread_id,
                    "input": turn_input(input),
                "cwd": agent.workspace,
                "approvalPolicy": policy,
                "approvalsReviewer": "user",
                "sandboxPolicy": sandbox_policy(agent),
            });
            if let Some(m) = &model {
                params["model"] = json!(m);
            }
            self.request("turn/start", params, cancel, &mut collect)?;
        }
        while turn.borrow().status.is_none() {
            if cancel.is_cancelled() {
                return Err("Cancelado.".into());
            }
            let poll = Duration::from_millis(250);
            let wait = if let Some((deadline, started)) = compaction_deadline.as_mut() {
                if !*started && turn.borrow().compaction_started {
                    *deadline = Instant::now() + COMPACTION_RUN_TIMEOUT;
                    *started = true;
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err("Codex context compaction timed out.".into());
                }
                poll.min(left)
            } else {
                poll
            };
            match self.lines.recv_timeout(wait) {
                Ok(v) => collect(self, v),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    let text = std::mem::take(&mut turn.borrow_mut().text);
                    return if input.compact || text.is_empty() {
                        Err(self.exited())
                    } else {
                        Ok(text)
                    };
                }
            }
        }
        drop(collect);
        let turn = turn.into_inner();
        match turn.status.as_deref() {
            Some("completed") => Ok(turn.text),
            Some("interrupted") => Err("Cancelado.".into()),
            _ if !input.compact && !turn.text.is_empty() && turn.failure.is_none() => Ok(turn.text),
            _ => Err(turn.failure.unwrap_or_else(|| "Falha no turno.".into())),
        }
    }

    /// One line that is not the answer to a request of ours: a request of the app-server (answered
    /// here) or a notification (given to `note`).
    fn serve(&mut self, gate: &Gate, v: Value, cancel: &Cancel, note: &mut dyn FnMut(&Value)) {
        let Some(method) = v["method"].as_str().map(String::from) else {
            return;
        };
        let Some(id) = v.get("id").cloned() else {
            note(&v);
            return;
        };
        let params = &v["params"];
        let result = match method.as_str() {
            "item/commandExecution/requestApproval" | "execCommandApproval" => {
                let fields = json!({ "command": command_text(params), "cwd": params["cwd"], "reason": params["reason"] });
                approval_reply(&method, params, &gate.decide("command", fields, cancel))
            }
            "item/fileChange/requestApproval" | "applyPatchApproval" => {
                let fields =
                    json!({ "reason": params["reason"], "grantRoot": params["grantRoot"] });
                approval_reply(&method, params, &gate.decide("file-change", fields, cancel))
            }
            "item/permissions/requestApproval" => {
                let fields = json!({ "cwd": params["cwd"], "reason": params["reason"], "permissions": approval_permissions(params) });
                approval_reply(&method, params, &gate.decide("permissions", fields, cancel))
            }
            "item/tool/requestUserInput" => crate::attention::ask(&gate.agent_id, params, cancel),
            // MCP questions (elicitations) are not ported yet: they are declined as cancelled.
            "mcpServer/elicitation/request" => {
                json!({ "action": "cancel", "content": Value::Null, "_meta": Value::Null })
            }
            _ => {
                self.send(&json!({ "id": id, "error": { "code": -32601, "message": format!("OpenRust does not handle {method}.") } }));
                return;
            }
        };
        self.send(&json!({ "id": id, "result": result }));
    }
}

fn text_only_config(config: &Value) -> Value {
    let servers: serde_json::Map<String, Value> = config["config"]["mcp_servers"]
        .as_object()
        .into_iter()
        .flat_map(|servers| servers.keys())
        .map(|name| (name.clone(), json!({ "enabled": false })))
        .collect();
    let features: serde_json::Map<String, Value> = [
        "shell_tool",
        "unified_exec",
        "apply_patch_freeform",
        "apps",
        "plugins",
        "hooks",
        "codex_hooks",
        "multi_agent",
        "js_repl",
        "browser_use",
        "computer_use",
        "image_generation",
        "memories",
        "memory_tool",
        "view_image",
        "code_mode",
        "code_mode_host",
        "in_app_browser",
        "in_app_local_automation",
        "remote_plugin",
        "collab",
        "multi_agent_v2",
        "goals",
        "tool_search",
        "tool_suggest",
        "search_tool",
        "sleep_tool",
        "web_search",
        "standalone_web_search",
    ]
    .into_iter()
    .map(|feature| (feature.into(), Value::Bool(false)))
    .collect();
    json!({
        "web_search": "disabled", "mcp_servers": servers, "features": features,
        "agents": { "enabled": false }, "skills.include_instructions": false,
    })
}

/// Who answers the app-server's approvals: the agent itself (#answersForAgent: full access with
/// automatic approval) or the person.
struct Gate {
    agent_id: String,
    answers_itself: bool,
}

impl Gate {
    fn decide(&self, kind: &str, fields: Value, cancel: &Cancel) -> String {
        if self.answers_itself {
            return "accept".into();
        }
        crate::attention::approve(&self.agent_id, kind, fields, cancel).into()
    }
}

/// What the turn's notifications built so far.
#[derive(Default)]
struct Turn {
    compaction_started: bool,
    text: String,
    /// Agent message items whose text arrived as deltas.
    streamed: std::collections::HashSet<String>,
    status: Option<String>,
    failure: Option<String>,
}

impl Turn {
    fn push_text(&mut self, piece: &str, sink: &mut dyn FnMut(Ev)) {
        self.text.push_str(piece);
        sink(Ev::Text(piece.to_string()));
    }

    fn note(&mut self, v: &Value, sink: &mut dyn FnMut(Ev)) {
        let p = &v["params"];
        match v["method"].as_str().unwrap_or_default() {
            "item/agentMessage/delta" => {
                let item = p["itemId"].as_str().unwrap_or_default().to_string();
                if self.streamed.insert(item) && !self.text.is_empty() {
                    self.push_text("\n\n", sink);
                }
                self.push_text(p["delta"].as_str().unwrap_or_default(), sink);
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                sink(Ev::Thought(
                    p["delta"].as_str().unwrap_or_default().to_string(),
                ));
            }
            "item/started" if p["item"]["type"] == "contextCompaction" => {
                self.compaction_started = true;
                sink(Ev::Compaction {
                    status: "running",
                    compare: true,
                });
            }
            "item/completed" if p["item"]["type"] == "contextCompaction" => {
                self.compaction_started = true;
                sink(Ev::Compaction {
                    status: "completed",
                    compare: true,
                });
            }
            "item/started" => {
                if let Some(line) = tool_line(&p["item"]) {
                    sink(Ev::Tool(line));
                }
            }
            "item/completed" => {
                let item = &p["item"];
                if item["type"] == "agentMessage"
                    && !self
                        .streamed
                        .contains(item["id"].as_str().unwrap_or_default())
                {
                    let t = item["text"].as_str().unwrap_or_default();
                    if !t.is_empty() {
                        let piece = if self.text.is_empty() {
                            t.to_string()
                        } else {
                            format!("\n\n{t}")
                        };
                        self.push_text(&piece, sink);
                    }
                }
            }
            "thread/tokenUsage/updated" => {
                let usage = &p["tokenUsage"];
                if let (Some(used), Some(window)) = (
                    usage["last"]["totalTokens"].as_f64(),
                    usage["modelContextWindow"].as_f64(),
                ) {
                    sink(Ev::Context {
                        used,
                        window,
                        estimated: usage["estimated"] == true,
                    });
                }
            }
            "error" if p["willRetry"] != true => {
                let message = p["error"]["message"].as_str().unwrap_or_default();
                // A plan limit (usageLimitExceeded that is not a spent balance) holds the turn.
                if p["error"]["codexErrorInfo"] == "usageLimitExceeded"
                    && !crate::usage_limits::is_balance_diagnostic(message)
                {
                    sink(Ev::UsageLimit(None));
                }
                self.failure = p["error"]["message"].as_str().map(String::from);
            }
            "turn/completed" => {
                let turn = &p["turn"];
                if let Some(m) = turn["error"]["message"].as_str() {
                    self.failure = Some(m.to_string());
                }
                self.status = Some(turn["status"].as_str().unwrap_or("completed").to_string());
            }
            _ => {}
        }
    }
}

fn tool_line(item: &Value) -> Option<String> {
    match item["type"].as_str()? {
        "commandExecution" => Some(format!(
            "shell {}",
            short(item["command"].as_str().unwrap_or(""), 140)
        )),
        "fileChange" => {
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
        "mcpToolCall" => Some(format!(
            "{}.{}",
            item["server"].as_str().unwrap_or("mcp"),
            item["tool"].as_str().unwrap_or("tool")
        )),
        "webSearch" => Some(format!(
            "web_search {}",
            short(item["query"].as_str().unwrap_or(""), 120)
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_config_keeps_credential_out_of_arguments() {
        let mut command = std::process::Command::new("codex");
        let fixture = "local-test-input";
        key_config(&mut command, fixture, true);
        assert!(
            command
                .get_args()
                .all(|arg| !arg.to_string_lossy().contains(fixture))
        );
        assert!(command.get_args().any(|arg| {
            arg == r#"shell_environment_policy.filters.OPENRUST_CODEX_API_KEY="exclude""#
        }));
        assert!(command.get_envs().any(|(name, value)| {
            name == "OPENRUST_CODEX_API_KEY" && value.is_some_and(|value| value == fixture)
        }));
    }

    #[test]
    fn policies_match_openbot() {
        assert_eq!(approval_policy(true, false), "untrusted");
        assert_eq!(approval_policy(true, true), "on-request");
        assert_eq!(approval_policy(false, false), "on-request");
        let p = json!({"permissions": {"fileSystem": {"read": ["/a"], "write": ["/b", 3]}, "network": {"enabled": true}}});
        assert_eq!(
            approval_permissions(&p),
            json!({"fileSystem": {"read": ["/a"], "write": ["/b"]}, "network": true})
        );
        assert_eq!(
            approval_reply("item/commandExecution/requestApproval", &p, "decline"),
            json!({"decision": "decline"})
        );
        assert_eq!(
            approval_reply("item/permissions/requestApproval", &p, "decline"),
            json!({"permissions": {}, "scope": "turn"})
        );
        assert_eq!(
            approval_reply("execCommandApproval", &p, "accept"),
            json!({"decision": "approved"})
        );
        assert_eq!(
            command_text(&json!({"command": ["git", "status"]})),
            json!("git status")
        );
    }

    #[test]
    fn tool_lines() {
        assert_eq!(
            tool_line(&json!({"type":"commandExecution","command":"ls -la"})).unwrap(),
            "shell ls -la"
        );
        let v = json!({"type":"fileChange","changes":[{"path":"a.rs"},{"path":"b.rs"}]});
        assert_eq!(tool_line(&v).unwrap(), "edit a.rs, b.rs");
        assert!(tool_line(&json!({"type":"agentMessage"})).is_none());
    }

    #[test]
    fn turn_text_from_deltas_and_items() {
        let mut t = Turn::default();
        let mut out = Vec::new();
        let mut sink = |e: Ev| out.push(e);
        t.note(
            &json!({"method":"item/agentMessage/delta","params":{"itemId":"1","delta":"Oi"}}),
            &mut sink,
        );
        t.note(&json!({"method":"item/completed","params":{"item":{"type":"agentMessage","id":"1","text":"Oi"}}}), &mut sink);
        t.note(&json!({"method":"item/completed","params":{"item":{"type":"agentMessage","id":"2","text":"Tchau"}}}), &mut sink);
        t.note(&json!({"method":"turn/completed","params":{"turn":{"status":"completed","error":null}}}), &mut sink);
        assert_eq!(t.text, "Oi\n\nTchau");
        assert_eq!(t.status.as_deref(), Some("completed"));
    }
}

/// The turn's input items (deliveryPromptInput): the text, then each attached image as a
/// `localImage` and each other file as a `mention`.
fn turn_input(input: &TurnInput) -> Value {
    let mut items = vec![json!({ "type": "text", "text": input.prompt, "text_elements": [] })];
    for a in &input.attachments {
        let path = a.path.to_string_lossy();
        items.push(if a.is_image() {
            json!({ "type": "localImage", "path": path })
        } else {
            json!({ "type": "mention", "name": a.name, "path": path })
        });
    }
    Value::Array(items)
}
