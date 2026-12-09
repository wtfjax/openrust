use serde_json::{Value, json};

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

pub(crate) struct Navigation {
    pub event: Value,
    pub reveal: bool,
}

pub(crate) fn navigation(input: &Value, presentation: &Value) -> Result<Navigation, String> {
    let rejected = || "Agent Dock action is invalid or its target is unavailable.".to_owned();
    let kind = input["type"].as_str().ok_or_else(rejected)?;
    if presentation["serverId"] != "local" {
        return Err(rejected());
    }
    let rows = |key: &str| presentation[key].as_array().into_iter().flatten();
    let displayed = |kind: &str, id: &str| {
        rows("seats").any(|seat| seat["kind"] == kind && seat[kind]["id"] == id)
            || (kind == "agent"
                && ["agents", "available"]
                    .into_iter()
                    .flat_map(rows)
                    .any(|agent| agent["id"] == id))
            || (kind == "channel" && rows("availableChannels").any(|channel| channel["id"] == id))
    };
    let identifier = |value: &Value| {
        value
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.encode_utf16().count() <= 128)
    };
    let mut event = json!({"type": kind});
    let reveal = match kind {
        "open-settings" => true,
        "hide" => false,
        _ if input["serverId"] != "local" => return Err(rejected()),
        "open-chat" => {
            let seat = &input["seat"];
            if seat.is_null() && input.get("seat").is_some() {
                event["seat"] = Value::Null;
            } else {
                let kind = seat["kind"]
                    .as_str()
                    .filter(|kind| matches!(*kind, "agent" | "channel"))
                    .ok_or_else(rejected)?;
                let id = seat["id"]
                    .as_str()
                    .filter(|_| identifier(&seat["id"]))
                    .ok_or_else(rejected)?;
                if !displayed(kind, id) {
                    return Err(rejected());
                }
                event["seat"] = json!({"kind": kind, "id": id});
            }
            false
        }
        "open-agent" | "open-window" | "open-channel" => {
            let (target, key) = if kind == "open-channel" {
                ("channel", "channelId")
            } else {
                ("agent", "agentId")
            };
            let id = input[key]
                .as_str()
                .filter(|_| identifier(&input[key]))
                .ok_or_else(rejected)?;
            if !displayed(target, id) {
                return Err(rejected());
            }
            event[key] = json!(id);
            kind != "open-window"
        }
        _ => return Err(rejected()),
    };
    if !matches!(kind, "open-settings" | "hide") {
        event["serverId"] = json!("local");
    }
    Ok(Navigation { event, reveal })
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
            || !list("seats", 24)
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
        let navigation = navigation(&input, &displayed).unwrap();
        assert!(!navigation.reveal);
        assert_eq!(
            navigation.event["seat"],
            json!({"kind":"agent","id":"agent-1"})
        );
        input["seat"]["id"] = json!("stale");
        assert!(super::navigation(&input, &displayed).is_err());
        input["type"] = json!("send");
        assert!(super::navigation(&input, &displayed).is_err());
    }
}
