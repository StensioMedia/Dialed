//! Painted widgets in the Windows 11 dark style. Everything that looks like a symbol
//! (chevrons, icons, check marks) is drawn with shapes, never with a font glyph.

use eframe::egui::{
    self, Align, Color32, CursorIcon, Layout, Pos2, Rect, Response, Sense, Shape, Stroke,
    StrokeKind, Ui, UiBuilder, pos2, vec2,
};

use super::theme as t;

// ------------------------------------------------------------ pure geometry

pub const TOGGLE_SIZE: egui::Vec2 = egui::vec2(40.0, 20.0);

/// Centre x of the toggle knob: `t` = 0 (off, left) to 1 (on, right).
pub fn toggle_knob_x(rect: Rect, t: f32) -> f32 {
    let r = rect.height() / 2.0;
    let left = rect.left() + r;
    let right = rect.right() - r;
    left + (right - left) * t.clamp(0.0, 1.0)
}

/// Chevron as a polyline `[end, tip, end]`, inside `rect` (shrunk to a small square).
pub fn chevron_points(rect: Rect, up: bool) -> [Pos2; 3] {
    let c = rect.center();
    let hw = (rect.width().min(rect.height()) * 0.18).max(1.0);
    let hh = hw * 0.55;
    if up {
        [pos2(c.x - hw, c.y + hh), pos2(c.x, c.y - hh), pos2(c.x + hw, c.y + hh)]
    } else {
        [pos2(c.x - hw, c.y - hh), pos2(c.x, c.y + hh), pos2(c.x + hw, c.y - hh)]
    }
}

// ----------------------------------------------------------------- toggle

/// Windows 11 style switch with an animated knob. Returns a response that is
/// `changed()` when the value flipped.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let enabled = ui.is_enabled();
    let (rect, mut resp) = ui.allocate_exact_size(TOGGLE_SIZE, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if enabled {
        resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    }
    let anim = ui.ctx().animate_bool_with_time(resp.id, *on, 0.12);
    let p = ui.painter();
    let radius = rect.height() / 2.0;
    let hover = resp.hovered() && enabled;
    let off_fill = if hover { Color32::from_rgb(0x3a, 0x3a, 0x3a) } else { Color32::from_rgb(0x2f, 0x2f, 0x2f) };
    let fill = t::mix(off_fill, t::ACCENT, anim);
    p.rect_filled(rect, radius, t::dim(fill, enabled));
    if anim < 1.0 {
        let stroke = t::dim(t::mix(t::TEXT_3, t::ACCENT, anim), enabled);
        p.rect_stroke(rect, radius, Stroke::new(1.0, stroke), StrokeKind::Inside);
    }
    let knob_r = 5.0 + 1.0 * anim + if resp.is_pointer_button_down_on() && enabled { 1.0 } else { 0.0 };
    let knob_col = t::mix(t::TEXT_2, t::ON_ACCENT, anim);
    p.circle_filled(pos2(toggle_knob_x(rect, anim), rect.center().y), knob_r, t::dim(knob_col, enabled));
    resp
}

// ------------------------------------------------------------ cards, rows

/// A rounded card with a subtle border. Rows inside are separated with [`row_divider`].
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(t::CARD)
        .stroke(Stroke::new(1.0, t::BORDER))
        .corner_radius(t::CARD_RADIUS)
        .inner_margin(egui::Margin::symmetric(16, 0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui)
        })
        .inner
}

/// Thin line between two rows inside a card.
pub fn row_divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, t::DIVIDER);
}

/// One setting: title and grey description on the left, the control right-aligned
/// in a box `ctrl_w` wide. `active == false` dims the texts.
pub fn setting_row(
    ui: &mut Ui,
    title: &str,
    desc: Option<&str>,
    ctrl_w: f32,
    active: bool,
    add_control: impl FnOnce(&mut Ui),
) {
    setting_row_ex(ui, None, title, desc, ctrl_w, active, add_control);
}

/// Like [`setting_row`], with an optional position number in a circle before the texts.
pub fn setting_row_ex(
    ui: &mut Ui,
    lead: Option<usize>,
    title: &str,
    desc: Option<&str>,
    ctrl_w: f32,
    active: bool,
    add_control: impl FnOnce(&mut Ui),
) {
    let w = ui.available_width();
    let inset = if lead.is_some() { 38.0 } else { 0.0 };
    let left_w = (w - ctrl_w - 16.0 - inset).max(60.0);
    let title_col = t::dim(t::TEXT, active);
    let desc_col = t::dim(t::TEXT_3, active);
    let tg = ui.painter().layout(title.to_string(), t::font_row(), title_col, left_w);
    let dg = desc.map(|d| ui.painter().layout(d.to_string(), t::font_desc(), desc_col, left_w));
    let text_h = tg.size().y + dg.as_ref().map_or(0.0, |g| g.size().y + 2.0);
    let h = (text_h + 14.0).max(t::ROW_H);
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let top = rect.center().y - text_h / 2.0;
    let title_h = tg.size().y;
    if let Some(n) = lead {
        let c = pos2(rect.left() + 12.0, rect.center().y);
        ui.painter().circle_stroke(c, 11.0, Stroke::new(1.0, t::dim(t::TEXT_3, active)));
        ui.painter().text(
            c,
            egui::Align2::CENTER_CENTER,
            n.to_string(),
            t::font_desc(),
            t::dim(t::TEXT_2, active),
        );
    }
    let x = rect.left() + inset;
    ui.painter().galley(pos2(x, top), tg, title_col);
    if let Some(dg) = dg {
        ui.painter().galley(pos2(x, top + title_h + 2.0), dg, desc_col);
    }
    let ctrl_rect = Rect::from_min_max(pos2(rect.right() - ctrl_w, rect.top()), rect.right_bottom());
    // A child Ui does not move the parent's cursor: the row allocation above is
    // the only one, so a small control can not pull the next row up into this one.
    let mut ctrl_ui =
        ui.new_child(UiBuilder::new().max_rect(ctrl_rect).layout(Layout::right_to_left(Align::Center)));
    add_control(&mut ctrl_ui);
}

/// Page title.
pub fn page_title(ui: &mut Ui, text: &str) {
    ui.label(egui::RichText::new(text).font(t::font_title()).color(t::TEXT));
}

/// Small grey help text.
pub fn help_text(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(egui::RichText::new(text).font(t::font_desc()).color(t::TEXT_3)).wrap());
}

// ----------------------------------------------------------------- icons

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Light,
    Knob,
    General,
}

/// Paints a 16x16 icon centred in `rect`.
pub fn paint_icon(ui: &Ui, rect: Rect, icon: Icon, color: Color32) {
    let p = ui.painter();
    let c = rect.center();
    let s = Stroke::new(1.5, color);
    match icon {
        Icon::Light => {
            p.circle_stroke(pos2(c.x, c.y - 1.5), 5.0, s);
            p.line_segment([pos2(c.x - 2.5, c.y + 5.0), pos2(c.x + 2.5, c.y + 5.0)], s);
            p.line_segment([pos2(c.x - 1.5, c.y + 7.5), pos2(c.x + 1.5, c.y + 7.5)], s);
        }
        Icon::Knob => {
            p.circle_stroke(c, 7.0, s);
            p.line_segment([pos2(c.x, c.y - 5.0), pos2(c.x, c.y - 1.0)], s);
        }
        Icon::General => {
            p.line_segment([pos2(c.x - 7.0, c.y - 3.5), pos2(c.x + 7.0, c.y - 3.5)], s);
            p.line_segment([pos2(c.x - 7.0, c.y + 3.5), pos2(c.x + 7.0, c.y + 3.5)], s);
            p.circle_filled(pos2(c.x + 2.5, c.y - 3.5), 2.5, color);
            p.circle_filled(pos2(c.x - 2.5, c.y + 3.5), 2.5, color);
        }
    }
}

/// Sidebar entry: icon + label, lighter pill and a short accent bar when selected.
pub fn sidebar_item(ui: &mut Ui, icon: Icon, label: &str, selected: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let pill = rect.shrink2(vec2(8.0, 2.0));
    if selected {
        ui.painter().rect_filled(pill, t::CONTROL_RADIUS, t::PILL);
        let bar = Rect::from_center_size(pos2(pill.left() + 1.5, pill.center().y), vec2(3.0, 16.0));
        ui.painter().rect_filled(bar, 1.5, t::ACCENT);
    } else if resp.hovered() {
        ui.painter().rect_filled(pill, t::CONTROL_RADIUS, t::mix(t::SIDEBAR, t::PILL, 0.6));
    }
    let col = if selected { t::TEXT } else { t::TEXT_2 };
    let icon_rect = Rect::from_center_size(pos2(pill.left() + 22.0, pill.center().y), vec2(16.0, 16.0));
    paint_icon(ui, icon_rect, icon, if selected { t::ACCENT } else { col });
    ui.painter().text(
        pos2(pill.left() + 42.0, pill.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        t::font_row(),
        col,
    );
    resp
}

/// Square-ish button with a painted up or down chevron. Dimmed when disabled.
pub fn chevron_button(ui: &mut Ui, up: bool) -> Response {
    let enabled = ui.is_enabled();
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
    if enabled {
        if resp.hovered() {
            let fill = if resp.is_pointer_button_down_on() { t::CARD } else { Color32::from_rgb(0x3a, 0x3a, 0x3a) };
            ui.painter().rect_filled(rect, t::CONTROL_RADIUS, fill);
        }
    } else {
        ui.painter().rect_stroke(
            rect,
            t::CONTROL_RADIUS,
            Stroke::new(1.0, Color32::from_rgb(0x34, 0x34, 0x34)),
            StrokeKind::Inside,
        );
    }
    let col = if enabled { t::TEXT } else { Color32::from_rgb(0x55, 0x55, 0x55) };
    let [a, b, c] = chevron_points(rect, up);
    ui.painter().add(Shape::line(vec![a, b, c], Stroke::new(1.6, col)));
    if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp }
}

// --------------------------------------------------------------- buttons

/// Rounded text button. `danger` gives the red tint.
pub fn button(ui: &mut Ui, text: &str, danger: bool) -> Response {
    let enabled = ui.is_enabled();
    let col = if danger { t::RED } else { t::TEXT };
    let g = ui.painter().layout_no_wrap(text.to_string(), t::font_row(), t::dim(col, enabled));
    let size = g.size() + vec2(32.0, 14.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hover = resp.hovered() && enabled;
    let fill = match (danger, hover) {
        (true, true) => t::RED_FILL_HOVER,
        (true, false) => t::RED_FILL,
        (false, true) => Color32::from_rgb(0x42, 0x42, 0x42),
        (false, false) => Color32::from_rgb(0x38, 0x38, 0x38),
    };
    let border = if danger { Color32::from_rgb(0x6b, 0x3a, 0x39) } else { Color32::from_rgb(0x4a, 0x4a, 0x4a) };
    ui.painter().rect_filled(rect, t::CONTROL_RADIUS, t::dim(fill, enabled));
    ui.painter().rect_stroke(rect, t::CONTROL_RADIUS, Stroke::new(1.0, t::dim(border, enabled)), StrokeKind::Inside);
    let pos = rect.center() - g.size() / 2.0;
    ui.painter().galley(pos, g, col);
    if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp }
}

// ------------------------------------------------------------- info bar

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoKind {
    Error,
    Warning,
}

/// Windows style info bar: tinted, with a painted "!" badge.
pub fn info_bar(ui: &mut Ui, kind: InfoKind, text: &str) {
    let (fill, accent) = match kind {
        InfoKind::Error => (t::RED_FILL, t::RED),
        InfoKind::Warning => (t::AMBER_FILL, t::AMBER),
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, t::mix(fill, accent, 0.25)))
        .corner_radius(t::CONTROL_RADIUS)
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                let c = r.center();
                ui.painter().circle_filled(c, 8.0, accent);
                let s = Stroke::new(1.6, Color32::from_rgb(0x20, 0x20, 0x20));
                ui.painter().line_segment([pos2(c.x, c.y - 4.5), pos2(c.x, c.y + 0.5)], s);
                ui.painter().circle_filled(pos2(c.x, c.y + 3.6), 1.1, Color32::from_rgb(0x20, 0x20, 0x20));
                ui.add(
                    egui::Label::new(egui::RichText::new(text).font(t::font_row()).color(t::TEXT)).wrap(),
                );
            });
        });
}

// -------------------------------------------------------------- swatches

pub const SWATCH: f32 = 34.0;

fn swatch_ring(ui: &Ui, rect: Rect, selected: bool, hovered: bool) {
    let c = rect.center();
    if selected {
        ui.painter().circle_stroke(c, SWATCH / 2.0 - 1.0, Stroke::new(2.0, t::ACCENT));
    } else if hovered {
        ui.painter().circle_stroke(c, SWATCH / 2.0 - 1.0, Stroke::new(1.5, t::TEXT_3));
    }
}

/// Round colour swatch; the selected one has an accent ring around it.
pub fn swatch(ui: &mut Ui, color: [u8; 3], selected: bool) -> Response {
    let enabled = ui.is_enabled();
    let (rect, resp) = ui.allocate_exact_size(vec2(SWATCH, SWATCH), Sense::click());
    let fill = Color32::from_rgb(color[0], color[1], color[2]);
    let c = rect.center();
    ui.painter().circle_filled(c, SWATCH / 2.0 - 5.0, t::dim(fill, enabled));
    ui.painter().circle_stroke(c, SWATCH / 2.0 - 5.0, Stroke::new(1.0, Color32::from_white_alpha(40)));
    swatch_ring(ui, rect, selected, resp.hovered() && enabled);
    if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp }
}

/// "Egen färg": a hue wheel that opens the colour picker. Returns true when the colour changed.
pub fn custom_swatch(ui: &mut Ui, color: &mut [u8; 3], selected: bool) -> bool {
    let enabled = ui.is_enabled();
    let (rect, resp) = ui.allocate_exact_size(vec2(SWATCH, SWATCH), Sense::click());
    let c = rect.center();
    let r = SWATCH / 2.0 - 5.0;
    const N: usize = 24;
    for i in 0..N {
        let a0 = i as f32 / N as f32 * std::f32::consts::TAU;
        let a1 = (i as f32 + 1.05) / N as f32 * std::f32::consts::TAU;
        let col = Color32::from(egui::ecolor::Hsva::new(i as f32 / N as f32, 0.85, 1.0, 1.0));
        let pts = vec![
            c,
            pos2(c.x + r * a0.cos(), c.y + r * a0.sin()),
            pos2(c.x + r * a1.cos(), c.y + r * a1.sin()),
        ];
        ui.painter().add(Shape::convex_polygon(pts, t::dim(col, enabled), Stroke::NONE));
    }
    ui.painter().circle_filled(c, r * 0.38, t::dim(t::CARD, true));
    swatch_ring(ui, rect, selected, resp.hovered() && enabled);
    let resp = if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
    let popup = egui::Popup::from_toggle_button_response(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let mut c32 = Color32::from_rgb(color[0], color[1], color[2]);
            let changed = egui::color_picker::color_picker_color32(ui, &mut c32, egui::color_picker::Alpha::Opaque);
            if changed {
                *color = [c32.r(), c32.g(), c32.b()];
            }
            changed
        });
    popup.is_some_and(|p| p.inner)
}

/// Big strip showing the current light colour (dark when off).
pub fn preview_strip(ui: &mut Ui, color: Option<[u8; 3]>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
    let fill = color.map_or(Color32::from_rgb(0x18, 0x18, 0x18), |c| Color32::from_rgb(c[0], c[1], c[2]));
    ui.painter().rect_filled(rect, 6.0, fill);
    ui.painter().rect_stroke(rect, 6.0, Stroke::new(1.0, Color32::from_white_alpha(28)), StrokeKind::Inside);
}

// ------------------------------------------------------ overlay position

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewSpot {
    BottomRight,
    Cursor,
}

/// Selectable card with a small painted screen showing where the box appears.
pub fn position_card(ui: &mut Ui, width: f32, label: &str, spot: PreviewSpot, selected: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 128.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let fill = if resp.hovered() { t::CARD_HOVER } else { t::CARD };
    ui.painter().rect_filled(rect, t::CARD_RADIUS, fill);
    let (stroke_col, w) = if selected { (t::ACCENT, 2.0) } else { (t::BORDER, 1.0) };
    ui.painter().rect_stroke(rect, t::CARD_RADIUS, Stroke::new(w, stroke_col), StrokeKind::Inside);

    // screen
    let screen = Rect::from_min_size(pos2(rect.left() + 16.0, rect.top() + 14.0), vec2(width - 32.0, 66.0));
    ui.painter().rect_filled(screen, 4.0, Color32::from_rgb(0x1a, 0x1a, 0x1a));
    ui.painter().rect_stroke(screen, 4.0, Stroke::new(1.0, Color32::from_rgb(0x4a, 0x4a, 0x4a)), StrokeKind::Inside);
    let bar = Rect::from_min_max(pos2(screen.left(), screen.bottom() - 6.0), screen.right_bottom());
    ui.painter().rect_filled(bar, egui::CornerRadius { nw: 0, ne: 0, sw: 4, se: 4 }, Color32::from_rgb(0x2c, 0x2c, 0x2c));
    let boxy = vec2(30.0, 14.0);
    let overlay_col = if selected { t::ACCENT } else { t::TEXT_3 };
    match spot {
        PreviewSpot::BottomRight => {
            let r = Rect::from_min_size(pos2(screen.right() - boxy.x - 8.0, screen.bottom() - boxy.y - 12.0), boxy);
            ui.painter().rect_filled(r, 3.0, overlay_col);
        }
        PreviewSpot::Cursor => {
            let tip = pos2(screen.left() + screen.width() * 0.42, screen.top() + screen.height() * 0.30);
            let r = Rect::from_min_size(tip + vec2(8.0, 10.0), boxy);
            ui.painter().rect_filled(r, 3.0, overlay_col);
            let arrow = vec![tip, tip + vec2(0.0, 13.0), tip + vec2(3.5, 10.0), tip + vec2(8.0, 10.0)];
            ui.painter().add(Shape::convex_polygon(arrow, t::TEXT, Stroke::new(1.0, Color32::from_rgb(0x20, 0x20, 0x20))));
        }
    }
    ui.painter().text(
        pos2(rect.left() + 16.0, rect.bottom() - 18.0),
        egui::Align2::LEFT_CENTER,
        label,
        t::font_row(),
        t::TEXT,
    );
    if selected {
        // painted check mark in an accent circle, top right
        let c = pos2(rect.right() - 16.0, rect.bottom() - 18.0);
        ui.painter().circle_filled(c, 8.0, t::ACCENT);
        ui.painter().add(Shape::line(
            vec![c + vec2(-3.5, 0.0), c + vec2(-1.0, 2.8), c + vec2(3.5, -2.8)],
            Stroke::new(1.8, t::ON_ACCENT),
        ));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knob_position_at_ends_and_middle() {
        let r = Rect::from_min_size(pos2(10.0, 0.0), vec2(40.0, 20.0));
        assert_eq!(toggle_knob_x(r, 0.0), 20.0);
        assert_eq!(toggle_knob_x(r, 1.0), 40.0);
        assert_eq!(toggle_knob_x(r, 0.5), 30.0);
        assert_eq!(toggle_knob_x(r, -3.0), 20.0); // clamped
        assert_eq!(toggle_knob_x(r, 9.0), 40.0);
    }

    #[test]
    fn chevron_points_inside_rect_and_right_way() {
        let r = Rect::from_min_size(pos2(5.0, 7.0), vec2(30.0, 30.0));
        for up in [true, false] {
            let p = chevron_points(r, up);
            assert!(p.iter().all(|q| r.contains(*q)), "{p:?}");
            // the tip is the middle point and is centred horizontally
            assert_eq!(p[1].x, r.center().x);
            if up {
                assert!(p[1].y < p[0].y && p[1].y < p[2].y);
            } else {
                assert!(p[1].y > p[0].y && p[1].y > p[2].y);
            }
        }
    }

    #[test]
    fn chevron_survives_tiny_rect() {
        let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(2.0, 2.0));
        let p = chevron_points(r, true);
        assert!(p.iter().all(|q| q.x.is_finite() && q.y.is_finite()));
    }
}
