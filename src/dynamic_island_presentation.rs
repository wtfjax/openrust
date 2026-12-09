use crate::dynamic_island_input::InputState;
use serde_json::{Value, json};

pub(crate) const PUBLISH: &str = "dynamic-island:publish-presentation";
pub(crate) const GET: &str = "dynamic-island:get-presentation";
pub(crate) const PRESENTATION: &str = "dynamic-island:presentation";
pub(crate) const GET_PREFERENCE: &str = "dynamic-island:get-preference";
pub(crate) const SET_PREFERENCE: &str = "dynamic-island:set-preference";
pub(crate) const PREFERENCE: &str = "dynamic-island:preference";
pub(crate) const GEOMETRY: &str = "dynamic-island:geometry";
pub(crate) const OVERLAY_PREFIX: &str = "dynamic-island-";
pub(crate) const PAGE: &str =
    "helper.html?surface=dynamic-island&display=island&variant=production";

#[derive(Clone)]
pub(crate) struct Overlay {
    pub label: String,
    pub url: String,
    pub input: InputState,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Sender {
    Main,
    Overlay,
    Other,
}

pub(crate) struct State {
    pub presentation: Value,
    pub overlay: Option<Overlay>,
    pub closed: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            presentation: idle(),
            overlay: None,
            closed: false,
        }
    }
}

impl State {
    pub fn sender(&self, view: &str, window: &str, url: &str, trusted_main_route: bool) -> Sender {
        if self.closed || view != window {
            return Sender::Other;
        }
        if view == "main" && trusted_main_route {
            return Sender::Main;
        }
        if self
            .overlay
            .as_ref()
            .is_some_and(|overlay| overlay.label == view && overlay.url == url)
        {
            return Sender::Overlay;
        }
        Sender::Other
    }

    pub fn destroyed(&mut self, label: &str) -> Option<Overlay> {
        if label == "main" {
            self.closed = true;
            self.presentation = idle();
            return self.overlay.take();
        }
        self.forget(label);
        None
    }

    pub fn forget(&mut self, label: &str) {
        if self
            .overlay
            .as_ref()
            .is_some_and(|overlay| overlay.label == label)
        {
            self.overlay = None;
        }
    }
}

pub(crate) fn visible(presentation: &Value, preference: &Value) -> bool {
    preference["enabled"] == true
        && (presentation["mode"] != "idle" || preference["idleVisible"] == true)
}

pub(crate) fn idle() -> Value {
    json!({"serverId":"local","mode":"idle"})
}

pub(crate) const fn windows_notch_geometry() -> Value {
    Value::Null
}

pub(crate) fn default_preference() -> Value {
    json!({
        "enabled": false, "hapticsEnabled": true, "idleVisible": true,
        "additionalDisplaysEnabled": true, "widthPercent": 100, "heightPercent": 100,
        "serverVisibility": {}, "newServersVisible": true
    })
}

pub(crate) fn valid_preference(item: &Value) -> bool {
    [
        "enabled",
        "hapticsEnabled",
        "idleVisible",
        "additionalDisplaysEnabled",
        "newServersVisible",
    ]
    .into_iter()
    .all(|key| item[key].is_boolean())
        && stepped(&item["widthPercent"], 20, 130)
        && stepped(&item["heightPercent"], 75, 125)
        && item["serverVisibility"].as_object().is_some_and(|entries| {
            entries.len() <= 256
                && entries.iter().all(|(key, value)| {
                    !key.is_empty() && key.encode_utf16().count() <= 128 && value.is_boolean()
                })
        })
}

fn stepped(value: &Value, min: i64, max: i64) -> bool {
    integer(value).is_some_and(|value| (min..=max).contains(&value) && (value - min) % 5 == 0)
}

pub(crate) fn valid(item: &Value) -> bool {
    if !short(&item["serverId"], 160) {
        return false;
    }
    match item["mode"].as_str() {
        Some("idle") => true,
        Some("working") => list(&item["working"], 3, |row| {
            identity(&row["agent"]) && short(&row["task"], 240) && nullable(row, "turnId", 160)
        }),
        Some("message") => {
            let message = &item["message"];
            count(&item["unreadCount"])
                && identity(&message["agent"])
                && short(&message["messageId"], 160)
                && short(&message["text"], 600)
                && short(&message["createdAt"], 80)
        }
        Some("question") => {
            let row = &item["item"];
            count(&item["remainingCount"])
                && requested(row)
                && list(&row["questions"], 32, question)
        }
        Some("approval") => {
            let row = &item["item"];
            count(&item["remainingCount"])
                && requested(row)
                && row["truncated"].is_boolean()
                && approval(&row["approval"])
        }
        Some("takeover") => requested(&item["item"]),
        Some("failed") => summary(&item["item"]) && short(&item["item"]["turnId"], 160),
        _ => false,
    }
}

fn identity(row: &Value) -> bool {
    short(&row["id"], 160)
        && short(&row["name"], 120)
        && short(&row["avatarSeed"], 160)
        && row.get("avatarHue").is_some_and(|value| {
            value.is_null()
                || integer(value).is_some_and(|hue| {
                    [0, 30, 55, 100, 150, 185, 215, 245, 280, 320].contains(&hue)
                })
        })
        && row.get("avatarColor").is_none_or(|value| {
            value.is_null()
                || value
                    .as_str()
                    .and_then(|color| color.strip_prefix('#'))
                    .is_some_and(|hex| {
                        hex.len() == 6
                            && hex
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    })
        })
        && nullable(row, "avatarUrl", 2048)
}

fn summary(row: &Value) -> bool {
    identity(&row["agent"]) && short(&row["title"], 180) && nullable(row, "detail", 600)
}

fn requested(row: &Value) -> bool {
    summary(row) && valid_request_id(&row["requestId"])
}

pub(crate) fn valid_request_id(value: &Value) -> bool {
    const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
    short(value, 160)
        || integer(value).is_some_and(|id| (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&id))
}

fn question(row: &Value) -> bool {
    short(&row["id"], 128)
        && short(&row["header"], 120)
        && short(&row["question"], 2000)
        && row.get("detail").is_none_or(|v| short(v, 2000))
        && row["isSecret"].is_boolean()
        && row.get("multiSelect").is_none_or(Value::is_boolean)
        && row.get("options").is_some_and(|v| {
            v.is_null()
                || list(v, 5, |choice| {
                    short(&choice["label"], 120) && short(&choice["description"], 2000)
                })
        })
}

fn approval(row: &Value) -> bool {
    matches!(
        row["kind"].as_str(),
        Some("command" | "file-change" | "permissions")
    ) && ["command", "cwd", "reason", "grantRoot"]
        .into_iter()
        .all(|key| nullable(row, key, 600))
        && row.get("permissions").is_some_and(|permissions| {
            permissions.is_null()
                || (permissions["network"].is_boolean()
                    && ["read", "write"]
                        .into_iter()
                        .all(|key| list(&permissions["fileSystem"][key], 3, |v| short(v, 600))))
        })
}

fn list(value: &Value, limit: usize, check: impl Fn(&Value) -> bool) -> bool {
    value
        .as_array()
        .is_some_and(|rows| rows.len() <= limit && rows.iter().all(check))
}

pub(crate) fn short(value: &Value, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|value| !value.is_empty() && value.encode_utf16().count() <= max)
}

fn nullable(record: &Value, key: &str, max: usize) -> bool {
    record
        .get(key)
        .is_some_and(|value| value.is_null() || short(value, max))
}

fn integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0).then_some(number as i64)
}

fn count(value: &Value) -> bool {
    integer(value).is_some_and(|value| (0..=10_000).contains(&value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures() -> Vec<Value> {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/dynamic-island.json")).unwrap();
        let agent = &fixture["agent"];
        fixture["presentations"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .map(|mut row| {
                match row["mode"].as_str().unwrap() {
                    "idle" => {}
                    "working" => row["working"][0]["agent"] = agent.clone(),
                    "message" => row["message"]["agent"] = agent.clone(),
                    _ => row["item"]["agent"] = agent.clone(),
                }
                row
            })
            .collect()
    }

    #[test]
    fn all_seven_presentation_modes_follow_the_contract() {
        let fixtures = fixtures();
        assert_eq!(fixtures.len(), 7);
        for row in fixtures {
            assert!(valid(&row), "{row}");
        }
    }

    #[test]
    fn invalid_keys_and_values_cannot_be_published() {
        let fixtures = fixtures();
        let cases = [
            (0, "/serverId", json!("🙂".repeat(81))),
            (1, "/working/0/agent/avatarHue", json!(40)),
            (2, "/unreadCount", json!(10_001)),
            (2, "/message/text", json!("")),
            (3, "/item/requestId", json!(9_007_199_254_740_992u64)),
            (3, "/item/questions/0/options/0/description", json!(null)),
            (
                4,
                "/item/approval/permissions/fileSystem/read",
                json!(["a", "b", "c", "d"]),
            ),
            (5, "/item/detail", json!(false)),
            (6, "/item/turnId", json!(false)),
        ];
        for (i, field, replacement) in cases {
            let mut row = fixtures[i].clone();
            *row.pointer_mut(field).unwrap() = replacement;
            assert!(!valid(&row), "{field}");
        }
        let mut row = fixtures[5].clone();
        row["item"].as_object_mut().unwrap().remove("detail");
        assert!(!valid(&row));
    }

    #[test]
    fn only_the_exact_registered_renderer_can_read_the_presentation() {
        let root = "http://tauri.localhost/";
        let label = "dynamic-island-fixture";
        let helper = format!("{root}{PAGE}");
        let mut state = State {
            overlay: Some(Overlay {
                label: label.into(),
                url: helper.clone(),
                input: InputState::default(),
            }),
            presentation: fixtures().remove(1),
            ..State::default()
        };
        assert_eq!(state.sender("main", "main", root, true), Sender::Main);
        assert_eq!(state.sender("main", "main", root, false), Sender::Other);
        assert_eq!(state.sender("main", "main", &helper, false), Sender::Other);
        assert_eq!(state.sender("chat-1", "chat-1", root, true), Sender::Other);
        assert_eq!(state.sender(label, label, &helper, false), Sender::Overlay);
        assert_eq!(state.sender(label, "main", &helper, false), Sender::Other);
        assert_eq!(state.sender(label, label, root, false), Sender::Other);
        state.destroyed("dynamic-island-outdated");
        assert_eq!(state.presentation["mode"], "working");
        assert_eq!(state.sender(label, label, &helper, false), Sender::Overlay);
        assert_eq!(state.destroyed("main").unwrap().label, label);
        assert_eq!(state.sender(label, label, &helper, false), Sender::Other);
        assert_eq!(state.sender("main", "main", root, true), Sender::Other);
        assert_eq!(state.presentation, idle());
    }

    #[test]
    fn presentation_visibility_respects_enable_and_idle_settings() {
        let mut preference = default_preference();
        let fixtures = fixtures();
        assert!(valid_preference(&preference));
        assert!(!visible(&fixtures[1], &preference));
        preference["enabled"] = json!(true);
        assert!(visible(&idle(), &preference));
        preference["idleVisible"] = json!(false);
        assert!(!visible(&idle(), &preference));
        assert!(visible(&fixtures[1], &preference));
        preference["widthPercent"] = json!(23);
        assert!(!valid_preference(&preference));
    }
}
