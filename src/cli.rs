//! Headless commands: `openrust ask`, `openrust agents`, `openrust send`.

use crate::proc::Cancel;
use crate::providers::{self, Ev, TurnInput};
use crate::store::{Agent, Store, new_id, now_ms};
use std::io::Write;

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn positional(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
        } else if a.starts_with("--") {
            skip = true;
        } else {
            out.push(a.clone());
        }
    }
    out
}

/// `openrust ask [--agent NAME | --provider ID] [--model M] PROMPT…`
/// Runs one turn in the terminal, streaming the answer.
pub fn ask(args: &[String]) -> i32 {
    let store = Store::open(&crate::paths::database())
        .ok()
        .map(std::sync::Arc::new);
    if let Some(s) = &store {
        crate::host_settings::load(s);
    }
    let prompt = positional(args).join(" ");
    if prompt.trim().is_empty() {
        eprintln!("uso: openrust ask [--agent NOME | --provider ID] [--model MODELO] PERGUNTA");
        return 2;
    }
    let mut agent = match (flag(args, "--agent"), &store) {
        (Some(name), Some(s)) => match s.agent_by_name(&name) {
            Some(a) => a,
            None => {
                eprintln!("agente não encontrado: {name}");
                return 2;
            }
        },
        _ => {
            let id = new_id();
            Agent {
                name: "OpenRust CLI".into(),
                provider: flag(args, "--provider").unwrap_or_else(|| "claude".into()),
                workspace: std::env::temp_dir()
                    .join("openrust-ask")
                    .join(&id)
                    .to_string_lossy()
                    .into_owned(),
                id,
                created_at: now_ms(),
                ..Default::default()
            }
        }
    };
    if let Some(m) = flag(args, "--model") {
        agent.model = m;
    }
    if let Some(e) = flag(args, "--endpoint") {
        agent.endpoint = e;
    }
    let persistent = store.as_ref().is_some_and(|s| s.agent(&agent.id).is_some());
    let history = if persistent {
        store.as_ref().unwrap().messages(&agent.id, 40)
    } else {
        Vec::new()
    };
    let input = TurnInput {
        agent: &agent,
        store: store.as_deref(),
        prompt: prompt.clone(),
        history,
        mcp_exe: persistent.then(|| std::env::current_exe().ok()).flatten(),
        attachments: Vec::new(),
        lane: None,
        turn_id: String::new(),
        compact: false,
        text_only: false,
    };
    let mut out = std::io::stdout();
    let mut last_session = None;
    let mut sink = |ev: Ev| {
        match ev {
            Ev::Text(t) => {
                let _ = write!(out, "{t}");
            }
            Ev::Tool(t) => {
                let _ = writeln!(out, "\n› {t}");
            }
            Ev::Note(n) => {
                let _ = writeln!(out, "\n· {n}");
            }
            Ev::Thought(_)
            | Ev::Context { .. }
            | Ev::Compaction { .. }
            | Ev::ClaudeCacheWrite { .. } => {}
            Ev::Session(s) => last_session = Some(s),
            Ev::UsageLimit(_) => {
                let _ = writeln!(out, "\n· {}", crate::usage_limits::USAGE_LIMIT_TEXT);
            }
        }
        let _ = out.flush();
    };
    let result = providers::run_turn(&input, &mut sink, &Cancel::default());
    println!();
    if persistent {
        let s = store.as_ref().unwrap();
        if let Some(sid) = &last_session {
            s.set_session(&agent.id, Some(sid));
        }
        s.add_message(&agent.id, "user", "Você", &prompt);
        match &result {
            Ok(t) if !t.trim().is_empty() => {
                s.add_message(&agent.id, "assistant", &agent.name, t.trim());
            }
            Err(e) => {
                s.add_message(&agent.id, "error", "", e);
            }
            _ => {}
        }
    }
    match result {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("erro: {e}");
            1
        }
    }
}

/// `openrust new NAME [--provider ID] [--model M] [--instructions TEXT]` — creates an agent.
pub fn new_agent(args: &[String]) -> i32 {
    let name = positional(args).join(" ");
    if name.trim().is_empty() {
        eprintln!("uso: openrust new NOME [--provider ID] [--model M] [--instructions TEXTO]");
        return 2;
    }
    let Ok(store) = Store::open(&crate::paths::database()) else {
        return 1;
    };
    let id = new_id();
    let provider = flag(args, "--provider").unwrap_or_else(|| "claude".into());
    if !providers::PROVIDERS.iter().any(|p| p.id == provider) {
        eprintln!("provedor desconhecido: {provider}");
        return 2;
    }
    let agent = Agent {
        name: name.trim().into(),
        provider,
        model: flag(args, "--model").unwrap_or_default(),
        instructions: flag(args, "--instructions").unwrap_or_default(),
        workspace: crate::paths::agent_workspace(&id)
            .to_string_lossy()
            .into_owned(),
        id,
        created_at: now_ms(),
        ..Default::default()
    };
    let _ = std::fs::create_dir_all(&agent.workspace);
    if store.insert_agent(&agent).is_err() {
        return 1;
    }
    providers::write_instruction_files(&agent);
    println!("{}\t{}", agent.name, agent.id);
    0
}

/// `openrust agents` — lists agents.
pub fn agents() -> i32 {
    let Ok(store) = Store::open(&crate::paths::database()) else {
        return 1;
    };
    let counts = store.pending_counts();
    for a in store.agents() {
        println!(
            "{}\t{}\t{}\t{} na fila",
            a.name,
            providers::label(&a.provider),
            a.id,
            counts.get(&a.id).copied().unwrap_or(0)
        );
    }
    0
}

/// `openrust send AGENT MESSAGE…` — queues a message for the app to process.
pub fn send(args: &[String]) -> i32 {
    let pos = positional(args);
    let Some((name, rest)) = pos.split_first() else {
        eprintln!("uso: openrust send AGENTE MENSAGEM");
        return 2;
    };
    let Ok(store) = Store::open(&crate::paths::database()) else {
        return 1;
    };
    let Some(agent) = store.agent_by_name(name) else {
        eprintln!("agente não encontrado: {name}");
        return 2;
    };
    store.enqueue(&agent.id, "Você", "user", &rest.join(" "));
    println!("Na fila de {}.", agent.name);
    0
}
