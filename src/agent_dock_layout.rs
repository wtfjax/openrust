use crate::overlay_actions::{self, Message, Recipient};
use serde_json::{Value, json};

const MAX_SEATS: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayChoice {
    Window,
    Primary,
    All,
    Display(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Bounds {
    pub(crate) fn wire(self) -> Option<Value> {
        let within_origin = |point| (-100_000..=100_000).contains(&point);
        let within_extent = |size| (1..=100_000).contains(&size);
        (within_origin(self.x)
            && within_origin(self.y)
            && within_extent(self.width)
            && within_extent(self.height))
        .then(|| json!({"x":self.x,"y":self.y,"width":self.width,"height":self.height}))
    }

    pub(crate) fn dock_y(self, height: u32, offset: f64) -> i32 {
        let room = f64::from(self.height.saturating_sub(height));
        self.y.saturating_add((room * offset).round() as i32)
    }

    pub(crate) fn dock_offset(self, height: u32, y: f64) -> f64 {
        let room = self.height.saturating_sub(height);
        if room == 0 {
            0.5
        } else {
            ((y - f64::from(self.y)) / f64::from(room)).clamp(0.0, 1.0)
        }
    }
}

pub(crate) struct Layout {
    pub display: DisplayChoice,
    pub zoom: f64,
    left: bool,
}

pub(crate) struct LocalAction {
    pub event: Value,
    pub reveal: bool,
}

#[derive(Clone, Copy)]
struct SeatRef<'a> {
    kind: &'a str,
    id: &'a str,
}

impl<'a> SeatRef<'a> {
    fn parse(value: &'a Value) -> Option<Self> {
        let kind = value["kind"]
            .as_str()
            .filter(|kind| matches!(*kind, "agent" | "channel"))?;
        let id = identifier(&value["id"])?;
        Some(Self { kind, id })
    }

    fn matches(self, row: &Value) -> bool {
        row["kind"] == self.kind && row[self.kind]["id"] == self.id
    }

    fn wire(self) -> Value {
        json!({"kind": self.kind, "id": self.id})
    }
}

fn identifier(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && id.encode_utf16().count() <= 128)
}

pub(crate) fn message_action(input: &Value, presentation: &Value) -> Result<Message, String> {
    let reject = "Agent Dock message target is unavailable.";
    if input["serverId"] != "local" || presentation["serverId"] != "local" {
        return Err(reject.into());
    }
    let starts_task = input["type"] == "start-thread";
    let seat = if starts_task {
        SeatRef {
            kind: "agent",
            id: identifier(&input["agentId"]).ok_or(reject)?,
        }
    } else {
        SeatRef::parse(&input["seat"]).ok_or(reject)?
    };
    let chat = chats(presentation)
        .find(|chat| {
            SeatRef::parse(&chat["seat"])
                .is_some_and(|row| row.kind == seat.kind && row.id == seat.id)
        })
        .ok_or(reject)?;
    let recipient = if seat.kind == "agent" {
        Recipient::Agent
    } else {
        Recipient::Channel
    };
    let message = Message::parse(input, recipient, seat.id, starts_task, 100_000)?;
    if starts_task && chat["threads"]["activeId"] != "draft" {
        return Err(reject.into());
    }
    if !starts_task
        && seat.kind == "agent"
        && (chat["threads"]["activeId"] == "draft"
            || message.task() != chat["thread"]["taskId"].as_str())
    {
        return Err(reject.into());
    }
    Ok(message)
}

fn chats(presentation: &Value) -> impl Iterator<Item = &Value> {
    presentation["chats"].as_array().into_iter().flatten()
}

pub(crate) fn local_action(input: &Value, presentation: &Value) -> Result<LocalAction, String> {
    let rejected = || "Agent Dock action is invalid or its target is unavailable.".to_owned();
    let kind = input["type"].as_str().ok_or_else(rejected)?;
    if presentation["serverId"] != "local" {
        return Err(rejected());
    }
    let rows = |key: &str| presentation[key].as_array().into_iter().flatten();
    let displayed = |kind: &str, id: &str| {
        rows("seats").any(|seat| SeatRef { kind, id }.matches(seat))
            || (kind == "agent"
                && ["agents", "available"]
                    .into_iter()
                    .flat_map(rows)
                    .any(|agent| agent["id"] == id))
            || (kind == "channel" && rows("availableChannels").any(|channel| channel["id"] == id))
    };
    let temporary = |seat: SeatRef<'_>| {
        rows("seats")
            .find(|row| seat.matches(row))
            .and_then(|row| row["temporary"].as_bool())
    };
    let mut event = json!({"type": kind});
    let reveal = match kind {
        "open-settings" => true,
        "hide" => false,
        "open-link" => {
            let url = input["url"]
                .as_str()
                .filter(|text| text.encode_utf16().count() <= 8192)
                .ok_or_else(rejected)?;
            if !url::Url::parse(url)
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https" | "mailto"))
            {
                return Err(rejected());
            }
            event["url"] = json!(url);
            false
        }
        _ if input["serverId"] != "local" => return Err(rejected()),
        "open-chat" => {
            let seat = &input["seat"];
            if seat.is_null() && input.get("seat").is_some() {
                event["seat"] = Value::Null;
            } else {
                let seat = SeatRef::parse(seat).ok_or_else(rejected)?;
                if !displayed(seat.kind, seat.id) {
                    return Err(rejected());
                }
                event["seat"] = seat.wire();
            }
            false
        }
        "add" | "remove" | "move" => {
            let seat = SeatRef::parse(&input["seat"]).ok_or_else(rejected)?;
            let shown = temporary(seat);
            match kind {
                "add" if shown.is_none() => {
                    let source = if seat.kind == "agent" {
                        "available"
                    } else {
                        "availableChannels"
                    };
                    if !rows(source).any(|row| row["id"] == seat.id) {
                        return Err(rejected());
                    }
                }
                "remove" if shown != Some(false) => return Err(rejected()),
                "move" => {
                    if shown.is_none() {
                        return Err(rejected());
                    }
                    let before = input.get("before").ok_or_else(rejected)?;
                    event["before"] = if before.is_null() {
                        Value::Null
                    } else {
                        let before = SeatRef::parse(before).ok_or_else(rejected)?;
                        if temporary(before).is_none() {
                            return Err(rejected());
                        }
                        before.wire()
                    };
                }
                _ => {}
            }
            if kind != "remove"
                && shown != Some(false)
                && rows("seats")
                    .filter(|row| row["temporary"] == false)
                    .count()
                    >= MAX_SEATS
            {
                return Err("The Agent Dock has reached its seat limit.".into());
            }
            event["seat"] = seat.wire();
            false
        }
        "open-thread" | "new-thread" => {
            let id = identifier(&input["agentId"]).ok_or_else(rejected)?;
            let chat = chats(presentation)
                .find(|chat| chat["seat"]["kind"] == "agent" && chat["seat"]["id"] == id)
                .ok_or_else(rejected)?;
            if kind == "open-thread" {
                let thread = identifier(&input["threadId"]).ok_or_else(rejected)?;
                if !matches!(input.get("started"), None | Some(Value::Bool(false)))
                    || !(thread == "main"
                        || chat["threads"]["threads"]
                            .as_array()
                            .is_some_and(|rows| rows.iter().any(|row| row["id"] == thread)))
                {
                    return Err(rejected());
                }
                event["threadId"] = json!(thread);
            }
            event["agentId"] = json!(id);
            false
        }
        "open-browser-takeover" => {
            let id = identifier(&input["agentId"]).ok_or_else(rejected)?;
            let tab = identifier(&input["tabId"]).ok_or_else(rejected)?;
            if !chats(presentation).any(|chat| {
                let request = &chat["takeover"]["request"];
                request["agentId"] == id && request["tabId"] == tab
            }) {
                return Err(rejected());
            }
            event["agentId"] = json!(id);
            event["tabId"] = json!(tab);
            true
        }
        "respond-approval" | "answer-prompt" => {
            let agent = identifier(&input["agentId"]).ok_or_else(rejected)?;
            let request = &input["requestId"];
            if !crate::dynamic_island_presentation::valid_request_id(request)
                || (request.is_string() && identifier(request).is_none())
            {
                return Err(rejected());
            }
            let matches_request =
                |row: &Value| row["agentId"] == agent && row["requestId"] == *request;
            if kind == "respond-approval" {
                let decision = input["decision"]
                    .as_str()
                    .filter(|decision| matches!(*decision, "accept" | "decline"))
                    .ok_or_else(rejected)?;
                if !chats(presentation).any(|chat| {
                    let approval = &chat["approval"];
                    matches_request(&approval["approval"])
                        && (decision == "decline" || approval["cut"] == false)
                }) {
                    return Err(rejected());
                }
                event["decision"] = json!(decision);
            } else {
                let thread = input.get("threadId").ok_or_else(rejected)?;
                let answers = &input["answers"];
                if !(thread.is_null() || identifier(thread).is_some())
                    || !overlay_actions::valid_answers(answers, false)
                    || !chats(presentation).any(|chat| {
                        let prompt = &chat["prompt"];
                        matches_request(prompt) && prompt["threadId"] == *thread
                    })
                {
                    return Err(rejected());
                }
                event["threadId"] = thread.clone();
                event["answers"] = answers.clone();
            }
            event["agentId"] = json!(agent);
            event["requestId"] = request.clone();
            false
        }
        "usage-limit-send" | "usage-limit-wait" => {
            let id = identifier(&input["agentId"]).ok_or_else(rejected)?;
            let limit = chats(presentation)
                .map(|chat| &chat["usageLimit"])
                .find(|limit| limit["agentId"] == id)
                .ok_or_else(rejected)?;
            if kind == "usage-limit-send" {
                let key = input["optionKey"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 400)
                    .ok_or_else(rejected)?;
                let remember = input["remember"].as_bool().ok_or_else(rejected)?;
                if !limit["options"].as_array().is_some_and(|options| {
                    options
                        .iter()
                        .any(|row| row["key"] == key && row["state"] == "ready")
                }) || (remember && limit["rememberable"] != true)
                {
                    return Err(rejected());
                }
                event["optionKey"] = json!(key);
                event["remember"] = json!(remember);
            }
            event["agentId"] = json!(id);
            false
        }
        "open-agent" | "open-window" | "open-channel" => {
            let (target, key) = if kind == "open-channel" {
                ("channel", "channelId")
            } else {
                ("agent", "agentId")
            };
            let id = identifier(&input[key]).ok_or_else(rejected)?;
            if !displayed(target, id) {
                return Err(rejected());
            }
            event[key] = json!(id);
            kind != "open-window"
        }
        _ => return Err(rejected()),
    };
    if !matches!(kind, "open-settings" | "hide" | "open-link") {
        event["serverId"] = json!("local");
    }
    Ok(LocalAction { event, reveal })
}

fn id(value: &Value) -> Option<u64> {
    let value = value.as_f64()?;
    ((0.0..=9_007_199_254_740_991.0).contains(&value) && value.fract() == 0.0)
        .then_some(value as u64)
}

pub(crate) fn saved_offset(value: &Value, display: u64) -> Option<f64> {
    offsets(value)
        .rfind(|row| id(&row["displayId"]) == Some(display))
        .and_then(|row| row["offset"].as_f64())
}

pub(crate) fn display_offset(
    value: &Value,
    display: u64,
    bounds: Bounds,
    connected: &[u64],
) -> f64 {
    saved_offset(value, display)
        .or_else(|| {
            let matches_bounds = |row: &Value| {
                row["x"].as_f64() == Some(f64::from(bounds.x))
                    && row["y"].as_f64() == Some(f64::from(bounds.y))
                    && row["width"].as_f64() == Some(f64::from(bounds.width))
                    && row["height"].as_f64() == Some(f64::from(bounds.height))
            };
            offsets(value)
                .rfind(|row| {
                    id(&row["displayId"]).is_some_and(|id| !connected.contains(&id))
                        && matches_bounds(&row["bounds"])
                })
                .and_then(|row| row["offset"].as_f64())
        })
        .unwrap_or(0.5)
}

fn offsets(value: &Value) -> impl DoubleEndedIterator<Item = &Value> {
    value["offsets"].as_array().into_iter().flatten()
}

pub(crate) fn extent_valid(value: &Value) -> bool {
    value.is_null()
        || ["inward", "above", "below"]
            .into_iter()
            .all(|field| id(&value[field]).is_some_and(|value| value <= 100_000))
}

impl Layout {
    pub(crate) fn parse(value: &Value) -> Result<Option<Self>, String> {
        if value.is_null() {
            return Ok(None);
        }
        let invalid = || String::from("Agent Dock presentation is invalid.");
        let display = match value["display"]["kind"].as_str() {
            Some("window") => DisplayChoice::Window,
            Some("primary") => DisplayChoice::Primary,
            Some("all") => DisplayChoice::All,
            Some("display") => {
                DisplayChoice::Display(id(&value["display"]["id"]).ok_or_else(invalid)?)
            }
            _ => return Err(invalid()),
        };
        let left = match value["edge"].as_str() {
            Some("left") => true,
            Some("right") => false,
            _ => return Err(invalid()),
        };
        let size = id(&value["sizePercent"])
            .filter(|size| (70..=140).contains(size))
            .ok_or_else(invalid)?;
        let list = |field: &str, limit| {
            value[field]
                .as_array()
                .is_some_and(|items| items.len() <= limit && items.iter().all(Value::is_object))
        };
        // The shim checks the full renderer contract. Enforce container
        // bounds and the fields used for placement again at the native edge.
        if !value["serverId"]
            .as_str()
            .is_some_and(|server| !server.is_empty() && server.encode_utf16().count() <= 128)
            || !value["autoHide"].is_boolean()
            || !value["edgeStrip"].is_boolean()
            || !list("offsets", 16)
            || !list("seats", MAX_SEATS)
            || !list("agents", 500)
            || !list("available", 500)
            || !list("availableChannels", 100)
            || !list("chats", 24)
            || !list("results", 24)
            || !value["offsets"].as_array().is_some_and(|offsets| {
                offsets.iter().all(|row| {
                    id(&row["displayId"]).is_some()
                        && row["offset"]
                            .as_f64()
                            .is_some_and(|offset| (0.0..=1.0).contains(&offset))
                })
            })
        {
            return Err(invalid());
        }
        Ok(Some(Self {
            display,
            zoom: size as f64 / 100.0,
            left,
        }))
    }

    pub(crate) fn placement(&self, area: Bounds, scale: f64, offset: f64) -> Bounds {
        // Reserve the original 502 logical pixels at the largest supported zoom.
        let width = ((703.0 * scale).round() as u32).min(area.width);
        let height = ((640.0 * self.zoom * scale).round() as u32).min(area.height);
        Bounds {
            x: if self.left {
                area.x
            } else {
                area.x.saturating_add((area.width - width) as i32)
            },
            y: area.dock_y(height, offset),
            width,
            height,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn presentation() -> Value {
        json!({
            "serverId":"local", "display":{"kind":"display","id":123},"edge":"right",
            "autoHide":false,"edgeStrip":false,"sizePercent":125,
            "offsets":[{"displayId":123,"offset":1}],
            "seats":[],"available":[],"availableChannels":[],"agents":[],"chats":[],"results":[]
        })
    }

    #[test]
    fn invalid_offsets_and_modes_cannot_reach_window_placement() {
        assert!(Layout::parse(&Value::Null).unwrap().is_none());
        for (field, invalid) in [
            (
                "display",
                json!({"kind":"display","id":9007199254740992u64}),
            ),
            ("edge", json!("bottom")),
            ("sizePercent", json!(141)),
            ("offsets", json!([{"displayId":123,"offset":1.5}])),
            ("seats", json!(vec![json!({}); 25])),
        ] {
            let mut value = presentation();
            value[field] = invalid;
            assert!(Layout::parse(&value).is_err(), "{field}");
        }
    }

    #[test]
    fn right_edge_and_vertical_offset_use_the_selected_monitors_physical_space() {
        let value = presentation();
        let layout = Layout::parse(&value).unwrap().unwrap();
        assert_eq!(layout.display, DisplayChoice::Display(123));
        assert_eq!(
            layout.placement(
                Bounds {
                    x: -2560,
                    y: -240,
                    width: 2560,
                    height: 1440
                },
                1.5,
                saved_offset(&value, 123).unwrap()
            ),
            Bounds {
                x: -1055,
                y: 0,
                width: 1055,
                height: 1200
            },
        );
    }

    #[test]
    fn optional_extent_keeps_the_windows_wire_limits() {
        assert!(extent_valid(&Value::Null));
        assert!(extent_valid(&json!({"inward":100000,"above":42,"below":0})));
        assert!(!extent_valid(&json!({"inward":1,"above":0.5,"below":0})));
        assert!(!extent_valid(&json!({"inward":1,"above":0})));
    }

    #[test]
    fn navigation_only_normalizes_targets_in_the_presented_local_dock() {
        let mut displayed = presentation();
        displayed["seats"] = json!([{"kind":"agent","agent":{"id":"agent-1"}}]);
        let mut input = json!({
            "type":"open-chat","serverId":"local","seat":{"kind":"agent","id":"agent-1","extra":"drop"}
        });
        let navigation = local_action(&input, &displayed).unwrap();
        assert!(!navigation.reveal);
        assert_eq!(
            navigation.event["seat"],
            json!({"kind":"agent","id":"agent-1"})
        );
        input["seat"]["id"] = json!("stale");
        assert!(local_action(&input, &displayed).is_err());
        input["type"] = json!("send");
        assert!(local_action(&input, &displayed).is_err());
    }

    fn shown_seat(kind: &str, id: &str, temporary: bool) -> Value {
        json!({"kind":kind, (kind):{"id":id}, "temporary":temporary})
    }

    #[test]
    fn seat_edits_forward_only_canonical_local_actions() {
        let mut shown = presentation();
        shown["seats"] = json!([
            shown_seat("agent", "shared", false),
            shown_seat("channel", "shared", false),
            shown_seat("agent", "temporary", true),
        ]);
        shown["available"] = json!([{"id":"candidate"}]);
        shown["availableChannels"] = json!([{"id":"another-channel"}]);
        for (kind, seat_kind, id, before) in [
            ("add", "agent", "candidate", None),
            ("add", "channel", "another-channel", None),
            ("add", "agent", "temporary", None),
            ("remove", "channel", "shared", None),
            (
                "move",
                "agent",
                "shared",
                Some(json!({"kind":"channel","id":"shared","extra":3})),
            ),
            ("move", "agent", "temporary", Some(Value::Null)),
        ] {
            let mut input = json!({
                "type":kind,"serverId":"local","seat":{"kind":seat_kind,"id":id,"extra":true},"extra":true
            });
            let mut expected =
                json!({"type":kind,"serverId":"local","seat":{"kind":seat_kind,"id":id}});
            if let Some(before) = before {
                expected["before"] = if before.is_null() {
                    Value::Null
                } else {
                    json!({"kind":"channel","id":"shared"})
                };
                input["before"] = before;
            }
            let action = local_action(&input, &shown).unwrap();
            assert_eq!(action.event, expected);
            assert!(!action.reveal);
        }
    }

    #[test]
    fn seat_edits_reject_other_servers_stale_targets_and_malformed_reordering() {
        let mut shown = presentation();
        shown["seats"] = json!([
            shown_seat("agent", "pinned", false),
            shown_seat("agent", "temporary", true),
        ]);
        shown["agents"] = json!([{"id":"hidden"}]);
        let pinned = json!({"kind":"agent","id":"pinned"});
        for (kind, seat, before) in [
            ("add", json!({"kind":"agent","id":"hidden"}), None),
            ("add", json!({"kind":"thread","id":"hidden"}), None),
            ("add", json!({"kind":"agent","id":"🙂".repeat(65)}), None),
            ("remove", json!({"kind":"agent","id":"temporary"}), None),
            ("remove", json!({"kind":"channel","id":"pinned"}), None),
            ("move", pinned.clone(), None),
            (
                "move",
                pinned.clone(),
                Some(json!({"kind":"agent","id":"removed"})),
            ),
        ] {
            let mut input = json!({"type":kind,"serverId":"local","seat":seat});
            if let Some(before) = before {
                input["before"] = before;
            }
            assert!(local_action(&input, &shown).is_err(), "{input}");
        }
        let mut remove = json!({"type":"remove","serverId":"remote","seat":pinned});
        assert!(local_action(&remove, &shown).is_err());
        shown["serverId"] = json!("remote");
        assert!(local_action(&remove, &shown).is_err());
        remove["serverId"] = json!("local");
        assert!(local_action(&remove, &shown).is_err());
    }

    #[test]
    fn full_dock_can_shrink_and_reorder_without_growing() {
        let mut shown = presentation();
        shown["seats"] = Value::Array(
            (0..MAX_SEATS)
                .map(|i| shown_seat("agent", &format!("seat-{i}"), false))
                .collect(),
        );
        shown["available"] = json!([{"id":"extra"}]);
        let extra = json!({"type":"add","serverId":"local","seat":{"kind":"agent","id":"extra"}});
        assert!(local_action(&extra, &shown).is_err());
        for kind in ["add", "remove", "move"] {
            let action = json!({"type":kind,"serverId":"local","seat":{"kind":"agent","id":"seat-0"}, "before":null});
            assert!(local_action(&action, &shown).is_ok());
        }
        shown["seats"].as_array_mut().unwrap().remove(1);
        assert!(local_action(&extra, &shown).is_ok());
    }
}
