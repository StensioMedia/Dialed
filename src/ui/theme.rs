//! Colours, sizes and the egui style for the settings window (Windows 11 dark look).

use eframe::egui::{self, Color32, FontFamily, FontId};

pub const BG: Color32 = Color32::from_rgb(0x20, 0x20, 0x20);
pub const SIDEBAR: Color32 = Color32::from_rgb(0x1b, 0x1b, 0x1b);
pub const CARD: Color32 = Color32::from_rgb(0x2b, 0x2b, 0x2b);
pub const CARD_HOVER: Color32 = Color32::from_rgb(0x32, 0x32, 0x32);
pub const BORDER: Color32 = Color32::from_rgb(0x3a, 0x3a, 0x3a);
pub const DIVIDER: Color32 = Color32::from_rgb(0x38, 0x38, 0x38);
pub const PILL: Color32 = Color32::from_rgb(0x2f, 0x2f, 0x2f);

pub const TEXT: Color32 = Color32::WHITE;
pub const TEXT_2: Color32 = Color32::from_rgb(0xc5, 0xc5, 0xc5);
pub const TEXT_3: Color32 = Color32::from_rgb(0x9a, 0x9a, 0x9a);

pub const ACCENT: Color32 = Color32::from_rgb(0x4c, 0xc2, 0xff);
/// Text/knob colour on top of the accent.
pub const ON_ACCENT: Color32 = Color32::from_rgb(0x00, 0x00, 0x00);

pub const GREEN: Color32 = Color32::from_rgb(0x6c, 0xcb, 0x5f);
pub const AMBER: Color32 = Color32::from_rgb(0xfc, 0xe1, 0x00);
pub const RED: Color32 = Color32::from_rgb(0xff, 0x99, 0xa4);
pub const RED_FILL: Color32 = Color32::from_rgb(0x44, 0x27, 0x26);
pub const RED_FILL_HOVER: Color32 = Color32::from_rgb(0x55, 0x2e, 0x2d);
pub const AMBER_FILL: Color32 = Color32::from_rgb(0x43, 0x3b, 0x19);

pub const WINDOW_SIZE: [f32; 2] = [720.0, 640.0];
pub const SIDEBAR_W: f32 = 190.0;
pub const CARD_RADIUS: f32 = 8.0;
pub const CONTROL_RADIUS: f32 = 4.0;
pub const ROW_H: f32 = 46.0;

/// The semibold font family (falls back to the regular font if seguisb.ttf is missing).
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn font_title() -> FontId {
    FontId::new(26.0, semibold())
}
pub fn font_row() -> FontId {
    FontId::new(14.0, FontFamily::Proportional)
}
pub fn font_desc() -> FontId {
    FontId::new(12.0, FontFamily::Proportional)
}

/// Installs the dark style: colours, spacing and slider look.
pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.window_stroke = egui::Stroke::new(1.0, BORDER);
    v.window_corner_radius = CARD_RADIUS.into();
    v.extreme_bg_color = Color32::from_rgb(0x1a, 0x1a, 0x1a);
    v.override_text_color = None;
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = egui::Stroke::new(1.0, ON_ACCENT);
    v.slider_trailing_fill = true;
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, TEXT_2);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, DIVIDER);
    v.widgets.inactive.bg_fill = Color32::from_rgb(0x3d, 0x3d, 0x3d);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x38, 0x38, 0x38);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT);
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, BORDER);
    v.widgets.hovered.bg_fill = Color32::from_rgb(0x48, 0x48, 0x48);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x42, 0x42, 0x42);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, TEXT);
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(0x55, 0x55, 0x55));
    v.widgets.active.bg_fill = Color32::from_rgb(0x30, 0x30, 0x30);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0x30, 0x30, 0x30);
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CONTROL_RADIUS.into();
    }
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(14.0, 6.0);
        s.spacing.slider_width = 170.0;
        s.spacing.slider_rail_height = 4.0;
        s.visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    });
}

// ------------------------------------------------------------ pure helpers

/// `c` scaled to `level` of `max` (0 = black, `max` = unchanged).
pub fn at_brightness(c: [u8; 3], level: u8, max: u8) -> [u8; 3] {
    let max = max.max(1);
    let f = f32::from(level.min(max)) / f32::from(max);
    c.map(|v| (f32::from(v) * f).round() as u8)
}

/// Linear blend of two colours, `t` clamped to 0..=1.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        f(a.r(), b.r()),
        f(a.g(), b.g()),
        f(a.b(), b.b()),
        f(a.a(), b.a()),
    )
}

/// Dims a colour for disabled or inactive content.
pub fn dim(c: Color32, enabled: bool) -> Color32 {
    if enabled { c } else { c.gamma_multiply(0.45) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brightness_scales_colour() {
        assert_eq!(at_brightness([255, 128, 0], 5, 5), [255, 128, 0]);
        assert_eq!(at_brightness([255, 128, 0], 0, 5), [0, 0, 0]);
        assert_eq!(at_brightness([200, 100, 50], 1, 2), [100, 50, 25]);
        assert_eq!(at_brightness([10, 10, 10], 9, 5), [10, 10, 10]); // above max is clamped
        assert_eq!(at_brightness([10, 10, 10], 3, 0), [10, 10, 10]); // max 0 does not divide by zero
    }

    #[test]
    fn mix_ends_and_clamp() {
        assert_eq!(mix(BG, ACCENT, 0.0), BG);
        assert_eq!(mix(BG, ACCENT, 1.0), ACCENT);
        assert_eq!(mix(BG, ACCENT, 7.0), ACCENT);
        assert_eq!(mix(BG, ACCENT, -1.0), BG);
    }
}
