//! SendInput behind a trait. Owner: step 2-inject.

use std::io;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MOUSE_EVENT_FLAGS, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_WHEEL, MOUSEINPUT,
    GetAsyncKeyState, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LEFT, VK_RIGHT, VK_VOLUME_DOWN, VK_VOLUME_MUTE,
    VK_VOLUME_UP,
};

use super::modes::Action;

/// Written to `dwExtraInfo` of every input Dialed injects, so the hook lets
/// our own events through. ASCII "DIAL".
pub const DIALED_SIGNATURE: usize = 0x4449_414C;

/// Turns an `Action` into real input. A trait so the rest can be tested
/// against a mock.
pub trait Injector {
    fn send(&mut self, action: Action) -> io::Result<()>;
}

/// Real injector: one `SendInput` call per action.
pub struct SendInputInjector;

impl Injector for SendInputInjector {
    fn send(&mut self, action: Action) -> io::Result<()> {
        let inputs = build_inputs(action, ctrl_is_down());
        // SAFETY: `inputs` is a valid slice of fully initialised INPUT structs
        // and the size argument is the size of one INPUT.
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        if (sent as usize) < inputs.len() {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// True when the user physically holds Ctrl (high bit of the async state).
fn ctrl_is_down() -> bool {
    // SAFETY: GetAsyncKeyState has no preconditions.
    unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, delta: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: DIALED_SIGNATURE,
            },
        },
    }
}

fn key(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: DIALED_SIGNATURE,
            },
        },
    }
}

/// Extended key pressed and released.
fn extended_tap(vk: VIRTUAL_KEY) -> Vec<INPUT> {
    vec![
        key(vk, KEYEVENTF_EXTENDEDKEY),
        key(vk, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ]
}

/// Pure translation of an action to INPUT structs, all signed with
/// `DIALED_SIGNATURE`. `ctrl_held` is whether Ctrl is already down; zoom then
/// sends only the wheel so the user's own Ctrl is not released.
pub fn build_inputs(action: Action, ctrl_held: bool) -> Vec<INPUT> {
    match action {
        Action::Wheel(d) => vec![mouse(MOUSEEVENTF_WHEEL, d)],
        Action::HWheel(d) => vec![mouse(MOUSEEVENTF_HWHEEL, d)],
        Action::CtrlWheel(d) if ctrl_held => vec![mouse(MOUSEEVENTF_WHEEL, d)],
        Action::CtrlWheel(d) => vec![
            key(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
            mouse(MOUSEEVENTF_WHEEL, d),
            key(VK_CONTROL, KEYEVENTF_KEYUP),
        ],
        Action::ArrowLeft => extended_tap(VK_LEFT),
        Action::ArrowRight => extended_tap(VK_RIGHT),
        Action::VolumeUp => extended_tap(VK_VOLUME_UP),
        Action::VolumeDown => extended_tap(VK_VOLUME_DOWN),
        Action::VolumeMute => extended_tap(VK_VOLUME_MUTE),
    }
}

/// Test double that only records what it was asked to send.
#[cfg(test)]
#[derive(Default)]
pub struct RecordingInjector {
    pub sent: Vec<Action>,
}

#[cfg(test)]
impl Injector for RecordingInjector {
    fn send(&mut self, action: Action) -> io::Result<()> {
        self.sent.push(action);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_key(i: &INPUT) -> bool {
        i.r#type == INPUT_KEYBOARD
    }

    fn ki(i: &INPUT) -> KEYBDINPUT {
        assert!(is_key(i));
        // SAFETY: type tag says keyboard.
        unsafe { i.Anonymous.ki }
    }

    fn mi(i: &INPUT) -> MOUSEINPUT {
        assert_eq!(i.r#type, INPUT_MOUSE);
        // SAFETY: type tag says mouse.
        unsafe { i.Anonymous.mi }
    }

    fn extra(i: &INPUT) -> usize {
        if is_key(i) { ki(i).dwExtraInfo } else { mi(i).dwExtraInfo }
    }

    const ALL: [Action; 8] = [
        Action::Wheel(-120),
        Action::HWheel(120),
        Action::CtrlWheel(120),
        Action::ArrowLeft,
        Action::ArrowRight,
        Action::VolumeUp,
        Action::VolumeDown,
        Action::VolumeMute,
    ];

    #[test]
    fn every_input_carries_signature() {
        for a in ALL {
            let v = build_inputs(a, false);
            assert!(!v.is_empty());
            assert!(v.iter().all(|i| extra(i) == DIALED_SIGNATURE), "{a:?}");
        }
    }

    #[test]
    fn wheel_and_hwheel() {
        let v = build_inputs(Action::Wheel(240), false);
        assert_eq!(v.len(), 1);
        assert_eq!(mi(&v[0]).dwFlags, MOUSEEVENTF_WHEEL);
        assert_eq!(mi(&v[0]).mouseData as i32, 240);

        let v = build_inputs(Action::HWheel(-120), false);
        assert_eq!(v.len(), 1);
        assert_eq!(mi(&v[0]).dwFlags, MOUSEEVENTF_HWHEEL);
        assert_eq!(mi(&v[0]).mouseData as i32, -120);
    }

    #[test]
    fn ctrl_wheel_wraps_wheel_in_ctrl() {
        let v = build_inputs(Action::CtrlWheel(-120), false);
        assert_eq!(v.len(), 3);
        assert_eq!(ki(&v[0]).wVk, VK_CONTROL);
        assert_eq!(ki(&v[0]).dwFlags, KEYBD_EVENT_FLAGS(0));
        assert_eq!(mi(&v[1]).dwFlags, MOUSEEVENTF_WHEEL);
        assert_eq!(mi(&v[1]).mouseData as i32, -120);
        assert_eq!(ki(&v[2]).wVk, VK_CONTROL);
        assert_eq!(ki(&v[2]).dwFlags, KEYEVENTF_KEYUP);
    }

    #[test]
    fn ctrl_wheel_with_ctrl_held_sends_only_wheel() {
        let v = build_inputs(Action::CtrlWheel(120), true);
        assert_eq!(v.len(), 1);
        assert_eq!(mi(&v[0]).dwFlags, MOUSEEVENTF_WHEEL);
        assert_eq!(mi(&v[0]).mouseData as i32, 120);
        assert_eq!(mi(&v[0]).dwExtraInfo, DIALED_SIGNATURE);
    }

    #[test]
    fn extended_keys_down_then_up() {
        let cases = [
            (Action::ArrowLeft, VK_LEFT),
            (Action::ArrowRight, VK_RIGHT),
            (Action::VolumeUp, VK_VOLUME_UP),
            (Action::VolumeDown, VK_VOLUME_DOWN),
            (Action::VolumeMute, VK_VOLUME_MUTE),
        ];
        for (a, vk) in cases {
            let v = build_inputs(a, false);
            assert_eq!(v.len(), 2, "{a:?}");
            assert_eq!(ki(&v[0]).wVk, vk);
            assert_eq!(ki(&v[0]).dwFlags, KEYEVENTF_EXTENDEDKEY);
            assert_eq!(ki(&v[1]).wVk, vk);
            assert_eq!(ki(&v[1]).dwFlags, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
        }
    }

    #[test]
    fn recording_injector_records_in_order() {
        let mut r = RecordingInjector::default();
        r.send(Action::VolumeUp).unwrap();
        r.send(Action::Wheel(120)).unwrap();
        assert_eq!(r.sent, vec![Action::VolumeUp, Action::Wheel(120)]);
    }
}
