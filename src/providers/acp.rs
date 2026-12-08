//! Agent Client Protocol (JSON-RPC 2.0 over stdio) client.
//! Covers Gemini, OpenCode, Cursor, Cline, Kimi, Devin, Copilot, Mistral Vibe,
//! Hermes and any custom ACP agent.

use super::{Ev, ProviderDef, TurnInput, TurnResult, drain_stderr, short};
use crate::proc::{self, Cancel};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::process::ChildStdin;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

struct Conn {
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next_id: u64,
    cwd: String,
}

impl Conn {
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
                    let reply = self.serve(m, &msg["params"]);
                    let req_id = req_id.clone();
                    let out = match reply {
                        Ok(result) => json!({"jsonrpc":"2.0","id":req_id,"result":result}),
                        Err((code, message)) => {
                            json!({"jsonrpc":"2.0","id":req_id,"error":{"code":code,"message":message}})
                        }
                    };
                    self.send(&out)?;
                }
                (Some("session/update"), None) => on_update(&msg["params"]["update"]),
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

    /// Requests the agent makes of the client. Agents run with full access,
    /// like OpenBot: permission prompts are approved automatically.
    fn serve(&mut self, method: &str, p: &Value) -> Result<Value, (i64, String)> {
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
            super::resolve_exe(d)?,
            d.args.iter().map(|s| s.to_string()).collect(),
        ))
    }
}

pub fn run(
    input: &TurnInput,
    d: &ProviderDef,
    api_key: Option<&str>,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
) -> TurnResult {
    // These providers keep to the workspace only inside a confined process (confineSpawnTarget),
    // which OpenBot builds with macOS's sandbox-exec; elsewhere it refuses the turn.
    if super::workspace_only(input.agent) {
        return Err(super::WORKSPACE_ONLY_MAC_ONLY.into());
    }
    let (exe, args) = command_line(input, d)?;
    let agent = input.agent;
    let mut cmd = proc::command(&exe);
    cmd.args(&args).current_dir(&agent.workspace);
    if d.id == "antigravity" {
        cmd.envs(crate::host_settings::provider_variables("antigravity"));
        if let Some(key) = api_key {
            cmd.env("GEMINI_API_KEY", key);
        }
    }
    let mut child = proc::piped(cmd)
        .spawn()
        .map_err(|e| format!("Falha ao iniciar {}: {e}", d.label))?;
    cancel.attach(child.id());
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
        cwd: agent.workspace.clone(),
    };

    let outcome = session(&mut conn, input, api_key.is_some(), sink, cancel);
    drop(conn);
    let _ = child.kill();
    let _ = child.wait();
    let tail = err_tail.join().unwrap_or_default();
    match outcome {
        Err(e) if e.is_empty() => Err(if tail.is_empty() {
            format!("{} encerrou inesperadamente.", d.label)
        } else {
            tail
        }),
        other => other,
    }
}

fn session(
    conn: &mut Conn,
    input: &TurnInput,
    using_api_key: bool,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
) -> TurnResult {
    let agent = input.agent;
    let id = conn.request(
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": true, "writeTextFile": true}, "terminal": false},
            "clientInfo": {"name": "openrust", "version": env!("CARGO_PKG_VERSION")}
        }),
    )?;
    let init = conn.wait(id, Some(Duration::from_secs(120)), cancel, &mut |_| {})?;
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

    let mcp = match &input.mcp_exe {
        Some(exe) => {
            json!([{"name": "openrust", "command": exe, "args": input.mcp_args(), "env": []}])
        }
        None => json!([]),
    };
    let mut session_id: Option<String> = None;
    if let (true, Some(sid)) = (can_load, agent.session_id.as_deref()) {
        let id = conn.request(
            "session/load",
            json!({"sessionId": sid, "cwd": agent.workspace, "mcpServers": mcp}),
        )?;
        match conn.wait(id, Some(Duration::from_secs(120)), cancel, &mut |_| {}) {
            Ok(_) => session_id = Some(sid.to_string()),
            Err(e) if e.is_empty() || cancel.is_cancelled() => return Err(e),
            Err(_) => sink(Ev::Note(
                "Sessão anterior não pôde ser carregada; iniciando uma nova.".into(),
            )),
        }
    }
    let fresh = session_id.is_none();
    let sid = match session_id {
        Some(s) => s,
        None => {
            let id = conn.request(
                "session/new",
                json!({"cwd": agent.workspace, "mcpServers": mcp}),
            )?;
            let res = conn.wait(id, Some(Duration::from_secs(120)), cancel, &mut |_| {})?;
            let sid = res["sessionId"]
                .as_str()
                .ok_or("Agente ACP não criou a sessão.")?
                .to_string();
            sink(Ev::Session(sid.clone()));
            sid
        }
    };
    if !agent.model.trim().is_empty() {
        if let Ok(id) = conn.request(
            "session/set_model",
            json!({"sessionId": sid, "modelId": agent.model.trim()}),
        ) {
            if let Err(e) = conn.wait(id, Some(Duration::from_secs(30)), cancel, &mut |_| {}) {
                if e.is_empty() {
                    return Err(e);
                }
                sink(Ev::Note(format!("Modelo não aplicado: {}", short(&e, 120))));
            }
        }
    }

    // An ACP session has no system prompt: a new session gets the system text with its first turn.
    let prompt_text = if fresh {
        format!(
            "{}\n{}\n\n{}",
            super::system_preamble(agent),
            agent.instructions.trim(),
            input.prompt
        )
    } else {
        input.prompt.clone()
    };
    let id = conn.request(
        "session/prompt",
        json!({"sessionId": sid, "prompt": prompt_blocks(&prompt_text, input, &init)}),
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
            "plan" => {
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
    let res = res?;
    match res["stopReason"].as_str() {
        Some("refusal") => sink(Ev::Note("O agente recusou o pedido.".into())),
        Some("max_tokens") => sink(Ev::Note("Limite de tokens atingido.".into())),
        _ => {}
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::slice_lines;

    #[test]
    fn slices_lines_one_based() {
        let s = "a\nb\nc\nd\n";
        assert_eq!(slice_lines(s, None, None), s);
        assert_eq!(slice_lines(s, Some(2), Some(2)), "b\nc\n");
        assert_eq!(slice_lines(s, Some(4), None), "d\n");
        assert_eq!(slice_lines(s, None, Some(1)), "a\n");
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
