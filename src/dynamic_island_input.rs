use serde_json::Value;

pub(crate) const INTERACTIVE: &str = "dynamic-island:set-interactive";
pub(crate) const INPUT_REGION: &str = "dynamic-island:set-input-region";
const MAX_RECTS: usize = 8;
const MAX_EXTENT: i32 = 100_000;
const INVALID_REGION: &str = "Dynamic Island input region is invalid.";
const INVALID_INTERACTION: &str = "Dynamic Island interaction state is required.";

pub(crate) fn set_xwayland(input: &Value) -> Result<Value, String> {
    if !input["enabled"].is_boolean() {
        return Err("XWayland state is required.".into());
    }
    // Upstream accepts this preference without applying it outside Linux.
    Ok(Value::Null)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy)]
pub(crate) struct Viewport {
    pub scale: f64,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy)]
pub(crate) struct FocusTarget {
    pub handle: usize,
    pub process: u32,
    pub thread: u32,
}

pub(crate) enum Change {
    Keyboard(bool),
    Region(Vec<Rect>),
    Refresh,
    Reset,
}

impl Change {
    pub(crate) fn keyboard(input: &Value, require_pointer: bool) -> Result<Self, String> {
        let interactive = input["interactive"].as_bool().ok_or(INVALID_INTERACTION)?;
        let keyboard = match input.get("keyboard") {
            Some(value) => value.as_bool().ok_or(INVALID_INTERACTION)?,
            None => false,
        };
        Ok(Self::Keyboard(
            keyboard && (interactive || !require_pointer),
        ))
    }

    pub(crate) fn parse(channel: &str, input: &Value) -> Result<Self, String> {
        if channel == INTERACTIVE {
            return Self::keyboard(input, true);
        }
        let rows = input
            .as_array()
            .filter(|rows| rows.len() <= MAX_RECTS)
            .ok_or(INVALID_REGION)?;
        let mut rects = Vec::with_capacity(rows.len());
        for row in rows {
            let left = coordinate(row, "x", 0)?;
            let top = coordinate(row, "y", 0)?;
            let right = left + coordinate(row, "width", 1)?;
            let bottom = top + coordinate(row, "height", 1)?;
            rects.push(Rect {
                left,
                top,
                right,
                bottom,
            });
        }
        Ok(Self::Region(rects))
    }
}

fn coordinate(row: &Value, key: &str, min: i32) -> Result<i32, String> {
    let value = row[key]
        .as_f64()
        .filter(|value| {
            value.fract() == 0.0 && (f64::from(min)..=f64::from(MAX_EXTENT)).contains(value)
        })
        .ok_or(INVALID_REGION)?;
    Ok(value as i32)
}

pub(crate) trait Transport {
    fn viewport(&self) -> Result<Viewport, String>;
    fn set_region(&mut self, rects: &[Rect]) -> Result<(), String>;
    fn take_keyboard(&mut self) -> Result<Option<FocusTarget>, String>;
    fn release_keyboard(&mut self, previous: Option<FocusTarget>) -> Result<(), String>;
}

#[derive(Clone, Default)]
enum Keyboard {
    #[default]
    Released,
    Focused(Option<FocusTarget>),
}

#[derive(Clone, Default)]
pub(crate) struct InputState {
    logical: Vec<Rect>,
    applied: Vec<Rect>,
    keyboard: Keyboard,
    generation: u64,
    needs_clear: bool,
}

impl InputState {
    pub(crate) fn begin_document(&mut self) {
        self.generation += 1;
        self.needs_clear = true;
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn needs_clear(&self) -> bool {
        self.needs_clear
    }

    pub(crate) fn update(
        &mut self,
        change: Change,
        transport: &mut impl Transport,
    ) -> Result<(), String> {
        if self.needs_clear || matches!(change, Change::Reset) {
            self.reset(transport)?;
        }
        match change {
            Change::Keyboard(true) => {
                if self.applied.is_empty() {
                    return Err("Dynamic Island has no active input region.".into());
                }
                if matches!(self.keyboard, Keyboard::Released) {
                    self.keyboard = Keyboard::Focused(transport.take_keyboard()?);
                }
                Ok(())
            }
            Change::Keyboard(false) => self.release(transport),
            Change::Region(region) => self
                .change_region(region, transport)
                .and_then(|()| self.release_without_region(transport)),
            Change::Refresh => self
                .change_region(self.logical.clone(), transport)
                .and_then(|()| self.release_without_region(transport)),
            Change::Reset => Ok(()),
        }
    }

    fn reset(&mut self, transport: &mut impl Transport) -> Result<(), String> {
        self.logical.clear();
        let region = if self.needs_clear || !self.applied.is_empty() {
            transport.set_region(&[])
        } else {
            Ok(())
        };
        self.needs_clear = region.is_err();
        if region.is_ok() {
            self.applied.clear();
        }
        region.and(self.release(transport))
    }

    fn release(&mut self, transport: &mut impl Transport) -> Result<(), String> {
        if let Keyboard::Focused(previous) = self.keyboard {
            transport.release_keyboard(previous)?;
            self.keyboard = Keyboard::Released;
        }
        Ok(())
    }

    fn change_region(
        &mut self,
        region: Vec<Rect>,
        transport: &mut impl Transport,
    ) -> Result<(), String> {
        let applied = if region.is_empty() {
            Ok(Vec::new())
        } else {
            transport
                .viewport()
                .and_then(|viewport| scale_region(&region, viewport))
        }
        .and_then(|pixels| {
            if pixels != self.applied {
                transport.set_region(&pixels)?;
            }
            Ok(pixels)
        });
        self.applied = match applied {
            Ok(pixels) => pixels,
            Err(error) => {
                // A valid update supersedes the previous shape even if Windows
                // cannot apply the replacement.
                let _ = self.reset(transport);
                return Err(error);
            }
        };
        self.logical = region;
        Ok(())
    }

    fn release_without_region(&mut self, transport: &mut impl Transport) -> Result<(), String> {
        if self.applied.is_empty() {
            self.release(transport)?;
        }
        Ok(())
    }
}

fn scale_region(rects: &[Rect], viewport: Viewport) -> Result<Vec<Rect>, String> {
    if !viewport.scale.is_finite()
        || viewport.scale <= 0.0
        || viewport.width <= 0
        || viewport.height <= 0
    {
        return Err("Dynamic Island viewport is unavailable.".into());
    }
    let scale = |coordinate| f64::from(coordinate) * viewport.scale;
    Ok(rects
        .iter()
        .filter_map(|rect| {
            let left = (scale(rect.left).floor() as i32).min(viewport.width);
            let top = (scale(rect.top).floor() as i32).min(viewport.height);
            let right = (scale(rect.right).ceil() as i32).min(viewport.width);
            let bottom = (scale(rect.bottom).ceil() as i32).min(viewport.height);
            (right > left && bottom > top).then_some(Rect {
                left,
                top,
                right,
                bottom,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Debug, PartialEq, Eq)]
    enum Event {
        Region(Vec<Rect>),
        TakeKeyboard,
        Restore(usize),
    }

    struct Mock {
        viewport: Viewport,
        events: Vec<Event>,
        fail_region: bool,
        fail_focus: bool,
    }

    impl Mock {
        fn new() -> Self {
            Self {
                viewport: Viewport {
                    scale: 1.25,
                    width: 100,
                    height: 100,
                },
                events: Vec::new(),
                fail_region: false,
                fail_focus: false,
            }
        }
    }

    impl Transport for Mock {
        fn viewport(&self) -> Result<Viewport, String> {
            Ok(self.viewport)
        }

        fn set_region(&mut self, rects: &[Rect]) -> Result<(), String> {
            if self.fail_region {
                return Err("region failed".into());
            }
            self.events.push(Event::Region(rects.to_vec()));
            Ok(())
        }

        fn take_keyboard(&mut self) -> Result<Option<FocusTarget>, String> {
            if self.fail_focus {
                return Err("focus failed".into());
            }
            self.events.push(Event::TakeKeyboard);
            Ok(Some(FocusTarget {
                handle: 17,
                process: 1,
                thread: 2,
            }))
        }

        fn release_keyboard(&mut self, previous: Option<FocusTarget>) -> Result<(), String> {
            self.events.push(Event::Restore(previous.unwrap().handle));
            Ok(())
        }
    }

    #[test]
    fn requests_match_pinned_interaction_and_rectangle_limits() {
        let fixtures: Value =
            serde_json::from_str(include_str!("../tests/fixtures/dynamic-island-input.json"))
                .unwrap();
        for item in fixtures["interactive"].as_array().unwrap() {
            let state = Change::parse(INTERACTIVE, &item["input"]);
            assert_eq!(state.is_ok(), item["valid"] == true);
            if let Ok(Change::Keyboard(keyboard)) = state {
                assert_eq!(keyboard, item["focus"] == true);
            }
        }
        for item in fixtures["regions"].as_array().unwrap() {
            assert_eq!(
                Change::parse(INPUT_REGION, &item["input"]).is_ok(),
                item["valid"] == true
            );
        }
        let rect = json!({"x":0,"y":0,"width":1,"height":1});
        assert!(Change::parse(INPUT_REGION, &json!(vec![rect.clone(); 8])).is_ok());
        assert!(Change::parse(INPUT_REGION, &json!(vec![rect; 9])).is_err());
    }

    #[test]
    fn windows_xwayland_matches_the_validated_upstream_noop() {
        for state in [true, false] {
            assert_eq!(set_xwayland(&json!({ "enabled": state })), Ok(Value::Null));
        }
        assert!(set_xwayland(&json!({ "enabled": "true" })).is_err());
        assert!(set_xwayland(&json!({})).is_err());
        let keyboard = json!({"interactive": false, "keyboard": true});
        assert!(matches!(
            Change::keyboard(&keyboard, false),
            Ok(Change::Keyboard(true))
        ));
        assert!(matches!(
            Change::keyboard(&keyboard, true),
            Ok(Change::Keyboard(false))
        ));
    }

    fn region() -> Change {
        Change::parse(
            INPUT_REGION,
            &json!([
                {"x":3,"y":7,"width":100,"height":33}, {"x":1000,"y":0,"width":20,"height":20},
            ]),
        )
        .unwrap()
    }

    #[test]
    fn pointer_region_is_clipped_and_keyboard_is_released_when_region_empties() {
        let mut state = InputState::default();
        let mut mock = Mock::new();
        assert!(state.update(Change::Keyboard(true), &mut mock).is_err());
        state.update(region(), &mut mock).unwrap();
        state.update(Change::Keyboard(false), &mut mock).unwrap();
        state.update(Change::Keyboard(true), &mut mock).unwrap();
        state.update(Change::Keyboard(true), &mut mock).unwrap();
        mock.viewport.scale = 2.0;
        state.update(Change::Refresh, &mut mock).unwrap();
        state.update(Change::Refresh, &mut mock).unwrap();
        state.update(Change::Region(Vec::new()), &mut mock).unwrap();
        state.update(Change::Reset, &mut mock).unwrap();
        assert_eq!(
            mock.events,
            [
                Event::Region(vec![Rect {
                    left: 3,
                    top: 8,
                    right: 100,
                    bottom: 50
                }]),
                Event::TakeKeyboard,
                Event::Region(vec![Rect {
                    left: 6,
                    top: 14,
                    right: 100,
                    bottom: 80
                }]),
                Event::Region(Vec::new()),
                Event::Restore(17),
            ]
        );
    }

    #[test]
    fn native_errors_keep_model_retriable_and_reset_still_releases_focus() {
        let mut state = InputState::default();
        let mut mock = Mock::new();
        mock.fail_region = true;
        assert!(state.update(region(), &mut mock).is_err());
        assert!(state.update(Change::Keyboard(true), &mut mock).is_err());
        mock.fail_region = false;
        state.update(region(), &mut mock).unwrap();
        mock.fail_focus = true;
        assert!(state.update(Change::Keyboard(true), &mut mock).is_err());
        mock.fail_focus = false;
        state.update(Change::Keyboard(true), &mut mock).unwrap();
        mock.fail_region = true;
        assert!(state.update(Change::Reset, &mut mock).is_err());
        assert!(state.needs_clear());
        assert_eq!(mock.events.last(), Some(&Event::Restore(17)));
        mock.fail_region = false;
        state.update(Change::Refresh, &mut mock).unwrap();
        assert_eq!(mock.events.last(), Some(&Event::Region(Vec::new())));
        assert!(!state.needs_clear());
    }

    #[test]
    fn reload_clears_previous_shape_and_focus_before_applying_the_new_document() {
        let mut state = InputState::default();
        let mut mock = Mock::new();
        state.update(region(), &mut mock).unwrap();
        state.update(Change::Keyboard(true), &mut mock).unwrap();
        let old_generation = state.generation();
        state.begin_document();
        assert_ne!(state.generation(), old_generation);

        // The new renderer may send its shape before the queued refresh runs.
        let replacement = Rect {
            left: 0,
            top: 0,
            right: 16,
            bottom: 8,
        };
        mock.viewport.scale = 1.0;
        mock.events.clear();
        state
            .update(Change::Region(vec![replacement]), &mut mock)
            .unwrap();
        state.update(Change::Refresh, &mut mock).unwrap();
        assert_eq!(
            mock.events,
            [
                Event::Region(Vec::new()),
                Event::Restore(17),
                Event::Region(vec![replacement])
            ]
        );
    }

    #[test]
    fn failed_geometry_replacement_clears_the_old_shape_without_reviving_it() {
        let mut state = InputState::default();
        let mut mock = Mock::new();
        state.update(region(), &mut mock).unwrap();
        state.update(Change::Keyboard(true), &mut mock).unwrap();
        mock.events.clear();

        mock.viewport.width = 0;
        assert!(state.update(Change::Refresh, &mut mock).is_err());
        mock.viewport.width = 100;
        state.update(Change::Refresh, &mut mock).unwrap();
        assert!(state.update(Change::Keyboard(true), &mut mock).is_err());
        assert_eq!(mock.events, [Event::Region(Vec::new()), Event::Restore(17)]);
    }
}
