//! Shared settings format for the Dialed desktop app and MCP server.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_WINDOW_MS: u64 = 300;

/// A knob mode. The order here is the default rotation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Scroll,
    Volume,
    Zoom,
    HScroll,
    Frame,
}

/// Settings that affect modes. Filled from config in phase 3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeSettings {
    /// Enabled modes in rotation order. Never empty in practice; see `next_mode`.
    pub enabled: Vec<Mode>,
    /// 1..=5, multiplies the wheel delta in Scroll and HScroll.
    pub scroll_speed: u8,
    /// Swap left and right in every mode.
    pub reverse: bool,
}

impl Default for ModeSettings {
    fn default() -> Self {
        Self {
            enabled: vec![Mode::Scroll, Mode::Volume, Mode::Zoom],
            scroll_speed: 1,
            reverse: false,
        }
    }
}

impl Mode {
    /// Every mode, in the default rotation order.
    pub const ALL: [Mode; 5] = [
        Mode::Scroll,
        Mode::Volume,
        Mode::Zoom,
        Mode::HScroll,
        Mode::Frame,
    ];

    /// Emoji shown before the label in the overlay.
    pub fn icon(self) -> &'static str {
        match self {
            Mode::Scroll => "\u{1F5B1}",
            Mode::Volume => "\u{1F50A}",
            Mode::Zoom => "\u{1F50D}",
            Mode::HScroll => "\u{2194}",
            Mode::Frame => "\u{1F39E}",
        }
    }

    /// Swedish label shown in the overlay.
    pub fn label(self) -> &'static str {
        match self {
            Mode::Scroll => "Scroll",
            Mode::Volume => "Volym",
            Mode::Zoom => "Zoom",
            Mode::HScroll => "Sidled",
            Mode::Frame => "Bildruta",
        }
    }
}

/// Where the overlay appears.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OverlayPosition {
    /// Bottom right of the work area on the monitor under the cursor.
    #[default]
    BottomRight,
    /// Next to the mouse pointer.
    Cursor,
}

/// Last RGB state that Dialed wrote (phase 4 uses it). Brightness is the UI level 0..=5
/// from docs/protocol.md, not the raw byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbConfig {
    pub color: [u8; 3],
    pub brightness: u8,
    pub on: bool,
}

const SPEED_RANGE: (u8, u8) = (1, 5);
/// Valid double-press window in ms (also the settings slider's range).
pub const WINDOW_RANGE: (u64, u64) = (50, 2000);
const MAX_BRIGHTNESS: u8 = 5;

fn default_modes() -> Vec<Mode> {
    vec![Mode::Scroll, Mode::Volume, Mode::Zoom]
}

/// Dialed settings. Missing fields fall back to their defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Rotation order of the enabled modes.
    pub enabled_modes: Vec<Mode>,
    pub last_mode: Mode,
    /// 1..=5.
    pub scroll_speed: u8,
    /// Double-press window in ms, 50..=2000.
    pub window_ms: u64,
    pub reverse: bool,
    pub overlay_position: OverlayPosition,
    /// None until phase 4 has read or written the keyboard.
    pub rgb: Option<RgbConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled_modes: default_modes(),
            last_mode: Mode::Scroll,
            scroll_speed: 1,
            window_ms: DEFAULT_WINDOW_MS,
            reverse: false,
            overlay_position: OverlayPosition::default(),
            rgb: None,
        }
    }
}

impl Config {
    /// `%APPDATA%\Dialed\config.toml`, or None if APPDATA is not set.
    pub fn default_path() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(appdata).join("Dialed").join("config.toml"))
    }

    /// Decode the same effective settings for all clients; report malformed TOML to the caller.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        let mut config: Self = toml::from_str(text)?;
        config.sanitize();
        Ok(config)
    }

    /// Forces every field into its valid range.
    pub fn sanitize(&mut self) {
        self.scroll_speed = self.scroll_speed.clamp(SPEED_RANGE.0, SPEED_RANGE.1);
        self.window_ms = self.window_ms.clamp(WINDOW_RANGE.0, WINDOW_RANGE.1);
        let mut seen = [false; Mode::ALL.len()];
        self.enabled_modes
            .retain(|mode| !std::mem::replace(&mut seen[*mode as usize], true));
        if self.enabled_modes.is_empty() {
            self.enabled_modes.extend(default_modes());
        }
        if !self.enabled_modes.contains(&self.last_mode) {
            self.last_mode = self.enabled_modes[0];
        }
        if let Some(rgb) = &mut self.rgb {
            rgb.brightness = rgb.brightness.min(MAX_BRIGHTNESS);
        }
    }

    pub fn mode_settings(&self) -> ModeSettings {
        ModeSettings {
            enabled: self.enabled_modes.clone(),
            scroll_speed: self.scroll_speed,
            reverse: self.reverse,
        }
    }
}
