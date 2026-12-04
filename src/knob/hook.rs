//! WH_KEYBOARD_LL hook on its own thread. Owner: step 2-hook.
//!
//! The hook swallows the knob's volume keys (VK_VOLUME_UP/DOWN/MUTE) and
//! forwards key-downs as `KnobEvent`s over a channel. Events carrying
//! `DIALED_SIGNATURE` in `dwExtraInfo` are Dialed's own injections and pass.
//! `LLKHF_INJECTED` is deliberately ignored: the knob arrives as injected.
//!
//! Windows removes an LL hook silently when a callback exceeds
//! `LowLevelHooksTimeout`, so a thread timer reinstalls the hook every
//! [`REINSTALL_MS`]: the new hook is installed before the old one is removed.

use std::cell::{Cell, OnceCell};
use std::fmt::Display;
use std::io;
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, KillTimer, MSG, PM_NOREMOVE,
    PeekMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};

use super::KnobEvent;
use super::inject::DIALED_SIGNATURE;
use super::modes::Dir;

const VK_VOLUME_MUTE: u32 = 0xAD;
const VK_VOLUME_DOWN: u32 = 0xAE;
const VK_VOLUME_UP: u32 = 0xAF;

/// How often the hook is reinstalled. Also covers resume: an overdue thread
/// timer fires once right after the machine wakes up.
const REINSTALL_MS: u32 = 60_000;

/// What the hook does with one key event.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    /// Hand the event on to the next hook / the system.
    Pass,
    /// Swallow the event; forward the contained event, if any.
    Swallow(Option<KnobEvent>),
}

/// Pure classification of one key event.
fn classify(vk: u32, extra_info: usize, is_down: bool) -> Verdict {
    if extra_info == DIALED_SIGNATURE {
        return Verdict::Pass;
    }
    let event = match vk {
        VK_VOLUME_UP => KnobEvent::Turn(Dir::Right),
        VK_VOLUME_DOWN => KnobEvent::Turn(Dir::Left),
        VK_VOLUME_MUTE => KnobEvent::Press,
        _ => return Verdict::Pass,
    };
    Verdict::Swallow(is_down.then_some(event))
}

/// Maps the hook's `wParam` message to down (`true`) / up (`false`).
fn key_direction(msg: u32) -> Option<bool> {
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
        WM_KEYUP | WM_SYSKEYUP => Some(false),
        _ => None,
    }
}

/// Decides whether to swallow, given a verdict and a way to send. Once a send
/// fails (receiver gone) everything passes, so the knob becomes a plain
/// volume knob again, key-ups included.
fn decide<E>(
    verdict: Verdict,
    disconnected: &Cell<bool>,
    send: impl FnOnce(KnobEvent) -> Result<(), E>,
) -> bool {
    if disconnected.get() {
        return false;
    }
    match verdict {
        Verdict::Pass => false,
        Verdict::Swallow(None) => true,
        Verdict::Swallow(Some(event)) => {
            if send(event).is_ok() {
                true
            } else {
                disconnected.set(true);
                false
            }
        }
    }
}

/// Swaps `old` for a freshly installed hook: install first, then unhook the
/// old one, so keys are never unhooked in between. If the install fails the
/// old hook is kept. Returns the hook that is active afterwards.
fn reinstall<H, E: Display>(
    old: H,
    install: impl FnOnce() -> Result<H, E>,
    unhook: impl FnOnce(H),
) -> H {
    match install() {
        Ok(new) => {
            unhook(old);
            log::debug!("keyboard hook reinstalled");
            new
        }
        Err(e) => {
            log::warn!("keyboard hook reinstall failed, keeping the old hook: {e}");
            old
        }
    }
}

/// Per-thread state reached by the callback. LL hook callbacks run on the
/// thread that installed the hook, so a thread_local needs no lock.
struct HookState {
    tx: Sender<KnobEvent>,
    disconnected: Cell<bool>,
}

thread_local! {
    static STATE: OnceCell<HookState> = const { OnceCell::new() };
}

/// Returns true if the event should be swallowed. Never blocks: the channel
/// is unbounded and the thread_local is uncontended.
fn should_swallow(msg: u32, vk: u32, extra_info: usize) -> bool {
    let Some(is_down) = key_direction(msg) else {
        return false;
    };
    let verdict = classify(vk, extra_info, is_down);
    if verdict == Verdict::Pass {
        return false;
    }
    STATE
        .try_with(|cell| {
            cell.get().is_some_and(|state| {
                decide(verdict, &state.disconnected, |event| state.tx.send(event))
            })
        })
        .unwrap_or(false)
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        // SAFETY: for WH_KEYBOARD_LL with HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if should_swallow(wparam.0 as u32, kb.vkCode, kb.dwExtraInfo) {
            return LRESULT(1);
        }
    }
    // SAFETY: forwards the unchanged arguments to the next hook.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Running hook thread. Stopping (explicitly or on drop) posts WM_QUIT,
/// joins the thread, and the thread removes the hook before exiting.
pub struct HookHandle {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl HookHandle {
    pub fn stop(self) {
        // Drop does the work.
    }

    fn shutdown(&mut self) {
        let Some(join) = self.join.take() else {
            return;
        };
        // SAFETY: plain message post to a thread id we own.
        match unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) } {
            Ok(()) => {
                if join.join().is_err() {
                    log::warn!("hook thread panicked");
                }
            }
            // Joining would hang without WM_QUIT; leave the thread detached.
            Err(e) => log::warn!("PostThreadMessageW(WM_QUIT) failed: {e}"),
        }
    }
}

impl Drop for HookHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Starts the hook thread. Returns once the hook is installed, or with the
/// installation error.
pub fn start(tx: Sender<KnobEvent>) -> io::Result<HookHandle> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<io::Result<u32>>(1);
    let join = thread::Builder::new()
        .name("dialed-hook".into())
        .spawn(move || hook_thread(tx, ready_tx))?;
    match ready_rx.recv() {
        Ok(Ok(thread_id)) => Ok(HookHandle {
            thread_id,
            join: Some(join),
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => {
            let _ = join.join();
            Err(io::Error::other("hook thread exited before reporting"))
        }
    }
}

fn hook_thread(tx: Sender<KnobEvent>, ready: mpsc::SyncSender<io::Result<u32>>) {
    let state = HookState {
        tx,
        disconnected: Cell::new(false),
    };
    if STATE.with(|cell| cell.set(state)).is_err() {
        let _ = ready.send(Err(io::Error::other("hook state already set")));
        return;
    }

    // A slow hook callback gets the hook removed by Windows; keep this thread responsive.
    // SAFETY: GetCurrentThread returns a pseudo handle that needs no closing.
    if let Err(e) = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) } {
        log::warn!("SetThreadPriority(HIGHEST) failed: {e}");
    }

    // Make sure the thread has a message queue before anyone posts WM_QUIT.
    let mut msg = MSG::default();
    // SAFETY: msg is a valid MSG; PM_NOREMOVE leaves the queue untouched.
    let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };

    // SAFETY: no preconditions; None = the current executable.
    let hinst = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(io::Error::other(e)));
            return;
        }
    };
    // SAFETY: hook_proc is a valid 'static callback; thread 0 = global LL hook.
    let install =
        || unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(hinst.into()), 0) };
    let mut hook = match install() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(io::Error::other(e)));
            return;
        }
    };
    // SAFETY: no preconditions.
    let thread_id = unsafe { GetCurrentThreadId() };
    let _ = ready.send(Ok(thread_id));

    // Thread timer (no window): WM_TIMER arrives in this thread's queue.
    // SAFETY: no window and no callback; the id is chosen by the system.
    let timer = unsafe { SetTimer(None, 0, REINSTALL_MS, None) };
    if timer == 0 {
        log::warn!(
            "SetTimer failed, the keyboard hook will not be reinstalled: {}",
            io::Error::last_os_error()
        );
    }

    loop {
        // SAFETY: msg is a valid MSG; None = all messages for this thread.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 == 0 || r.0 == -1 {
            break;
        }
        if timer != 0 && msg.message == WM_TIMER && msg.wParam.0 == timer {
            hook = reinstall(hook, install, unhook);
        }
    }

    if timer != 0 {
        // SAFETY: timer came from SetTimer on this thread and is killed once.
        if let Err(e) = unsafe { KillTimer(None, timer) } {
            log::warn!("KillTimer failed: {e}");
        }
    }
    unhook(hook);
}

fn unhook(hook: HHOOK) {
    // SAFETY: hook came from SetWindowsHookExW and is unhooked once: the
    // callers drop their copy right after.
    if let Err(e) = unsafe { UnhookWindowsHookEx(hook) } {
        log::warn!("UnhookWindowsHookEx failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTHER: usize = 0;

    #[test]
    fn volume_up_down_is_turn_right() {
        assert_eq!(
            classify(VK_VOLUME_UP, OTHER, true),
            Verdict::Swallow(Some(KnobEvent::Turn(Dir::Right)))
        );
    }

    #[test]
    fn volume_down_down_is_turn_left() {
        assert_eq!(
            classify(VK_VOLUME_DOWN, OTHER, true),
            Verdict::Swallow(Some(KnobEvent::Turn(Dir::Left)))
        );
    }

    #[test]
    fn mute_down_is_press() {
        assert_eq!(
            classify(VK_VOLUME_MUTE, OTHER, true),
            Verdict::Swallow(Some(KnobEvent::Press))
        );
    }

    #[test]
    fn key_up_is_swallowed_without_event() {
        for vk in [VK_VOLUME_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE] {
            assert_eq!(classify(vk, OTHER, false), Verdict::Swallow(None));
        }
    }

    #[test]
    fn dialed_signature_passes() {
        for vk in [VK_VOLUME_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, 0x41] {
            for down in [true, false] {
                assert_eq!(classify(vk, DIALED_SIGNATURE, down), Verdict::Pass);
            }
        }
    }

    #[test]
    fn other_extra_info_does_not_pass() {
        assert_eq!(
            classify(VK_VOLUME_UP, DIALED_SIGNATURE + 1, true),
            Verdict::Swallow(Some(KnobEvent::Turn(Dir::Right)))
        );
    }

    #[test]
    fn other_keys_pass() {
        // A, Enter, Left arrow, Media next track, Ctrl.
        for vk in [0x41, 0x0D, 0x25, 0xB0, 0x11] {
            for down in [true, false] {
                assert_eq!(classify(vk, OTHER, down), Verdict::Pass);
            }
        }
    }

    #[test]
    fn key_direction_maps_messages() {
        assert_eq!(key_direction(WM_KEYDOWN), Some(true));
        assert_eq!(key_direction(WM_SYSKEYDOWN), Some(true));
        assert_eq!(key_direction(WM_KEYUP), Some(false));
        assert_eq!(key_direction(WM_SYSKEYUP), Some(false));
        assert_eq!(key_direction(0x0102), None); // WM_CHAR
    }

    #[test]
    fn decide_swallows_and_sends() {
        let (tx, rx) = mpsc::channel();
        let gone = Cell::new(false);
        let v = Verdict::Swallow(Some(KnobEvent::Press));
        assert!(decide(v, &gone, |e| tx.send(e)));
        assert_eq!(rx.try_recv(), Ok(KnobEvent::Press));
        assert!(!gone.get());
    }

    #[test]
    fn decide_pass_and_keyup() {
        let gone = Cell::new(false);
        let never = |_: KnobEvent| -> Result<(), ()> { panic!("must not send") };
        assert!(!decide(Verdict::Pass, &gone, never));
        assert!(decide(Verdict::Swallow(None), &gone, never));
    }

    #[test]
    fn reinstall_installs_before_unhooking_the_old_hook() {
        let order = std::cell::RefCell::new(Vec::new());
        let active = reinstall(
            1,
            || {
                order.borrow_mut().push("install");
                Ok::<_, &str>(2)
            },
            |old| {
                assert_eq!(old, 1);
                order.borrow_mut().push("unhook");
            },
        );
        assert_eq!(active, 2);
        assert_eq!(*order.borrow(), ["install", "unhook"]);
    }

    #[test]
    fn failed_reinstall_keeps_the_old_hook() {
        let active = reinstall(1, || Err("no hook"), |_| panic!("must not unhook"));
        assert_eq!(active, 1);
    }

    #[test]
    fn dropped_receiver_leads_to_pass() {
        let (tx, rx) = mpsc::channel();
        drop(rx);
        let gone = Cell::new(false);
        let v = Verdict::Swallow(Some(KnobEvent::Turn(Dir::Left)));
        assert!(!decide(v.clone(), &gone, |e| tx.send(e)));
        assert!(gone.get());
        // Afterwards everything passes, the matching key-up too.
        assert!(!decide(Verdict::Swallow(None), &gone, |e| tx.send(e)));
        assert!(!decide(v, &gone, |e| tx.send(e)));
    }
}
