//! Knob pipeline: hook thread -> worker (press + modes) -> injector.

pub mod hook;
pub mod inject;
pub mod modes;
pub mod press;
pub mod worker;

/// Event sent to the worker: from the hook thread (only key-down is
/// forwarded) or from the tray menu (`SetMode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnobEvent {
    /// The knob was turned one notch.
    Turn(modes::Dir),
    /// The knob was pressed (the firmware sends a short mute pulse).
    Press,
    /// The user picked a mode in the tray menu.
    SetMode(modes::Mode),
    /// The settings window saved: new modes, order, speed, direction and press window.
    Configure {
        settings: modes::ModeSettings,
        window_ms: u64,
    },
}
