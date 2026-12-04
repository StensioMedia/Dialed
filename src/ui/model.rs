//! Pure logic behind the settings window (brief 5-model). No egui, no HID.

use crate::config::{Config, OverlayPosition, RgbConfig};
use crate::device::protocol::{Edit, LightState, Rgb, MAX_LEVEL};
use crate::knob::modes::Mode;

// ---------------------------------------------------------------- knob form

/// One row of the mode list in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeRow {
    pub mode: Mode,
    pub enabled: bool,
}

/// Editable copy of the knob settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnobForm {
    pub modes: Vec<ModeRow>,
    pub scroll_speed: u8,
    pub window_ms: u64,
    pub reverse: bool,
    pub overlay_position: OverlayPosition,
}

impl KnobForm {
    /// All modes as rows: enabled ones first in config order, then the rest in `Mode::ALL` order.
    pub fn from_config(cfg: &Config) -> Self {
        let mut modes: Vec<ModeRow> = Vec::new();
        for &mode in &cfg.enabled_modes {
            if !modes.iter().any(|r| r.mode == mode) {
                modes.push(ModeRow { mode, enabled: true });
            }
        }
        for mode in Mode::ALL {
            if !modes.iter().any(|r| r.mode == mode) {
                modes.push(ModeRow { mode, enabled: false });
            }
        }
        Self {
            modes,
            scroll_speed: cfg.scroll_speed,
            window_ms: cfg.window_ms,
            reverse: cfg.reverse,
            overlay_position: cfg.overlay_position,
        }
    }

    /// Writes the form into `cfg` (last_mode and rgb are kept) and sanitizes it.
    pub fn apply_to(&self, cfg: &mut Config) {
        cfg.enabled_modes = self.modes.iter().filter(|r| r.enabled).map(|r| r.mode).collect();
        cfg.scroll_speed = self.scroll_speed;
        cfg.window_ms = self.window_ms;
        cfg.reverse = self.reverse;
        cfg.overlay_position = self.overlay_position;
        cfg.sanitize();
    }

    /// Flips row `i`. Refuses (false, unchanged) to disable the last enabled row or on a bad index.
    pub fn toggle(&mut self, i: usize) -> bool {
        let Some(row) = self.modes.get(i) else {
            return false;
        };
        if row.enabled && self.modes.iter().filter(|r| r.enabled).count() <= 1 {
            return false;
        }
        self.modes[i].enabled = !self.modes[i].enabled;
        true
    }

    /// Swaps row `i` with the one above; no-op at the top.
    pub fn move_up(&mut self, i: usize) {
        if i > 0 && i < self.modes.len() {
            self.modes.swap(i, i - 1);
        }
    }

    /// Swaps row `i` with the one below; no-op at the bottom.
    pub fn move_down(&mut self, i: usize) {
        if i + 1 < self.modes.len() {
            self.modes.swap(i, i + 1);
        }
    }
}

// -------------------------------------------------------------------- light

/// The keyboard mode Dialed uses for a fixed colour (protocol.md §7.1); 0 = off.
pub const ON_MODE: u16 = 1;

/// What the user changed in the light section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightChange {
    On(bool),
    Color(Rgb),
    /// UI level 0..=5.
    Brightness(u8),
}

/// Edits needed to apply `change` when the keyboard is in `current_mode`.
pub fn plan(current_mode: u16, change: LightChange) -> Vec<Edit> {
    match change {
        LightChange::On(true) if current_mode == 0 => vec![Edit::Mode(ON_MODE)],
        LightChange::On(true) => vec![],
        LightChange::On(false) if current_mode == 0 => vec![],
        LightChange::On(false) => vec![Edit::Mode(0)],
        LightChange::Color(c) => with_on_mode(current_mode, Edit::Color(c)),
        LightChange::Brightness(l) if l > MAX_LEVEL => vec![],
        LightChange::Brightness(l) => with_on_mode(current_mode, Edit::Brightness(l)),
    }
}

fn with_on_mode(current_mode: u16, edit: Edit) -> Vec<Edit> {
    match current_mode {
        0 => vec![],
        ON_MODE => vec![edit],
        _ => vec![Edit::Mode(ON_MODE), edit],
    }
}

/// What the light section shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightView {
    pub on: bool,
    pub color: Rgb,
    pub brightness: u8,
}

const WHITE: Rgb = Rgb { r: 255, g: 255, b: 255 };

/// Light view from a read state. The colour is only trusted for palette 0; otherwise
/// the last saved colour (or white) is shown.
pub fn view(state: &LightState, fallback: Option<RgbConfig>) -> LightView {
    let fallback_color = fallback.map(|f| Rgb { r: f.color[0], g: f.color[1], b: f.color[2] });
    let color = match (state.palette, state.color) {
        (0, Some(c)) => c,
        _ => fallback_color.unwrap_or(WHITE),
    };
    LightView {
        on: state.mode != 0,
        color,
        brightness: (state.bright_raw / 4).min(MAX_LEVEL),
    }
}

impl From<LightView> for RgbConfig {
    fn from(v: LightView) -> Self {
        RgbConfig { color: [v.color.r, v.color.g, v.color.b], brightness: v.brightness, on: v.on }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

pub const QUICK_COLORS: [(&str, Rgb); 8] = [
    ("Vit", rgb(255, 255, 255)),
    ("Röd", rgb(255, 0, 0)),
    ("Orange", rgb(255, 128, 0)),
    ("Gul", rgb(255, 255, 0)),
    ("Grön", rgb(0, 255, 0)),
    ("Cyan", rgb(0, 255, 255)),
    ("Blå", rgb(0, 0, 255)),
    ("Lila", rgb(160, 32, 240)),
];

// ----------------------------------------------------------------- debounce

pub const DEBOUNCE_MS: u64 = 300;

/// Holds the latest value until it has been quiet for `DEBOUNCE_MS`. Time is injected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Debounce<T> {
    pending: Option<(T, u64)>,
}

impl<T> Default for Debounce<T> {
    fn default() -> Self {
        Self { pending: None }
    }
}

impl<T> Debounce<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the pending value and restarts the timer.
    pub fn set(&mut self, value: T, now_ms: u64) {
        self.pending = Some((value, now_ms));
    }

    /// The pending value once `DEBOUNCE_MS` has passed since the last `set`.
    pub fn poll(&mut self, now_ms: u64) -> Option<T> {
        match &self.pending {
            Some((_, at)) if now_ms.saturating_sub(*at) >= DEBOUNCE_MS => self.flush(),
            _ => None,
        }
    }

    /// The pending value at once (window closing).
    pub fn flush(&mut self) -> Option<T> {
        self.pending.take().map(|(v, _)| v)
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            enabled_modes: vec![Mode::Zoom, Mode::Scroll],
            last_mode: Mode::Zoom,
            scroll_speed: 3,
            window_ms: 400,
            reverse: true,
            overlay_position: OverlayPosition::Cursor,
            rgb: Some(RgbConfig { color: [1, 2, 3], brightness: 2, on: true }),
        }
    }

    #[test]
    fn from_config_orders_rows() {
        let f = KnobForm::from_config(&cfg());
        assert_eq!(f.modes.len(), Mode::ALL.len());
        assert_eq!(f.modes[0], ModeRow { mode: Mode::Zoom, enabled: true });
        assert_eq!(f.modes[1], ModeRow { mode: Mode::Scroll, enabled: true });
        let rest: Vec<Mode> = Mode::ALL.into_iter().filter(|m| !matches!(m, Mode::Zoom | Mode::Scroll)).collect();
        let tail: Vec<Mode> = f.modes[2..].iter().map(|r| r.mode).collect();
        assert_eq!(tail, rest);
        assert!(f.modes[2..].iter().all(|r| !r.enabled));
        assert_eq!((f.scroll_speed, f.window_ms, f.reverse), (3, 400, true));
    }

    #[test]
    fn apply_round_trip_keeps_order_and_untouched_fields() {
        let c = cfg();
        let f = KnobForm::from_config(&c);
        let mut out = c.clone();
        f.apply_to(&mut out);
        assert_eq!(out, c);
    }

    #[test]
    fn apply_writes_changes_and_keeps_last_mode_and_rgb() {
        let c = cfg();
        let mut f = KnobForm::from_config(&c);
        f.move_up(1); // Scroll, Zoom
        assert!(f.toggle(2)); // enable the next mode
        f.scroll_speed = 5;
        f.reverse = false;
        f.overlay_position = OverlayPosition::BottomRight;
        let mut out = c.clone();
        f.apply_to(&mut out);
        assert_eq!(out.enabled_modes[..2], [Mode::Scroll, Mode::Zoom]);
        assert_eq!(out.enabled_modes.len(), 3);
        assert_eq!(out.scroll_speed, 5);
        assert!(!out.reverse);
        assert_eq!(out.overlay_position, OverlayPosition::BottomRight);
        assert_eq!(out.last_mode, c.last_mode);
        assert_eq!(out.rgb, c.rgb);
    }

    #[test]
    fn apply_sanitizes() {
        let mut f = KnobForm::from_config(&cfg());
        f.scroll_speed = 99;
        f.window_ms = 1;
        let mut out = cfg();
        f.apply_to(&mut out);
        assert_eq!((out.scroll_speed, out.window_ms), (5, 50));
    }

    #[test]
    fn toggle_refuses_last_enabled() {
        let mut c = cfg();
        c.enabled_modes = vec![Mode::Zoom];
        let mut f = KnobForm::from_config(&c);
        let before = f.clone();
        assert!(!f.toggle(0));
        assert_eq!(f, before);
        assert!(f.toggle(1)); // enable another
        assert!(f.toggle(0)); // now Zoom may go
        assert!(!f.toggle(99));
    }

    #[test]
    fn move_up_down_and_ends() {
        let mut f = KnobForm::from_config(&cfg());
        let orig: Vec<Mode> = f.modes.iter().map(|r| r.mode).collect();
        f.move_up(0);
        f.move_down(f.modes.len() - 1);
        f.move_up(99);
        f.move_down(99);
        assert_eq!(f.modes.iter().map(|r| r.mode).collect::<Vec<_>>(), orig);
        f.move_down(0);
        assert_eq!(f.modes[0].mode, orig[1]);
        assert_eq!(f.modes[1].mode, orig[0]);
        f.move_up(1);
        assert_eq!(f.modes[0].mode, orig[0]);
    }

    fn c(r: u8) -> Rgb {
        Rgb { r, g: 0, b: 0 }
    }

    #[test]
    fn plan_table() {
        use LightChange::*;
        assert_eq!(plan(0, On(true)), vec![Edit::Mode(1)]);
        assert_eq!(plan(1, On(true)), vec![]);
        assert_eq!(plan(5, On(true)), vec![]);
        assert_eq!(plan(0, On(false)), vec![]);
        assert_eq!(plan(1, On(false)), vec![Edit::Mode(0)]);
        assert_eq!(plan(5, On(false)), vec![Edit::Mode(0)]);
        assert_eq!(plan(0, Color(c(9))), vec![]);
        assert_eq!(plan(1, Color(c(9))), vec![Edit::Color(c(9))]);
        assert_eq!(plan(7, Color(c(9))), vec![Edit::Mode(1), Edit::Color(c(9))]);
        assert_eq!(plan(0, Brightness(3)), vec![]);
        assert_eq!(plan(1, Brightness(3)), vec![Edit::Brightness(3)]);
        assert_eq!(plan(7, Brightness(5)), vec![Edit::Mode(1), Edit::Brightness(5)]);
        assert_eq!(plan(1, Brightness(6)), vec![]);
        assert_eq!(plan(7, Brightness(6)), vec![]);
    }

    fn state(mode: u16, bright_raw: u8, palette: u8, color: Option<Rgb>) -> LightState {
        LightState { mode, bright_raw, speed: 0, multicolor: false, palette, color }
    }

    #[test]
    fn view_cases() {
        let fb = Some(RgbConfig { color: [10, 20, 30], brightness: 1, on: true });
        let v = view(&state(1, 0x0C, 0, Some(c(200))), fb);
        assert_eq!(v, LightView { on: true, color: c(200), brightness: 3 });
        // palette != 0 -> fallback, then white
        assert_eq!(view(&state(1, 4, 2, Some(c(200))), fb).color, Rgb { r: 10, g: 20, b: 30 });
        assert_eq!(view(&state(1, 4, 2, Some(c(200))), None).color, WHITE);
        // no colour in the table -> fallback
        assert_eq!(view(&state(1, 4, 0, None), None).color, WHITE);
        // off, and brightness clamp
        let off = view(&state(0, 0, 0, None), None);
        assert!(!off.on);
        assert_eq!(view(&state(1, 0xFF, 0, None), None).brightness, 5);
    }

    #[test]
    fn light_view_into_rgb_config() {
        let v = LightView { on: true, color: Rgb { r: 1, g: 2, b: 3 }, brightness: 4 };
        assert_eq!(RgbConfig::from(v), RgbConfig { color: [1, 2, 3], brightness: 4, on: true });
    }

    #[test]
    fn quick_colors_named() {
        let names: Vec<&str> = QUICK_COLORS.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["Vit", "Röd", "Orange", "Gul", "Grön", "Cyan", "Blå", "Lila"]);
    }

    #[test]
    fn debounce_waits_and_latest_wins() {
        let mut d = Debounce::new();
        assert_eq!(d.poll(1000), None);
        d.set(1, 1000);
        assert_eq!(d.poll(1000 + DEBOUNCE_MS - 1), None);
        d.set(2, 1200); // restarts the timer
        assert_eq!(d.poll(1000 + DEBOUNCE_MS), None);
        assert_eq!(d.poll(1200 + DEBOUNCE_MS), Some(2));
        assert_eq!(d.poll(5000), None);
        assert!(!d.is_pending());
    }

    #[test]
    fn debounce_flush() {
        let mut d = Debounce::new();
        assert_eq!(d.flush(), None);
        d.set("a", 0);
        d.set("b", 10);
        assert_eq!(d.flush(), Some("b"));
        assert_eq!(d.flush(), None);
        assert_eq!(d.poll(10_000), None);
    }
}
