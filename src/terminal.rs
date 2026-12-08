//! The local terminal panel owns one Windows pseudoconsole per agent.

#[cfg(windows)]
mod conpty;

pub fn is_request(channel: &str) -> bool {
    matches!(
        channel,
        "terminal:open" | "terminal:write" | "terminal:resize"
    )
}

#[cfg(not(windows))]
pub fn handle(
    _: &crate::ipc::Backend,
    _: &str,
    _: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    Err("The local terminal is available on Windows.".into())
}

#[cfg(windows)]
pub use windows::{Terminals, handle};

#[cfg(windows)]
mod windows {
    use super::conpty::{Running, Shell};
    use crate::ipc::{Backend, Emit};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    const INPUT_LIMIT: usize = 64 * 1024;
    const SCROLLBACK_LIMIT: usize = 512 * 1024;
    const LIVE_LIMIT: usize = 8;
    const HISTORY_LIMIT: usize = 16;

    #[derive(Default)]
    struct Registry {
        closed: bool,
        sessions: HashMap<String, Arc<Mutex<Session>>>,
    }

    #[derive(Default)]
    struct Session {
        running: Option<Running>,
        starting: bool,
        exit_during_start: Option<u32>,
        retired: bool,
        cwd: PathBuf,
        data: String,
        seq: u64,
    }

    impl Session {
        fn append(&mut self, data: &str) {
            self.data.push_str(data);
            // UTF-8 bytes bound memory and also satisfy the bridge's UTF-16 limit.
            let mut cut = self.data.len().saturating_sub(SCROLLBACK_LIMIT);
            if cut == 0 {
                return;
            }
            while !self.data.is_char_boundary(cut) {
                cut += 1;
            }
            let newline = self.data.as_bytes()[cut..]
                .iter()
                .take(8 * 1024 + 1)
                .position(|&byte| byte == b'\n');
            if let Some(offset) = newline {
                cut += offset + 1;
            }
            self.data.drain(..cut);
        }

        fn snapshot(&self, agent_id: &str) -> Value {
            json!({
                "agentId": agent_id, "cwd": display_cwd(&self.cwd), "data": self.data,
                "seq": self.seq, "running": self.running.is_some()
            })
        }

        fn retire(&mut self) {
            self.retired = true;
            if let Some(running) = self.running.take() {
                running.stop();
            }
        }
    }

    pub struct Terminals {
        registry: Mutex<Registry>,
        emit: Emit,
        shell: Shell,
    }

    impl Terminals {
        pub fn new(emit: Emit) -> Self {
            Self {
                registry: Mutex::new(Registry::default()),
                emit,
                shell: Shell::default(),
            }
        }

        fn open(
            &self,
            agent_id: &str,
            cols: i16,
            rows: i16,
            workspace: impl FnOnce() -> Option<PathBuf>,
        ) -> Result<Value, String> {
            let mut registry = self.registry.lock().unwrap();
            if registry.closed {
                return Err("The terminal service is closing.".into());
            }
            // Read the registered workspace while serializing opens and agent removal.
            let cwd = workspace()
                .as_deref()
                .and_then(valid_workspace)
                .ok_or("The agent workspace folder is unavailable.")?;

            if let Some(existing) = registry.sessions.get(agent_id) {
                let running = {
                    let session = existing.lock().unwrap();
                    if session.running.is_some() && session.cwd != cwd {
                        return Err("The terminal is still open in the previous workspace.".into());
                    }
                    session.running.clone()
                };
                if let Some(running) = running {
                    running.resize(cols, rows).map_err(|e| e.to_string())?;
                    return Ok(existing.lock().unwrap().snapshot(agent_id));
                }
            }
            let live = registry
                .sessions
                .values()
                .filter(|entry| entry.lock().unwrap().running.is_some())
                .count();
            if live >= LIVE_LIMIT {
                return Err(
                    "Too many local terminals are running. Exit one to open another.".into(),
                );
            }
            if registry.sessions.len() >= HISTORY_LIMIT && !registry.sessions.contains_key(agent_id)
            {
                let inactive = registry.sessions.iter().find_map(|(id, entry)| {
                    entry.lock().unwrap().running.is_none().then(|| id.clone())
                });
                if let Some(id) = inactive {
                    registry.sessions.remove(&id);
                }
            }

            let session = registry
                .sessions
                .entry(agent_id.into())
                .or_default()
                .clone();
            {
                let mut state = session.lock().unwrap();
                if state.cwd != cwd {
                    state.data.clear();
                }
                state.cwd = cwd.clone();
                state.starting = true;
                state.exit_during_start = None;
            }

            let output_session = session.clone();
            let output_id = agent_id.to_owned();
            let emit_output = self.emit.clone();
            let exit_session = session.clone();
            let exit_id = agent_id.to_owned();
            let emit_exit = self.emit.clone();
            let result = self.shell.start(
                &cwd,
                cols,
                rows,
                move |data| {
                    let mut state = output_session.lock().unwrap();
                    if state.retired || data.is_empty() {
                        return;
                    }
                    state.append(data);
                    if !state.starting {
                        state.seq += 1;
                        emit_output(
                            "terminal:output",
                            json!({ "agentId": output_id, "data": data, "seq": state.seq }),
                        );
                    }
                },
                move |exit_code| {
                    let mut state = exit_session.lock().unwrap();
                    if state.retired {
                        return;
                    }
                    if state.starting {
                        state.exit_during_start = Some(exit_code);
                    } else {
                        state.running.take();
                        send_exit(&emit_exit, &exit_id, exit_code);
                    }
                },
            );

            let mut state = session.lock().unwrap();
            state.starting = false;
            match result {
                Ok(running) => {
                    if let Some(code) = state.exit_during_start.take() {
                        send_exit(&self.emit, agent_id, code);
                    } else {
                        state.running = Some(running);
                    }
                    Ok(state.snapshot(agent_id))
                }
                Err(error) => {
                    state.retire();
                    registry.sessions.remove(agent_id);
                    Err(format!("Could not start the local terminal: {error}"))
                }
            }
        }

        fn with_running(
            &self,
            agent_id: &str,
            action: impl FnOnce(&Running) -> Result<(), String>,
        ) -> Result<Value, String> {
            let registry = self.registry.lock().unwrap();
            let running = registry
                .sessions
                .get(agent_id)
                .and_then(|entry| entry.lock().unwrap().running.clone());
            if let Some(running) = running {
                action(&running)?;
            }
            Ok(Value::Null)
        }

        pub fn forget(&self, agent_id: &str) {
            let mut registry = self.registry.lock().unwrap();
            if let Some(entry) = registry.sessions.remove(agent_id) {
                entry.lock().unwrap().retire();
            }
        }

        pub fn shutdown(&self) {
            let mut registry = self.registry.lock().unwrap();
            registry.closed = true;
            for (_, entry) in registry.sessions.drain() {
                entry.lock().unwrap().retire();
            }
        }
    }

    impl Drop for Terminals {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    fn send_exit(emit: &Emit, agent_id: &str, exit_code: u32) {
        emit(
            "terminal:exit",
            json!({ "agentId": agent_id, "exitCode": exit_code }),
        );
    }

    fn valid_workspace(path: &Path) -> Option<PathBuf> {
        if !path.is_absolute() {
            return None;
        }
        let cwd = crate::workspace_files::plain(path.canonicalize().ok()?);
        (cwd.is_dir() && display_cwd(&cwd).encode_utf16().count() <= 4096).then_some(cwd)
    }

    fn display_cwd(path: &Path) -> String {
        if let Some(home) = dirs::home_dir() {
            if let Ok(relative) = path.strip_prefix(home) {
                if relative.as_os_str().is_empty() {
                    return "~".into();
                }
                return format!("~\\{}", relative.display());
            }
        }
        path.to_string_lossy().into_owned()
    }

    fn size(input: &Value) -> Option<(i16, i16)> {
        let cols = input["cols"].as_f64()?;
        let rows = input["rows"].as_f64()?;
        (cols.fract() == 0.0
            && rows.fract() == 0.0
            && (2.0..=1000.0).contains(&cols)
            && (1.0..=500.0).contains(&rows))
        .then_some((cols as i16, rows as i16))
    }

    impl Terminals {
        fn request(
            &self,
            channel: &str,
            input: &Value,
            workspace: impl FnOnce(&str) -> Option<PathBuf>,
        ) -> Result<Value, String> {
            let invalid = || format!("Invalid {channel} input.");
            let id = input["agentId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.encode_utf16().count() <= 128)
                .ok_or_else(invalid)?;
            match channel {
                "terminal:open" => {
                    let (cols, rows) = size(input).ok_or_else(invalid)?;
                    self.open(id, cols, rows, || workspace(id))
                }
                "terminal:resize" => {
                    let (cols, rows) = size(input).ok_or_else(invalid)?;
                    self.with_running(id, |shell| {
                        shell.resize(cols, rows).map_err(|e| e.to_string())
                    })
                }
                "terminal:write" => {
                    let data = input["data"]
                        .as_str()
                        .filter(|text| text.encode_utf16().count() <= INPUT_LIMIT)
                        .ok_or_else(invalid)?;
                    if data.is_empty() {
                        return Ok(Value::Null);
                    }
                    self.with_running(id, |shell| shell.write(data))
                }
                _ => Err(invalid()),
            }
        }
    }

    pub fn handle(backend: &Backend, channel: &str, input: &Value) -> Result<Value, String> {
        backend.ob.terminals.request(channel, input, |id| {
            backend
                .store
                .agent(id)
                .map(|agent| PathBuf::from(agent.workspace))
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::{Duration, Instant};

        #[test]
        fn terminal_requests_validate_before_opening_a_process() {
            let terminals = Terminals::new(Arc::new(|_, _| {}));
            let request = |channel, input| terminals.request(channel, &input, |_| None);
            assert!(
                request(
                    "terminal:open",
                    json!({"agentId": "missing", "cols": 80, "rows": 24, "cwd": "."})
                )
                .unwrap_err()
                .contains("workspace")
            );
            assert!(
                request(
                    "terminal:open",
                    json!({"agentId": "a", "cols": 1, "rows": 24})
                )
                .is_err()
            );
            assert!(
                request(
                    "terminal:resize",
                    json!({"agentId": "a", "cols": 80, "rows": 2.5})
                )
                .is_err()
            );
            assert!(
                request(
                    "terminal:write",
                    json!({"agentId": "a", "data": "😀".repeat(INPUT_LIMIT / 2 + 1)})
                )
                .is_err()
            );
            assert_eq!(
                request("terminal:write", json!({"agentId": "a", "data": ""})).unwrap(),
                Value::Null
            );
            assert!(valid_workspace(Path::new(".")).is_none());
            assert!(terminals.registry.lock().unwrap().sessions.is_empty());
        }

        #[test]
        fn terminal_streams_output_and_exit_from_the_registered_workspace() {
            let cwd =
                std::env::temp_dir().join(format!("openrust-pty-smoke-{}", std::process::id()));
            std::fs::create_dir(&cwd).unwrap();
            let (send, events) = std::sync::mpsc::channel();
            let terminals = Terminals {
                registry: Mutex::new(Registry::default()),
                shell: Shell::cmd(),
                emit: Arc::new(move |channel, data| {
                    let _ = send.send((channel.to_owned(), data));
                }),
            };
            let request = |channel, input| {
                terminals.request(channel, &input, |id| (id == "a").then(|| cwd.clone()))
            };
            let size = json!({"agentId": "a", "cols": 80, "rows": 24, "cwd": "ignored"});
            let opened = request("terminal:open", size.clone()).unwrap();
            assert_eq!(opened["running"], true);
            assert!(
                opened["cwd"]
                    .as_str()
                    .unwrap()
                    .ends_with(cwd.file_name().unwrap().to_str().unwrap())
            );
            let session = terminals.registry.lock().unwrap().sessions["a"].clone();
            request("terminal:open", size.clone()).unwrap();
            assert!(Arc::ptr_eq(
                &session,
                &terminals.registry.lock().unwrap().sessions["a"]
            ));
            request(
                "terminal:resize",
                json!({"agentId": "a", "cols": 120, "rows": 35}),
            )
            .unwrap();
            request("terminal:write", json!({"agentId": "a", "data": "powershell.exe -NoProfile -NonInteractive -Command \"[Console]::WriteLine((Get-Location).Path); [Console]::WriteLine([Console]::WindowWidth + 9000)\" & exit 7\r"})).unwrap();

            let deadline = Instant::now() + Duration::from_secs(20);
            let mut output = opened["data"].as_str().unwrap().to_owned();
            let mut seq = opened["seq"].as_u64().unwrap();
            loop {
                let (channel, event) = events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                assert_eq!(event["agentId"], "a");
                if channel == "terminal:exit" {
                    assert_eq!(event["exitCode"], 7);
                    break;
                }
                assert_eq!(channel, "terminal:output");
                let current = event["seq"].as_u64().unwrap();
                if current > seq {
                    assert_eq!(current, seq + 1);
                    output.push_str(event["data"].as_str().unwrap());
                    seq = current;
                }
            }
            assert!(
                output.contains(cwd.file_name().unwrap().to_str().unwrap()),
                "{output:?}"
            );
            assert!(output.contains("9120"), "{output:?}");
            assert_eq!(session.lock().unwrap().snapshot("a")["running"], false);
            let reopened = request("terminal:open", size).unwrap();
            assert_eq!(reopened["running"], true);
            assert!(reopened["data"].as_str().unwrap().contains("9120"));
            terminals.forget("a");
            assert!(terminals.registry.lock().unwrap().sessions.is_empty());
            terminals.shutdown();
            assert!(
                request(
                    "terminal:open",
                    json!({"agentId": "a", "cols": 80, "rows": 24})
                )
                .is_err()
            );
            let deadline = Instant::now() + Duration::from_secs(10);
            while Arc::strong_count(&session) > 1 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                Arc::strong_count(&session),
                1,
                "terminal workers did not stop"
            );
            std::fs::remove_dir(cwd).unwrap();
        }
    }
}
