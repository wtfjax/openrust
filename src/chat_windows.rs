//! Native windows for the original renderer's per-agent chat view.
// coverage-partial: app:open-chat-window — abre conversas do servidor local; faltam os servidores remotos.

use crate::{ipc::Backend, ob::LOCAL_SERVER};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, mpsc};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewUrl, WebviewWindowBuilder};
use url::{Position, Url};

const MAIN: &str = "main";
const MAIN_CLOSED: &str = "The main window is closed.";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    server_id: String,
    agent_id: String,
}

impl Target {
    fn parse(value: &Value) -> Result<Self, String> {
        if !value.is_object() {
            return Err("A chat is required.".into());
        }
        let server_id = identifier(value, "serverId", "Server")?;
        let agent_id = identifier(value, "agentId", "Agent")?;
        if server_id != LOCAL_SERVER {
            return Err("OpenRust supports chat windows on the local server.".into());
        }
        Ok(Self {
            server_id: server_id.into(),
            agent_id: agent_id.into(),
        })
    }

    fn renderer_url(&self, mut base: Url) -> Url {
        base.set_query(None);
        base.set_fragment(None);
        base.query_pairs_mut()
            .append_pair("window", "chat")
            .append_pair("server", &self.server_id)
            .append_pair("agent", &self.agent_id);
        base
    }
}

fn identifier<'a>(value: &'a Value, key: &str, name: &str) -> Result<&'a str, String> {
    let string = value[key]
        .as_str()
        .filter(|string| !string.trim().is_empty())
        .ok_or_else(|| format!("{name} is required."))?;
    if string.encode_utf16().count() > 128 {
        return Err(format!("{name} is too long."));
    }
    Ok(string)
}

#[derive(Default)]
pub struct ChatWindows {
    // Only an IPC worker takes this lock. The UI thread must stay free to build and close windows.
    opening: Mutex<()>,
    registry: Mutex<Registry>,
}

#[derive(Default)]
struct Registry {
    // Preserve the opening order in the list sent to the original sidebar.
    entries: Vec<(String, Target)>,
    main_closed: bool,
}

impl Registry {
    fn register(&mut self, label: String, target: Target) {
        // A stale window can still have its Destroyed event queued.
        self.entries.retain(|(_, open)| open != &target);
        self.entries.push((label, target));
    }

    fn label(&self, target: &Target) -> Option<&str> {
        self.entries
            .iter()
            .find(|(_, open)| open == target)
            .map(|(label, _)| label.as_str())
    }

    fn targets(&self) -> Vec<Target> {
        self.entries
            .iter()
            .map(|(_, target)| target.clone())
            .collect()
    }

    fn remove(&mut self, label: &str) -> bool {
        let count = self.entries.len();
        self.entries.retain(|(open, _)| open != label);
        self.entries.len() != count
    }
}

pub fn handle(backend: &Backend, channel: &str, payload: &Value) -> Option<Result<Value, String>> {
    match channel {
        "app:open-chat-window" => Some(Target::parse(payload).and_then(|target| {
            let app = backend.app.get().ok_or(MAIN_CLOSED)?;
            backend.chat_windows.open(app, target)?;
            Ok(Value::Null)
        })),
        "app:get-chat-windows" => Some(match backend.app.get() {
            Some(app) => on_ui(app, |app| {
                Ok(json!(app.state::<Arc<Backend>>().chat_windows.targets()))
            }),
            None => Ok(json!([])),
        }),
        _ => None,
    }
}

impl ChatWindows {
    fn targets(&self) -> Vec<Target> {
        self.registry.lock().unwrap().targets()
    }

    fn open(&self, app: &AppHandle, target: Target) -> Result<(), String> {
        let _opening = self.opening.lock().unwrap();
        let existing = {
            let registry = self.registry.lock().unwrap();
            if registry.main_closed {
                return Err(MAIN_CLOSED.into());
            }
            registry.label(&target).map(str::to_owned)
        };
        if let Some(label) = existing
            && on_ui(app, move |app| {
                let Some(window) = app.get_webview_window(&label) else {
                    return Ok(false);
                };
                if window.is_minimized().map_err(|e| e.to_string())? {
                    window.unminimize().map_err(|e| e.to_string())?;
                }
                window
                    .show()
                    .and_then(|_| window.set_focus())
                    .map_err(|e| e.to_string())?;
                Ok(true)
            })?
        {
            return Ok(());
        }

        let main = app.get_webview_window(MAIN).ok_or(MAIN_CLOSED)?;
        let label = format!("chat-{}", uuid::Uuid::new_v4());
        let base = app
            .config()
            .build
            .dev_url
            .clone()
            .filter(|_| tauri::is_dev())
            .unwrap_or_else(|| {
                Url::parse(if cfg!(windows) {
                    "http://tauri.localhost/"
                } else {
                    "tauri://localhost/"
                })
                .expect("valid Tauri app URL")
            });
        let url = target.renderer_url(base);
        // WebView2 can deadlock if a synchronous IPC handler creates the window on the UI thread.
        let window = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url.clone()))
            .title(app.config().product_name.as_deref().unwrap_or("OpenRust"))
            .inner_size(560.0, 760.0)
            .min_inner_size(380.0, 480.0)
            .theme(main.theme().ok())
            .background_color(tauri::webview::Color(11, 13, 14, 255))
            .disable_drag_drop_handler()
            .visible(false)
            .on_navigation(move |candidate| &candidate[..Position::AfterQuery] == url.as_str())
            .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
            .build()
            .map_err(|e| e.to_string())?;

        on_ui(app, move |app| {
            let backend = app.state::<Arc<Backend>>();
            let windows = &backend.chat_windows;
            if windows.registry.lock().unwrap().main_closed {
                let _ = window.destroy();
                return Err(MAIN_CLOSED.into());
            }
            if let Err(error) = window.show().and_then(|_| window.set_focus()) {
                let _ = window.destroy();
                return Err(error.to_string());
            }
            let targets = {
                let mut registry = windows.registry.lock().unwrap();
                registry.register(label, target);
                registry.targets()
            };
            announce(&app, targets);
            Ok(())
        })
    }

    pub fn destroyed(&self, app: &AppHandle, label: &str) {
        if label == MAIN {
            let entries = {
                let mut registry = self.registry.lock().unwrap();
                registry.main_closed = true;
                std::mem::take(&mut registry.entries)
            };
            for (label, _) in entries {
                if let Some(window) = app.get_webview_window(&label) {
                    let _ = window.destroy();
                }
            }
        } else {
            let targets = {
                let mut registry = self.registry.lock().unwrap();
                registry.remove(label).then(|| registry.targets())
            };
            if let Some(targets) = targets {
                announce(app, targets);
            }
        }
    }
}

// Registry changes and snapshots run on the UI thread so a close cannot overtake an open event.
fn on_ui<T: Send + 'static>(
    app: &AppHandle,
    task: impl FnOnce(AppHandle) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (send, receive) = mpsc::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let _ = send.send(task(handle));
    })
    .map_err(|e| e.to_string())?;
    receive.recv().map_err(|_| MAIN_CLOSED.to_string())?
}

fn announce(app: &AppHandle, targets: Vec<Target>) {
    let _ = app.emit_to(
        EventTarget::webview(MAIN),
        "openbot-ipc",
        json!({ "channel": "app:chat-windows", "value": targets }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(agent: &str) -> Target {
        Target::parse(&json!({ "serverId": "local", "agentId": agent })).unwrap()
    }

    #[test]
    fn renderer_query_preserves_the_chat_target() {
        let target = target("Agent & #? / ç");
        let url = target.renderer_url(Url::parse("http://tauri.localhost/").unwrap());
        let pairs: Vec<_> = url.query_pairs().collect();
        assert_eq!(pairs[0], ("window".into(), "chat".into()));
        assert_eq!(pairs[1], ("server".into(), "local".into()));
        assert_eq!(pairs[2], ("agent".into(), target.agent_id.into()));
        assert_eq!(url.path(), "/");
        assert_eq!(url.fragment(), None);
    }

    #[test]
    fn registry_keeps_order_and_only_removes_the_matching_window() {
        let first = target("first");
        let second = target("second");
        let mut registry = Registry::default();
        registry.register("chat-1".into(), first.clone());
        registry.register("chat-2".into(), second.clone());
        assert_eq!(registry.label(&first), Some("chat-1"));
        assert_eq!(registry.label(&second), Some("chat-2"));
        assert_eq!(registry.targets(), [first.clone(), second.clone()]);
        assert!(registry.remove("chat-1"));
        registry.register("chat-3".into(), first.clone());
        registry.register("chat-4".into(), second.clone());
        assert!(!registry.remove("chat-1"));
        assert!(!registry.remove("chat-2"));
        assert_eq!(registry.label(&first), Some("chat-3"));
        assert_eq!(registry.targets(), [first, second]);
    }

    #[test]
    fn target_requires_local_server_and_bounded_nonblank_ids() {
        assert!(Target::parse(&Value::Null).is_err());
        assert!(Target::parse(&json!({ "serverId": "", "agentId": "agent" })).is_err());
        assert!(Target::parse(&json!({ "serverId": "local", "agentId": "  " })).is_err());
        assert!(Target::parse(&json!({ "serverId": "remote", "agentId": "agent" })).is_err());
        assert!(
            Target::parse(&json!({ "serverId": "local", "agentId": "🙂".repeat(65) })).is_err()
        );
        assert_eq!(
            target("🙂".repeat(64).as_str())
                .agent_id
                .encode_utf16()
                .count(),
            128
        );
    }
}
