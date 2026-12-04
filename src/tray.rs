//! Tray icon and menu. Owner: step 3-tray. See docs/briefs/.
//!
//! Must be created on the thread that runs the Win32 message loop.

use tray_icon::menu::{CheckMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::knob::modes::Mode;

const SIZE: usize = 32;

/// What a click in the tray menu asks the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    SelectMode(Mode),
    OpenSettings,
    ToggleAutostart,
    Quit,
}

const ID_SETTINGS: &str = "dialed.settings";
const ID_AUTOSTART: &str = "dialed.autostart";
const ID_QUIT: &str = "dialed.quit";

fn mode_id(mode: Mode) -> String {
    format!("dialed.mode.{mode:?}")
}

/// Pure id -> command mapping, testable without a real tray icon.
#[derive(Debug, Clone, Default)]
struct IdMap {
    modes: Vec<(String, Mode)>,
}

impl IdMap {
    fn new(enabled: &[Mode]) -> Self {
        Self {
            modes: enabled.iter().map(|&m| (mode_id(m), m)).collect(),
        }
    }

    fn command(&self, id: &str) -> Option<TrayCommand> {
        match id {
            ID_SETTINGS => Some(TrayCommand::OpenSettings),
            ID_AUTOSTART => Some(TrayCommand::ToggleAutostart),
            ID_QUIT => Some(TrayCommand::Quit),
            _ => self
                .modes
                .iter()
                .find(|(i, _)| i == id)
                .map(|&(_, m)| TrayCommand::SelectMode(m)),
        }
    }
}

pub struct Tray {
    icon: TrayIcon,
    /// Keeps the menu alive while the tray icon shows it.
    menu: Menu,
    mode_items: Vec<(Mode, CheckMenuItem)>,
    autostart: CheckMenuItem,
    ids: IdMap,
}

struct Built {
    menu: Menu,
    mode_items: Vec<(Mode, CheckMenuItem)>,
    autostart: CheckMenuItem,
}

fn build_menu(enabled: &[Mode], current: Mode, autostart: bool) -> Result<Built, tray_icon::Error> {
    build_menu_inner(enabled, current, autostart)
        .map_err(|e| tray_icon::Error::OsError(std::io::Error::other(e)))
}

fn build_menu_inner(
    enabled: &[Mode],
    current: Mode,
    autostart: bool,
) -> Result<Built, tray_icon::menu::Error> {
    let menu = Menu::new();
    let mut mode_items = Vec::new();
    for &m in enabled {
        let item = CheckMenuItem::with_id(mode_id(m), m.label(), true, m == current, None);
        menu.append(&item)?;
        mode_items.push((m, item));
    }
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id(
        ID_SETTINGS,
        "Inställningar…",
        true,
        None,
    ))?;
    let autostart_item =
        CheckMenuItem::with_id(ID_AUTOSTART, "Starta med Windows", true, autostart, None);
    menu.append(&autostart_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id(ID_QUIT, "Avsluta", true, None))?;
    Ok(Built {
        menu,
        mode_items,
        autostart: autostart_item,
    })
}

fn make_icon(mode: Mode) -> Result<Icon, tray_icon::Error> {
    Icon::from_rgba(icon_rgba(mode), SIZE as u32, SIZE as u32)
        .map_err(|e| tray_icon::Error::OsError(std::io::Error::other(e)))
}

fn tooltip(mode: Mode) -> String {
    format!("Dialed – {}", mode.label())
}

impl Tray {
    pub fn new(enabled: &[Mode], current: Mode, autostart: bool) -> Result<Tray, tray_icon::Error> {
        let built = build_menu(enabled, current, autostart)?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(built.menu.clone()))
            .with_menu_on_left_click(true)
            .with_icon(make_icon(current)?)
            .with_tooltip(tooltip(current))
            .build()?;
        Ok(Tray {
            icon,
            menu: built.menu,
            mode_items: built.mode_items,
            autostart: built.autostart,
            ids: IdMap::new(enabled),
        })
    }

    /// Update icon, tooltip and the radio check. Failures are cosmetic and ignored.
    pub fn set_mode(&self, mode: Mode) {
        if let Ok(icon) = make_icon(mode) {
            let _ = self.icon.set_icon(Some(icon));
        }
        let _ = self.icon.set_tooltip(Some(tooltip(mode)));
        for (m, item) in &self.mode_items {
            item.set_checked(*m == mode);
        }
    }

    /// Rebuild the mode rows after the set of enabled modes changed.
    pub fn set_modes(&mut self, enabled: &[Mode], current: Mode) {
        let autostart = self.autostart.is_checked();
        let Ok(built) = build_menu(enabled, current, autostart) else {
            return;
        };
        self.icon.set_menu(Some(Box::new(built.menu.clone())));
        self.menu = built.menu;
        self.mode_items = built.mode_items;
        self.autostart = built.autostart;
        self.ids = IdMap::new(enabled);
        self.set_mode(current);
    }

    pub fn set_autostart(&self, on: bool) {
        self.autostart.set_checked(on);
    }

    /// Map a menu event id to a command. muda toggles check items itself, so the
    /// caller should follow up with `set_mode` / `set_autostart` with the real state.
    pub fn command(&self, id: &MenuId) -> Option<TrayCommand> {
        self.ids.command(id.as_ref())
    }
}

fn mode_color(mode: Mode) -> [u8; 3] {
    match mode {
        Mode::Scroll => [0x2E, 0x7D, 0xD8],
        Mode::Volume => [0xD8, 0x5A, 0x2E],
        Mode::Zoom => [0x2E, 0xA8, 0x5C],
        Mode::HScroll => [0x8E, 0x4B, 0xC8],
        Mode::Frame => [0xC8, 0x9A, 0x1E],
    }
}

/// Is pixel (x, y) in 0..32 part of the white symbol for this mode?
fn symbol(mode: Mode, x: i32, y: i32) -> bool {
    let rect = |x0: i32, y0: i32, x1: i32, y1: i32| x >= x0 && x <= x1 && y >= y0 && y <= y1;
    // Triangle pointing up with apex (cx, top), half-width growing 1 px per row.
    let tri_up = |cx: i32, top: i32, h: i32| y >= top && y < top + h && (x - cx).abs() <= (y - top);
    let tri_down = |cx: i32, bottom: i32, h: i32| {
        y <= bottom && y > bottom - h && (x - cx).abs() <= (bottom - y)
    };
    let tri_left =
        |cy: i32, left: i32, w: i32| x >= left && x < left + w && (y - cy).abs() <= (x - left);
    let tri_right =
        |cy: i32, right: i32, w: i32| x <= right && x > right - w && (y - cy).abs() <= (right - x);
    match mode {
        // Up and down arrows.
        Mode::Scroll => tri_up(16, 5, 9) || tri_down(16, 26, 9),
        // Speaker: box plus cone, and one wave.
        Mode::Volume => {
            rect(6, 12, 11, 19)
                || ((12..=20).contains(&x) && (y - 16).abs() <= (x - 11))
                || rect(23, 8, 25, 23)
        }
        // Plus sign.
        Mode::Zoom => rect(14, 6, 17, 25) || rect(6, 14, 25, 17),
        // Left and right arrows.
        Mode::HScroll => tri_left(16, 5, 9) || tri_right(16, 26, 9),
        // Film frame: hollow rectangle.
        Mode::Frame => rect(6, 8, 25, 23) && !rect(10, 12, 21, 19),
    }
}

/// 32×32 RGBA: a colored rounded square with a white symbol.
pub fn icon_rgba(mode: Mode) -> Vec<u8> {
    let [r, g, b] = mode_color(mode);
    let mut out = Vec::with_capacity(SIZE * SIZE * 4);
    for y in 0..SIZE as i32 {
        for x in 0..SIZE as i32 {
            // Cut the four corners for a rounded look.
            let corner = {
                let cx = if x < 16 { 4.0 } else { 27.0 };
                let cy = if y < 16 { 4.0 } else { 27.0 };
                let in_corner = (x as f32 - 16.0).abs() > 11.0 && (y as f32 - 16.0).abs() > 11.0;
                in_corner && ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() > 4.5
            };
            if corner {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else if symbol(mode, x, y) {
                out.extend_from_slice(&[255, 255, 255, 255]);
            } else {
                out.extend_from_slice(&[r, g, b, 255]);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Mode; 5] = [
        Mode::Scroll,
        Mode::Volume,
        Mode::Zoom,
        Mode::HScroll,
        Mode::Frame,
    ];

    #[test]
    fn icon_is_32x32_rgba() {
        for m in ALL {
            assert_eq!(icon_rgba(m).len(), 4096);
        }
    }

    #[test]
    fn icons_differ_per_mode() {
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
                assert_ne!(icon_rgba(*a), icon_rgba(*b), "{a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn icon_has_symbol_pixels() {
        for m in ALL {
            let white = icon_rgba(m)
                .chunks(4)
                .filter(|p| p == &[255, 255, 255, 255])
                .count();
            assert!(white > 30, "{m:?} has too small a symbol: {white}");
        }
    }

    #[test]
    fn ids_map_to_commands() {
        let map = IdMap::new(&[Mode::Scroll, Mode::Zoom]);
        assert_eq!(
            map.command(&mode_id(Mode::Zoom)),
            Some(TrayCommand::SelectMode(Mode::Zoom))
        );
        assert_eq!(map.command(ID_SETTINGS), Some(TrayCommand::OpenSettings));
        assert_eq!(
            map.command(ID_AUTOSTART),
            Some(TrayCommand::ToggleAutostart)
        );
        assert_eq!(map.command(ID_QUIT), Some(TrayCommand::Quit));
    }

    #[test]
    fn unknown_or_disabled_id_gives_none() {
        let map = IdMap::new(&[Mode::Scroll]);
        assert_eq!(map.command("nope"), None);
        assert_eq!(map.command(&mode_id(Mode::Frame)), None);
    }
}
