use std::time::{Duration, Instant};

pub(super) const DEFAULT_WIDTH: f64 = 688.0;
pub(super) const INITIAL_HEIGHT: f64 = 160.0;
const HEIGHT_STEP: f64 = 8.0;
const SHRINK_DELAY: Duration = Duration::from_millis(500);

pub(super) struct FrameSizing {
    seq: Option<u64>,
    width: f64,
    height: f64,
    shrink: Option<(Instant, f64)>,
    wake_armed: bool,
}

impl Default for FrameSizing {
    fn default() -> Self {
        Self {
            seq: None,
            width: DEFAULT_WIDTH,
            height: INITIAL_HEIGHT,
            shrink: None,
            wake_armed: false,
        }
    }
}

impl FrameSizing {
    pub(super) fn reset(&mut self) {
        // A wake already queued for this window can serve the new document's deadline.
        *self = Self {
            wake_armed: self.wake_armed,
            ..Self::default()
        };
    }

    pub(super) fn dimensions(&self) -> (f64, f64) {
        (self.width, self.height)
    }

    pub(super) fn accept(&mut self, seq: u64, width: f64, height: f64, now: Instant) -> bool {
        if self.seq.is_some_and(|previous| seq <= previous) {
            return false;
        }
        self.seq = Some(seq);
        self.width = width;
        let height = (height / HEIGHT_STEP).ceil() * HEIGHT_STEP;
        if height >= self.height {
            self.height = height;
            self.shrink = None;
        } else {
            self.shrink = Some((now + SHRINK_DELAY, height));
        }
        true
    }

    pub(super) fn arm_wake(&mut self) -> Option<Instant> {
        let (deadline, _) = self.shrink?;
        if self.wake_armed {
            return None;
        }
        self.wake_armed = true;
        Some(deadline)
    }

    pub(super) fn wake(&mut self, now: Instant) -> bool {
        self.wake_armed = false;
        if let Some((deadline, height)) = self.shrink
            && now >= deadline
        {
            self.shrink = None;
            self.height = height;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_immediately_and_shrinks_after_500_ms() {
        let now = Instant::now();
        let mut sizing = FrameSizing::default();
        assert_eq!(sizing.dimensions(), (688.0, 160.0));
        assert!(sizing.accept(0, 688.0, 191.0, now));
        assert_eq!(sizing.dimensions(), (688.0, 192.0));
        assert_eq!(sizing.arm_wake(), None);

        assert!(sizing.accept(1, 416.0, 95.0, now));
        assert_eq!(sizing.dimensions(), (416.0, 192.0));
        let deadline = now + Duration::from_millis(500);
        assert_eq!(sizing.arm_wake(), Some(deadline));
        assert!(!sizing.wake(deadline - Duration::from_millis(1)));
        assert_eq!(sizing.arm_wake(), Some(deadline));
        assert!(sizing.wake(deadline));
        assert_eq!(sizing.dimensions(), (416.0, 96.0));
        assert_eq!(sizing.arm_wake(), None);
    }

    #[test]
    fn only_a_newer_report_restarts_a_pending_shrink() {
        let now = Instant::now();
        let mut sizing = FrameSizing::default();
        assert!(sizing.accept(2, 500.0, 105.0, now));
        let first_wake = sizing.arm_wake().unwrap();
        let newer = now + Duration::from_millis(200);
        assert!(sizing.accept(3, 430.0, 81.0, newer));
        assert!(!sizing.accept(3, 560.0, 200.0, newer));
        assert!(!sizing.accept(2, 600.0, 50.0, newer));
        assert_eq!(sizing.dimensions(), (430.0, 160.0));
        assert_eq!(sizing.arm_wake(), None);
        assert!(!sizing.wake(first_wake));

        let deadline = newer + Duration::from_millis(500);
        assert_eq!(sizing.arm_wake(), Some(deadline));
        assert!(sizing.wake(deadline));
        assert_eq!(sizing.dimensions(), (430.0, 88.0));
    }

    #[test]
    fn equal_and_growing_heights_cancel_pending_shrinks() {
        let now = Instant::now();
        let mut sizing = FrameSizing::default();
        for (seq, height) in [(1, 160.0), (3, 240.0)] {
            assert!(sizing.accept(seq, 400.0, 80.0, now));
            let deadline = sizing.arm_wake().unwrap();
            assert!(sizing.accept(seq + 1, 450.0, height, now));
            assert!(!sizing.wake(deadline));
            assert_eq!(sizing.dimensions(), (450.0, height));
            assert_eq!(sizing.arm_wake(), None);
        }
    }

    #[test]
    fn reload_discards_the_old_frame_and_accepts_the_new_documents_sequence() {
        let now = Instant::now();
        let mut sizing = FrameSizing::default();
        assert!(sizing.accept(40, 440.0, 96.0, now));
        let old_deadline = sizing.arm_wake().unwrap();
        sizing.reset();
        assert_eq!(sizing.dimensions(), (688.0, 160.0));

        let new_report = now + Duration::from_millis(100);
        assert!(sizing.accept(1, 400.0, 0.0, new_report));
        assert_eq!(sizing.arm_wake(), None);
        assert!(!sizing.wake(old_deadline));
        let deadline = new_report + Duration::from_millis(500);
        assert_eq!(sizing.arm_wake(), Some(deadline));
        assert!(sizing.wake(deadline));
        assert_eq!(sizing.dimensions(), (400.0, 0.0));
    }
}
