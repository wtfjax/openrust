//! Local Desktop IPC, notification sources and navigation from a transport click.

use crate::ipc::Backend;
use crate::notification_delivery::{Notice, Target, Transport};
use crate::ob::{LOCAL_SERVER, Ob};
use serde_json::{Value, json};
use std::sync::Arc;
use tauri::{Emitter, Manager};

pub(crate) use crate::notification_delivery::LocalNotifications;

const UNSUPPORTED: &str = "Desktop notifications are not available on this platform.";

// coverage-partial: notifications:test — adaptador nativo Windows ligado. Exibição real ainda não verificada.
// coverage-partial: notifications:opened-event — callback Windows ligado. Clique real com o app aberto ainda não verificado.
// coverage-partial: notifications:workflow-opened-event — callback Windows ligado. Clique real com o app aberto ainda não verificado.
const TEST: &str = "notifications:test";
const CONVERSATION_OPENED: &str = "notifications:opened-event";
const WORKFLOW_OPENED: &str = "notifications:workflow-opened-event";

#[cfg(any(not(windows), test))]
struct Disconnected;

#[cfg(any(not(windows), test))]
impl Transport for Disconnected {
    fn available(&self) -> bool {
        false
    }

    fn show(
        &self,
        _: &str,
        _: &str,
        _: Option<crate::notification_delivery::Click>,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
}

fn opened(target: Target) -> (&'static str, Value) {
    match target {
        Target::Conversation {
            agent_id,
            thread_id,
            channel_id,
        } => {
            let mut event = json!({
                "serverId": LOCAL_SERVER,
                "agentId": agent_id,
                "threadId": thread_id,
            });
            if let Some(channel_id) = channel_id {
                event["channelId"] = json!(channel_id);
            }
            (CONVERSATION_OPENED, event)
        }
        Target::Workflow { workflow_id } => (
            WORKFLOW_OPENED,
            json!({"serverId": LOCAL_SERVER, "workflowId": workflow_id}),
        ),
    }
}

pub(crate) fn connect(
    app: tauri::AppHandle,
    store: Arc<crate::store::Store>,
) -> LocalNotifications {
    let activation_app = app.clone();
    #[cfg(windows)]
    let transport: Arc<dyn Transport> =
        Arc::new(crate::windows_notifications::WindowsTransport::default());
    #[cfg(not(windows))]
    let transport: Arc<dyn Transport> = Arc::new(Disconnected);
    LocalNotifications::new(
        transport,
        Arc::new(move |target| {
            let (channel, payload) = opened(target);
            let app = activation_app.clone();
            let event = json!({"channel": channel, "value": payload});
            let _ = activation_app.run_on_main_thread(move || {
                let Some(window) = app.get_webview_window("main") else {
                    return;
                };
                crate::tray::show_window(&app);
                let _ = window.emit("openbot-ipc", event);
            });
        }),
        Arc::new(move || {
            app.webview_windows()
                .values()
                .any(|window| window.is_focused().unwrap_or(false))
        }),
        Some(Arc::new(move |text| {
            crate::notification_redaction::redact(
                text,
                crate::provider_admin::notification_preview_keys(&store),
            )
        })),
    )
}

pub fn handle(backend: &Backend, channel: &str) -> Option<Result<Value, String>> {
    if channel != TEST {
        return None;
    }
    Some(
        backend
            .ob
            .desktop_notifications
            .get()
            .ok_or_else(|| UNSUPPORTED.to_string())
            .and_then(|notifications| {
                let body = if crate::tray::portuguese_in(&backend.store) {
                    "As notificações estão funcionando."
                } else {
                    "Notifications are working."
                };
                notifications.test("OpenRust", body)
            })
            .map(|()| Value::Null),
    )
}

fn reply_for_turn(store: &crate::store::Store, agent_id: &str, turn_id: &str) -> Option<String> {
    let queue_id = turn_id.strip_prefix("turn-")?.parse::<i64>().ok()?;
    let marker = format!("q{queue_id}");
    let messages = store.messages(agent_id, 100);
    let offset = messages
        .iter()
        .rposition(|m| m.ext_id.as_deref() == Some(marker.as_str()))?;
    messages
        .into_iter()
        .skip(offset + 1)
        .take_while(|m| {
            !m.ext_id
                .as_deref()
                .and_then(|id| id.strip_prefix('q'))
                .is_some_and(|id| id.parse::<i64>().is_ok())
        })
        .filter(|m| m.role == "assistant")
        .map(|m| m.content)
        .last()
}

pub fn agent_finished(ob: &Ob, agent_id: &str, thread_id: &str, turn_id: &str, status: &str) {
    let Some(notifications) = ob
        .desktop_notifications
        .get()
        .filter(|service| service.available())
    else {
        return;
    };
    let preference = crate::prefs::notification_preference(&ob.store);
    if preference["desktopNotifications"] != true || crate::sidebar::mute_state(ob).0 {
        return;
    }
    let kind = match status {
        "completed" => "reply",
        "failed" => "failed",
        _ => return,
    };
    let Some(agent) = ob.store.agent(agent_id) else {
        return;
    };
    let metadata = crate::ob::meta(&agent);
    if metadata.get("notifications").and_then(Value::as_bool) == Some(false)
        || !crate::notification_rules::allows_computer(
            &crate::notification_rules::rules(ob),
            kind,
            Some(agent_id),
            None,
            metadata.get("hiddenAt").and_then(Value::as_str).is_some(),
            crate::store::now_ms(),
        )
    {
        return;
    }
    let fallback = match (status, crate::tray::portuguese_in(&ob.store)) {
        ("failed", true) => "Parou com um erro.",
        ("failed", false) => "Stopped with an error.",
        (_, true) => "Terminou o trabalho.",
        (_, false) => "Finished working.",
    };
    let preview_enabled = preference["messagePreview"] == true;
    let preview = if kind == "reply" && preview_enabled && notifications.previews_available() {
        reply_for_turn(&ob.store, agent_id, turn_id)
    } else {
        None
    };
    let _ = notifications.present(
        true,
        preview_enabled,
        Notice {
            target: Target::Conversation {
                agent_id: agent_id.into(),
                thread_id: Some(thread_id.into()),
                channel_id: None,
            },
            title: &agent.name,
            fallback,
            preview: preview.as_deref(),
        },
    );
}

pub fn workflow_notice(ob: &Ob, kind: &str, workflow_id: &str, title: &str, text: &str) {
    let Some(notifications) = ob
        .desktop_notifications
        .get()
        .filter(|service| service.available())
    else {
        return;
    };
    let preference = crate::prefs::notification_preference(&ob.store);
    let approval = kind == "approval";
    if preference["desktopNotifications"] != true
        || !crate::notification_rules::allows_computer(
            &crate::notification_rules::rules(ob),
            if approval { "approval" } else { "workflow" },
            None,
            None,
            false,
            crate::store::now_ms(),
        )
    {
        return;
    }
    let fallback = match (approval, crate::tray::portuguese_in(&ob.store)) {
        (true, true) => "Uma etapa aguarda sua aprovação.",
        (true, false) => "A step waits for your approval.",
        (false, true) => "Um fluxo de trabalho tem um novo resultado.",
        (false, false) => "A workflow has a new result.",
    };
    let _ = notifications.present(
        true,
        preference["messagePreview"] == true,
        Notice {
            target: Target::Workflow {
                workflow_id: workflow_id.into(),
            },
            title,
            fallback,
            preview: Some(text),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_notification_ipc_preserves_optional_targets() {
        assert_eq!(
            opened(Target::Conversation {
                agent_id: "test-agent".into(),
                thread_id: Some("test-thread".into()),
                channel_id: None,
            }),
            (
                CONVERSATION_OPENED,
                json!({"serverId":"local","agentId":"test-agent","threadId":"test-thread"})
            )
        );
        assert_eq!(
            opened(Target::Conversation {
                agent_id: "test-agent".into(),
                thread_id: None,
                channel_id: Some("test-channel".into()),
            }),
            (
                CONVERSATION_OPENED,
                json!({"serverId":"local","agentId":"test-agent","threadId":null,"channelId":"test-channel"})
            )
        );
        assert_eq!(
            opened(Target::Workflow {
                workflow_id: "test-workflow".into()
            }),
            (
                WORKFLOW_OPENED,
                json!({"serverId":"local","workflowId":"test-workflow"})
            )
        );
        assert_eq!(
            Disconnected.show("OpenRust", "Fixture", None),
            Err(UNSUPPORTED.into())
        );
    }

    #[test]
    fn desktop_notification_reply_preview_cannot_cross_a_turn_boundary() {
        let store = crate::store::Store::memory();
        let id = "fixture-agent";
        store
            .insert_agent(&crate::store::Agent {
                id: id.into(),
                name: "Fixture".into(),
                ..Default::default()
            })
            .unwrap();
        store.add_message_ext(id, "user", "User", "First question", Some("q1"));
        store.add_message(id, "assistant", "Fixture", "First answer");
        store.add_message_ext(id, "user", "User", "Second question", Some("q2"));
        store.add_message(id, "assistant", "Fixture", "Second answer");
        assert_eq!(
            reply_for_turn(&store, id, "turn-1").as_deref(),
            Some("First answer")
        );
        assert_eq!(
            reply_for_turn(&store, id, "turn-2").as_deref(),
            Some("Second answer")
        );
        assert!(reply_for_turn(&store, id, "turn-3").is_none());
    }

    #[test]
    fn desktop_notification_rules_respect_scope_inheritance_mute_and_devices() {
        use crate::notification_rules::allows_computer;
        let mut rules = json!({
            "defaults": {"kinds":["approval","reply"]},
            "exceptions": [
                {"scope":"server","id":"server","level":"all","devices":{"computer":true},"mute":null},
                {"scope":"agent","id":"agent","level":"needs-me","devices":{"computer":true},"mute":{"until":20}},
                {"scope":"channel","id":"channel","level":"custom","kinds":["reply","approval"],"devices":{"computer":true},"mute":null}
            ]
        });
        assert!(!allows_computer(
            &rules,
            "reply",
            Some("agent"),
            None,
            false,
            20
        ));
        assert!(!allows_computer(
            &rules,
            "reply",
            Some("agent"),
            Some("channel"),
            false,
            19
        ));
        assert!(allows_computer(
            &rules,
            "reply",
            Some("agent"),
            Some("channel"),
            false,
            20
        ));
        assert!(allows_computer(
            &rules,
            "approval",
            Some("agent"),
            None,
            false,
            19
        ));
        assert!(!allows_computer(
            &rules,
            "reply",
            Some("hidden"),
            None,
            true,
            20
        ));
        rules["exceptions"][0]["devices"]["computer"] = json!(false);
        assert!(!allows_computer(
            &rules,
            "approval",
            Some("agent"),
            Some("channel"),
            false,
            20
        ));
    }
}
