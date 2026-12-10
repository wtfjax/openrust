//! OpenRust — unofficial Rust port of OpenBot. OpenBot's original interface
//! runs in the system webview (Tauri); the Electron main process and the Node
//! backend are replaced by this Rust binary. Noncommercial use only
//! (PolyForm Noncommercial 1.0.0).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod acp_registry;
mod agent_admin;
mod agent_analytics;
#[cfg(windows)]
mod agent_dock;
#[cfg(windows)]
mod agent_dock_displays;
#[cfg(windows)]
mod agent_dock_drag;
#[cfg(windows)]
mod agent_dock_layout;
mod agent_duplicate;
mod agent_folders;
mod agent_import;
mod agent_instructions;
mod agent_profile;
mod agent_settings;
mod agent_side_requests;
mod agent_templates;
mod agent_waits;
mod app_channels;
mod app_local;
mod app_quit;
mod attachments;
mod attention;
mod background_processes;
mod browser_profiles;
#[cfg(windows)]
mod browser_runtime;
mod central_account;
mod channel_memories;
mod channels;
mod cli;
mod context;
mod conversation_reads;
mod custom_agents;
mod custom_providers;
mod dashboard;
mod dashboard_chart;
mod dashboard_command;
mod dashboard_refresh;
mod dashboard_tool;
mod deep_links;
mod desktop_notifications;
mod detect;
#[cfg(windows)]
mod dynamic_island;
#[cfg(windows)]
mod dynamic_island_actions;
#[cfg(windows)]
mod dynamic_island_input;
#[cfg(windows)]
mod dynamic_island_presentation;
#[cfg(windows)]
mod dynamic_island_windows_input;
mod external_links;
mod host_identity;
mod host_settings;
mod idle_restart;
mod installed_cli;
mod instance_transfer;
mod ipc;
mod js;
#[cfg(windows)]
mod keep_awake;
mod library_folders;
mod local_avatar;
mod local_profile;
mod machine_metrics;
mod maintenance;
mod marketplace;
mod mcp;
mod mcp_probe;
mod mcp_servers;
mod memories;
mod memory;
mod message_links;
mod message_marks;
mod messaging;
mod model_visibility;
mod notification_delivery;
mod notification_redaction;
mod notification_rules;
mod ob;
#[cfg(windows)]
mod overlay_actions;
mod paths;
mod personality;
mod ported;
mod prefs;
mod proc;
mod provider_admin;
mod provider_detection;
mod provider_runtimes;
mod provider_use;
mod providers;
mod queue_controls;
mod routine_feed;
mod routines;
mod runtime;
mod schedule;
mod secondary_windows;
mod secret;
mod server_admin;
mod shared_tables;
mod sidebar;
mod sidebar_layout;
mod skills;
mod status;
mod storage;
mod store;
mod tasks;
mod team_host;
mod terminal;
mod timezone;
mod tray;
mod turn_state;
mod updates;
mod usage;
mod usage_limits;
mod vault;
mod voice_preferences;
mod voice_server;
#[cfg(windows)]
mod windows_notifications;
mod workflow_answers;
mod workflow_exports;
mod workflow_folders;
mod workflow_github;
mod workflow_graph;
mod workflow_runs;
mod workflow_webhook_http;
mod workflow_webhooks;
mod workflows;
mod workspace_files;

use std::sync::Arc;
use std::time::Instant;
use tauri::{Emitter, Manager};

fn main() {
    let start = Instant::now();
    let mut env = tauri::Env::default();
    let args: Vec<String> = env
        .args_os
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        Some("mcp-configured-stdio") => {
            std::process::exit(mcp_servers::relay_stdio(rest));
        }
        Some("mcp") => {
            let value = |name: &str| {
                args.iter()
                    .position(|a| a == name)
                    .and_then(|i| args.get(i + 1))
                    .cloned()
            };
            let agent = value("--agent").unwrap_or_default();
            let lane = value("--lane");
            let turn = value("--turn").unwrap_or_default();
            std::process::exit(mcp::serve(&agent, lane.as_deref(), &turn));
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
        Some("discord-configure") => {
            attach_console();
            match messaging::configure_cli(rest) {
                Ok(()) => println!("Discord access settings are ready."),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
            return;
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
                 openrust discord-configure ID prepara os cargos do Discord (token de bot via stdin)\n\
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
    let links = deep_links::Links::default();
    links.receive(args.iter().map(String::as_str), |_| false);
    // An OS activation is consumed once, including across an idle restart.
    deep_links::retain_restart_args(&mut env.args_os);
    let result = tauri::Builder::default()
        .manage(env)
        .manage(links)
        // The process that owns the instance lock is the only desktop launch that opens storage.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            receive_deep_links(app, args.iter().skip(1).map(String::as_str));
            tray::show_or_reopen_window(app);
        }))
        .plugin(
            tauri::plugin::Builder::<_, ()>::new("openrust-storage")
                .setup(move |app, _| {
                    paths::ensure_layout();
                    let store = store::Store::open(&paths::database()).map_err(|error| {
                        std::io::Error::other(format!(
                            "não foi possível abrir o banco de dados: {error}"
                        ))
                    })?;
                    if bench {
                        ipc::bench_line(&format!(
                            "{:>6} ms  database open",
                            start.elapsed().as_millis()
                        ));
                    }
                    #[cfg(windows)]
                    webview_args(prefs::use_gpu_at_start(&store));
                    app.manage(Arc::new(store));
                    Ok(())
                })
                .build(),
        )
        .plugin(dashboard_refresh::plugin())
        // Agent, channel, server and local profile pictures (OpenBot's `openbot-avatar:` protocol).
        .register_uri_scheme_protocol("openbot-avatar", |ctx, request| {
            let store = ctx.app_handle().state::<Arc<store::Store>>();
            let uri = request.uri().to_string();
            let (status, mime, body) = host_identity::serve_logo(&store, &uri)
                .or_else(|| local_profile::serve_avatar(&store, &uri))
                .or_else(|| channels::serve_image(&store, &uri))
                .unwrap_or_else(|| agent_duplicate::serve(&store, &uri));
            let mut response = tauri::http::Response::builder()
                .status(status)
                .header("X-Content-Type-Options", "nosniff");
            if let Some(mime) = mime {
                response = response
                    .header("Content-Type", mime)
                    .header("Cache-Control", "private, max-age=31536000, immutable");
            }
            response.body(body).unwrap_or_default()
        })
        // File preview pages (OpenBot's `openbot-visual:` protocol).
        .register_uri_scheme_protocol("openbot-visual", |ctx, request| {
            let store = ctx.app_handle().state::<Arc<store::Store>>();
            let served = workspace_files::serve(
                &store,
                request.method().as_str(),
                &request.uri().to_string(),
            );
            let mut response = tauri::http::Response::builder().status(served.status);
            for (name, value) in served.headers {
                response = response.header(name, value);
            }
            response.body(served.body).unwrap_or_default()
        })
        // Chat attachments (OpenBot's `openbot-attachment:` protocol).
        .register_uri_scheme_protocol("openbot-attachment", |ctx, request| {
            let store = ctx.app_handle().state::<Arc<store::Store>>();
            let range = request.headers().get("Range").and_then(|v| v.to_str().ok());
            let served = attachments::serve(&store, &request.uri().to_string(), range);
            let mut response = tauri::http::Response::builder().status(served.status);
            for (name, value) in served.headers {
                response = response.header(name, value);
            }
            response.body(served.body).unwrap_or_default()
        })
        .setup(move |app| {
            if bench {
                ipc::bench_line(&format!(
                    "{:>6} ms  window ready (WebView2 started)",
                    start.elapsed().as_millis()
                ));
            }
            let handle = app.handle().clone();
            let store = app.state::<Arc<store::Store>>().inner().clone();
            prefs::frame_theme(&handle, &prefs::appearance_at_start(&store));
            let emitter = handle.clone();
            let backend = ipc::Backend::start(
                store,
                Arc::new(move |channel: &str, value: serde_json::Value| {
                    #[cfg(windows)]
                    browser_runtime::dock_preference_changed(&emitter, channel, &value);
                    #[cfg(windows)]
                    if browser_runtime::emit_private_browser_state(&emitter, channel, &value) {
                        return;
                    }
                    let payload = serde_json::json!({ "channel": channel, "value": value });
                    if channel.starts_with("terminal:") {
                        let _ = emitter.emit_to(
                            tauri::EventTarget::webview("main"),
                            "openrust-terminal",
                            payload,
                        );
                    } else if channel == "auth:event" || vault::owns_channel(channel) {
                        let _ = emitter.emit_to(
                            tauri::EventTarget::webview("main"),
                            "openbot-ipc",
                            payload,
                        );
                    } else {
                        let _ = emitter.emit("openbot-ipc", payload);
                    }
                }),
                bench.then_some(start),
            );
            // Once the interface is up, let WebView2 drop its startup caches.
            if let Some(window) = app.get_webview_window("main") {
                *backend.on_ready.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(Box::new(move || {
                        memory::trim_after_start(window);
                    }));
            }
            let _ = backend.app.set(app.handle().clone());
            let _ = backend
                .ob
                .desktop_notifications
                .set(desktop_notifications::connect(
                    app.handle().clone(),
                    backend.store.clone(),
                ));
            #[cfg(windows)]
            browser_runtime::restore(&handle, &backend.ob);
            #[cfg(windows)]
            backend.sync_keep_awake(prefs::keep_awake_at_start(&backend.store));
            app.manage(backend.clone());
            tray::sync(&backend);
            idle_restart::start(backend.clone());
            #[cfg(target_os = "macos")]
            if let Err(error) = app_quit::install_mac_menu(app.handle(), &backend) {
                backend.log(&format!("quit menu: {error}"));
            }
            Ok(())
        })
        .on_page_load(|webview, load| {
            if load.event() == tauri::webview::PageLoadEvent::Started
                && webview.label() == "main"
                && let Some(links) = webview.app_handle().try_state::<deep_links::Links>()
            {
                links.page_loading();
            }
            #[cfg(windows)]
            if load.event() == tauri::webview::PageLoadEvent::Started {
                if webview.label() == "main" {
                    browser_runtime::main_page_loading(webview.app_handle());
                    agent_dock::main_loading(webview.app_handle());
                } else if webview.label().starts_with(agent_dock::PREFIX) {
                    agent_dock::refresh_input(webview.app_handle(), webview.label(), true);
                } else if webview
                    .label()
                    .starts_with(dynamic_island_presentation::OVERLAY_PREFIX)
                {
                    dynamic_island::reload_input(webview.app_handle(), webview.label());
                } else {
                    browser_runtime::secondary_page_loading(webview.label());
                }
            }
        })
        .on_window_event(|window, event| {
            #[cfg(windows)]
            browser_runtime::on_window_event(window, event);
            #[cfg(windows)]
            if window.label().starts_with(agent_dock::PREFIX)
                && matches!(event, tauri::WindowEvent::ScaleFactorChanged { .. })
            {
                agent_dock::refresh_input(window.app_handle(), window.label(), false);
            }
            #[cfg(windows)]
            if window.label() == "main"
                && matches!(
                    event,
                    tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_)
                )
            {
                agent_dock::follow_main(window.app_handle());
            }
            #[cfg(windows)]
            if window
                .label()
                .starts_with(dynamic_island_presentation::OVERLAY_PREFIX)
                && matches!(event, tauri::WindowEvent::ScaleFactorChanged { .. })
            {
                dynamic_island::refresh_input(window.app_handle(), window.label());
            }
            if matches!(event, tauri::WindowEvent::Destroyed) {
                let app = window.app_handle();
                if let Some(backend) = app.try_state::<Arc<ipc::Backend>>() {
                    #[cfg(windows)]
                    backend.agent_dock.destroyed(app, window.label());
                    #[cfg(windows)]
                    backend.dynamic_island.destroyed(app, window.label());
                    backend.secondary_windows.destroyed(app, window.label());
                }
                #[cfg(windows)]
                if window.label() == "main" {
                    browser_runtime::close_all();
                    if let Some(backend) = app.try_state::<Arc<ipc::Backend>>() {
                        backend.ob.terminals.shutdown();
                    }
                }
            }
            if window.label() == "main"
                && let tauri::WindowEvent::CloseRequested { api, .. } = event
            {
                app_quit::close_main(window, api);
            }
            // Minimized: WebView2 keeps less memory until the window is back.
            if let tauri::WindowEvent::Resized(_) = event {
                if let Some(webview) = window.get_webview_window(window.label()) {
                    memory::set_low(&webview, window.is_minimized().unwrap_or(false));
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            ipc::openbot_ipc,
            ipc::openrust_log,
            secondary_windows::close_secondary_window,
            app_quit::quit_shortcut
        ])
        .build(tauri::generate_context!())
        .map(|app| {
            app.run(|handle, event| {
                #[cfg(target_os = "macos")]
                if let tauri::RunEvent::Opened { urls } = &event
                    && receive_deep_links(handle, urls.iter().map(url::Url::as_str))
                {
                    tray::show_or_reopen_window(handle);
                }
                if matches!(event, tauri::RunEvent::Exit)
                    && let Some(backend) = handle.try_state::<Arc<ipc::Backend>>()
                {
                    #[cfg(windows)]
                    backend.keep_awake.shutdown();
                    backend.side_runs.shutdown();
                    #[cfg(windows)]
                    backend.ob.terminals.shutdown();
                }
                app_quit::app_event(handle, event);
            });
        });
    if let Err(e) = result {
        attach_console();
        eprintln!("OpenRust: {e}");
        std::process::exit(1);
    }
}

fn receive_deep_links<'a>(app: &tauri::AppHandle, urls: impl IntoIterator<Item = &'a str>) -> bool {
    let Some(links) = app.try_state::<deep_links::Links>() else {
        return false;
    };
    links.receive(urls, |link| {
        app.get_webview_window("main").is_some_and(|window| {
            window
                .url()
                .is_ok_and(|url| ipc::main_document_url_allowed(app, &url))
                && app
                    .emit_to(
                        tauri::EventTarget::webview("main"),
                        "openbot-ipc",
                        link.event(),
                    )
                    .is_ok()
        })
    })
}

/// WebView2 options for a light process tree: OpenBot's "Use GPU" setting
/// decides the GPU process; Tauri's own defaults are kept. A value the user
/// already set in WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS wins.
#[cfg(windows)]
fn webview_args(use_gpu: bool) {
    if std::env::var_os("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").is_some() {
        return;
    }
    // Network and audio run inside WebView2's browser process instead of their own
    // processes (8 -> 5 processes, about 30 MB less), and so does the GPU process when
    // the GPU is off. Chromium keeps only the last --disable-features, so it is one list.
    let mut args = String::from(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,AudioServiceOutOfProcess \
         --enable-features=NetworkServiceInProcess,NetworkServiceInProcess2 \
         --disable-background-networking --disable-component-update",
    );
    if !use_gpu {
        args.push_str(" --disable-gpu --in-process-gpu");
    }
    // SAFETY: Windows supports concurrent environment access. No WebView2 window exists yet.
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
            let text: Vec<u16> = format!(
                "O OpenRust não conseguiu abrir.

{info}"
            )
            .encode_utf16()
            .chain(Some(0))
            .collect();
            let title: Vec<u16> = "OpenRust".encode_utf16().chain(Some(0)).collect();
            unsafe extern "system" {
                fn MessageBoxW(
                    hwnd: *mut core::ffi::c_void,
                    text: *const u16,
                    caption: *const u16,
                    kind: u32,
                ) -> i32;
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
