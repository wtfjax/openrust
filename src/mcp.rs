//! `openrust mcp --agent <id>`: a tiny stdio MCP server each agent gets, so
//! agents can list their teammates and message them (agent-to-agent queue).

use crate::store::Store;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

/// `lane` is the task the turn runs in, `turn` its id (both empty for a plain bridge).
pub fn serve(agent_id: &str, lane: Option<&str>, turn: &str) -> i32 {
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
        let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let Some(id) = msg.get("id").cloned() else {
            continue;
        }; // notifications need no reply
        let reply = match handle_turn(
            &store,
            agent_id,
            lane,
            turn,
            msg["method"].as_str().unwrap_or(""),
            &msg["params"],
        ) {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(m) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":m}}),
        };
        if writeln!(out, "{reply}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
    0
}

#[cfg(test)]
pub fn handle(store: &Store, me: &str, method: &str, params: &Value) -> Result<Value, String> {
    handle_turn(store, me, None, "", method, params)
}

pub fn handle_turn(
    store: &Store,
    me: &str,
    lane: Option<&str>,
    turn: &str,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    if let Some(lane) = lane.filter(|id| crate::channels::turns::is_thread_id(id))
        && matches!(method, "tools/list" | "tools/call")
    {
        return crate::channels::history_tool::handle(store, me, lane, turn, method, params);
    }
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
            },
            {
                "name": "search_memories",
                "description": "Search your saved memories. Returns committed entries and their selection revisions. Search terms are words, not query operators.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "minLength": 1, "maxLength": 256},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 10}
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }
            },
            {
                "name": "list_memories",
                "description": "Read a bounded page of your saved memories for review or maintenance. Pass nextCursor as after to continue. Search is usually better for a specific fact.",
                "inputSchema": {
                    "type": "object",
                    "properties": {"after": {"anyOf": [{"type": "string", "minLength": 1, "maxLength": 128}, {"type": "null"}]}},
                    "additionalProperties": false
                }
            },
            {
                "name": "set_memory_inclusion",
                "description": "Stage selection of memories to include in every prompt. Use essential only for facts needed across tasks, and searchable for other facts. Read current revisions with search_memories or list_memories. Changes commit together only after a successful turn, within the prompt budget. User-controlled choices cannot be changed. This never deletes memory text.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "changes": {
                            "type": "array", "minItems": 1, "maxItems": 25,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "memoryId": {"type": "string", "minLength": 1, "maxLength": 128},
                                    "inclusion": {"type": "string", "enum": ["essential", "searchable"]},
                                    "expectedRevision": {"type": "integer", "minimum": 0}
                                },
                                "required": ["memoryId", "inclusion", "expectedRevision"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["changes"],
                    "additionalProperties": false
                }
            },
            {
                "name": "remember",
                "description": "Stage one durable memory for this agent, up to 500 characters. memoryId corrects or merges a saved memory. New entries are searchable unless inclusion is essential. A site, host or URL, shows it on its pages. Commits only if the turn completes.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text": {"type": "string", "minLength": 1, "maxLength": 500},
                        "memoryId": {"type": "string"},
                        "inclusion": {"type": "string", "enum": ["essential", "searchable"]},
                        "site": {"type": "string", "maxLength": 2048}
                    },
                    "required": ["text"]
                }
            },
            {
                "name": "forget_memory",
                "description": "Stage deletion of one saved memory when the user asks you to forget it, or when it is stale or merged into another memory and you need room under the memory limit. The change commits only if the current turn completes.",
                "inputSchema": {
                    "type": "object",
                    "properties": {"memoryId": {"type": "string", "minLength": 1}},
                    "required": ["memoryId"]
                }
            }
        ]}))
        .map(|mut list| {
            if let Some(tools) = list["tools"].as_array_mut() {
                tools.extend(crate::tasks::tool_definitions());
                tools.extend(crate::agent_waits::tool_definitions());
                tools.push(crate::dashboard_tool::definition());
            }
            list
        }),
        "tools/call" => {
            let args = &params["arguments"];
            let name = params["name"].as_str().unwrap_or("");
            if let Some(result) = crate::agent_waits::tool(store, me, lane, turn, name, args) {
                let (text, is_error) = match result {
                    Ok(value) => (value.to_string(), false),
                    Err(error) => (error, true),
                };
                return Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}));
            }
            if let Some(agent) = store.agent(me) {
                static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let call = format!(
                    "{}-{}",
                    std::process::id(),
                    CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                );
                if let Some((text, is_error)) =
                    crate::memories::tool(&store.db(), &agent, &call, name, args)
                {
                    return Ok(
                        json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
                    );
                }
            }
            if let Some((text, is_error)) = crate::tasks::tool(store, me, lane, turn, name, args) {
                return Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}));
            }
            let (text, is_error) = match name {
                "dashboard" => crate::dashboard_tool::call(store, me, args),
                "list_agents" => (list_agents(store, me), false),
                "send_message" => send_message(
                    store,
                    me,
                    args["to"].as_str().unwrap_or(""),
                    args["text"].as_str().unwrap_or(""),
                ),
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
    let sender = store
        .agent(me)
        .map(|a| a.name)
        .unwrap_or_else(|| "agent".into());
    store.enqueue(&target.id, &sender, "agent", text.trim());
    store.add_message(
        me,
        "tool",
        "",
        &format!("› mensagem enviada para {}", target.name),
    );
    (format!("Queued for {}.", target.name), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Agent, new_id, now_ms};

    #[test]
    fn agents_can_message_each_other() {
        let s = Store::memory();
        let mk = |n: &str| Agent {
            id: new_id(),
            name: n.into(),
            provider: "codex".into(),
            workspace: ".".into(),
            created_at: now_ms(),
            ..Default::default()
        };
        let (a, b) = (mk("Ana"), mk("Beto"));
        s.insert_agent(&a).unwrap();
        s.insert_agent(&b).unwrap();
        let list = handle(
            &s,
            &a.id,
            "tools/call",
            &json!({"name":"list_agents","arguments":{}}),
        )
        .unwrap();
        assert!(
            list["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Beto")
        );
        let r = handle(
            &s,
            &a.id,
            "tools/call",
            &json!({"name":"send_message","arguments":{"to":"beto","text":"oi"}}),
        )
        .unwrap();
        assert_eq!(r["isError"], false);
        let q = s.queue(&b.id);
        assert_eq!(
            (
                q[0].author.as_str(),
                q[0].kind.as_str(),
                q[0].content.as_str()
            ),
            ("Ana", "agent", "oi")
        );
        let r = handle(
            &s,
            &a.id,
            "tools/call",
            &json!({"name":"send_message","arguments":{"to":"Ana","text":"x"}}),
        )
        .unwrap();
        assert_eq!(r["isError"], true);
    }
}
