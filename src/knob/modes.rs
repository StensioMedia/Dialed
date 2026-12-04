//! Knob modes and what a turn does in each mode. Owner: step 2-logic.

pub use dialed_config::{Mode, ModeSettings};

/// Turn direction of the knob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
}

/// Platform-neutral action that the injector turns into SendInput calls.
/// Wheel deltas are in WHEEL_DELTA units (120 = one notch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Wheel(i32),
    HWheel(i32),
    CtrlWheel(i32),
    ArrowLeft,
    ArrowRight,
    VolumeUp,
    VolumeDown,
    VolumeMute,
}

const NOTCH: i32 = 120;

/// What one notch in direction `dir` does in `mode`.
pub fn action(mode: Mode, dir: Dir, s: &ModeSettings) -> Action {
    let right = (dir == Dir::Right) != s.reverse;
    let speed = i32::from(s.scroll_speed.clamp(1, 5));
    let sign = if right { 1 } else { -1 };
    match mode {
        Mode::Scroll => Action::Wheel(-sign * NOTCH * speed),
        Mode::HScroll => Action::HWheel(sign * NOTCH * speed),
        Mode::Zoom => Action::CtrlWheel(sign * NOTCH),
        Mode::Volume if right => Action::VolumeUp,
        Mode::Volume => Action::VolumeDown,
        Mode::Frame if right => Action::ArrowRight,
        Mode::Frame => Action::ArrowLeft,
    }
}

/// Next enabled mode after `current`, wrapping around.
pub fn next_mode(current: Mode, s: &ModeSettings) -> Mode {
    match s.enabled.iter().position(|&m| m == current) {
        Some(i) => s.enabled[(i + 1) % s.enabled.len()],
        None => s.enabled.first().copied().unwrap_or(current),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s() -> ModeSettings {
        ModeSettings::default()
    }

    #[test]
    fn each_mode_and_direction() {
        let s = s();
        assert_eq!(action(Mode::Scroll, Dir::Right, &s), Action::Wheel(-120));
        assert_eq!(action(Mode::Scroll, Dir::Left, &s), Action::Wheel(120));
        assert_eq!(action(Mode::HScroll, Dir::Right, &s), Action::HWheel(120));
        assert_eq!(action(Mode::HScroll, Dir::Left, &s), Action::HWheel(-120));
        assert_eq!(action(Mode::Zoom, Dir::Right, &s), Action::CtrlWheel(120));
        assert_eq!(action(Mode::Zoom, Dir::Left, &s), Action::CtrlWheel(-120));
        assert_eq!(action(Mode::Volume, Dir::Right, &s), Action::VolumeUp);
        assert_eq!(action(Mode::Volume, Dir::Left, &s), Action::VolumeDown);
        assert_eq!(action(Mode::Frame, Dir::Right, &s), Action::ArrowRight);
        assert_eq!(action(Mode::Frame, Dir::Left, &s), Action::ArrowLeft);
    }

    #[test]
    fn reverse_swaps_all_modes() {
        let s = ModeSettings { reverse: true, ..s() };
        assert_eq!(action(Mode::Scroll, Dir::Right, &s), Action::Wheel(120));
        assert_eq!(action(Mode::HScroll, Dir::Right, &s), Action::HWheel(-120));
        assert_eq!(action(Mode::Zoom, Dir::Right, &s), Action::CtrlWheel(-120));
        assert_eq!(action(Mode::Volume, Dir::Right, &s), Action::VolumeDown);
        assert_eq!(action(Mode::Volume, Dir::Left, &s), Action::VolumeUp);
        assert_eq!(action(Mode::Frame, Dir::Right, &s), Action::ArrowLeft);
        assert_eq!(action(Mode::Frame, Dir::Left, &s), Action::ArrowRight);
    }

    #[test]
    fn scroll_speed_multiplies_and_clamps() {
        let mk = |v| ModeSettings { scroll_speed: v, ..s() };
        assert_eq!(action(Mode::Scroll, Dir::Right, &mk(3)), Action::Wheel(-360));
        assert_eq!(action(Mode::HScroll, Dir::Right, &mk(5)), Action::HWheel(600));
        assert_eq!(action(Mode::Scroll, Dir::Right, &mk(0)), Action::Wheel(-120));
        assert_eq!(action(Mode::Scroll, Dir::Right, &mk(9)), Action::Wheel(-600));
        // Speed does not affect zoom.
        assert_eq!(action(Mode::Zoom, Dir::Right, &mk(5)), Action::CtrlWheel(120));
    }

    #[test]
    fn rotation_wraps() {
        let s = s();
        assert_eq!(next_mode(Mode::Scroll, &s), Mode::Volume);
        assert_eq!(next_mode(Mode::Volume, &s), Mode::Zoom);
        assert_eq!(next_mode(Mode::Zoom, &s), Mode::Scroll);
    }

    #[test]
    fn rotation_skips_disabled() {
        let s = ModeSettings { enabled: vec![Mode::Scroll, Mode::Frame], ..s() };
        assert_eq!(next_mode(Mode::Scroll, &s), Mode::Frame);
        assert_eq!(next_mode(Mode::Frame, &s), Mode::Scroll);
    }

    #[test]
    fn current_missing_gives_first() {
        let s = s();
        assert_eq!(next_mode(Mode::Frame, &s), Mode::Scroll);
    }

    #[test]
    fn empty_list_keeps_current() {
        let s = ModeSettings { enabled: vec![], ..s() };
        assert_eq!(next_mode(Mode::Zoom, &s), Mode::Zoom);
    }

    #[test]
    fn single_mode_stays() {
        let s = ModeSettings { enabled: vec![Mode::Zoom], ..s() };
        assert_eq!(next_mode(Mode::Zoom, &s), Mode::Zoom);
    }

    #[test]
    fn icons() {
        assert_eq!(Mode::Scroll.icon(), "🖱");
        assert_eq!(Mode::Volume.icon(), "🔊");
        assert_eq!(Mode::Zoom.icon(), "🔍");
        assert_eq!(Mode::HScroll.icon(), "↔");
        assert_eq!(Mode::Frame.icon(), "🎞");
    }

    #[test]
    fn all_lists_each_mode_once() {
        for (i, m) in Mode::ALL.iter().enumerate() {
            assert!(!Mode::ALL[..i].contains(m));
        }
    }
}
