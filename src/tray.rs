//! OpenBot's "Keep running in the background" and "Launch at login" settings
//! (src/main/background-tray.ts, main-window.ts and login-item.ts in OpenBot).
//! With the first on, closing the window hides it and a tray icon stays; the
//! next open only shows the window that is already loaded.

use crate::ipc::Backend;
use std::sync::{Arc, atomic::Ordering};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

const TRAY_ID: &str = "main";

pub fn keep_running(b: &Backend) -> bool {
    crate::prefs::current(b, "app:get-behavior-preference")
        .and_then(|v| v["keepRunningInBackground"].as_bool())
        .unwrap_or(false)
}

/// Shows the main window (tray click, second launch).
pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        if window.show().is_err() {
            return;
        }
        let _ = window.set_focus();
        #[cfg(windows)]
        crate::browser_runtime::main_visibility_changed();
        crate::memory::set_low(&window, false);
        if let Some(backend) = app.try_state::<Arc<Backend>>()
            && backend
                .quit
                .hidden_while_working
                .swap(false, Ordering::AcqRel)
        {
            sync(&backend);
        }
    }
}

pub(crate) fn show_or_reopen_window(app: &AppHandle) {
    if app.get_webview_window("main").is_some() {
        show_window(app);
        return;
    }
    let Some(backend) = app.try_state::<Arc<Backend>>() else {
        // The initial launch still owns opening the main window.
        return;
    };
    let Some(config) = app.config().app.windows.iter().find(|w| w.label == "main") else {
        return;
    };
    if *backend.store.restart_gate() || backend.quit.reopening_main.swap(true, Ordering::AcqRel) {
        return;
    }
    let (app, backend, config) = (app.clone(), backend.inner().clone(), config.clone());
    // WebView2 construction must run outside the synchronous second-instance callback.
    tauri::async_runtime::spawn(async move {
        let result = tauri::WebviewWindowBuilder::from_config(&app, &config)
            .and_then(|builder| builder.build());
        backend.quit.reopening_main.store(false, Ordering::Release);
        match result {
            Ok(_) => {
                crate::prefs::frame_theme(&app, &crate::prefs::appearance_at_start(&backend.store));
                show_window(&app);
            }
            Err(error) => backend.log(&format!("reopen main window: {error}")),
        }
    });
}

/// A temporary tray keeps the hidden workspace reachable until it is opened again.
pub fn hide_window(app: &AppHandle, b: &Backend, temporary: bool) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if temporary {
        b.quit.hidden_while_working.store(true, Ordering::Release);
    }
    if !sync_now(app, b) || window.hide().is_err() {
        if temporary {
            b.quit.hidden_while_working.store(false, Ordering::Release);
            sync_now(app, b);
        }
        return;
    }
    #[cfg(windows)]
    crate::browser_runtime::main_visibility_changed();
    crate::memory::set_low(&window, true);
}

pub fn sync(b: &Backend) {
    let Some(app) = b.app.get() else { return };
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(backend) = handle.try_state::<Arc<Backend>>() {
            sync_now(&handle, &backend);
        }
    });
}

fn sync_now(app: &AppHandle, b: &Backend) -> bool {
    let hidden_while_working = b.quit.hidden_while_working.load(Ordering::Acquire);
    let want = keep_running(b) || hidden_while_working;
    let has = app.tray_by_id(TRAY_ID).is_some();
    if want && !has {
        if let Err(e) = create(app, portuguese(b)) {
            b.log(&format!("tray: {e}"));
            return false;
        }
    } else if !want && has {
        let _ = app.remove_tray_by_id(TRAY_ID);
    }
    true
}

fn create(app: &AppHandle, pt: bool) -> tauri::Result<()> {
    // OpenBot's own labels (menu.trayOpen / menu.trayQuit / menu.trayTooltip).
    let (open_label, settings_label, updates_label, quit_label) = if pt {
        (
            "Abrir o OpenRust",
            "Configurações",
            "Atualizações",
            "Sair do OpenRust",
        )
    } else {
        ("Open OpenRust", "Settings", "Updates", "Quit OpenRust")
    };
    let open = MenuItem::with_id(app, "open", open_label, true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", settings_label, true, None::<&str>)?;
    let updates = MenuItem::with_id(app, "updates", updates_label, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", quit_label, true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &open,
            &settings,
            &updates,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;
    let mut tray = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("OpenRust")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_window(app),
            "settings" => open_settings(app, "app:open-settings"),
            "updates" => open_settings(app, "app:open-update-settings"),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

fn open_settings(app: &AppHandle, channel: &str) {
    show_window(app);
    if let Some(backend) = app.try_state::<std::sync::Arc<Backend>>() {
        backend.ob.emit_channel(channel, serde_json::Value::Null);
    }
}

fn portuguese(b: &Backend) -> bool {
    portuguese_in(&b.store)
}

/// The interface language is Portuguese (its preference, else Windows' language).
pub fn portuguese_in(store: &crate::store::Store) -> bool {
    let lang = crate::prefs::current_in(store, "app:get-language-preference")
        .and_then(|v| v["language"].as_str().map(str::to_string))
        .unwrap_or_default();
    if lang != "system" && !lang.is_empty() {
        return lang.starts_with("pt");
    }
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        // SAFETY: no arguments; LANG_PORTUGUESE is primary language 0x16.
        unsafe { GetUserDefaultUILanguage() & 0x3ff == 0x16 }
    }
    #[cfg(not(windows))]
    std::env::var("LANG").is_ok_and(|l| l.starts_with("pt"))
}

/// "Launch at login": the per-user Run key, as Electron's setLoginItemSettings does on Windows.
#[cfg(windows)]
pub mod login {
    use core::ffi::c_void;

    const HKCU: isize = 0x8000_0001u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x2;
    const REG_SZ: u32 = 1;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            k: isize,
            sub: *const u16,
            v: *const u16,
            f: u32,
            t: *mut u32,
            d: *mut c_void,
            n: *mut u32,
        ) -> i32;
        fn RegSetKeyValueW(
            k: isize,
            sub: *const u16,
            v: *const u16,
            t: u32,
            d: *const c_void,
            n: u32,
        ) -> i32;
        fn RegDeleteKeyValueW(k: isize, sub: *const u16, v: *const u16) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "OpenRust";

    pub fn enabled() -> bool {
        let (sub, name) = (wide(RUN), wide(NAME));
        // SAFETY: valid NUL-terminated strings; only the value's existence is queried.
        unsafe {
            RegGetValueW(
                HKCU,
                sub.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            ) == 0
        }
    }

    pub fn set(on: bool) -> Result<(), String> {
        let (sub, name) = (wide(RUN), wide(NAME));
        let code = if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let data = wide(&format!("\"{}\"", exe.display()));
            // SAFETY: data is a NUL-terminated UTF-16 string; size in bytes includes the NUL.
            unsafe {
                RegSetKeyValueW(
                    HKCU,
                    sub.as_ptr(),
                    name.as_ptr(),
                    REG_SZ,
                    data.as_ptr().cast(),
                    (data.len() * 2) as u32,
                )
            }
        } else {
            // SAFETY: valid NUL-terminated strings.
            match unsafe { RegDeleteKeyValueW(HKCU, sub.as_ptr(), name.as_ptr()) } {
                2 => 0, // already absent
                c => c,
            }
        };
        if code == 0 {
            Ok(())
        } else {
            Err(format!("Registro do Windows: erro {code}"))
        }
    }
}

#[cfg(not(windows))]
pub mod login {
    pub fn enabled() -> bool {
        false
    }
    pub fn set(_on: bool) -> Result<(), String> {
        Err("Ainda não disponível neste sistema.".into())
    }
}
