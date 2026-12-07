//! `openrust mcp --agent <id>`: a tiny stdio MCP server each agent gets, so
//! agents can list their teammates and message them (agent-to-agent queue).

use crate::store::Store;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

pub fn serve(agent_id: &str) -> i32 {
    let store = match Store::open(&crate::paths::database()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("openrust mcp: cannot open database: {e}");
            return 1;
        }
    };
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else { continue };
        let Some(id) = msg.get("id").cloned() else { continue }; // notifications need no reply
        let reply = match handle(&store, agent_id, msg["method"].as_str().unwrap_or(""), &msg["params"]) {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(m) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":m}}),
        };
        if writeln!(out, "{reply}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
    0
}

pub fn handle(store: &Store, me: &str, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "openrust", "version": env!("CARGO_PKG_VERSION")}
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": [
            {
                "name": "list_agents",
                "description": "List the other OpenRust agents (teammates) you can message, with their provider and queue size.",
                "inputSchema": {"type": "object", "properties": {}}
            },
            {
                "name": "send_message",
                "description": "Send a message to another OpenRust agent. It is queued (FIFO) and the agent answers in its own conversation; it can reply to you with send_message.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "to": {"type": "string", "description": "Agent name or id"},
                        "text": {"type": "string", "description": "Message text"}
                    },
                    "required": ["to", "text"]
                }
            }
        ]})),
        "tools/call" => {
            let args = &params["arguments"];
            let (text, is_error) = match params["name"].as_str().unwrap_or("") {
                "list_agents" => (list_agents(store, me), false),
                "send_message" => send_message(store, me, args["to"].as_str().unwrap_or(""), args["text"].as_str().unwrap_or("")),
                other => (format!("Unknown tool: {other}"), true),
            };
            Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
        }
        _ => Err(format!("Method not found: {method}")),
    }
}

fn list_agents(store: &Store, me: &str) -> String {
    let counts = store.pending_counts();
    let lines: Vec<String> = store
        .agents()
        .into_iter()
        .filter(|a| a.id != me)
        .map(|a| {
            format!(
                "- {} (id {}, {}{}, {} queued)",
                a.name,
                a.id,
                crate::providers::label(&a.provider),
                if a.paused { ", paused" } else { "" },
                counts.get(&a.id).copied().unwrap_or(0)
            )
        })
        .collect();
    if lines.is_empty() {
        "You are the only agent.".into()
    } else {
        lines.join("\n")
    }
}

fn send_message(store: &Store, me: &str, to: &str, text: &str) -> (String, bool) {
    if text.trim().is_empty() {
        return ("Message text is empty.".into(), true);
    }
    let Some(target) = store.agent_by_name(to) else {
        return (format!("No agent named \"{to}\". Use list_agents."), true);
    };
    if target.id == me {
        return ("You cannot message yourself.".into(), true);
    }
    let sender = store.agent(me).map(|a| a.name).unwrap_or_else(|| "agent".into());
    store.enqueue(&target.id, &sender, "agent", text.trim());
    store.add_message(me, "tool", "", &format!("› mensagem enviada para {}", target.name));
    (format!("Queued for {}.", target.name), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Agent, new_id, now_ms};

    #[test]
    fn agents_can_message_each_other() {
        let s = Store::memory();
        let mk = |n: &str| Agent { id: new_id(), name: n.into(), provider: "codex".into(), workspace: ".".into(), created_at: now_ms(), ..Default::default() };
        let (a, b) = (mk("Ana"), mk("Beto"));
        s.insert_agent(&a).unwrap();
        s.insert_agent(&b).unwrap();
        let list = handle(&s, &a.id, "tools/call", &json!({"name":"list_agents","arguments":{}})).unwrap();
        assert!(list["content"][0]["text"].as_str().unwrap().contains("Beto"));
        let r = handle(&s, &a.id, "tools/call", &json!({"name":"send_message","arguments":{"to":"beto","text":"oi"}})).unwrap();
        assert_eq!(r["isError"], false);
        let q = s.queue(&b.id);
        assert_eq!((q[0].author.as_str(), q[0].kind.as_str(), q[0].content.as_str()), ("Ana", "agent", "oi"));
        let r = handle(&s, &a.id, "tools/call", &json!({"name":"send_message","arguments":{"to":"Ana","text":"x"}})).unwrap();
        assert_eq!(r["isError"], true);
    }
}
