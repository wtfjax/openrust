//! Desktop close and quit behavior from OpenBot's main window and app menu.

use crate::ipc::Backend;
use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{AppHandle, Emitter, EventTarget, Manager, Window};

#[derive(Default)]
pub struct QuitState {
    pub hidden_while_working: AtomicBool,
    pub reopening_main: AtomicBool,
    confirmation_open: AtomicBool,
}

const BEHAVIOR: &str = "app:get-behavior-preference";

pub fn valid_guard(value: &Value) -> bool {
    matches!(value.as_str(), Some("working" | "always" | "never"))
}

pub fn expose_guard(behavior: &mut Value) {
    if !cfg!(target_os = "macos") {
        behavior["quitGuard"] = Value::Null;
    } else if !valid_guard(&behavior["quitGuard"]) {
        behavior["quitGuard"] = json!("working");
    }
}

fn working_agents(backend: &Backend) -> HashSet<String> {
    backend
        .ob
        .rt
        .running()
        .iter()
        .map(|lane| crate::tasks::owner(&backend.store, lane))
        .collect()
}

fn guard_applies(guard: &str, working: usize) -> bool {
    match guard {
        "always" => true,
        "never" => false,
        _ => working != 0,
    }
}

fn guarded_agents(backend: &Backend) -> Option<HashSet<String>> {
    let prefs = crate::prefs::current(backend, BEHAVIOR).unwrap_or(Value::Null);
    let guard = prefs["quitGuard"].as_str().unwrap_or("working");
    if guard == "never" {
        return None;
    }
    let working = working_agents(backend);
    guard_applies(guard, working.len()).then_some(working)
}

#[derive(Debug, PartialEq, Eq)]
enum CloseAction {
    Close,
    Hide,
    Confirm,
}

fn close_action(keeps_running: bool, macos: bool, working: usize) -> CloseAction {
    if keeps_running || macos {
        CloseAction::Hide
    } else if working > 0 {
        CloseAction::Confirm
    } else {
        CloseAction::Close
    }
}

pub fn close_main(window: &Window, api: &tauri::CloseRequestApi) {
    let app = window.app_handle();
    let Some(backend) = app.try_state::<Arc<Backend>>() else {
        return;
    };
    let keep_running = crate::tray::keep_running(&backend);
    let macos = cfg!(target_os = "macos");
    let working = if keep_running || macos {
        0
    } else {
        working_agents(&backend).len()
    };
    match close_action(keep_running, macos, working) {
        CloseAction::Close => {}
        CloseAction::Hide => {
            api.prevent_close();
            crate::tray::hide_window(app, &backend, false);
        }
        CloseAction::Confirm => {
            api.prevent_close();
            ask(app, &backend, Confirmation::Close(working), Some(window));
        }
    }
}

enum Confirmation {
    Close(usize),
    #[cfg(target_os = "macos")]
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
enum Choice {
    KeepRunning,
    Quit,
    Cancel,
}

fn choice(answer: MessageDialogResult, keep: Option<&str>, quit: &str) -> Choice {
    match answer {
        MessageDialogResult::Custom(label) if Some(label.as_str()) == keep => Choice::KeepRunning,
        MessageDialogResult::Custom(label) if label == quit => Choice::Quit,
        _ => Choice::Cancel,
    }
}

fn ask(app: &AppHandle, backend: &Backend, confirmation: Confirmation, owner: Option<&Window>) {
    if backend.quit.confirmation_open.swap(true, Ordering::AcqRel) {
        return;
    }
    let pt = crate::tray::portuguese_in(&backend.store);
    let (keep, quit, cancel) = if pt {
        ("Continuar", "Sair", "Cancelar")
    } else {
        ("Keep Running", "Quit", "Cancel")
    };
    let (title, body, buttons, keep) = match confirmation {
        Confirmation::Close(count) => {
            let title = match (pt, count) {
                (true, 1) => "1 agente ainda está trabalhando".into(),
                (true, _) => format!("{count} agentes ainda estão trabalhando"),
                (false, 1) => "1 agent is still working".into(),
                (false, _) => format!("{count} agents are still working"),
            };
            let body = if pt {
                "Se você sair do OpenRust, os agentes param. Mantenha-o aberto para que terminem. Para mostrar a janela de novo, abra o OpenRust."
            } else {
                "If you quit OpenRust, the agents stop. Keep it running to let them finish. To show the window again, open OpenRust."
            };
            (
                title,
                body,
                MessageButtons::YesNoCancelCustom(keep.into(), quit.into(), cancel.into()),
                Some(keep),
            )
        }
        #[cfg(target_os = "macos")]
        Confirmation::Quit => {
            let (title, body) = if pt {
                (
                    "Sair do OpenRust?",
                    "Os agentes e as rotinas param até você abrir o OpenRust de novo.",
                )
            } else {
                (
                    "Quit OpenRust?",
                    "Agents and routines stop until you open OpenRust again.",
                )
            };
            (
                title.into(),
                body,
                MessageButtons::OkCancelCustom(quit.into(), cancel.into()),
                None,
            )
        }
    };
    let mut dialog = AsyncMessageDialog::new()
        .set_title(title)
        .set_description(body)
        .set_level(MessageLevel::Warning)
        .set_buttons(buttons);
    if let Some(owner) = owner {
        dialog = dialog.set_parent(owner);
    }
    let answer = dialog.show();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let choice = choice(answer.await, keep, quit);
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            let Some(backend) = handle.try_state::<Arc<Backend>>() else {
                return;
            };
            backend
                .quit
                .confirmation_open
                .store(false, Ordering::Release);
            match choice {
                Choice::KeepRunning => crate::tray::hide_window(&handle, &backend, true),
                Choice::Quit => handle.exit(0),
                Choice::Cancel => {}
            }
        });
    });
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShortcutAction {
    ShowHint,
    HideHint,
    Quit,
}

#[tauri::command]
pub fn quit_shortcut(
    window: tauri::WebviewWindow,
    backend: tauri::State<'_, Arc<Backend>>,
    action: ShortcutAction,
) -> Result<bool, String> {
    if !cfg!(target_os = "macos")
        || (window.label() != "main" && !crate::secondary_windows::is_secondary(window.label()))
    {
        return Err("The quit shortcut is unavailable in this window.".into());
    }
    let app = window.app_handle();
    let (value, guarded) = match action {
        ShortcutAction::ShowHint => {
            let Some(active) = guarded_agents(&backend) else {
                return Ok(false);
            };
            let agents = backend
                .store
                .agents()
                .iter()
                .filter(|agent| active.contains(&agent.id))
                .map(|agent| backend.ob.summary(agent))
                .collect::<Vec<_>>();
            (json!(agents), true)
        }
        ShortcutAction::HideHint => (Value::Null, false),
        ShortcutAction::Quit => {
            app.exit(0);
            return Ok(false);
        }
    };
    let _ = app.emit_to(
        EventTarget::webview(window.label()),
        "openbot-ipc",
        json!({ "channel": "app:quit-shortcut-hint", "value": value }),
    );
    Ok(guarded)
}

#[cfg(target_os = "macos")]
pub fn install_mac_menu(app: &AppHandle, backend: &Backend) -> tauri::Result<()> {
    use tauri::menu::{MenuItem, MenuItemKind};
    const MENU_QUIT: &str = "openrust-quit";
    let Some(menu) = app.menu() else {
        return Ok(());
    };
    let items = menu.items()?;
    let Some(MenuItemKind::Submenu(app_menu)) = items.first() else {
        return Ok(());
    };
    let app_items = app_menu.items()?;
    // Tauri's default macOS app submenu ends with the predefined Quit and its Cmd+Q binding.
    if let Some(MenuItemKind::Predefined(item)) = app_items.last() {
        app_menu.remove(item)?;
    }
    let label = if crate::tray::portuguese_in(&backend.store) {
        "Sair do OpenRust"
    } else {
        "Quit OpenRust"
    };
    app_menu.append(&MenuItem::with_id(
        app,
        MENU_QUIT,
        label,
        true,
        None::<&str>,
    )?)?;
    app.on_menu_event(|app, event| {
        if event.id().as_ref() != MENU_QUIT {
            return;
        }
        let Some(backend) = app.try_state::<Arc<Backend>>() else {
            return;
        };
        if guarded_agents(&backend).is_none() {
            app.exit(0);
            return;
        }
        let owner = app.get_focused_window();
        ask(app, &backend, Confirmation::Quit, owner.as_ref());
    });
    Ok(())
}

pub fn app_event(app: &AppHandle, event: tauri::RunEvent) {
    match event {
        tauri::RunEvent::Exit => {
            if let Some(backend) = app.try_state::<Arc<Backend>>() {
                backend.ob.rt.shutdown();
            }
        }
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => crate::tray::show_window(app),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_turns_guard_the_main_close_unless_it_can_hide() {
        assert_eq!(close_action(false, false, 0), CloseAction::Close);
        assert_eq!(close_action(false, false, 2), CloseAction::Confirm);
        assert_eq!(close_action(true, false, 2), CloseAction::Hide);
        assert_eq!(close_action(false, true, 2), CloseAction::Hide);
    }

    #[test]
    fn quit_guard_distinguishes_always_working_and_never() {
        assert!(guard_applies("always", 0));
        assert!(!guard_applies("working", 0));
        assert!(guard_applies("working", 1));
        assert!(!guard_applies("never", 1));
        assert!(!valid_guard(&json!("invalid")));
    }

    #[test]
    fn dismissing_a_dialog_cannot_quit_or_hide() {
        assert_eq!(
            choice(MessageDialogResult::Cancel, Some("Keep Running"), "Quit"),
            Choice::Cancel
        );
        assert_eq!(
            choice(
                MessageDialogResult::Custom("Keep Running".into()),
                Some("Keep Running"),
                "Quit"
            ),
            Choice::KeepRunning
        );
        assert_eq!(
            choice(
                MessageDialogResult::Custom("Quit".into()),
                Some("Keep Running"),
                "Quit"
            ),
            Choice::Quit
        );
    }
}
