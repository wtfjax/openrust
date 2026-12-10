use crate::{
    dynamic_island_presentation::{Sender, short, valid_request_id},
    overlay_actions::{self, Message, Recipient},
};
use serde_json::{Value, json};

// coverage-partial: dynamic-island:perform-action — navega e executa ações críticas locais; faltam servidores remotos.
pub(crate) const PERFORM: &str = "dynamic-island:perform-action";
// coverage-partial: dynamic-island:action — emite navegação e resolução de pedidos locais; faltam servidores remotos.
pub(crate) const ACTION: &str = "dynamic-island:action";
// coverage-partial: dynamic-island:open-browser-takeover — abre abas locais vinculadas ao agente; faltam abas remotas.
pub(crate) const OPEN_BROWSER: &str = "dynamic-island:open-browser-takeover";
const INVALID: &str = "Dynamic Island action is invalid.";
const UNAVAILABLE: &str = "This Dynamic Island action is unavailable.";
const STALE: &str = "The Dynamic Island target is no longer available.";

pub(crate) struct LocalAction {
    reveal_main: bool,
    event: Option<Value>,
    pub(crate) critical: Option<CriticalAction>,
}

pub(crate) enum CriticalAction {
    Send(Message),
    Stop { agent: String, turn: String },
    Respond(Value),
}

impl CriticalAction {
    pub(crate) fn is_response(&self) -> bool {
        matches!(self, Self::Respond(_))
    }
}

impl LocalAction {
    pub(crate) fn validate_browser_tab(
        &self,
        exists: impl FnOnce(&str, &str) -> bool,
    ) -> Result<(), String> {
        if let Some(event) = self.event.as_ref()
            && event["type"] == "open-browser-takeover"
            && !event["agentId"]
                .as_str()
                .zip(event["tabId"].as_str())
                .is_some_and(|(agent, tab)| exists(agent, tab))
        {
            return Err(STALE.into());
        }
        Ok(())
    }

    pub(crate) fn dispatch(
        self,
        show_main: impl FnOnce(),
        send: impl FnOnce(&Value) -> Result<(), String>,
    ) -> Result<Value, String> {
        if self.reveal_main {
            show_main();
        }
        if let Some(payload) = self.event {
            send(&payload)?;
        }
        Ok(Value::Null)
    }
}

pub(crate) fn browser_takeover(
    input: &Value,
    may_open_tab: impl FnOnce(&str, &str) -> bool,
) -> Result<LocalAction, String> {
    let field = |key| {
        input[key]
            .as_str()
            .filter(|text| !text.is_empty() && text.encode_utf16().count() <= 160)
            .ok_or(INVALID)
    };
    let (server, agent, tab) = (field("serverId")?, field("agentId")?, field("tabId")?);
    if server != "local" || !may_open_tab(agent, tab) {
        return Err(STALE.into());
    }
    Ok(LocalAction {
        reveal_main: true,
        critical: None,
        event: Some(json!({
            "type": "open-browser-takeover",
            "serverId": server,
            "agentId": agent,
            "tabId": tab,
        })),
    })
}

pub(crate) fn plan(
    sender: Sender,
    input: &Value,
    presentation: &Value,
    local_agent_exists: impl FnOnce(&str) -> bool,
) -> Result<LocalAction, String> {
    if sender != Sender::Overlay {
        return Err(UNAVAILABLE.into());
    }
    let kind = input["type"].as_str().ok_or(INVALID)?;
    if kind == "open-app" {
        return Ok(LocalAction {
            reveal_main: true,
            event: None,
            critical: None,
        });
    }
    if !short(&input["serverId"], 160) || !short(&input["agentId"], 160) {
        return Err(INVALID.into());
    }
    let agent = input["agentId"].as_str().ok_or(INVALID)?;
    if input["serverId"] != "local" || presentation["serverId"] != "local" {
        return Err(UNAVAILABLE.into());
    }

    let mode = presentation["mode"].as_str().unwrap_or("");
    let item = &presentation["item"];
    let matches_agent = |row: &Value| row["agent"]["id"] == agent;
    if kind == "open-browser-takeover" {
        return browser_takeover(input, |agent, _| {
            mode == "takeover" && matches_agent(item) && local_agent_exists(agent)
        });
    }
    if matches!(
        kind,
        "send-message" | "stop-agent" | "answer-prompt" | "respond-approval"
    ) {
        let critical = critical_action(kind, agent, input, presentation)?;
        if !local_agent_exists(agent) {
            return Err(STALE.into());
        }
        return Ok(LocalAction {
            reveal_main: false,
            event: None,
            critical: Some(critical),
        });
    }
    let target_field = match kind {
        "open-agent" => {
            if mode != "working"
                || !presentation["working"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(matches_agent))
            {
                return Err(STALE.into());
            }
            None
        }
        "open-message" => {
            let message = &presentation["message"];
            check_target(
                input,
                message,
                "messageId",
                |value| short(value, 160),
                mode == "message" && matches_agent(message),
            )?;
            Some("messageId")
        }
        "review-attention" => {
            check_target(
                input,
                item,
                "requestId",
                valid_request_id,
                matches!(mode, "question" | "approval" | "takeover") && matches_agent(item),
            )?;
            Some("requestId")
        }
        "open-failure" | "dismiss-failure" => {
            check_target(
                input,
                item,
                "turnId",
                |value| short(value, 160),
                mode == "failed" && matches_agent(item),
            )?;
            Some("turnId")
        }
        _ => return Err(UNAVAILABLE.into()),
    };
    if !local_agent_exists(agent) {
        return Err(STALE.into());
    }
    let mut event = json!({"type": kind, "serverId": "local", "agentId": agent});
    if let Some(field) = target_field {
        event[field] = input[field].clone();
    }
    Ok(LocalAction {
        reveal_main: kind != "dismiss-failure",
        event: Some(event),
        critical: None,
    })
}

fn critical_action(
    kind: &str,
    agent: &str,
    input: &Value,
    presentation: &Value,
) -> Result<CriticalAction, String> {
    let mode = presentation["mode"].as_str().unwrap_or("");
    let item = &presentation["item"];
    match kind {
        "send-message" => {
            if mode != "message" || presentation["message"]["agent"]["id"] != agent {
                return Err(STALE.into());
            }
            let message =
                json!({ "text": input["text"], "clientMessageId": input["clientMessageId"] });
            Ok(CriticalAction::Send(Message::parse(
                &message,
                Recipient::Agent,
                agent,
                false,
                20_000,
            )?))
        }
        "stop-agent" => {
            let turn = input["turnId"]
                .as_str()
                .filter(|_| short(&input["turnId"], 160))
                .ok_or(INVALID)?;
            if mode != "working"
                || !presentation["working"].as_array().is_some_and(|rows| {
                    rows.iter()
                        .any(|row| row["agent"]["id"] == agent && row["turnId"] == turn)
                })
            {
                return Err(STALE.into());
            }
            Ok(CriticalAction::Stop {
                agent: agent.into(),
                turn: turn.into(),
            })
        }
        "answer-prompt" | "respond-approval" => {
            let expected_mode = if kind == "answer-prompt" {
                "question"
            } else {
                "approval"
            };
            check_target(
                input,
                item,
                "requestId",
                valid_request_id,
                mode == expected_mode && item["agent"]["id"] == agent,
            )?;
            let mut event = json!({
                "type": kind, "serverId": "local", "agentId": agent, "requestId": input["requestId"],
            });
            if kind == "answer-prompt" {
                let answers = &input["answers"];
                if !overlay_actions::valid_answers(answers, true)
                    || !item["questions"].as_array().is_some_and(|questions| {
                        questions.len() == answers.as_object().map_or(0, |value| value.len())
                            && questions.iter().all(|q| {
                                q["isSecret"] == false
                                    && q["id"].as_str().is_some_and(|id| answers.get(id).is_some())
                            })
                    })
                {
                    return Err(INVALID.into());
                }
                event["answers"] = answers.clone();
            } else {
                let decision = input["decision"]
                    .as_str()
                    .filter(|value| matches!(*value, "accept" | "decline"))
                    .ok_or(INVALID)?;
                if decision == "accept" && item["truncated"] != false {
                    return Err(UNAVAILABLE.into());
                }
                event["decision"] = json!(decision);
            }
            Ok(CriticalAction::Respond(event))
        }
        _ => Err(UNAVAILABLE.into()),
    }
}

fn check_target(
    input: &Value,
    presented: &Value,
    field: &str,
    well_formed: impl FnOnce(&Value) -> bool,
    matches_agent_and_mode: bool,
) -> Result<(), String> {
    let id = &input[field];
    if !well_formed(id) {
        return Err(INVALID.into());
    }
    if !matches_agent_and_mode || id != &presented[field] {
        return Err(STALE.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn actions() -> Vec<Value> {
        serde_json::from_str(include_str!(
            "../tests/fixtures/dynamic-island-actions.json"
        ))
        .unwrap()
    }

    fn presentation(action: &Value) -> Value {
        let agent = json!({"id":"agent-1"});
        match action["type"].as_str().unwrap() {
            "open-app" => json!({"serverId":"local","mode":"idle"}),
            "open-agent" => {
                json!({"serverId":"local","mode":"working","working":[{"agent":agent}]})
            }
            "open-message" => {
                json!({"serverId":"local","mode":"message","message":{"agent":agent,"messageId":"m-1"}})
            }
            "review-attention" => {
                json!({"serverId":"local","mode":"question","item":{"agent":agent,"requestId":7}})
            }
            _ => json!({"serverId":"local","mode":"failed","item":{"agent":agent,"turnId":"t-1"}}),
        }
    }

    #[test]
    fn navigation_dispatches_only_the_normalized_local_action() {
        for action in actions() {
            let shown = presentation(&action);
            let mut input = action.clone();
            input["unused"] = json!("not forwarded");
            let effects = RefCell::new(Vec::new());
            let value = plan(Sender::Overlay, &input, &shown, |agent| agent == "agent-1")
                .unwrap()
                .dispatch(
                    || effects.borrow_mut().push(json!("show")),
                    |event| {
                        effects.borrow_mut().push(event.clone());
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(value, Value::Null);
            let expected = match action["type"].as_str().unwrap() {
                "open-app" => vec![json!("show")],
                "dismiss-failure" => vec![action],
                _ => vec![json!("show"), action],
            };
            assert_eq!(effects.into_inner(), expected);
        }
    }

    #[test]
    fn non_overlay_and_stale_or_remote_targets_cannot_dispatch() {
        let mut actions = actions();
        let action = actions.remove(2);
        let shown = presentation(&action);
        for sender in [Sender::Main, Sender::Other] {
            assert!(
                plan(sender, &action, &shown, |_| panic!(
                    "unexpected local lookup"
                ))
                .is_err()
            );
        }
        for (key, value) in [
            ("serverId", json!("remote")),
            ("agentId", json!("different")),
            ("messageId", json!("older")),
            ("messageId", json!("🙂".repeat(81))),
            ("messageId", json!(42)),
        ] {
            let mut bad = action.clone();
            bad[key] = value;
            assert!(
                plan(Sender::Overlay, &bad, &shown, |_| panic!(
                    "unexpected local lookup"
                ))
                .is_err()
            );
        }
        assert!(plan(Sender::Overlay, &action, &shown, |_| false).is_err());
        let mut remote = shown.clone();
        remote["serverId"] = json!("joined");
        assert!(plan(Sender::Overlay, &action, &remote, |_| true).is_err());
        for kind in [
            "send-message",
            "stop-agent",
            "answer-prompt",
            "respond-approval",
            "open-browser-takeover",
        ] {
            let mut unsupported = action.clone();
            unsupported["type"] = json!(kind);
            assert!(plan(Sender::Overlay, &unsupported, &shown, |_| true).is_err());
        }
    }

    #[test]
    fn takeover_dispatches_only_the_verified_chat_tab_to_main() {
        let mut request = json!({
            "serverId":"local", "agentId":"a-1", "tabId":"tab-5", "unused":"discard"
        });
        let action =
            browser_takeover(&request, |agent, tab| (agent, tab) == ("a-1", "tab-5")).unwrap();
        assert!(action.validate_browser_tab(|_, _| false).is_err());
        assert!(
            action
                .validate_browser_tab(|agent, tab| (agent, tab) == ("a-1", "tab-5"))
                .is_ok()
        );
        let shown = std::cell::Cell::new(false);
        action.dispatch(
            || shown.set(true),
            |event| {
                assert!(shown.get());
                assert_eq!(event, &json!({
                    "type":"open-browser-takeover","serverId":"local","agentId":"a-1","tabId":"tab-5"
                }));
                Ok(())
            },
        ).unwrap();
        assert!(browser_takeover(&request, |_, _| false).is_err());
        request["serverId"] = json!("remote");
        assert!(browser_takeover(&request, |_, _| panic!("remote lookup")).is_err());
        request["serverId"] = json!("local");
        request["tabId"] = json!("🙂".repeat(81));
        assert!(browser_takeover(&request, |_, _| panic!("invalid lookup")).is_err());
    }

    #[test]
    fn the_overlay_can_reveal_only_the_agent_in_its_current_takeover() {
        let request = json!({
            "type":"open-browser-takeover","serverId":"local","agentId":"a","tabId":"tab-5"
        });
        let mut shown = json!({"serverId":"local","mode":"takeover","item":{"agent":{"id":"a"}}});
        assert!(plan(Sender::Overlay, &request, &shown, |agent| agent == "a").is_ok());
        shown["item"]["agent"]["id"] = json!("different");
        assert!(
            plan(Sender::Overlay, &request, &shown, |_| panic!(
                "stale lookup"
            ))
            .is_err()
        );
    }

    #[test]
    fn request_and_failure_actions_match_the_current_token_and_mode() {
        let mut fixtures = actions().into_iter().skip(3);
        let request = fixtures.next().unwrap();
        let mut approval = presentation(&request);
        approval["mode"] = json!("approval");
        assert!(plan(Sender::Overlay, &request, &approval, |_| true).is_ok());
        approval["item"]["requestId"] = json!(8);
        assert!(plan(Sender::Overlay, &request, &approval, |_| true).is_err());
        let mut oversized = request;
        oversized["requestId"] = json!(9_007_199_254_740_992u64);
        approval["item"]["requestId"] = oversized["requestId"].clone();
        assert!(plan(Sender::Overlay, &oversized, &approval, |_| true).is_err());

        for fail in fixtures {
            let mut stale = presentation(&fail);
            stale["item"]["turnId"] = json!("new-turn");
            assert!(plan(Sender::Overlay, &fail, &stale, |_| true).is_err());
        }
    }
}
