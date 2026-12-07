//! OpenRust — unofficial Rust port of OpenBot. OpenBot's original interface
//! runs in the system webview (Tauri); the Electron main process and the Node
//! backend are replaced by this Rust binary. Noncommercial use only
//! (PolyForm Noncommercial 1.0.0).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app_channels;
mod cli;
mod detect;
mod ipc;
mod mcp;
mod memory;
mod ob;
mod paths;
mod prefs;
mod proc;
mod providers;
mod runtime;
mod status;
mod store;

use std::sync::Arc;
use std::time::Instant;
use tauri::{Emitter, Manager};

fn main() {
    let start = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        Some("mcp") => {
            let agent = args
                .iter()
                .position(|a| a == "--agent")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_default();
            std::process::exit(mcp::serve(&agent));
        }
        Some("--version" | "-V") => {
            attach_console();
            println!("openrust {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("ask") => {
            attach_console();
            paths::ensure_layout();
            std::process::exit(cli::ask(rest));
        }
        Some("new") => {
            attach_console();
            paths::ensure_layout();
            std::process::exit(cli::new_agent(rest));
        }
        Some("agents") => {
            attach_console();
            std::process::exit(cli::agents());
        }
        Some("send") => {
            attach_console();
            std::process::exit(cli::send(rest));
        }
        Some("help" | "--help" | "-h") => {
            attach_console();
            println!(
                "OpenRust {} — port não oficial do OpenBot em Rust (uso não comercial)\n\n\
                 openrust                      abre o app\n\
                 openrust ask [--agent NOME | --provider ID] [--model M] PERGUNTA\n\
                 openrust new NOME [--provider ID] [--model M]  cria um agente\n\
                 openrust agents               lista os agentes\n\
                 openrust send AGENTE MENSAGEM coloca uma mensagem na fila do agente\n\
                 openrust mcp --agent ID       servidor MCP (usado pelos agentes)\n\
                 openrust --bench-startup      mede o tempo até a interface carregar",
                env!("CARGO_PKG_VERSION")
            );
            return;
        }
        _ => {}
    }
    let bench = args.iter().any(|a| a == "--bench-startup");
    if bench || cfg!(debug_assertions) {
        attach_console();
    }

    show_fatal_errors();
    paths::ensure_layout();
    let store = match store::Store::open(&paths::database()) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            attach_console();
            eprintln!("OpenRust: não foi possível abrir o banco de dados: {e}");
            std::process::exit(1);
        }
    };

    if bench {
        ipc::bench_line(&format!("{:>6} ms  database open", start.elapsed().as_millis()));
    }
    webview_args(prefs::use_gpu_at_start(&store));
    let result = tauri::Builder::default()
        // One OpenRust at a time (like OpenBot): a second launch focuses the window.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .setup(move |app| {
            if bench {
                ipc::bench_line(&format!("{:>6} ms  window ready (WebView2 started)", start.elapsed().as_millis()));
            }
            let handle = app.handle().clone();
            let emitter = handle.clone();
            let backend = ipc::Backend::start(
                store.clone(),
                Arc::new(move |channel: &str, value: serde_json::Value| {
                    let _ = emitter.emit("openbot-ipc", serde_json::json!({ "channel": channel, "value": value }));
                }),
                bench.then_some(start),
            );
            // Once the interface is up, let WebView2 drop its startup caches.
            if let Some(window) = app.get_webview_window("main") {
                *backend.on_ready.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(move || {
                    memory::trim_after_start(window);
                }));
            }
            let _ = backend.app.set(app.handle().clone());
            app.manage(backend);
            Ok(())
        })
        .on_window_event(|window, event| {
            // Minimized: WebView2 keeps less memory until the window is back.
            if let tauri::WindowEvent::Resized(_) = event {
                if let Some(webview) = window.get_webview_window(window.label()) {
                    memory::set_low(&webview, window.is_minimized().unwrap_or(false));
                }
            }
        })
        .invoke_handler(tauri::generate_handler![ipc::openbot_ipc, ipc::openrust_log])
        .run(tauri::generate_context!());
    if let Err(e) = result {
        attach_console();
        eprintln!("OpenRust: {e}");
        std::process::exit(1);
    }
}

/// WebView2 options for a light process tree: OpenBot's "Use GPU" setting
/// decides the GPU process; Tauri's own defaults are kept. A value the user
/// already set in WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS wins.
fn webview_args(use_gpu: bool) {
    if std::env::var_os("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").is_some() {
        return;
    }
    let mut args = String::from(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --disable-background-networking --disable-component-update",
    );
    if !use_gpu {
        args.push_str(" --disable-gpu");
    }
    // SAFETY: called on the main thread before any other thread exists.
    unsafe { std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", args) };
}

/// A fatal error (for example WebView2 failing to start) shows a dialog with
/// the reason instead of the window silently never appearing.
fn show_fatal_errors() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        #[cfg(windows)]
        {
            let text: Vec<u16> = format!("O OpenRust não conseguiu abrir.

{info}")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let title: Vec<u16> = "OpenRust".encode_utf16().chain(Some(0)).collect();
            unsafe extern "system" {
                fn MessageBoxW(hwnd: *mut core::ffi::c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
            }
            // SAFETY: valid NUL-terminated UTF-16 strings; MB_ICONERROR.
            unsafe { MessageBoxW(core::ptr::null_mut(), text.as_ptr(), title.as_ptr(), 0x10) };
        }
    }));
}

/// Release builds use the GUI subsystem on Windows; reattach to the parent
/// console so CLI flags can still print.
fn attach_console() {
    #[cfg(windows)]
    unsafe {
        unsafe extern "system" {
            fn AttachConsole(pid: u32) -> i32;
        }
        AttachConsole(u32::MAX);
    }
}
