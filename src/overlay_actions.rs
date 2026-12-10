use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

const INVALID_MESSAGE: &str = "Overlay message is invalid.";

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Recipient {
    Agent,
    Channel,
}

#[derive(Debug)]
pub(crate) struct Message {
    recipient: Recipient,
    id: String,
    task: Option<String>,
    starts_task: bool,
    text: String,
    client_id: String,
}

impl Message {
    pub(crate) fn parse(
        input: &Value,
        recipient: Recipient,
        id: &str,
        starts_task: bool,
        max_text: usize,
    ) -> Result<Self, String> {
        let text = input["text"]
            .as_str()
            .filter(|s| crate::js::len(s) <= max_text && !crate::js::trim(s).is_empty())
            .ok_or(INVALID_MESSAGE)?;
        let client_id = input["clientMessageId"]
            .as_str()
            .filter(|s| !s.is_empty() && crate::js::len(s) <= 128)
            .ok_or(INVALID_MESSAGE)?;
        let task = match input.get("taskId") {
            Some(value) if recipient == Recipient::Agent && !starts_task => Some(
                value
                    .as_str()
                    .filter(|s| !s.is_empty() && crate::js::len(s) <= 128)
                    .ok_or(INVALID_MESSAGE)?
                    .to_owned(),
            ),
            Some(_) => return Err(INVALID_MESSAGE.into()),
            None => None,
        };
        Ok(Self {
            recipient,
            id: id.to_owned(),
            task,
            starts_task,
            text: text.to_owned(),
            client_id: client_id.to_owned(),
        })
    }

    pub(crate) fn task(&self) -> Option<&str> {
        self.task.as_deref()
    }

    fn payload(&self) -> (&'static str, Value) {
        if self.recipient == Recipient::Channel {
            return (
                "agent:channels:command",
                json!({
                    "type": "send", "channelId": self.id, "operationId": self.client_id,
                    "text": self.text, "recipientAgentId": first_mention(&self.text),
                    "replyToMessageId": null, "attachmentDraftIds": [],
                }),
            );
        }
        let mut payload = json!({
            "agentId": self.id, "text": self.text, "clientMessageId": self.client_id,
        });
        if let Some(task) = &self.task {
            payload["taskId"] = json!(task);
        }
        let channel = if self.starts_task {
            "agent:tasks:start"
        } else {
            "agent:send-message"
        };
        (channel, payload)
    }

    fn execute(
        &self,
        invoke: impl FnOnce(&str, &Value) -> Result<Value, String>,
    ) -> Result<Option<Value>, String> {
        let (channel, payload) = self.payload();
        let receipt = invoke(channel, &payload)?;
        if self.starts_task {
            let task_id = receipt["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("The new Agent Dock thread is unavailable.")?;
            return Ok(Some(json!({
                "type": "open-thread", "serverId": "local", "agentId": self.id,
                "threadId": task_id, "started": true,
            })));
        }
        Ok(None)
    }
}

type MessageKey = (Recipient, String, Option<String>, bool, String);
type Delivery = Result<Option<Value>, String>;
type InFlight = Arc<OnceLock<Delivery>>;

#[derive(Default)]
pub(crate) struct Messages(Mutex<HashMap<MessageKey, InFlight>>);

impl Messages {
    pub(crate) fn send(
        &self,
        message: &Message,
        invoke: impl FnOnce(&str, &Value) -> Result<Value, String>,
    ) -> Result<Option<Value>, String> {
        let key = (
            message.recipient,
            message.id.clone(),
            message.task.clone(),
            message.starts_task,
            message.client_id.clone(),
        );
        let flight = self
            .0
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_default()
            .clone();
        let result = flight
            .get_or_init(|| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| message.execute(invoke)))
                    .unwrap_or_else(|_| Err("OpenRust could not send the overlay message.".into()))
            })
            .clone();
        let mut pending = self.0.lock().unwrap();
        if pending
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, &flight))
        {
            pending.remove(&key);
        }
        result
    }
}

pub(crate) fn valid_answers(value: &Value, island: bool) -> bool {
    let Some(answers) = value.as_object() else {
        return false;
    };
    if answers.len() > 32 || (island && answers.is_empty()) {
        return false;
    }
    let mut total = 0;
    let max_text = if island { 20_000 } else { 100_000 };
    for (id, list) in answers {
        if crate::js::len(id) > 128 || (island && id.is_empty()) {
            return false;
        }
        let Some(list) = list.as_array() else {
            return false;
        };
        if list.len() > 32 || (island && list.is_empty()) {
            return false;
        }
        for answer in list {
            let Some(answer) = answer.as_str() else {
                return false;
            };
            let length = crate::js::len(answer);
            if length > max_text || (island && length == 0) {
                return false;
            }
            total += length;
            if total > 100_000 {
                return false;
            }
        }
    }
    true
}

fn first_mention(text: &str) -> Option<String> {
    // Only a leading address counts. Quoted references may precede it.
    static TAG: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"@\[[^\]\r\n]+\]\((agent|skill|mcp|quote|tab|thread)(\+uri)?:([^\)\r\n]+)\)",
        )
        .unwrap()
    });
    let mut end = 0;
    for tag in TAG.captures_iter(text) {
        let matched = tag.get(0)?;
        if !is_address_gap(&text[end..matched.start()]) {
            break;
        }
        match &tag[1] {
            "agent" => {
                let id = &tag[3];
                return Some(if tag.get(2).is_some() {
                    decode_component(id).unwrap_or_else(|| id.to_owned())
                } else {
                    id.to_owned()
                });
            }
            "quote" => end = matched.end(),
            _ => break,
        }
    }
    None
}

fn is_address_gap(mut gap: &str) -> bool {
    static SEPARATORS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\A(?:[\x09-\x0D \u{00A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF},&]|and(?-u:\b))*").unwrap()
    });
    static WORD_SUFFIX: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\A[\p{L}\p{N}_'\u{2019}-]").unwrap());
    loop {
        gap = &gap[SEPARATORS.find(gap).expect("empty prefix matches").end()..];
        if gap.is_empty() {
            return true;
        }
        let Some(token) = gap.get(..9).filter(|s| s.eq_ignore_ascii_case("@everyone")) else {
            return false;
        };
        gap = &gap[token.len()..];
        if WORD_SUFFIX.is_match(gap) {
            return false;
        }
    }
}

fn decode_component(value: &str) -> Option<String> {
    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)? as u8;
            let low = char::from(bytes.next()?).to_digit(16)? as u8;
            decoded.push(high * 16 + low);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent_dock_layout::{local_action, message_action},
        dynamic_island_actions::{self, CriticalAction},
        dynamic_island_presentation::Sender,
    };

    fn actions() -> Vec<Value> {
        serde_json::from_str(include_str!("../tests/fixtures/overlay-local-actions.json")).unwrap()
    }

    fn dock() -> Value {
        json!({
            "serverId": "local",
            "chats": [
                { "seat": {"kind":"agent","id":"worker"}, "thread": null,
                    "threads": {"activeId":"main","threads":[{"id":"task-1"}]},
                    "approval": {"approval":{"agentId":"worker","requestId":7},"cut":false},
                    "prompt": {"agentId":"worker","requestId":"prompt-1","threadId":"task-1"},
                    "takeover": {"request":{"agentId":"worker","tabId":"tab-1"}},
                    "usageLimit": {"agentId":"worker","options":[{"key":"backup","state":"ready"}],"rememberable":true}
                },
                {"seat": {"kind":"channel","id":"lobby"}}
            ]
        })
    }

    #[test]
    fn dock_dispatches_chat_task_channel_and_draft_to_existing_local_routes() {
        let fixtures = actions();
        let mut view = dock();
        let msg = message_action(&fixtures[0], &view).unwrap();
        let (route, payload) = msg.payload();
        assert_eq!(route, "agent:send-message");
        assert_eq!(
            payload,
            json!({"agentId":"worker","text":"Fixture chat","clientMessageId":"main-1"})
        );
        assert!(message_action(&fixtures[1], &view).is_err());
        view["chats"][0]["thread"] = json!({"taskId":"task-1"});
        assert!(message_action(&fixtures[0], &view).is_err());
        let msg = message_action(&fixtures[1], &view).unwrap();
        assert_eq!(msg.payload().1["taskId"], "task-1");
        let msg = message_action(&fixtures[2], &view).unwrap();
        let (route, payload) = msg.payload();
        assert_eq!(route, "agent:channels:command");
        assert_eq!(payload["operationId"], "channel-1");
        assert_eq!(payload["recipientAgentId"], "worker");
        let mut invalid = fixtures[2].clone();
        invalid["taskId"] = json!("task-1");
        assert!(message_action(&invalid, &view).is_err());
        assert!(message_action(&fixtures[3], &view).is_err());
        view["chats"][0]["threads"]["activeId"] = json!("draft");
        let msg = message_action(&fixtures[3], &view).unwrap();
        let pending = Messages::default();
        assert!(
            pending
                .send(&msg, |_, _| Err("fixture failed".into()))
                .is_err()
        );
        let event = pending
            .send(&msg, |route, payload| {
                assert_eq!(route, "agent:tasks:start");
                assert_eq!(payload["clientMessageId"], "draft-1");
                Ok(json!({"id":"saved-task"}))
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            event,
            json!({
                "type":"open-thread","serverId":"local","agentId":"worker","threadId":"saved-task","started":true
            })
        );
        view["serverId"] = json!("remote");
        assert!(message_action(&fixtures[3], &view).is_err());
    }

    #[test]
    fn dock_reuses_main_window_events_and_rejects_stale_or_unconfirmed_inputs() {
        let fixtures = actions();
        let mut view = dock();
        for event in &fixtures[4..12] {
            let action = local_action(event, &view).unwrap();
            assert_eq!(action.event, *event);
            assert_eq!(action.reveal, event["type"] == "open-browser-takeover");
        }
        view["chats"][0]["approval"]["cut"] = json!(true);
        assert!(local_action(&fixtures[7], &view).is_err());
        let mut decline = fixtures[7].clone();
        decline["decision"] = json!("decline");
        assert!(local_action(&decline, &view).is_ok());
        view["chats"][0]["prompt"]["threadId"] = json!("other-task");
        assert!(local_action(&fixtures[8], &view).is_err());
        view["chats"][0]["usageLimit"]["options"][0]["state"] = json!("unavailable");
        assert!(local_action(&fixtures[9], &view).is_err());
        let mut forged = fixtures[4].clone();
        forged["started"] = json!(true);
        assert!(local_action(&forged, &view).is_err());
        let mut link = fixtures[11].clone();
        link["url"] = json!("file:///test-only");
        assert!(local_action(&link, &view).is_err());
        let mut remote = fixtures[6].clone();
        remote["serverId"] = json!("remote");
        assert!(local_action(&remote, &view).is_err());
    }

    #[test]
    fn island_binds_effects_to_visible_agent_turn_and_requests() {
        let fixtures = actions();
        let views = [
            json!({"mode":"message", "serverId":"local", "message":{"agent":{"id":"worker"}}}),
            json!({"mode":"working", "serverId":"local", "working":[{"agent":{"id":"worker"},"turnId":"turn-1"}]}),
            json!({"mode":"question", "serverId":"local", "item":{"agent":{"id":"worker"},
                "requestId":"prompt-1", "questions":[{"id":"q1","isSecret":false}]}}),
            json!({"mode":"approval", "serverId":"local", "item":{"agent":{"id":"worker"},
                "requestId":7, "truncated":true}}),
        ];
        for (i, (action, view)) in fixtures[12..].iter().zip(&views).enumerate() {
            let plan =
                dynamic_island_actions::plan(Sender::Overlay, action, view, |id| id == "worker")
                    .unwrap();
            match (i, plan.critical.unwrap()) {
                (0, CriticalAction::Send(message)) => {
                    assert_eq!(message.payload().0, "agent:send-message")
                }
                (1, CriticalAction::Stop { agent, turn }) => {
                    assert_eq!((agent.as_str(), turn.as_str()), ("worker", "turn-1"))
                }
                (2 | 3, CriticalAction::Respond(event)) => assert_eq!(event, *action),
                _ => panic!("wrong action: {action}"),
            }
            assert!(dynamic_island_actions::plan(Sender::Main, action, view, |_| true).is_err());
            assert!(
                dynamic_island_actions::plan(Sender::Overlay, action, view, |_| false).is_err()
            );
        }
        let rejects = |action: &Value, view: &Value| {
            assert!(dynamic_island_actions::plan(Sender::Overlay, action, view, |_| true).is_err());
        };
        let mut stop = fixtures[13].clone();
        stop["turnId"] = json!("previous-turn");
        rejects(&stop, &views[1]);
        let mut hidden = views[2].clone();
        hidden["item"]["questions"][0]["isSecret"] = json!(true);
        rejects(&fixtures[14], &hidden);
        let mut accept = fixtures[15].clone();
        accept["decision"] = json!("accept");
        rejects(&accept, &views[3]);
        let mut different = fixtures[14].clone();
        different["answers"] = json!({"another":["fixture"]});
        rejects(&different, &views[2]);
    }

    #[test]
    fn overlapping_retries_share_the_same_delivery_and_release_it_on_error() {
        use std::{
            sync::mpsc,
            thread,
            time::{Duration, Instant},
        };
        let deliveries = Messages::default();
        let message = message_action(&actions()[0], &dock()).unwrap();
        let (started, wait_for_delivery) = mpsc::channel();
        let (finish, wait_for_result) = mpsc::channel();
        thread::scope(|scope| {
            let first = scope.spawn(|| {
                deliveries.send(&message, move |_, _| {
                    started.send(()).unwrap();
                    wait_for_result
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                    Err("fixture failed".into())
                })
            });
            wait_for_delivery
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            let retry =
                scope.spawn(|| deliveries.send(&message, |_, _| Err("duplicate routed".into())));
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let joined = deliveries
                    .0
                    .lock()
                    .unwrap()
                    .values()
                    .any(|flight| Arc::strong_count(flight) == 3);
                if joined || Instant::now() >= deadline {
                    finish.send(()).unwrap();
                    assert!(joined);
                    break;
                }
                thread::yield_now();
            }
            assert_eq!(first.join().unwrap(), Err("fixture failed".into()));
            assert_eq!(retry.join().unwrap(), Err("fixture failed".into()));
        });
        assert_eq!(deliveries.send(&message, |_, _| Ok(Value::Null)), Ok(None));
    }

    #[test]
    fn a_channel_only_addresses_the_first_leading_agent() {
        for (text, expected) in [
            ("@[A](agent:a) @[B](agent:b) fixture", Some("a")),
            (
                "\u{feff} @[quote](quote:source), and @[A](agent+uri:a%20b) fixture",
                Some("a b"),
            ),
            ("@everyone, @[A](agent:a) fixture", Some("a")),
            ("@everyoneand @[A](agent:a) fixture", None),
            ("fixture, @[A](agent:a)", None),
            ("@[skill](skill:s) @[A](agent:a)", None),
        ] {
            assert_eq!(first_mention(text).as_deref(), expected, "{text}");
        }
    }
}
