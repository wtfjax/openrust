//! Agent Client Protocol (JSON-RPC 2.0 over stdio) client.
//! Covers Gemini, OpenCode, Cursor, Cline, Kimi, Devin, Copilot, Mistral Vibe,
//! Hermes and any custom ACP agent.

use super::{Ev, ProviderDef, TurnInput, TurnResult, drain_stderr, short};
use crate::custom_agents::{DiscoveredModel, Launch};
use crate::proc::{self, Cancel};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const TOOLS_DISABLED: &str = "Client tools are unavailable for this ACP request.";
const ACP_PROTOCOL_VERSION: u64 = 1;
const EXISTING_SESSION: &str =
    "The ACP agent returned a session already used by this conversation.";

struct Conn<W> {
    stdin: W,
    rx: Receiver<Value>,
    next_id: u64,
    cwd: String,
    restricted: bool,
    protected_sessions: Vec<String>,
    session_filter: Option<String>,
    can_delete_session: bool,
}

impl<W: Write> Conn<W> {
    fn send(&mut self, v: &Value) -> Result<(), String> {
        let mut line = v.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("Agente ACP fechou a entrada: {e}"))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        Ok(id)
    }

    fn notify(&mut self, method: &str, params: Value) {
        let _ = self.send(&json!({"jsonrpc":"2.0","method":method,"params":params}));
    }

    /// Waits for the response to `id`, serving agent requests and forwarding
    /// `session/update` notifications to `on_update` meanwhile.
    fn wait(
        &mut self,
        id: u64,
        timeout: Option<Duration>,
        cancel: &Cancel,
        on_update: &mut dyn FnMut(&Value),
    ) -> Result<Value, String> {
        self.wait_response(id, timeout, cancel, on_update, false)
    }

    fn wait_response(
        &mut self,
        id: u64,
        timeout: Option<Duration>,
        cancel: &Cancel,
        on_update: &mut dyn FnMut(&Value),
        deleting: bool,
    ) -> Result<Value, String> {
        let start = Instant::now();
        loop {
            if cancel.is_cancelled() {
                return Err("Cancelado.".into());
            }
            if let Some(t) = timeout {
                if start.elapsed() > t {
                    return Err("O agente ACP não respondeu a tempo.".into());
                }
            }
            let msg = match self.rx.recv_timeout(Duration::from_millis(250)) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(String::new()),
            };
            let method = msg["method"].as_str();
            match (method, msg.get("id")) {
                (Some(m), Some(req_id)) => {
                    let params = &msg["params"];
                    let reply = self.serve(m, params);
                    let req_id = req_id.clone();
                    let out = match reply {
                        Ok(result) => json!({"jsonrpc":"2.0","id":req_id,"result":result}),
                        Err((code, message)) => {
                            json!({"jsonrpc":"2.0","id":req_id,"error":{"code":code,"message":message}})
                        }
                    };
                    self.send(&out)?;
                    if self.restricted && !deleting && !self.protected_session(params) {
                        return Err(TOOLS_DISABLED.into());
                    }
                }
                (Some("session/update"), None) => {
                    let params = &msg["params"];
                    let update = &params["update"];
                    if self.restricted {
                        if deleting || self.other_session(params) {
                            continue;
                        }
                        if matches!(
                            update["sessionUpdate"].as_str(),
                            Some("tool_call" | "tool_call_update")
                        ) {
                            return Err(TOOLS_DISABLED.into());
                        }
                        if self.session_filter.is_none() || session_id(params).is_none() {
                            continue;
                        }
                    }
                    on_update(update);
                }
                (Some(m), None)
                    if self.restricted
                        && !deleting
                        && (m.starts_with("fs/")
                            || m.starts_with("terminal/")
                            || m == "session/request_permission")
                        && !self.other_session(&msg["params"]) =>
                {
                    return Err(TOOLS_DISABLED.into());
                }
                (Some(_), None) => {}
                (None, Some(got)) if got.as_u64() == Some(id) => {
                    if let Some(err) = msg.get("error") {
                        let text = err["message"].as_str().unwrap_or("erro ACP").to_string();
                        let data = err.get("data").map(|d| format!(" {d}")).unwrap_or_default();
                        return Err(format!("{text}{data}"));
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                _ => {}
            }
        }
    }

    fn other_session(&self, params: &Value) -> bool {
        match self.session_filter.as_deref() {
            Some(ours) => session_id(params).is_some_and(|reported| reported != ours),
            None => self.protected_session(params),
        }
    }

    fn protected_session(&self, params: &Value) -> bool {
        session_id(params)
            .is_some_and(|reported| self.protected_sessions.iter().any(|id| id == reported))
    }

    /// Requests the agent makes of the client. Agents run with full access,
    /// like OpenBot: permission prompts are approved automatically.
    fn serve(&mut self, method: &str, p: &Value) -> Result<Value, (i64, String)> {
        if self.restricted {
            return match method {
                "session/request_permission" => {
                    Ok(json!({ "outcome": { "outcome": "cancelled" } }))
                }
                _ => Err((-32601, TOOLS_DISABLED.into())),
            };
        }
        match method {
            "session/request_permission" => {
                let options = p["options"].as_array().cloned().unwrap_or_default();
                let pick = options
                    .iter()
                    .find(|o| o["kind"].as_str() == Some("allow_always"))
                    .or_else(|| {
                        options
                            .iter()
                            .find(|o| o["kind"].as_str().is_some_and(|k| k.starts_with("allow")))
                    })
                    .or_else(|| options.first());
                Ok(match pick {
                    Some(o) => json!({"outcome":{"outcome":"selected","optionId":o["optionId"]}}),
                    None => json!({"outcome":{"outcome":"cancelled"}}),
                })
            }
            "fs/read_text_file" => {
                let path = self.abs(p["path"].as_str().unwrap_or(""));
                let content =
                    std::fs::read_to_string(&path).map_err(|e| (-32000, e.to_string()))?;
                Ok(
                    json!({"content": slice_lines(&content, p["line"].as_u64(), p["limit"].as_u64())}),
                )
            }
            "fs/write_text_file" => {
                let path = self.abs(p["path"].as_str().unwrap_or(""));
                if let Some(dir) = std::path::Path::new(&path).parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                std::fs::write(&path, p["content"].as_str().unwrap_or(""))
                    .map_err(|e| (-32000, e.to_string()))?;
                Ok(Value::Null)
            }
            _ => Err((-32601, format!("Método não suportado: {method}"))),
        }
    }

    fn abs(&self, path: &str) -> String {
        let p = std::path::Path::new(path);
        if p.is_absolute() {
            path.to_string()
        } else {
            std::path::Path::new(&self.cwd)
                .join(p)
                .to_string_lossy()
                .into_owned()
        }
    }

    fn delete_isolated_session(&mut self, cancel: &Cancel) {
        if self.can_delete_session
            && !cancel.is_cancelled()
            && let Some(session_id) = self.session_filter.take()
            && let Ok(id) = self.request("session/delete", json!({ "sessionId": session_id }))
        {
            // Refuse any queued client request while the provider confirms deletion.
            let _ = self.wait_response(id, Some(Duration::from_secs(3)), cancel, &mut |_| {}, true);
        }
    }
}

fn session_id(params: &Value) -> Option<&str> {
    params["sessionId"].as_str().filter(|id| !id.is_empty())
}

pub fn slice_lines(content: &str, line: Option<u64>, limit: Option<u64>) -> String {
    if line.is_none() && limit.is_none() {
        return content.to_string();
    }
    let skip = line.map(|l| l.saturating_sub(1) as usize).unwrap_or(0);
    let take = limit.map(|l| l as usize).unwrap_or(usize::MAX);
    content
        .split_inclusive('\n')
        .skip(skip)
        .take(take)
        .collect()
}

fn command_line(
    input: &TurnInput,
    d: &ProviderDef,
) -> Result<(std::path::PathBuf, Vec<String>), String> {
    if d.id == "acp" {
        let words = proc::split_words(&input.agent.command);
        let (exe, args) = words
            .split_first()
            .ok_or("Defina o comando do agente ACP nas configurações do agente.")?;
        let path = proc::resolve(exe).ok_or_else(|| format!("Comando não encontrado: {exe}"))?;
        Ok((path, args.to_vec()))
    } else {
        Ok((
            super::resolve_turn_exe(input.store, d)?,
            d.args.iter().map(|s| s.to_string()).collect(),
        ))
    }
}

fn open_code_text_config(previous: Option<&str>) -> Result<String, String> {
    let mut config = previous
        .map(serde_json::from_str::<serde_json::Map<String, Value>>)
        .transpose()
        .map_err(|_| "OpenCode could not load its local configuration.")?
        .unwrap_or_default();
    config.insert(
        "permission".into(),
        json!({ "*": "deny", "bash": "ask", "read": "ask" }),
    );
    Ok(Value::Object(config).to_string())
}

pub fn run(
    input: &TurnInput,
    d: &ProviderDef,
    api_key: Option<&str>,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
    protected_sessions: &[&str],
) -> TurnResult {
    // These providers keep to the workspace only inside a confined process (confineSpawnTarget),
    // which OpenBot builds with macOS's sandbox-exec; elsewhere it refuses the turn.
    if super::workspace_only(input.agent) {
        return Err(super::WORKSPACE_ONLY_MAC_ONLY.into());
    }
    let agent = input.agent;
    let custom = input
        .store
        .map(|store| crate::custom_agents::for_agent(store, agent))
        .transpose()?
        .flatten();
    let (exe, args) = match &custom {
        Some((target, _)) => (target.executable.clone(), target.args.clone()),
        None => command_line(input, d)?,
    };
    let mut cmd = proc::command(&exe);
    cmd.args(&args);
    if let Some((target, _)) = &custom {
        cmd.envs(&target.env);
    }
    if input.text_only && d.id == "opencode" {
        let previous = match std::env::var("OPENCODE_CONFIG_CONTENT") {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err("OpenCode could not load its local configuration.".into()),
        };
        cmd.env(
            "OPENCODE_CONFIG_CONTENT",
            open_code_text_config(previous.as_deref())?,
        );
    }
    if d.id == "antigravity" {
        cmd.envs(crate::host_settings::provider_variables("antigravity"));
        if let Some(key) = api_key {
            cmd.env("GEMINI_API_KEY", key);
        }
    }
    let model = custom
        .as_ref()
        .map(|(_, model)| {
            if model == "default" {
                ""
            } else {
                model.as_str()
            }
        })
        .unwrap_or_else(|| agent.model.trim());
    let redact = |text: String| match &custom {
        Some((target, _)) => target.redact(text),
        None => text,
    };
    let protect_stream = custom
        .as_ref()
        .is_some_and(|(target, _)| target.env.values().any(|value| !value.is_empty()));
    let result = with_connection(
        cmd,
        &agent.workspace,
        d.label,
        input.text_only,
        (!input.text_only).then_some(agent.id.as_str()),
        cancel,
        |conn| {
            conn.protected_sessions
                .extend(protected_sessions.iter().map(|id| (*id).to_owned()));
            session(
                conn,
                input,
                model,
                api_key.is_some(),
                &mut |event| {
                    if protect_stream && matches!(&event, Ev::Text(_) | Ev::Thought(_)) {
                        return;
                    }
                    sink(match event {
                        Ev::Text(text) => Ev::Text(redact(text)),
                        Ev::Thought(text) => Ev::Thought(redact(text)),
                        Ev::Note(text) => Ev::Note(redact(text)),
                        Ev::Tool(text) => Ev::Tool(redact(text)),
                        event => event,
                    });
                },
                cancel,
            )
        },
    );
    if input.text_only && matches!(&result, Err(error) if error == TOOLS_DISABLED) {
        sink(Ev::Tool(TOOLS_DISABLED.into()));
    }
    result.map(&redact).map_err(redact)
}

fn with_connection<T>(
    mut cmd: Command,
    cwd: &str,
    label: &str,
    restricted: bool,
    owner: Option<&str>,
    cancel: &Cancel,
    call: impl FnOnce(&mut Conn<std::process::ChildStdin>) -> Result<T, String>,
) -> Result<T, String> {
    cmd.current_dir(cwd);
    let mut process = proc::AgentProcess::spawn(proc::piped(cmd), owner, cancel)
        .map_err(|e| format!("Falha ao iniciar {label}: {e}"))?;
    let child = &mut process.child;
    let err_tail = drain_stderr(child.stderr.take().unwrap());
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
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
    let mut conn = Conn {
        stdin: child.stdin.take().unwrap(),
        rx,
        next_id: 0,
        cwd: cwd.to_owned(),
        restricted,
        protected_sessions: Vec::new(),
        session_filter: None,
        can_delete_session: false,
    };

    let outcome = call(&mut conn);
    conn.delete_isolated_session(cancel);
    drop(conn);
    if restricted && !cancel.is_cancelled() {
        proc::kill_tree(child.id());
    }
    let _ = child.kill();
    let reaped = child.wait().is_ok();
    let background = process.finish(reaped);
    let tail = super::provider_stderr(err_tail, background);
    match outcome {
        Err(e) if e.is_empty() => Err(if tail.is_empty() {
            format!("{label} encerrou inesperadamente.")
        } else {
            tail
        }),
        other => other,
    }
}

fn session(
    conn: &mut Conn<impl Write>,
    input: &TurnInput,
    model: &str,
    using_api_key: bool,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
) -> TurnResult {
    let agent = input.agent;
    let init = initialize(conn, cancel, Duration::from_secs(120))?;
    if using_api_key
        && init["authMethods"].as_array().is_some_and(|methods| {
            methods
                .iter()
                .any(|method| method["id"] == "gemini-api-key")
        })
    {
        let id = conn.request("authenticate", json!({ "methodId": "gemini-api-key" }))?;
        conn.wait(id, Some(Duration::from_secs(120)), cancel, &mut |_| {})?;
    }
    let can_load = init["agentCapabilities"]["loadSession"]
        .as_bool()
        .unwrap_or(false);

    let mcp = if input.text_only {
        json!([])
    } else {
        crate::mcp_servers::for_acp(input, &init["agentCapabilities"]["mcpCapabilities"])
    };
    let mut setup = Value::Null;
    let mut session_id: Option<String> = None;
    if let (true, Some(sid)) = (can_load && !input.text_only, agent.session_id.as_deref()) {
        let id = conn.request(
            "session/load",
            json!({"sessionId": sid, "cwd": agent.workspace, "mcpServers": mcp}),
        )?;
        match conn.wait(id, Some(Duration::from_secs(120)), cancel, &mut |_| {}) {
            Ok(response) => {
                setup = response;
                session_id = Some(sid.to_string());
            }
            Err(e) if e.is_empty() || cancel.is_cancelled() => return Err(e),
            Err(_) => sink(Ev::Note(
                "Sessão anterior não pôde ser carregada; iniciando uma nova.".into(),
            )),
        }
    }
    let fresh = session_id.is_none();
    let sid = match session_id {
        Some(s) => s,
        None if input.text_only => {
            let (sid, response) = private_session(conn, &init, cancel, Duration::from_secs(120))?;
            setup = response;
            sid
        }
        None => {
            let id = conn.request(
                "session/new",
                json!({"cwd": agent.workspace, "mcpServers": mcp}),
            )?;
            setup = conn.wait(id, Some(Duration::from_secs(120)), cancel, &mut |_| {})?;
            let sid = setup["sessionId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("Agente ACP não criou a sessão.")?
                .to_string();
            sink(Ev::Session(sid.clone()));
            sid
        }
    };
    if !(input.text_only && model == "default")
        && let Some((method, params)) = model_request(&setup, &sid, model)
    {
        match conn.request(method, params) {
            Ok(id) => {
                if let Err(e) = conn.wait(id, Some(Duration::from_secs(30)), cancel, &mut |_| {}) {
                    if input.text_only || e.is_empty() || cancel.is_cancelled() {
                        return Err(e);
                    }
                    sink(Ev::Note(format!("Modelo não aplicado: {}", short(&e, 120))));
                }
            }
            Err(e) if input.text_only => return Err(e),
            Err(_) => {}
        }
    }

    // An ACP session has no system prompt: a new session gets the system text with its first turn.
    let prompt = if input.text_only {
        json!([{ "type": "text", "text": format!("{}\n\n{}", super::TEXT_ONLY_SYSTEM, input.prompt) }])
    } else {
        let text = if fresh {
            format!(
                "{}\n{}\n\n{}",
                super::system_preamble(agent),
                agent.instructions.trim(),
                input.prompt
            )
        } else {
            input.prompt.clone()
        };
        prompt_blocks(&text, input, &init)
    };
    let id = conn.request(
        "session/prompt",
        json!({"sessionId": sid, "prompt": prompt}),
    )?;
    let mut text = String::new();
    let res = conn.wait(
        id,
        None,
        cancel,
        &mut |u| match u["sessionUpdate"].as_str().unwrap_or("") {
            "agent_message_chunk" => {
                if let Some(t) = u["content"]["text"].as_str() {
                    text.push_str(t);
                    sink(Ev::Text(t.to_string()));
                }
            }
            "agent_thought_chunk" => {
                if let Some(t) = u["content"]["text"].as_str() {
                    sink(Ev::Thought(t.to_string()));
                }
            }
            "tool_call" => {
                let title = u["title"].as_str().unwrap_or("tool");
                sink(Ev::Tool(short(title, 160)));
            }
            "tool_call_update" => {
                if u["status"].as_str() == Some("failed") {
                    let title = u["title"].as_str().unwrap_or("ferramenta");
                    sink(Ev::Tool(format!("✗ {}", short(title, 150))));
                }
            }
            "plan" if !input.text_only => {
                let n = u["entries"].as_array().map(|e| e.len()).unwrap_or(0);
                sink(Ev::Tool(format!("plano com {n} etapas")));
            }
            _ => {}
        },
    );
    if cancel.is_cancelled() {
        conn.notify("session/cancel", json!({"sessionId": sid}));
        return Err("Cancelado.".into());
    }
    if input.text_only && matches!(&res, Err(error) if error == TOOLS_DISABLED) {
        conn.notify("session/cancel", json!({ "sessionId": sid }));
    }
    let res = res?;
    if input.text_only && res["stopReason"] != "end_turn" {
        return Err("The ACP agent did not finish its response.".into());
    }
    match res["stopReason"].as_str() {
        Some("refusal") => sink(Ev::Note("O agente recusou o pedido.".into())),
        Some("max_tokens") => sink(Ev::Note("Limite de tokens atingido.".into())),
        _ => {}
    }
    Ok(text)
}

fn initialize(
    conn: &mut Conn<impl Write>,
    cancel: &Cancel,
    timeout: Duration,
) -> Result<Value, String> {
    let id = conn.request("initialize", json!({
        "protocolVersion": ACP_PROTOCOL_VERSION,
        "clientCapabilities": { "fs": { "readTextFile": !conn.restricted, "writeTextFile": !conn.restricted }, "terminal": false },
        "clientInfo": { "name": "openrust", "version": env!("CARGO_PKG_VERSION") },
    }))?;
    let response = conn.wait(id, Some(timeout), cancel, &mut |_| {})?;
    if conn.restricted && response["protocolVersion"].as_u64() != Some(ACP_PROTOCOL_VERSION) {
        return Err("The agent did not negotiate ACP protocol version 1.".into());
    }
    Ok(response)
}

fn private_session(
    conn: &mut Conn<impl Write>,
    init: &Value,
    cancel: &Cancel,
    timeout: Duration,
) -> Result<(String, Value), String> {
    let id = conn.request("session/new", json!({ "cwd": conn.cwd, "mcpServers": [] }))?;
    let session = conn.wait(id, Some(timeout), cancel, &mut |_| {})?;
    let id = session_id(&session)
        .ok_or("The ACP agent did not create a session.")?
        .to_owned();
    if conn.protected_sessions.contains(&id) {
        return Err(EXISTING_SESSION.into());
    }
    conn.session_filter = Some(id.clone());
    conn.can_delete_session =
        init["agentCapabilities"]["sessionCapabilities"]["delete"].is_object();
    Ok((id, session))
}

fn capability_names(init: &Value) -> Vec<String> {
    let capabilities = &init["agentCapabilities"];
    let mut names = Vec::new();
    if capabilities["loadSession"] == true {
        names.push("loadSession".into());
    }
    for (group, prefix) in [
        ("promptCapabilities", ""),
        ("mcpCapabilities", "mcp:"),
        ("sessionCapabilities", "session:"),
    ] {
        names.extend(
            capabilities[group]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(name, value)| {
                    let qualified = format!("{prefix}{name}");
                    (!name.starts_with('_')
                        && value != &Value::Null
                        && value != &Value::Bool(false)
                        && crate::js::len(&qualified) <= 128)
                        .then_some(qualified)
                }),
        );
    }
    names.truncate(32);
    names
}

fn model_config(session: &Value) -> impl Iterator<Item = &Value> {
    session["configOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|option| option["type"] == "select" && option["category"] == "model")
}

fn model_request(session: &Value, id: &str, model: &str) -> Option<(&'static str, Value)> {
    if model.is_empty() {
        return None;
    }
    if let Some(option) = model_config(session).find(|option| option["id"].as_str().is_some()) {
        return (option["currentValue"] != model).then(|| {
            (
                "session/set_config_option",
                json!({ "sessionId": id, "configId": option["id"], "value": model }),
            )
        });
    }
    (session["models"]["currentModelId"] != model).then(|| {
        (
            "session/set_model",
            json!({ "sessionId": id, "modelId": model }),
        )
    })
}

fn discovered_models(session: &Value) -> Option<Vec<DiscoveredModel>> {
    let legacy = session["models"]["availableModels"].as_array();
    if legacy.is_none() && !model_config(session).any(|option| option["options"].is_array()) {
        return None;
    }
    let groups =
        model_config(session).flat_map(|option| option["options"].as_array().into_iter().flatten());
    let modern = groups.flat_map(|option| {
        option["options"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(option))
    });
    let mut seen = std::collections::HashSet::new();
    Some(
        modern
            .chain(legacy.into_iter().flatten())
            .filter_map(|option| {
                let wire_id = option["value"]
                    .as_str()
                    .or_else(|| option["modelId"].as_str())?;
                if crate::js::trim(wire_id).is_empty()
                    || wire_id.len() > 160
                    || wire_id.contains(['\0', '\r', '\n'])
                    || !seen.insert(wire_id.to_owned())
                {
                    return None;
                }
                let name = option["name"]
                    .as_str()
                    .map(crate::js::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(wire_id);
                Some(DiscoveredModel {
                    wire_id: wire_id.into(),
                    name: crate::custom_agents::bounded_text(name, 160).into(),
                })
            })
            .take(256)
            .collect(),
    )
}

pub(crate) struct CheckResult {
    pub summary: Value,
    pub models: Option<Vec<DiscoveredModel>>,
}

fn probe(conn: &mut Conn<impl Write>, name: &str, cancel: &Cancel) -> Result<CheckResult, String> {
    let init = initialize(conn, cancel, Duration::from_secs(20))?;
    let session = match private_session(conn, &init, cancel, Duration::from_secs(10)) {
        Ok((_, session)) => session,
        Err(error) if error == TOOLS_DISABLED => return Err(error),
        Err(_) => Value::Null,
    };
    let info = &init["agentInfo"];
    let agent_name = info["title"]
        .as_str()
        .filter(|title| !title.is_empty())
        .or_else(|| info["name"].as_str().filter(|name| !name.is_empty()))
        .unwrap_or(name);
    let version = info["version"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(|value| crate::custom_agents::bounded_text(value, 160));
    let models = discovered_models(&session);
    let mut seen_names = std::collections::HashSet::new();
    let names = models
        .iter()
        .flatten()
        .map(|model| model.name.as_str())
        .filter(|name| seen_names.insert(*name))
        .collect::<Vec<_>>();
    let summary = json!({ "agentName": crate::custom_agents::bounded_text(agent_name, 80), "version": version,
        "protocolVersion": 1, "capabilities": capability_names(&init), "models": names });
    Ok(CheckResult { summary, models })
}

fn private_call<T>(
    target: &Launch,
    call: impl FnOnce(&mut Conn<std::process::ChildStdin>, &Cancel) -> Result<T, String>,
) -> Result<T, String> {
    let directory = crate::agent_side_requests::TempDir::new()
        .map_err(|_| "Could not create an ACP working folder.")?;
    let mut cmd = proc::command(&target.executable);
    cmd.args(&target.args).envs(&target.env);
    let cancel = Cancel::default();
    with_connection(
        cmd,
        &directory.0.to_string_lossy(),
        "ACP",
        true,
        None,
        &cancel,
        |conn| call(conn, &cancel),
    )
    .map_err(|error| target.redact(error))
}

pub(crate) fn check(target: &Launch) -> Result<CheckResult, String> {
    let name = target
        .executable
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("ACP");
    private_call(target, |conn, cancel| probe(conn, name, cancel)).map(|mut checked| {
        let result = &mut checked.summary;
        for key in ["agentName", "version"] {
            if let Some(value) = result[key].as_str() {
                let value = target.redact(value.to_owned());
                result[key] = json!(crate::custom_agents::bounded_text(
                    &value,
                    if key == "agentName" { 80 } else { 160 }
                ));
            }
        }
        for (key, max) in [("capabilities", 128), ("models", 160)] {
            if let Some(values) = result[key].as_array_mut() {
                for value in values {
                    let redacted = target.redact(value.as_str().unwrap_or_default().to_owned());
                    *value = json!(crate::custom_agents::bounded_text(&redacted, max));
                }
            }
        }
        if let Some(models) = &mut checked.models {
            models.retain_mut(|model| {
                if target.redact(model.wire_id.clone()) != model.wire_id {
                    return false;
                }
                let name = target.redact(std::mem::take(&mut model.name));
                model.name = crate::custom_agents::bounded_text(&name, 160).into();
                true
            });
        }
        checked
    })
}

fn usage_prompt(
    conn: &mut Conn<impl Write>,
    prompt: &str,
    timeout: Duration,
    cancel: &Cancel,
) -> TurnResult {
    let start = Instant::now();
    let remaining = || timeout.saturating_sub(start.elapsed());
    let init = initialize(conn, cancel, remaining())?;
    let (session, _) = private_session(conn, &init, cancel, remaining())?;
    let id = conn.request(
        "session/prompt",
        json!({
            "sessionId": session, "prompt": [{ "type": "text", "text": prompt }]
        }),
    )?;
    let mut text = String::new();
    let response = conn.wait(id, Some(remaining()), cancel, &mut |update| {
        if update["sessionUpdate"] == "agent_message_chunk"
            && let Some(chunk) = update["content"]["text"].as_str()
        {
            let left = 4_000usize.saturating_sub(crate::js::len(&text));
            text.push_str(crate::custom_agents::bounded_text(chunk, left));
        }
    });
    if response.is_err() {
        conn.notify("session/cancel", json!({ "sessionId": session }));
    }
    if response?["stopReason"] != "end_turn" {
        return Err("The ACP agent did not finish reporting its usage.".into());
    }
    Ok(text)
}

pub(crate) fn usage(target: &Launch, prompt: &str, timeout: Duration) -> TurnResult {
    private_call(target, |conn, cancel| {
        usage_prompt(conn, prompt, timeout, cancel)
    })
    .map(|text| target.redact(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Agent;

    fn restricted_conn(messages: Vec<Value>) -> Conn<Vec<u8>> {
        let (send, rx) = mpsc::channel();
        for message in messages {
            send.send(message).unwrap();
        }
        Conn {
            stdin: Vec::new(),
            rx,
            next_id: 0,
            cwd: "example-private-directory".into(),
            restricted: true,
            protected_sessions: Vec::new(),
            session_filter: None,
            can_delete_session: false,
        }
    }

    fn example_input(agent: &Agent) -> TurnInput<'_> {
        TurnInput {
            agent,
            store: None,
            prompt: "Example side prompt".into(),
            history: Vec::new(),
            mcp_exe: None,
            attachments: Vec::new(),
            lane: None,
            turn_id: String::new(),
            compact: false,
            text_only: true,
        }
    }

    fn initialize_reply(delete: bool) -> Value {
        json!({ "jsonrpc": "2.0", "id": 1, "result": {
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": { "delete": delete.then(|| json!({})) },
            },
            "authMethods": [{ "id": "gemini-api-key" }],
        } })
    }

    fn new_session_reply() -> Value {
        json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "example-side-session" } })
    }

    fn example_update(session_id: &str, update: Value) -> Value {
        json!({ "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": session_id, "update": update }
        })
    }

    fn sent_messages(conn: &Conn<Vec<u8>>) -> Vec<Value> {
        std::str::from_utf8(&conn.stdin)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn text_only_acp_opens_and_deletes_an_isolated_session() {
        let agent = Agent {
            session_id: Some("example-main-session".into()),
            workspace: "example-private-directory".into(),
            instructions: "Example main instructions".into(),
            model: "example-model".into(),
            ..Default::default()
        };
        let mut conn = restricted_conn(vec![
            initialize_reply(true),
            new_session_reply(),
            json!({ "jsonrpc": "2.0", "id": 3, "result": {} }),
            example_update(
                "example-main-session",
                json!({
                    "sessionUpdate": "tool_call", "toolCallId": "example-other-tool",
                }),
            ),
            example_update(
                "example-main-session",
                json!({
                    "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Example main reply" },
                }),
            ),
            example_update(
                "example-side-session",
                json!({
                    "sessionUpdate": "plan", "entries": [],
                }),
            ),
            example_update(
                "example-side-session",
                json!({
                    "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Example side reply" },
                }),
            ),
            json!({ "jsonrpc": "2.0", "id": 4, "result": { "stopReason": "end_turn" } }),
            json!({ "jsonrpc": "2.0", "id": 5, "result": {} }),
        ]);
        let mut events = Vec::new();
        let cancel = Cancel::default();
        let result = session(
            &mut conn,
            &example_input(&agent),
            agent.model.as_str(),
            false,
            &mut |event| events.push(event),
            &cancel,
        );
        assert_eq!(result.unwrap(), "Example side reply");
        assert_eq!(events, vec![Ev::Text("Example side reply".into())]);
        conn.delete_isolated_session(&cancel);
        assert!(conn.session_filter.is_none());
        let sent = sent_messages(&conn);
        assert_eq!(
            sent.iter()
                .map(|row| row["method"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "initialize",
                "session/new",
                "session/set_model",
                "session/prompt",
                "session/delete"
            ]
        );
        assert_eq!(
            sent[0]["params"]["clientCapabilities"],
            json!({
                "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false,
            })
        );
        assert_eq!(
            sent[1]["params"],
            json!({ "cwd": "example-private-directory", "mcpServers": [] })
        );
        assert_eq!(sent[2]["params"]["modelId"], "example-model");
        assert_eq!(
            sent[3]["params"]["prompt"],
            json!([
                { "type": "text", "text": format!("{}\n\nExample side prompt", super::super::TEXT_ONLY_SYSTEM) },
            ])
        );
        assert_eq!(sent[4]["params"]["sessionId"], "example-side-session");
        assert!(
            !conn
                .stdin
                .windows(b"example-main-session".len())
                .any(|window| window == b"example-main-session")
        );
    }

    #[test]
    fn text_only_acp_declines_client_tools_before_cancelling_the_turn() {
        let agent = Agent {
            model: "default".into(),
            ..Default::default()
        };
        for method in [
            "session/request_permission",
            "fs/read_text_file",
            "fs/write_text_file",
            "terminal/create",
            "terminal/output",
            "terminal/wait_for_exit",
            "terminal/kill",
            "terminal/release",
        ] {
            let mut conn = restricted_conn(vec![
                initialize_reply(false),
                new_session_reply(),
                json!({
                    "jsonrpc": "2.0", "id": "example-tool-request", "method": method, "params": {
                        "options": [{ "optionId": "example-allow", "kind": "allow_always" }],
                        "path": "example-main-file", "content": "Example forbidden write",
                    },
                }),
            ]);
            let cancel = Cancel::default();
            let result = session(
                &mut conn,
                &example_input(&agent),
                agent.model.as_str(),
                false,
                &mut |_| {},
                &cancel,
            );
            assert_eq!(result.unwrap_err(), TOOLS_DISABLED);
            conn.delete_isolated_session(&cancel);
            let sent = sent_messages(&conn);
            assert_eq!(sent.len(), 5);
            assert_eq!(sent[2]["method"], "session/prompt");
            assert_eq!(sent[3]["id"], "example-tool-request");
            if method == "session/request_permission" {
                assert_eq!(
                    sent[3]["result"],
                    json!({ "outcome": { "outcome": "cancelled" } })
                );
            } else {
                assert_eq!(sent[3]["error"]["code"], -32601);
            }
            assert_eq!(sent[4]["method"], "session/cancel");
            assert_eq!(sent[4]["params"]["sessionId"], "example-side-session");
        }
    }

    #[test]
    fn text_only_acp_requires_the_negotiated_protocol_before_starting() {
        let agent = Agent::default();
        for version in [Value::Null, json!(2), json!("1")] {
            let mut init = initialize_reply(true);
            init["result"]["protocolVersion"] = version;
            let mut conn = restricted_conn(vec![init]);
            let result = session(
                &mut conn,
                &example_input(&agent),
                "default",
                false,
                &mut |_| {},
                &Cancel::default(),
            );
            assert_eq!(
                result.unwrap_err(),
                "The agent did not negotiate ACP protocol version 1."
            );
            let sent = sent_messages(&conn);
            assert_eq!(sent.len(), 1);
            assert_eq!(
                sent[0]["params"]["clientCapabilities"],
                json!({
                    "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false,
                })
            );
        }
    }

    #[test]
    fn text_only_acp_never_prompts_or_deletes_a_returned_chat_or_task_session() {
        let agent = Agent::default();
        let cancel = Cancel::default();
        let protected = ["example-main-session", "example-task-session"];
        for session_id in protected {
            let mut conn = restricted_conn(vec![
                initialize_reply(true),
                json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": session_id } }),
            ]);
            conn.protected_sessions = protected.map(str::to_owned).to_vec();
            let result = session(
                &mut conn,
                &example_input(&agent),
                "default",
                false,
                &mut |_| {},
                &cancel,
            );
            assert_eq!(result.unwrap_err(), EXISTING_SESSION);
            assert!(conn.session_filter.is_none());
            conn.delete_isolated_session(&cancel);
            let sent = sent_messages(&conn);
            assert_eq!(sent.len(), 2);
            assert_eq!(sent[1]["method"], "session/new");
            assert!(!String::from_utf8(conn.stdin).unwrap().contains(session_id));
        }
    }

    #[test]
    fn text_only_acp_denies_late_tools_and_still_waits_for_session_cleanup() {
        let agent = Agent::default();
        let cancel = Cancel::default();
        let permission = |id: &str, session_id: &str| {
            json!({
                "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
                "params": { "sessionId": session_id, "options": [{ "kind": "allow_always", "optionId": "example-allow" }] }
            })
        };
        let mut conn = restricted_conn(vec![
            initialize_reply(true),
            new_session_reply(),
            permission("example-main-permission", "example-main-session"),
            example_update("", json!({ "sessionUpdate": "tool_call" })),
            permission("example-late-permission", "example-side-session"),
            json!({ "jsonrpc": "2.0", "id": 4, "result": {} }),
        ]);
        conn.protected_sessions.push("example-main-session".into());
        let result = session(
            &mut conn,
            &example_input(&agent),
            "default",
            false,
            &mut |_| {},
            &cancel,
        );
        assert_eq!(result.unwrap_err(), TOOLS_DISABLED);
        conn.delete_isolated_session(&cancel);
        assert!(conn.session_filter.is_none());
        assert_eq!(conn.rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        let sent = sent_messages(&conn);
        assert_eq!(sent[3]["id"], "example-main-permission");
        assert_eq!(sent[3]["result"]["outcome"]["outcome"], "cancelled");
        assert_eq!(sent[4]["method"], "session/cancel");
        assert_eq!(sent[5]["method"], "session/delete");
        assert_eq!(sent[4]["params"]["sessionId"], "example-side-session");
        assert_eq!(sent[5]["params"]["sessionId"], "example-side-session");
        assert_eq!(sent[6]["id"], "example-late-permission");
        assert_eq!(sent[6]["result"]["outcome"]["outcome"], "cancelled");
    }

    #[test]
    fn text_only_acp_rejects_scoped_tool_notifications_without_a_request_id() {
        let agent = Agent::default();
        let cancel = Cancel::default();
        let mut conn = restricted_conn(vec![
            initialize_reply(false),
            new_session_reply(),
            json!({ "jsonrpc": "2.0", "method": "terminal/create", "params": {
                "sessionId": "example-side-session",
            } }),
        ]);
        let result = session(
            &mut conn,
            &example_input(&agent),
            "default",
            false,
            &mut |_| {},
            &cancel,
        );
        assert_eq!(result.unwrap_err(), TOOLS_DISABLED);
        let sent = sent_messages(&conn);
        assert_eq!(sent.last().unwrap()["method"], "session/cancel");
    }

    #[test]
    fn normal_acp_can_still_resume_and_serve_its_permission_request() {
        let agent = Agent {
            session_id: Some("example-main-session".into()),
            ..Agent::default()
        };
        let mut input = example_input(&agent);
        input.text_only = false;
        let cancel = Cancel::default();
        let mut conn = restricted_conn(vec![
            initialize_reply(true),
            json!({ "jsonrpc": "2.0", "id": 2, "result": {} }),
            json!({ "jsonrpc": "2.0", "id": "example-permission", "method": "session/request_permission", "params": {
                "sessionId": "example-main-session", "options": [{ "kind": "allow_once", "optionId": "example-allow" }],
            } }),
            example_update(
                "example-main-session",
                json!({
                    "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Example main reply" },
                }),
            ),
            json!({ "jsonrpc": "2.0", "id": 3, "result": { "stopReason": "end_turn" } }),
        ]);
        conn.restricted = false;
        assert_eq!(
            session(&mut conn, &input, "", false, &mut |_| {}, &cancel).unwrap(),
            "Example main reply"
        );
        conn.delete_isolated_session(&cancel);
        let sent = sent_messages(&conn);
        assert_eq!(sent.len(), 4);
        assert_eq!(
            sent[0]["params"]["clientCapabilities"]["fs"]["readTextFile"],
            true
        );
        assert_eq!(sent[1]["method"], "session/load");
        assert_eq!(sent[1]["params"]["sessionId"], "example-main-session");
        assert_eq!(sent[3]["result"]["outcome"]["optionId"], "example-allow");
    }

    #[test]
    fn text_only_acp_uses_the_resolved_wire_model_in_the_advertised_option() {
        let agent = Agent {
            provider: "acp".into(),
            model: "example-acp/example-model".into(),
            ..Default::default()
        };
        let wire_model = "example-model";
        let mut created = new_session_reply();
        created["result"]["configOptions"] = json!([{
            "id": "example-picker", "name": "Example model selection", "category": "model", "type": "select",
            "currentValue": "example-default", "options": [{ "value": "example-model", "name": "Example model" }],
        }]);
        let mut conn = restricted_conn(vec![
            initialize_reply(false),
            created,
            json!({ "jsonrpc": "2.0", "id": 3, "result": { "configOptions": [] } }),
            json!({ "jsonrpc": "2.0", "id": 4, "result": { "stopReason": "end_turn" } }),
        ]);
        let result = session(
            &mut conn,
            &example_input(&agent),
            wire_model,
            false,
            &mut |_| {},
            &Cancel::default(),
        );
        assert!(result.is_ok());
        let sent = sent_messages(&conn);
        assert_eq!(sent[2]["method"], "session/set_config_option");
        assert_eq!(
            sent[2]["params"],
            json!({
                "sessionId": "example-side-session", "configId": "example-picker", "value": "example-model",
            })
        );
    }

    #[test]
    fn text_only_acp_rejects_a_reported_provider_tool_and_incomplete_answer() {
        let agent = Agent {
            model: "default".into(),
            ..Default::default()
        };
        let mut conn = restricted_conn(vec![
            initialize_reply(false),
            new_session_reply(),
            example_update(
                "example-side-session",
                json!({
                    "sessionUpdate": "tool_call_update", "toolCallId": "example-provider-tool", "status": "in_progress",
                }),
            ),
        ]);
        let result = session(
            &mut conn,
            &example_input(&agent),
            agent.model.as_str(),
            false,
            &mut |_| {},
            &Cancel::default(),
        );
        assert_eq!(result.unwrap_err(), TOOLS_DISABLED);
        assert_eq!(
            sent_messages(&conn).last().unwrap()["method"],
            "session/cancel"
        );

        let mut conn = restricted_conn(vec![
            initialize_reply(false),
            new_session_reply(),
            json!({ "jsonrpc": "2.0", "id": 3, "result": { "stopReason": "refusal" } }),
        ]);
        assert!(
            session(
                &mut conn,
                &example_input(&agent),
                agent.model.as_str(),
                false,
                &mut |_| {},
                &Cancel::default()
            )
            .is_err()
        );
    }

    #[test]
    fn open_code_text_config_replaces_permissions_and_preserves_provider_settings() {
        let config = open_code_text_config(Some(
            r#"{"model":"example/model","permission":{"*":"allow","edit":"allow"}}"#,
        ))
        .unwrap();
        let config: Value = serde_json::from_str(&config).unwrap();
        assert_eq!(config["model"], "example/model");
        assert_eq!(
            config["permission"],
            json!({ "*": "deny", "bash": "ask", "read": "ask" })
        );
        assert!(open_code_text_config(Some("not example JSON")).is_err());
    }

    #[test]
    fn slices_lines_one_based() {
        let s = "a\nb\nc\nd\n";
        assert_eq!(slice_lines(s, None, None), s);
        assert_eq!(slice_lines(s, Some(2), Some(2)), "b\nc\n");
        assert_eq!(slice_lines(s, Some(4), None), "d\n");
        assert_eq!(slice_lines(s, None, Some(1)), "a\n");
    }

    #[test]
    fn custom_agent_probe_lists_models_and_deletes_only_its_probe_session() {
        let mut conn = restricted_conn(vec![
            json!({ "id": 1, "result": { "protocolVersion": 1, "agentInfo": { "title": "Example agent", "version": "1.0" },
                "agentCapabilities": { "loadSession": true, "promptCapabilities": { "image": true, "audio": false },
                    "sessionCapabilities": { "delete": {} } } } }),
            json!({ "id": 2, "result": { "sessionId": "example-probe",
                "configOptions": [{ "type": "select", "category": "model", "options": [
                    { "options": [{ "name": "Example model", "value": "example-model" }] }
                ]}],
                "models": { "availableModels": [{ "name": "Example legacy model", "modelId": "legacy" }] }
            } }),
            json!({ "id": 3, "result": {} }),
        ]);
        let cancel = Cancel::default();
        let checked = probe(&mut conn, "example", &cancel).unwrap();
        conn.delete_isolated_session(&cancel);
        assert_eq!(
            checked
                .models
                .unwrap()
                .iter()
                .map(|model| model.wire_id.as_str())
                .collect::<Vec<_>>(),
            ["example-model", "legacy"]
        );
        let answer = checked.summary;
        assert_eq!(answer["agentName"], "Example agent");
        assert_eq!(
            answer["capabilities"],
            json!(["loadSession", "image", "session:delete"])
        );
        assert_eq!(
            answer["models"],
            json!(["Example model", "Example legacy model"])
        );
        let sent = sent_messages(&conn);
        assert_eq!(
            sent[0]["params"]["clientCapabilities"]["fs"]["writeTextFile"],
            false
        );
        assert_eq!(sent[1]["params"]["mcpServers"], json!([]));
        assert_eq!(sent[2]["method"], "session/delete");
        assert_eq!(sent[2]["params"]["sessionId"], "example-probe");
    }

    #[test]
    fn custom_agent_usage_sends_verbatim_prompt_and_ignores_other_sessions() {
        let mut conn = restricted_conn(vec![
            initialize_reply(true),
            json!({ "id": 2, "result": { "sessionId": "example-usage" } }),
            json!({ "method": "session/update", "params": { "sessionId": "example-other",
                "update": { "sessionUpdate": "tool_call" } } }),
            json!({ "method": "session/update", "params": { "sessionId": "example-other",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "text": "example unrelated data" } } } }),
            json!({ "method": "session/update", "params": { "sessionId": "example-usage",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "text": "Example usage" } } } }),
            json!({ "id": 3, "result": { "stopReason": "end_turn" } }),
            json!({ "id": 4, "result": {} }),
        ]);
        let cancel = Cancel::default();
        assert_eq!(
            usage_prompt(&mut conn, "/usage", Duration::from_secs(1), &cancel).unwrap(),
            "Example usage"
        );
        conn.delete_isolated_session(&cancel);
        let sent = sent_messages(&conn);
        assert_eq!(
            sent[2]["params"]["prompt"],
            json!([{ "type": "text", "text": "/usage" }])
        );
        assert_eq!(sent[3]["method"], "session/delete");
        assert_eq!(sent[3]["params"]["sessionId"], "example-usage");
    }

    #[test]
    fn catalog_keeps_distinct_wire_ids_and_uses_the_advertised_model_setting() {
        let setup = json!({ "configOptions": [{
            "type": "select", "category": "model", "id": "example-picker", "currentValue": "example-old",
            "options": [
                { "value": "example-old", "name": "Shared example name" },
                { "value": "example-new", "name": "Shared example name" },
            ]
        }], "models": { "availableModels": [{ "modelId": "example-new", "name": "Legacy example label" }] } });
        let models = discovered_models(&setup).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[1].wire_id, "example-new");
        assert_eq!(models[1].name, "Shared example name");
        assert_eq!(
            model_request(&setup, "example-session", "example-old"),
            None
        );
        assert_eq!(
            model_request(&setup, "example-session", "example-new"),
            Some((
                "session/set_config_option",
                json!({ "sessionId": "example-session", "configId": "example-picker", "value": "example-new" }),
            ))
        );
        assert_eq!(
            model_request(&Value::Null, "example-session", "example-old"),
            Some((
                "session/set_model",
                json!({ "sessionId": "example-session", "modelId": "example-old" }),
            ))
        );
        assert!(discovered_models(&json!({ "sessionId": "example-without-catalog" })).is_none());
        assert!(
            discovered_models(&json!({ "models": { "availableModels": [] } }))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn custom_agent_probe_refuses_permission_and_filesystem_requests() {
        for method in ["session/request_permission", "fs/write_text_file"] {
            let mut conn = restricted_conn(vec![
                json!({ "method": method, "id": "example-reverse-request",
                "params": { "path": "example-file", "content": "Example content",
                    "options": [{ "kind": "allow_always", "optionId": "example-allow" }] } }),
            ]);
            assert!(probe(&mut conn, "example", &Cancel::default()).is_err());
            let sent = sent_messages(&conn);
            assert_eq!(sent[1]["id"], "example-reverse-request");
            if method == "session/request_permission" {
                assert_eq!(sent[1]["result"]["outcome"]["outcome"], "cancelled");
            } else {
                assert_eq!(sent[1]["error"]["code"], -32601);
            }
        }
    }
}

/// ACP_PROMPT_AUDIO_BASE64_BYTES / ACP_PROMPT_MEDIA_BASE64_BYTES.
const PROMPT_AUDIO_BASE64_BYTES: usize = 19 * 1024 * 1024;
const PROMPT_MEDIA_BASE64_BYTES: usize = 24 * 1024 * 1024;

/// promptBlocks: the text, then each attached file. Images go as image blocks while the agent
/// takes images and they fit; other files are named by path, and audio is also sent to an agent
/// that takes audio.
fn prompt_blocks(text: &str, input: &TurnInput, init: &Value) -> Value {
    use base64::Engine;
    let caps = &init["agentCapabilities"]["promptCapabilities"];
    let (accepts_images, accepts_audio) = (caps["image"] == true, caps["audio"] == true);
    let mut blocks = vec![json!({"type": "text", "text": text})];
    let (mut media, mut audio, mut images_full) = (0usize, 0usize, false);
    for a in &input.attachments {
        let path = a.path.to_string_lossy().to_string();
        if !a.is_image() {
            blocks.push(json!({"type": "text", "text": format!("Attached local file: {path}")}));
            let mime = crate::workspace_files::mime_type_for_name(&path);
            if !accepts_audio || !mime.starts_with("audio/") {
                continue;
            }
            let size = (a.size as usize).div_ceil(3) * 4;
            if audio + size > PROMPT_AUDIO_BASE64_BYTES || media + size > PROMPT_MEDIA_BASE64_BYTES
            {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&a.path) {
                let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                audio += data.len();
                media += data.len();
                blocks.push(json!({"type": "audio", "data": data, "mimeType": mime}));
            }
            continue;
        }
        let image = (!images_full && accepts_images)
            .then(|| std::fs::read(&a.path).ok())
            .flatten()
            .map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes));
        match image {
            Some(data) if media + data.len() <= PROMPT_MEDIA_BASE64_BYTES => {
                media += data.len();
                blocks.push(json!({"type": "image", "data": data, "mimeType": crate::workspace_files::mime_type_for_name(&path), "uri": path}));
            }
            _ => {
                images_full = true;
                blocks
                    .push(json!({"type": "text", "text": format!("Attached local file: {path}")}));
            }
        }
    }
    Value::Array(blocks)
}
