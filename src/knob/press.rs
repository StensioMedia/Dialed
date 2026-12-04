//! Single press = next mode, double press = mute. Owner: step 2-logic.

/// Default double-press window in milliseconds.
#[cfg(test)]
use dialed_config::DEFAULT_WINDOW_MS;

/// Decision made by the detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressAction {
    NextMode,
    Mute,
}

/// Distinguishes single from double press. Time is injected in milliseconds.
#[derive(Debug, Clone)]
pub struct PressDetector {
    window_ms: u64,
    /// Time of a lone press that is still waiting for a possible second one.
    pending: Option<u64>,
}

impl PressDetector {
    pub fn new(window_ms: u64) -> Self {
        Self { window_ms, pending: None }
    }

    /// Register a press. A second press inside the window gives `Mute`.
    pub fn on_press(&mut self, now_ms: u64) -> Option<PressAction> {
        match self.pending {
            Some(t) if now_ms < t.saturating_add(self.window_ms) => {
                self.pending = None;
                Some(PressAction::Mute)
            }
            // Stale pending press (poll was late): settle it, start a new one.
            Some(_) => {
                self.pending = Some(now_ms);
                Some(PressAction::NextMode)
            }
            None => {
                self.pending = Some(now_ms);
                None
            }
        }
    }

    /// `NextMode` once a lone press has outlived the window.
    pub fn poll(&mut self, now_ms: u64) -> Option<PressAction> {
        match self.pending {
            Some(t) if now_ms >= t.saturating_add(self.window_ms) => {
                self.pending = None;
                Some(PressAction::NextMode)
            }
            _ => None,
        }
    }

    /// When the pending press expires, if any.
    pub fn deadline(&self) -> Option<u64> {
        self.pending.map(|t| t.saturating_add(self.window_ms))
    }

    /// Settle a pending press now as `NextMode` (call when the knob turns).
    pub fn flush(&mut self) -> Option<PressAction> {
        self.pending.take().map(|_| PressAction::NextMode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d() -> PressDetector {
        PressDetector::new(DEFAULT_WINDOW_MS)
    }

    #[test]
    fn single_press_resolves_after_window() {
        let mut d = d();
        assert_eq!(d.on_press(1000), None);
        assert_eq!(d.poll(1299), None);
        assert_eq!(d.poll(1300), Some(PressAction::NextMode));
        assert_eq!(d.poll(2000), None);
    }

    #[test]
    fn double_press_gives_mute_only() {
        let mut d = d();
        assert_eq!(d.on_press(1000), None);
        assert_eq!(d.on_press(1200), Some(PressAction::Mute));
        assert_eq!(d.poll(5000), None);
        assert_eq!(d.deadline(), None);
    }

    #[test]
    fn slow_presses_give_two_next_mode() {
        let mut d = d();
        assert_eq!(d.on_press(1000), None);
        assert_eq!(d.poll(1300), Some(PressAction::NextMode));
        assert_eq!(d.on_press(2000), None);
        assert_eq!(d.poll(2300), Some(PressAction::NextMode));
    }

    #[test]
    fn late_second_press_without_poll_settles_first() {
        let mut d = d();
        assert_eq!(d.on_press(1000), None);
        assert_eq!(d.on_press(1300), Some(PressAction::NextMode));
        assert_eq!(d.deadline(), Some(1600));
        assert_eq!(d.poll(1600), Some(PressAction::NextMode));
    }

    #[test]
    fn third_press_after_double_starts_new_pending() {
        let mut d = d();
        d.on_press(1000);
        assert_eq!(d.on_press(1100), Some(PressAction::Mute));
        assert_eq!(d.on_press(1200), None);
        assert_eq!(d.deadline(), Some(1500));
        assert_eq!(d.poll(1500), Some(PressAction::NextMode));
    }

    #[test]
    fn deadline_and_flush() {
        let mut d = d();
        assert_eq!(d.deadline(), None);
        assert_eq!(d.flush(), None);
        d.on_press(1000);
        assert_eq!(d.deadline(), Some(1300));
        assert_eq!(d.flush(), Some(PressAction::NextMode));
        assert_eq!(d.deadline(), None);
        assert_eq!(d.poll(2000), None);
    }
}
