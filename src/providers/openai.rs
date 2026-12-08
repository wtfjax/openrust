//! OpenAI-compatible `/chat/completions` streaming (Ollama, LM Studio, custom endpoints).

use super::{Ev, ProviderDef, TurnInput, TurnResult};
use crate::proc::Cancel;
use serde_json::{Value, json};
use std::io::BufRead;

pub fn endpoint(input_endpoint: &str, d: &ProviderDef) -> String {
    let e = input_endpoint.trim();
    let e = if e.is_empty() { d.default_endpoint } else { e };
    e.trim_end_matches('/').to_string()
}

pub fn build_messages(input: &TurnInput) -> Vec<Value> {
    let agent = input.agent;
    let mut msgs = vec![json!({
        "role": "system",
        "content": format!("{}\n{}", super::system_preamble(agent), agent.instructions.trim()),
    })];
    for m in &input.history {
        let role = match m.role.as_str() {
            "user" | "agent" | crate::tasks::REPORT_KIND => "user",
            "assistant" => "assistant",
            _ => continue,
        };
        msgs.push(json!({"role": role, "content": m.content}));
    }
    msgs.push(json!({"role": "user", "content": input.prompt}));
    msgs
}

pub fn run(
    input: &TurnInput,
    d: &ProviderDef,
    sink: &mut dyn FnMut(Ev),
    cancel: &Cancel,
) -> TurnResult {
    let agent = input.agent;
    let base = endpoint(&agent.endpoint, d);
    let model = agent.model.trim();
    if model.is_empty() {
        return Err("Escolha um modelo nas configurações do agente.".into());
    }
    let body = json!({"model": model, "stream": true, "messages": build_messages(input)});
    let mut req =
        ureq::post(&format!("{base}/chat/completions")).header("Content-Type", "application/json");
    if !agent.api_key.trim().is_empty() {
        req = req.header("Authorization", &format!("Bearer {}", agent.api_key.trim()));
    }
    let resp = req
        .send(body.to_string().as_bytes())
        .map_err(|e| format!("Falha ao chamar {base}: {e}"))?;
    let reader = std::io::BufReader::new(resp.into_body().into_reader());
    let mut text = String::new();
    let mut in_think = false;
    for line in reader.lines() {
        if cancel.is_cancelled() {
            return Err("Cancelado.".into());
        }
        let Ok(line) = line else { break };
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if let Some(err) = v.get("error") {
            return Err(err["message"]
                .as_str()
                .unwrap_or("erro do endpoint")
                .to_string());
        }
        let delta = &v["choices"][0]["delta"];
        if let Some(r) = delta["reasoning_content"]
            .as_str()
            .or(delta["reasoning"].as_str())
        {
            sink(Ev::Thought(r.to_string()));
        }
        if let Some(t) = delta["content"].as_str() {
            // Local reasoning models often inline <think>…</think>.
            let mut rest = t;
            while !rest.is_empty() {
                if in_think {
                    match rest.find("</think>") {
                        Some(i) => {
                            sink(Ev::Thought(rest[..i].to_string()));
                            rest = &rest[i + 8..];
                            in_think = false;
                        }
                        None => {
                            sink(Ev::Thought(rest.to_string()));
                            rest = "";
                        }
                    }
                } else {
                    match rest.find("<think>") {
                        Some(i) => {
                            let before = &rest[..i];
                            text.push_str(before);
                            sink(Ev::Text(before.to_string()));
                            rest = &rest[i + 7..];
                            in_think = true;
                        }
                        None => {
                            text.push_str(rest);
                            sink(Ev::Text(rest.to_string()));
                            rest = "";
                        }
                    }
                }
            }
        }
    }
    Ok(text.trim_start().to_string())
}

/// Lists model ids from `GET {base}/models` (fast probe for local servers).
pub fn list_models(base: &str, timeout_ms: u64) -> Option<Vec<String>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_millis(timeout_ms)))
        .build()
        .into();
    let resp = agent
        .get(&format!("{}/models", base.trim_end_matches('/')))
        .call()
        .ok()?;
    let body = resp.into_body().read_to_string().ok()?;
    let v: Value = serde_json::from_str(&body).ok()?;
    Some(
        v["data"]
            .as_array()?
            .iter()
            .filter_map(|m| m["id"].as_str().map(String::from))
            .collect(),
    )
}
