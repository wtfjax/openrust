use crate::agent_dock_layout::{Bounds, saved_offset};
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Start,
    Move,
    End,
}

impl Phase {
    pub(crate) fn parse(value: &Value) -> Result<Self, String> {
        match value.as_str() {
            Some("start") => Ok(Self::Start),
            Some("move") => Ok(Self::Move),
            Some("end") => Ok(Self::End),
            _ => Err("Agent Dock drag phase is invalid.".into()),
        }
    }
}

#[derive(Default)]
pub(crate) struct DragState {
    active: Option<Gesture>,
    // Bridge the gap between reporting a move and the renderer republishing
    // the offset it saved with the existing Agent Dock preference.
    pending: HashMap<u64, f64>,
}

struct Gesture {
    display: u64,
    pointer_start: f64,
    window_start: i32,
    initial_offset: f64,
    offset: f64,
}

impl DragState {
    pub(crate) fn start(&mut self, display: u64, pointer: f64, window_y: i32, offset: f64) {
        if self.active.is_none() && pointer.is_finite() {
            self.active = Some(Gesture {
                display,
                pointer_start: pointer,
                window_start: window_y,
                initial_offset: offset,
                offset,
            });
        }
    }

    pub(crate) fn owns(&self, display: u64) -> bool {
        self.active
            .as_ref()
            .is_some_and(|drag| drag.display == display)
    }

    pub(crate) fn calculate(
        &self,
        display: u64,
        pointer: Option<f64>,
        area: Bounds,
        height: u32,
    ) -> Option<f64> {
        let drag = self
            .active
            .as_ref()
            .filter(|drag| drag.display == display)?;
        let Some(pointer) = pointer.filter(|pointer| pointer.is_finite()) else {
            return Some(drag.offset);
        };
        let y = f64::from(drag.window_start) + (pointer - drag.pointer_start);
        Some(area.dock_offset(height, y))
    }

    pub(crate) fn applied(&mut self, display: u64, phase: Phase, offset: f64) -> bool {
        let Some(drag) = self.active.as_mut().filter(|drag| drag.display == display) else {
            return false;
        };
        if phase == Phase::End {
            self.active = None;
            self.pending.insert(display, offset);
            return true;
        }
        drag.offset = offset;
        false
    }

    pub(crate) fn cancel(&mut self, display: u64) -> Option<f64> {
        if self.owns(display) {
            return self.active.take().map(|drag| drag.initial_offset);
        }
        None
    }

    pub(crate) fn offset(&self, display: u64) -> Option<f64> {
        self.active
            .as_ref()
            .filter(|drag| drag.display == display)
            .map(|drag| drag.offset)
            .or_else(|| self.pending.get(&display).copied())
    }

    pub(crate) fn acknowledge(&mut self, value: &Value) {
        self.pending.retain(|display, pending| {
            !saved_offset(value, *display)
                .is_some_and(|offset| (offset - *pending).abs() <= f64::EPSILON)
        });
    }

    pub(crate) fn retain_connected(&mut self, connected: &[u64]) {
        self.pending
            .retain(|display, _| connected.contains(display));
    }
}

pub(crate) fn moved_event(display_id: u64, offset: f64, bounds: Bounds) -> Value {
    let mut event = json!({"displayId":display_id,"offset":offset});
    if let Some(bounds) = bounds.wire() {
        event["bounds"] = bounds;
    }
    event
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_dock_layout::display_offset;

    // 150% monitor above/left of the main monitor, with a reserved top strip.
    const DISPLAY: Bounds = Bounds {
        x: -2560,
        y: -1440,
        width: 2560,
        height: 1440,
    };
    const WORK: Bounds = Bounds {
        x: -2560,
        y: -1380,
        width: 2560,
        height: 1380,
    };
    const HEIGHT: u32 = 960;

    #[test]
    fn owner_deltas_stay_in_the_original_physical_work_area() {
        let initial = WORK.dock_y(HEIGHT, 0.5);
        let mut drag = DragState::default();
        drag.start(41, -1000.0, initial, 0.5);
        drag.start(42, 20.0, 0, 0.5);
        assert_eq!(drag.calculate(42, Some(200.0), WORK, HEIGHT), None);
        assert_eq!(drag.calculate(41, Some(-2000.0), WORK, HEIGHT), Some(0.0));
        assert_eq!(drag.calculate(41, Some(200.0), WORK, HEIGHT), Some(1.0));
        assert_eq!(drag.calculate(41, Some(-895.0), WORK, HEIGHT), Some(0.75));
        assert_eq!(WORK.dock_y(HEIGHT, 0.75), -1065);
        assert!(!drag.applied(41, Phase::Move, 0.75));
        assert_eq!(drag.offset(41), Some(0.75));
        assert_eq!(drag.offset(42), None);
        assert_eq!(drag.calculate(41, None, WORK, HEIGHT), Some(0.75));
        assert_eq!(
            drag.calculate(41, Some(-800.0), WORK, WORK.height),
            Some(0.5)
        );
    }

    #[test]
    fn completion_emits_once_and_holds_the_offset_until_the_preference_comes_back() {
        let mut drag = DragState::default();
        drag.start(41, -1000.0, WORK.dock_y(HEIGHT, 0.5), 0.5);
        assert!(drag.applied(41, Phase::End, 0.75));
        assert!(!drag.applied(41, Phase::End, 0.75));
        drag.acknowledge(&json!({"offsets":[{"displayId":41,"offset":0.5}]}));
        assert_eq!(drag.offset(41), Some(0.75));

        let event = moved_event(41, 0.75, DISPLAY);
        assert_eq!(
            event,
            json!({"displayId":41,"offset":0.75,
            "bounds":{"x":-2560,"y":-1440,"width":2560,"height":1440}})
        );
        let reloaded = json!({"offsets":[event]});
        drag.acknowledge(&reloaded);
        assert_eq!(drag.offset(41), None);
        assert_eq!(display_offset(&reloaded, 41, DISPLAY, &[41, 42]), 0.75);
        assert_eq!(display_offset(&reloaded, 42, DISPLAY, &[41, 42]), 0.5);
        assert_eq!(display_offset(&reloaded, 44, DISPLAY, &[42, 44]), 0.75);
    }

    #[test]
    fn closing_or_reloading_the_owner_discards_only_the_unfinished_drag() {
        let mut drag = DragState::default();
        drag.start(41, -1000.0, WORK.dock_y(HEIGHT, 0.5), 0.5);
        assert!(drag.applied(41, Phase::End, 0.75));
        drag.start(42, 100.0, 100, 0.3);
        assert!(!drag.applied(42, Phase::Move, 0.7));
        assert_eq!(drag.cancel(41), None);
        assert!(drag.owns(42));
        assert_eq!(drag.cancel(42), Some(0.3));
        assert!(!drag.applied(42, Phase::End, 0.9));
        assert_eq!(drag.offset(42), None);
        assert_eq!(drag.offset(41), Some(0.75));
        drag.retain_connected(&[42]);
        assert_eq!(drag.offset(41), None);
    }

    #[test]
    fn phases_and_optional_geometry_follow_the_wire_contract() {
        assert_eq!(Phase::parse(&json!("start")), Ok(Phase::Start));
        assert_eq!(Phase::parse(&json!("move")), Ok(Phase::Move));
        assert_eq!(Phase::parse(&json!("end")), Ok(Phase::End));
        assert!(Phase::parse(&json!("cancel")).is_err());
        assert!(Phase::parse(&Value::Null).is_err());
        assert_eq!(
            moved_event(
                4,
                0.5,
                Bounds {
                    x: -100_001,
                    ..DISPLAY
                }
            ),
            json!({"displayId":4,"offset":0.5})
        );
    }
}
