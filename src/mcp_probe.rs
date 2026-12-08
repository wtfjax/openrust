//! Test configured MCP servers by initializing the selected transport and
//! enumerating its tools. A probe never calls a tool.

use crate::mcp_servers::Config;
use crate::proc;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use ureq::http::HeaderValue;

const PROTOCOL: &str = "2025-03-26";
const MAX_RESPONSE: u64 = 16 * 1024 * 1024;
const MAX_TOOLS: usize = 10_000;
const INCOMPATIBLE: &str = "Something answered at this address, but not as an MCP server over Streamable HTTP. Check the URL, and update the app that runs the server.";
const UNREACHABLE: &str = "OpenRust could not reach the server. Check the URL and your network.";
const EXITED: &str =
    "The server stopped before it answered. Run the command in a terminal to see its error.";

pub fn test(config: &Config) -> Value {
    let seconds = if config.stdio { 60 } else { 30 };
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let timeout = format!("The server did not answer in {seconds} seconds.");
    let outcome = if config.stdio {
        StdioProbe::new(config, deadline, &timeout)
            .and_then(|mut probe| count_tools(|message| probe.send(message)))
    } else {
        let mut probe = HttpProbe::new(config, deadline, &timeout);
        count_tools(|message| probe.send(message))
    };
    match outcome {
        Ok(count) => json!({ "toolCount": count, "error": null }),
        Err(error) => {
            // Child output and network error details can contain credentials. Only
            // the known setting values and our own fixed errors enter the result.
            let mut error = error;
            for secret in config
                .env
                .iter()
                .chain(&config.headers)
                .map(|(_, value)| value)
            {
                if !secret.is_empty() {
                    error = error.replace(secret, "[redacted]");
                }
            }
            let error: String = error.chars().take(1000).collect();
            json!({ "toolCount": 0, "error": error })
        }
    }
}

fn count_tools(mut send: impl FnMut(Value) -> Result<Value, String>) -> Result<usize, String> {
    let started = send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": { "name": "openrust", "version": env!("CARGO_PKG_VERSION") },
        },
    }))?;
    if !started["protocolVersion"].is_string() || !started["capabilities"].is_object() {
        return Err(INCOMPATIBLE.into());
    }
    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
    if started["capabilities"].get("tools").is_none() {
        return Ok(0);
    }

    let mut count = 0;
    let mut cursors = std::collections::HashSet::new();
    let mut params = json!({});
    for id in 2..=MAX_TOOLS + 1 {
        let listed =
            send(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list", "params": params }))?;
        let tools = listed["tools"].as_array().ok_or(INCOMPATIBLE)?;
        if tools
            .iter()
            .any(|tool| !tool["name"].is_string() || !tool["inputSchema"].is_object())
        {
            return Err(INCOMPATIBLE.into());
        }
        count += tools.len();
        if count >= MAX_TOOLS {
            return Ok(MAX_TOOLS);
        }
        let Some(cursor) = listed["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(count);
        };
        if cursor.len() > 4096 || !cursors.insert(cursor.to_owned()) {
            return Err(INCOMPATIBLE.into());
        }
        params = json!({ "cursor": cursor });
    }
    Err(INCOMPATIBLE.into())
}

fn response(value: Value, id: &Value) -> Option<Result<Value, String>> {
    if value.get("id") != Some(id) {
        return None;
    }
    Some(
        value
            .get("result")
            .filter(|result| value["jsonrpc"] == "2.0" && result.is_object())
            .cloned()
            .ok_or_else(|| INCOMPATIBLE.to_owned()),
    )
}

struct StdioProbe<'a> {
    child: Child,
    outgoing: mpsc::Sender<Value>,
    incoming: mpsc::Receiver<Value>,
    deadline: Instant,
    timeout: &'a str,
}

impl<'a> StdioProbe<'a> {
    fn new(config: &Config, deadline: Instant, timeout: &'a str) -> Result<Self, String> {
        let mut command = config.launch()?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("The server did not start: {err}"))?;
        let mut stdin = child.stdin.take().expect("piped stdio");
        let mut stdout = BufReader::new(child.stdout.take().expect("piped stdio"));
        let (outgoing, writes) = mpsc::channel::<Value>();
        let (reads, incoming) = mpsc::sync_channel(16);
        std::thread::spawn(move || {
            for message in writes {
                if writeln!(stdin, "{message}").is_err() || stdin.flush().is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            loop {
                let mut line = Vec::new();
                match stdout
                    .by_ref()
                    .take(MAX_RESPONSE + 1)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) | Err(_) => break,
                    Ok(bytes) if bytes as u64 > MAX_RESPONSE => break,
                    Ok(_) => {}
                }
                if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                    if reads.send(value).is_err() {
                        break;
                    }
                }
            }
        });
        Ok(Self {
            child,
            outgoing,
            incoming,
            deadline,
            timeout,
        })
    }

    fn send(&mut self, value: Value) -> Result<Value, String> {
        let id = value.get("id").cloned();
        self.outgoing.send(value).map_err(|_| EXITED.to_owned())?;
        let Some(id) = id else { return Ok(Value::Null) };
        loop {
            let wait = remaining(self.deadline, self.timeout)?;
            let value = self
                .incoming
                .recv_timeout(wait)
                .map_err(|error| match error {
                    mpsc::RecvTimeoutError::Timeout => self.timeout,
                    mpsc::RecvTimeoutError::Disconnected => EXITED,
                })?;
            if value.get("method").is_none()
                && let Some(result) = response(value.clone(), &id)
            {
                return result;
            }
            if let (Some(method), Some(peer_id)) = (value["method"].as_str(), value.get("id")) {
                let reply = if method == "ping" {
                    json!({ "jsonrpc": "2.0", "id": peer_id, "result": {} })
                } else {
                    json!({ "jsonrpc": "2.0", "id": peer_id, "error": { "code": -32601, "message": "Method not found" } })
                };
                self.outgoing.send(reply).map_err(|_| EXITED.to_owned())?;
            }
        }
    }
}

impl Drop for StdioProbe<'_> {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            proc::kill_tree(self.child.id());
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn remaining(deadline: Instant, timeout: &str) -> Result<Duration, String> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| timeout.to_owned())
}

struct HttpProbe<'a> {
    config: &'a Config,
    deadline: Instant,
    timeout: &'a str,
    session: Option<HeaderValue>,
    protocol: Option<HeaderValue>,
}

impl<'a> HttpProbe<'a> {
    fn new(config: &'a Config, deadline: Instant, timeout: &'a str) -> Self {
        Self {
            config,
            deadline,
            timeout,
            session: None,
            protocol: None,
        }
    }

    fn agent(&self) -> Result<ureq::Agent, String> {
        let seconds = remaining(self.deadline, self.timeout)?;
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .build();
        Ok(ureq::Agent::config_builder()
            .timeout_global(Some(seconds))
            .max_redirects(0)
            .http_status_as_error(false)
            .tls_config(tls)
            .build()
            .into())
    }

    fn headers(
        &self,
        mut request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    ) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        for (key, value) in &self.config.headers {
            // Protocol-controlled headers must agree with the actual request.
            if ![
                "accept",
                "content-type",
                "content-length",
                "host",
                "mcp-session-id",
                "mcp-protocol-version",
            ]
            .iter()
            .any(|reserved| key.eq_ignore_ascii_case(reserved))
            {
                request = request.header(key.as_str(), value.as_str());
            }
        }
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session.clone());
        }
        if let Some(protocol) = &self.protocol {
            request = request.header("MCP-Protocol-Version", protocol.clone());
        }
        request
    }

    fn send(&mut self, value: Value) -> Result<Value, String> {
        let agent = self.agent()?;
        let initial = value["method"] == "initialize";
        let req = self
            .headers(agent.post(&self.config.url))
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        let mut reply = req.send(value.to_string()).map_err(|err| match err {
            ureq::Error::Timeout(_) => self.timeout,
            _ => UNREACHABLE,
        })?;
        match reply.status().as_u16() {
            200..=299 => {}
            401 | 403
                if self
                    .config
                    .headers
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case("authorization")) =>
            {
                return Err(
                    "The server did not accept the API key. Check the key, then try again.".into(),
                );
            }
            401 => {
                return Err(
                    "This server asks you to sign in. Choose Sign in to continue in your browser."
                        .into(),
                );
            }
            _ => return Err(INCOMPATIBLE.into()),
        }
        let Some(id) = value.get("id") else {
            return Ok(Value::Null);
        };
        if initial {
            self.session = reply.headers().get("Mcp-Session-Id").cloned();
        }
        let sse = reply
            .headers()
            .get("Content-Type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|text| {
                text.split(';')
                    .next()
                    .is_some_and(|m| m.trim().eq_ignore_ascii_case("text/event-stream"))
            });
        let result = if sse {
            read_sse(reply.body_mut().as_reader(), id, self.timeout)?
        } else {
            let body = reply
                .body_mut()
                .with_config()
                .limit(MAX_RESPONSE)
                .read_to_string()
                .map_err(|err| {
                    if matches!(err, ureq::Error::Timeout(_)) {
                        self.timeout
                    } else {
                        INCOMPATIBLE
                    }
                })?;
            let value = serde_json::from_str(&body).map_err(|_| INCOMPATIBLE)?;
            response(value, id).ok_or(INCOMPATIBLE)??
        };
        if initial {
            self.protocol = result["protocolVersion"]
                .as_str()
                .and_then(|version| HeaderValue::from_str(version).ok());
        }
        Ok(result)
    }
}

fn read_sse(reader: impl Read, id: &Value, timeout: &str) -> Result<Value, String> {
    let mut stream = BufReader::new(reader.take(MAX_RESPONSE));
    let mut pending = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = stream.read_line(&mut line).map_err(|err| {
            if err.kind() == std::io::ErrorKind::TimedOut {
                timeout
            } else {
                INCOMPATIBLE
            }
        })?;
        if bytes == 0 {
            return Err(INCOMPATIBLE.into());
        }
        let text = line.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            if let Ok(message) = serde_json::from_str(&pending) {
                if let Some(result) = response(message, id) {
                    return result;
                }
            }
            pending.clear();
        } else if let Some(data) = text.strip_prefix("data:") {
            pending.push_str(data.strip_prefix(' ').unwrap_or(data));
            pending.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_counts_multiple_pages_without_calling_a_tool() {
        let mut calls = Vec::new();
        let count = count_tools(|request| {
            let method = request["method"].as_str().unwrap();
            calls.push(method.to_owned());
            match method {
                "initialize" => Ok(json!({ "protocolVersion": PROTOCOL, "capabilities": { "tools": {} }})),
                "notifications/initialized" => Ok(Value::Null),
                "tools/list" if request["params"]["cursor"] == "next" => Ok(json!({
                    "tools": [{ "name": "third", "inputSchema": {} }],
                })),
                "tools/list" => Ok(json!({
                    "tools": [{ "name": "first", "inputSchema": {} }, { "name": "second", "inputSchema": {} }],
                    "nextCursor": "next",
                })),
                _ => panic!("unexpected message: {method}"),
            }
        }).unwrap();
        assert_eq!(count, 3);
        assert_eq!(
            calls,
            [
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/list"
            ]
        );
    }

    #[test]
    fn event_stream_waits_for_the_response_with_the_requested_id() {
        let stream = b": heartbeat\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":2,\"result\":{\"tools\":[]}}\r\n\r\n";
        let result = read_sse(&stream[..], &json!(2), "timeout").unwrap();
        assert_eq!(result, json!({ "tools": [] }));
    }

    #[test]
    fn streamable_http_probe_sends_the_session_and_protocol_headers() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for expected in ["initialize", "notifications/initialized", "tools/list"] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut headers = Vec::new();
                let mut line = String::new();
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    assert!(!line.is_empty());
                    headers.push(line.trim().to_ascii_lowercase());
                }
                assert!(
                    headers
                        .iter()
                        .any(|s| s == "authorization: bearer synthetic")
                );
                if expected != "initialize" {
                    assert!(headers.iter().any(|s| s == "mcp-session-id: fixture"));
                    assert!(
                        headers
                            .iter()
                            .any(|s| s == "mcp-protocol-version: 2025-03-26")
                    );
                }
                let size = headers
                    .iter()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap();
                let mut data = vec![0; size];
                reader.read_exact(&mut data).unwrap();
                let request: Value = serde_json::from_slice(&data).unwrap();
                assert_eq!(request["method"], expected);
                let (status, body) = match expected {
                    "initialize" => ("200 OK", json!({
                        "jsonrpc": "2.0", "id": request["id"],
                        "result": { "protocolVersion": PROTOCOL, "capabilities": { "tools": {} }},
                    }).to_string()),
                    "tools/list" => ("200 OK", json!({
                        "jsonrpc": "2.0", "id": request["id"],
                        "result": { "tools": [{ "name": "fixture", "inputSchema": {} }] },
                    }).to_string()),
                    _ => ("202 Accepted", String::new()),
                };
                write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nMCP-Session-Id: fixture\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let config = test_config(format!("http://{address}/mcp"), false);
        let mut client =
            HttpProbe::new(&config, Instant::now() + Duration::from_secs(4), "timeout");
        assert_eq!(count_tools(|message| client.send(message)).unwrap(), 1);
        server.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn stdio_probe_handshakes_with_a_child_process() {
        let mut config = test_config(String::new(), true);
        config.command = "powershell.exe".into();
        config.args = vec![
            "-NoProfile".into(), "-NonInteractive".into(), "-Command".into(),
            concat!(
                "while ($line = [Console]::ReadLine()) { ",
                "$m = ConvertFrom-Json -InputObject $line; ",
                "switch ($m.method) { ",
                "'initialize' { $r = @{protocolVersion='2025-03-26';capabilities=@{tools=@{}}} }; ",
                "'tools/list' { $r = @{tools=@(@{name='fixture';inputSchema=@{}})} }; ",
                "default { continue } }; ",
                "$reply = @{jsonrpc='2.0';id=$m.id;result=$r} | ConvertTo-Json -Compress -Depth 8; ",
                "[Console]::WriteLine($reply) }"
            ).into(),
        ];
        let mut probe =
            StdioProbe::new(&config, Instant::now() + Duration::from_secs(10), "timeout").unwrap();
        assert_eq!(count_tools(|message| probe.send(message)).unwrap(), 1);
    }

    fn test_config(url: String, stdio: bool) -> Config {
        Config {
            id: String::new(),
            name: "fixture".into(),
            stdio,
            enabled: true,
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            passthrough: Vec::new(),
            cwd: String::new(),
            url,
            headers: vec![("Authorization".into(), "Bearer synthetic".into())],
        }
    }
}
