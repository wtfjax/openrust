//! Native windows for the original renderer's chat, email and dashboard views.
// coverage-partial: app:open-chat-window — abre conversas do servidor local; faltam os servidores remotos.
// coverage-partial: app:open-email-window — abre a interface local; faltam os servidores remotos e o backend de e-mail.
// coverage-partial: app:open-dashboard-window — abre o painel do servidor local; faltam os servidores remotos.

use crate::{ipc::Backend, ob::LOCAL_SERVER};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, mpsc};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewUrl, WebviewWindowBuilder};
use url::{Position, Url};

const MAIN: &str = "main";
const MAIN_CLOSED: &str = "The main window is closed.";

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChatTarget {
    server_id: String,
    agent_id: String,
}

#[derive(Debug, Eq, PartialEq)]
enum Page {
    Chat(String),
    Email,
    Dashboard,
}

impl Page {
    fn route(&self) -> &'static str {
        match self {
            Self::Chat(_) => "chat",
            Self::Email => "email",
            Self::Dashboard => "dashboard",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Target {
    server_id: String,
    page: Page,
}

impl Target {
    fn chat(value: &Value) -> Result<Self, String> {
        if !value.is_object() {
            return Err("A chat is required.".into());
        }
        let server_id = local_server(value)?;
        let agent_id = identifier(value, "agentId", "Agent")?;
        Ok(Self {
            server_id: server_id.into(),
            page: Page::Chat(agent_id.into()),
        })
    }

    fn server_page(value: &Value, page: Page) -> Result<Self, String> {
        if !value.is_object() {
            return Err("A server is required.".into());
        }
        Ok(Self {
            server_id: local_server(value)?.into(),
            page,
        })
    }

    fn renderer_url(&self, mut base: Url) -> Url {
        base.set_query(None);
        base.set_fragment(None);
        {
            let mut query = base.query_pairs_mut();
            query
                .append_pair("window", self.page.route())
                .append_pair("server", &self.server_id);
            if let Page::Chat(agent) = &self.page {
                query.append_pair("agent", agent);
            }
        }
        base
    }

    fn chat_target(&self) -> Option<ChatTarget> {
        let Page::Chat(agent_id) = &self.page else {
            return None;
        };
        Some(ChatTarget {
            server_id: self.server_id.clone(),
            agent_id: agent_id.clone(),
        })
    }
}

fn local_server(value: &Value) -> Result<&str, String> {
    let server_id = identifier(value, "serverId", "Server")?;
    if server_id != LOCAL_SERVER {
        return Err("OpenRust supports secondary windows on the local server.".into());
    }
    Ok(server_id)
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
pub struct SecondaryWindows {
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

    fn chat_targets(&self) -> Vec<ChatTarget> {
        self.entries
            .iter()
            .filter_map(|(_, target)| target.chat_target())
            .collect()
    }

    fn remove(&mut self, label: &str) -> Option<Target> {
        let index = self.entries.iter().position(|(open, _)| open == label)?;
        Some(self.entries.remove(index).1)
    }
}

fn renderer_base(app: &AppHandle) -> Url {
    app.config()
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
        })
}

pub fn handle(backend: &Backend, channel: &str, payload: &Value) -> Option<Result<Value, String>> {
    let target = match channel {
        "app:open-chat-window" => Target::chat(payload),
        "app:open-email-window" => Target::server_page(payload, Page::Email),
        "app:open-dashboard-window" => Target::server_page(payload, Page::Dashboard),
        "app:get-chat-windows" => {
            return Some(match backend.app.get() {
                Some(app) => on_ui(app, |app| {
                    let backend = app.state::<Arc<Backend>>();
                    let registry = backend.secondary_windows.registry.lock().unwrap();
                    Ok(json!(registry.chat_targets()))
                }),
                None => Ok(json!([])),
            });
        }
        _ => return None,
    };
    Some(target.and_then(|target| {
        let app = backend.app.get().ok_or(MAIN_CLOSED)?;
        backend.secondary_windows.open(app, target)?;
        Ok(Value::Null)
    }))
}

#[tauri::command]
pub fn close_secondary_window(window: tauri::WebviewWindow) -> Result<(), String> {
    // The command receives its own window from Tauri so it cannot close a different window.
    if !is_secondary(window.label()) {
        return Err("Only secondary windows can close themselves.".into());
    }
    window.close().map_err(|error| error.to_string())
}

pub fn is_secondary(label: &str) -> bool {
    ["chat-", "email-", "dashboard-"]
        .into_iter()
        .any(|prefix| label.starts_with(prefix))
}

impl SecondaryWindows {
    #[cfg(windows)]
    pub(crate) fn matches_chat(
        &self,
        app: &AppHandle,
        label: &str,
        url: &Url,
        agent: &str,
    ) -> bool {
        let target = Target {
            server_id: LOCAL_SERVER.into(),
            page: Page::Chat(agent.into()),
        };
        self.registry.lock().unwrap().label(&target) == Some(label)
            && &url[..Position::AfterQuery] == target.renderer_url(renderer_base(app)).as_str()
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
        let label = format!("{}-{}", target.page.route(), uuid::Uuid::new_v4());
        let is_chat = matches!(&target.page, Page::Chat(_));
        let (width, height, min_width) = if is_chat {
            (560.0, 760.0, 380.0)
        } else {
            (1180.0, 780.0, 900.0)
        };
        let url = target.renderer_url(renderer_base(app));
        // WebView2 can deadlock if a synchronous IPC handler creates the window on the UI thread.
        let window = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url.clone()))
            .title(app.config().product_name.as_deref().unwrap_or("OpenRust"))
            .inner_size(width, height)
            .min_inner_size(min_width, 480.0)
            .theme(main.theme().ok())
            .background_color(tauri::webview::Color(11, 13, 14, 255))
            .disable_drag_drop_handler()
            .visible(false)
            .on_navigation(move |candidate| &candidate[..Position::AfterQuery] == url.as_str())
            .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
            .on_document_title_changed(|window, title| {
                if !title.is_empty() {
                    let _ = window.set_title(&title);
                }
            })
            .build()
            .map_err(|e| e.to_string())?;

        on_ui(app, move |app| {
            let backend = app.state::<Arc<Backend>>();
            let windows = &backend.secondary_windows;
            if windows.registry.lock().unwrap().main_closed {
                let _ = window.destroy();
                return Err(MAIN_CLOSED.into());
            }
            if app.get_webview_window(&label).is_none() {
                return Ok(());
            }
            if let Err(error) = window.show().and_then(|_| window.set_focus()) {
                let _ = window.destroy();
                return Err(error.to_string());
            }
            let targets = {
                let mut registry = windows.registry.lock().unwrap();
                registry.register(label, target);
                is_chat.then(|| registry.chat_targets())
            };
            if let Some(targets) = targets {
                announce(&app, targets);
            }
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
                registry
                    .remove(label)
                    .filter(|target| matches!(&target.page, Page::Chat(_)))
                    .map(|_| registry.chat_targets())
            };
            if let Some(targets) = targets {
                announce(app, targets);
            }
        }
    }
}

// Registry changes and snapshots run on the UI thread so a close cannot overtake an open event.
pub(crate) fn on_ui<T: Send + 'static>(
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

fn announce(app: &AppHandle, targets: Vec<ChatTarget>) {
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
        Target::chat(&json!({ "serverId": "local", "agentId": agent })).unwrap()
    }

    fn server_page(page: Page) -> Target {
        Target::server_page(&json!({ "serverId": "local" }), page).unwrap()
    }

    #[test]
    fn renderer_query_preserves_the_chat_target() {
        let target = target("Agent & #? / ç");
        let url = target.renderer_url(Url::parse("http://tauri.localhost/").unwrap());
        let pairs: Vec<_> = url.query_pairs().collect();
        assert_eq!(pairs[0], ("window".into(), "chat".into()));
        assert_eq!(pairs[1], ("server".into(), "local".into()));
        assert_eq!(pairs[2], ("agent".into(), "Agent & #? / ç".into()));
        assert_eq!(url.path(), "/");
        assert_eq!(url.fragment(), None);
    }

    #[test]
    fn registry_keeps_order_and_only_removes_the_matching_window() {
        let first = target("first");
        let second = target("second");
        let mut registry = Registry::default();
        registry.register("chat-1".into(), target("first"));
        registry.register("chat-2".into(), target("second"));
        assert_eq!(registry.label(&first), Some("chat-1"));
        assert_eq!(registry.label(&second), Some("chat-2"));
        let expected = [first.chat_target().unwrap(), second.chat_target().unwrap()];
        assert_eq!(registry.chat_targets(), expected);
        assert_eq!(registry.remove("chat-1"), Some(target("first")));
        registry.register("chat-3".into(), target("first"));
        registry.register("chat-4".into(), target("second"));
        assert_eq!(registry.remove("chat-1"), None);
        assert_eq!(registry.remove("chat-2"), None);
        assert_eq!(registry.label(&first), Some("chat-3"));
        assert_eq!(registry.chat_targets(), expected);
    }

    #[test]
    fn target_requires_local_server_and_bounded_nonblank_ids() {
        assert!(Target::chat(&Value::Null).is_err());
        assert!(Target::chat(&json!({ "serverId": "", "agentId": "agent" })).is_err());
        assert!(Target::chat(&json!({ "serverId": "local", "agentId": "  " })).is_err());
        assert!(Target::chat(&json!({ "serverId": "remote", "agentId": "agent" })).is_err());
        assert!(Target::chat(&json!({ "serverId": "local", "agentId": "🙂".repeat(65) })).is_err());
        assert_eq!(
            target("🙂".repeat(64).as_str())
                .chat_target()
                .unwrap()
                .agent_id
                .encode_utf16()
                .count(),
            128
        );
    }

    #[test]
    fn server_page_routes_use_only_the_validated_server_scope() {
        for (page, route) in [(Page::Email, "email"), (Page::Dashboard, "dashboard")] {
            let base = Url::parse("http://tauri.localhost/?window=chat&agent=old#section").unwrap();
            let url = server_page(page).renderer_url(base);
            assert_eq!(
                url.query(),
                Some(format!("window={route}&server=local").as_str())
            );
            assert_eq!(url.fragment(), None);
        }
        for page in [Page::Email, Page::Dashboard] {
            assert!(Target::server_page(&Value::Null, page).is_err());
        }
        assert!(Target::server_page(&json!({ "serverId": "remote" }), Page::Email).is_err());
        assert!(Target::server_page(&json!({ "serverId": "  " }), Page::Dashboard).is_err());
    }

    #[test]
    fn dashboard_and_email_have_distinct_entries_outside_the_chat_list() {
        let mut registry = Registry::default();
        let dashboard = server_page(Page::Dashboard);
        let email = server_page(Page::Email);
        registry.register("chat-1".into(), target("first"));
        registry.register("dashboard-1".into(), server_page(Page::Dashboard));
        registry.register("email-1".into(), server_page(Page::Email));
        assert_eq!(registry.label(&dashboard), Some("dashboard-1"));
        assert_eq!(registry.label(&email), Some("email-1"));
        assert_eq!(
            registry.chat_targets(),
            [target("first").chat_target().unwrap()]
        );
        assert_eq!(registry.remove("email-1"), Some(server_page(Page::Email)));
        assert_eq!(registry.label(&email), None);
        assert_eq!(registry.label(&dashboard), Some("dashboard-1"));
        registry.register("email-2".into(), server_page(Page::Email));
        assert_eq!(registry.remove("email-1"), None);
        assert_eq!(registry.label(&email), Some("email-2"));
    }
}
