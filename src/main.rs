//! OpenRust — unofficial Rust port of OpenBot, a local-first multi-agent
//! desktop workspace. Noncommercial use only (PolyForm Noncommercial 1.0.0).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod cli;
mod detect;
mod i18n;
mod mcp;
mod paths;
mod png;
mod proc;
mod providers;
mod runtime;
mod store;

use std::sync::Arc;
use std::time::Instant;

fn main() {
    let start = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();

    // `openrust mcp --agent <id>`: stdio MCP bridge for agents.
    if args.first().map(String::as_str) == Some("mcp") {
        let agent = args
            .iter()
            .position(|a| a == "--agent")
            .and_then(|i| args.get(i + 1))
            .cloned()
            .unwrap_or_default();
        std::process::exit(mcp::serve(&agent));
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        attach_console();
        println!("openrust {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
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
                 openrust --bench-startup      mede o tempo até o primeiro quadro",
                env!("CARGO_PKG_VERSION")
            );
            return;
        }
        _ => {}
    }
    let bench = args.iter().any(|a| a == "--bench-startup");
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let shot = flag("--screenshot").map(|p| app::Shot {
        path: p.into(),
        view: flag("--view").unwrap_or_default(),
        requested: false,
    });
    if bench || shot.is_some() {
        attach_console();
    }

    paths::ensure_layout();
    let store = match store::Store::open(&paths::database()) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            attach_console();
            eprintln!("OpenRust: não foi possível abrir o banco de dados: {e}");
            std::process::exit(1);
        }
    };

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("OpenRust")
            .with_app_id("openrust")
            .with_inner_size([1120.0, 740.0])
            .with_min_inner_size([640.0, 420.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "OpenRust",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, store, bench.then_some(start), shot)))),
    );
    if let Err(e) = result {
        attach_console();
        eprintln!("OpenRust: {e}");
        std::process::exit(1);
    }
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
