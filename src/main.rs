//! Dialed: tray app that turns the keyboard's volume knob into a dial with
//! modes (scroll, volume, zoom, sideways, frame).
//!
//! Threads: main (tray + Win32 message loop), "dialed-hook" (LL keyboard
//! hook), "dialed-relay" (hook channel -> worker channel, notices when the
//! hook ends), "dialed-worker" (press detection, modes, SendInput) and
//! "dialed-overlay" (fading mode box).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod device;
mod instance;
mod knob;
mod logger;
mod overlay;
mod tray;
mod ui;
mod uninstall;

use std::cell::RefCell;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};

use tray_icon::TrayIconEvent;
use tray_icon::menu::MenuEvent;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, RegisterClassW, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WNDCLASSW,
};
use windows::core::PCWSTR;

use config::{Config, OverlayPosition};
use knob::KnobEvent;
use knob::hook;
use knob::inject::SendInputInjector;
use knob::modes::Mode;
use knob::worker::{self, Knob};
use overlay::Overlay;
use tray::{Tray, TrayCommand};

/// Thread message to the main thread: `Shared` changed, look at it.
const WM_WAKE: u32 = WM_APP;
/// Window message from the settings window: config.toml was saved, reload it.
pub(crate) const WM_RELOAD: u32 = WM_APP + 1;
/// Window message from `dialed uninstall`: quit like "Avsluta" in the tray menu.
pub(crate) const WM_QUIT_DIALED: u32 = WM_APP + 2;
/// Class of the tray's message-only window that receives `WM_RELOAD`
/// (found by `dialed settings` with `FindWindowExW(HWND_MESSAGE, …)`).
pub(crate) const RELOAD_CLASS: &str = "Dialed.ReloadWindow";

/// Same key and value as in `autostart` (private there); used to read the stored path.
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Dialed";

/// What the worker and relay threads hand to the main thread. The main thread
/// reads it after every message, so a WM_WAKE lost in a modal loop (an open
/// tray menu drops thread messages) is caught up by the next message.
struct Shared {
    /// Index into `Mode::ALL`.
    mode: AtomicUsize,
    /// The hook thread ended or the worker is gone.
    knob_down: AtomicBool,
    /// `OverlayPosition` as a number, changed by a reload.
    overlay_pos: AtomicU8,
    /// The settings window saved config.toml; the loop reloads it.
    reload: AtomicBool,
    /// `dialed uninstall` asked the tray to quit.
    quit: AtomicBool,
    main_thread: u32,
}

impl Shared {
    fn new(mode: Mode, main_thread: u32) -> Self {
        Self {
            mode: AtomicUsize::new(mode_index(mode)),
            knob_down: AtomicBool::new(false),
            overlay_pos: AtomicU8::new(0),
            reload: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            main_thread,
        }
    }

    fn overlay_pos(&self) -> OverlayPosition {
        match self.overlay_pos.load(Ordering::Acquire) {
            1 => OverlayPosition::Cursor,
            _ => OverlayPosition::BottomRight,
        }
    }

    fn set_overlay_pos(&self, pos: OverlayPosition) {
        let n = match pos {
            OverlayPosition::BottomRight => 0,
            OverlayPosition::Cursor => 1,
        };
        self.overlay_pos.store(n, Ordering::Release);
    }

    fn mode(&self) -> Mode {
        Mode::ALL
            .get(self.mode.load(Ordering::Acquire))
            .copied()
            .unwrap_or(Mode::Scroll)
    }

    fn set_mode(&self, mode: Mode) {
        self.mode.store(mode_index(mode), Ordering::Release);
        self.wake();
    }

    fn is_down(&self) -> bool {
        self.knob_down.load(Ordering::Acquire)
    }

    fn set_down(&self) {
        self.knob_down.store(true, Ordering::Release);
        self.wake();
    }

    fn request_reload(&self) {
        self.reload.store(true, Ordering::Release);
        self.wake();
    }

    /// True once per `request_reload`.
    fn take_reload(&self) -> bool {
        self.reload.swap(false, Ordering::AcqRel)
    }

    fn request_quit(&self) {
        self.quit.store(true, Ordering::Release);
        self.wake();
    }

    fn take_quit(&self) -> bool {
        self.quit.swap(false, Ordering::AcqRel)
    }

    fn wake(&self) {
        // SAFETY: plain thread message; failure only delays the update.
        if let Err(e) =
            unsafe { PostThreadMessageW(self.main_thread, WM_WAKE, WPARAM(0), LPARAM(0)) }
        {
            log::debug!("PostThreadMessageW(WM_WAKE) failed: {e}");
        }
    }
}

fn mode_index(mode: Mode) -> usize {
    Mode::ALL.iter().position(|&m| m == mode).unwrap_or(0)
}

/// Text in the overlay, e.g. "🔊 Volym".
fn overlay_text(mode: Mode) -> String {
    format!("{} {}", mode.icon(), mode.label())
}

/// True when the stored Run command does not start this exe.
fn needs_rewrite(stored: &str, exe: &Path) -> bool {
    !stored
        .trim()
        .eq_ignore_ascii_case(&autostart::command_line(exe))
}

/// If autostart is on but points to another exe (Dialed was moved), point it here.
/// Only in release builds: a `cargo run` must not repoint the Run value at a debug exe.
fn refresh_autostart() {
    if !cfg!(not(debug_assertions)) {
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            log::warn!("cannot find the exe path: {e}");
            return;
        }
    };
    match autostart::read_value(RUN_KEY, RUN_VALUE) {
        Ok(Some(stored)) if needs_rewrite(&stored, &exe) => {
            log::info!("autostart pointed to {stored}, rewriting to {}", exe.display());
            if let Err(e) = autostart::set_enabled(true) {
                log::warn!("rewriting autostart failed: {e}");
            }
        }
        Ok(_) => {}
        Err(e) => log::warn!("reading autostart failed: {e}"),
    }
}

/// Stores the current mode without overwriting what the settings window saved.
fn save_last_mode(mode: Mode, path: Option<&Path>) {
    if let Some(path) = path
        && let Err(e) = crate::config::update(path, |c| c.last_mode = mode)
    {
        log::warn!("saving {} failed: {e}", path.display());
    }
}

fn main() -> ExitCode {
    // `dialed rgb …`: console RGB command, before the instance lock and logger.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("rgb") {
        return device::cli::run(&args[2..]);
    }
    // `dialed settings …`: the settings window, a separate process started by
    // the tray (winit allows one event loop per process, and closing the
    // window then frees everything).
    if args.get(1).map(String::as_str) == Some("settings") {
        return ui::settings::run(&args[2..]);
    }
    // `dialed uninstall [--yes]`: removes everything Dialed created. Before the
    // instance lock and the logger (a log file would recreate the data folder).
    if args.get(1).map(String::as_str) == Some("uninstall") {
        return uninstall::run(&args[2..]);
    }

    let config_path = Config::default_path();
    let log_path = config_path
        .as_deref()
        .and_then(Path::parent)
        .map(|dir| dir.join("dialed.log"));

    // The logger starts after the check: a second instance must not rotate the
    // log the running one is writing to.
    let _instance = match instance::acquire(instance::MUTEX_NAME) {
        Ok(Some(guard)) => {
            logger::init(log_path.as_deref(), log::LevelFilter::Info);
            Some(guard)
        }
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            logger::init(log_path.as_deref(), log::LevelFilter::Info);
            log::warn!("single-instance check failed, running anyway: {e}");
            None
        }
    };

    log::info!("Dialed {} starting", env!("CARGO_PKG_VERSION"));
    for arg in std::env::args().skip(1) {
        log::info!("ignoring argument {arg}");
    }
    let config = match config_path.as_deref() {
        Some(path) => crate::config::load(path),
        None => {
            log::warn!("APPDATA is not set, using default settings without saving");
            Config::default()
        }
    };
    refresh_autostart();
    uninstall::register();

    let code = run(config, config_path.as_deref());
    log::info!("Dialed exiting");
    code
}

/// Starts the threads, runs the tray loop on this thread and shuts down in order.
fn run(mut config: Config, config_path: Option<&Path>) -> ExitCode {
    // SAFETY: no preconditions.
    let main_thread = unsafe { GetCurrentThreadId() };
    // Create this thread's message queue before other threads post to it.
    let mut msg = MSG::default();
    // SAFETY: msg is a valid MSG; PM_NOREMOVE leaves the queue untouched.
    let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };

    let overlay = match Overlay::start() {
        Ok(o) => Some(Arc::new(o)),
        Err(e) => {
            log::warn!("overlay could not start, continuing without it: {e}");
            None
        }
    };

    let (hook_tx, hook_rx) = mpsc::channel();
    let hook = match hook::start(hook_tx) {
        Ok(h) => h,
        Err(e) => {
            log::error!("keyboard hook could not start: {e}");
            stop_overlay(overlay);
            return ExitCode::FAILURE;
        }
    };

    let knob = Knob::new(config.mode_settings(), config.window_ms, SendInputInjector)
        .with_mode(config.last_mode);
    let shared = Arc::new(Shared::new(knob.mode(), main_thread));
    shared.set_overlay_pos(config.overlay_position);
    log::info!(
        "modes {:?}, starting in {:?}",
        config.enabled_modes,
        knob.mode()
    );

    let (tx, rx) = mpsc::channel();
    let relay = worker::relay(hook_rx, tx.clone(), {
        let shared = Arc::clone(&shared);
        move || shared.set_down()
    });
    let relay = match relay {
        Ok(r) => r,
        Err(_) => {
            // Already logged by `relay`.
            hook.stop();
            stop_overlay(overlay);
            return ExitCode::FAILURE;
        }
    };
    let worker = worker::spawn(rx, knob, {
        let shared = Arc::clone(&shared);
        let overlay = overlay.clone();
        move |mode| {
            if let Some(o) = &overlay {
                o.show(&overlay_text(mode), shared.overlay_pos());
            }
            shared.set_mode(mode);
        }
    });
    let Ok(worker) = worker else {
        // Already logged by `spawn`; unwind what is running.
        hook.stop();
        drop(tx);
        let _ = relay.join();
        stop_overlay(overlay);
        return ExitCode::FAILURE;
    };

    let reload_window = create_reload_window(&shared);
    let code = match Tray::new(&config.enabled_modes, shared.mode(), autostart::is_enabled()) {
        Ok(mut tray) => message_loop(&mut tray, &tx, &shared, &mut config, config_path),
        Err(e) => {
            log::error!("tray icon could not be created: {e}");
            ExitCode::FAILURE
        }
    };
    destroy_reload_window(reload_window);

    // Hook first: its channel closes, the relay ends and drops its sender.
    // With ours dropped too the worker ends. The overlay goes last because
    // the worker's callback uses it.
    hook.stop();
    drop(tx);
    if relay.join().is_err() {
        log::warn!("relay thread panicked");
    }
    if worker.join().is_err() {
        log::warn!("worker thread panicked");
    }
    stop_overlay(overlay);
    code
}

thread_local! {
    /// What the reload window's wnd_proc reaches; set and used on the main thread only.
    static RELOAD_TARGET: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn reload_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_RELOAD {
        // try_borrow: never panic inside a window procedure.
        RELOAD_TARGET.with(|t| {
            if let Ok(t) = t.try_borrow()
                && let Some(shared) = t.as_ref()
            {
                shared.request_reload();
            }
        });
        return LRESULT(0);
    }
    if msg == WM_QUIT_DIALED {
        RELOAD_TARGET.with(|t| {
            if let Ok(t) = t.try_borrow()
                && let Some(shared) = t.as_ref()
            {
                shared.request_quit();
            }
        });
        return LRESULT(0);
    }
    // SAFETY: forwards the unchanged arguments.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Creates the message-only window that the settings window posts `WM_RELOAD` to.
/// Must run on the thread that runs the message loop. Failure is logged and means
/// that saved settings apply at the next start.
fn create_reload_window(shared: &Arc<Shared>) -> Option<HWND> {
    let class: Vec<u16> = RELOAD_CLASS.encode_utf16().chain(Some(0)).collect();
    // SAFETY: class outlives the calls; reload_proc is a valid window procedure.
    let result = unsafe {
        let hinst = GetModuleHandleW(None).map_err(std::io::Error::other);
        hinst.and_then(|hinst| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(reload_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(class.as_ptr()),
                ..Default::default()
            };
            // 0 also when the class exists already, which CreateWindowExW then accepts.
            let _ = RegisterClassW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinst.into()),
                None,
            )
            .map_err(std::io::Error::other)
        })
    };
    match result {
        Ok(hwnd) => {
            RELOAD_TARGET.with(|t| *t.borrow_mut() = Some(Arc::clone(shared)));
            Some(hwnd)
        }
        Err(e) => {
            log::warn!("reload window could not be created, settings apply at restart: {e}");
            None
        }
    }
}

fn destroy_reload_window(hwnd: Option<HWND>) {
    if let Some(hwnd) = hwnd {
        // SAFETY: the window was created on this thread.
        if let Err(e) = unsafe { DestroyWindow(hwnd) } {
            log::warn!("DestroyWindow(reload window) failed: {e}");
        }
    }
    RELOAD_TARGET.with(|t| *t.borrow_mut() = None);
}

fn stop_overlay(overlay: Option<Arc<Overlay>>) {
    match overlay.map(Arc::try_unwrap) {
        Some(Ok(o)) => o.stop(),
        Some(Err(_)) => log::warn!("overlay still in use at exit, not stopped"),
        None => {}
    }
}

/// Runs `GetMessageW` until Quit, WM_QUIT or the knob pipeline goes down.
fn message_loop(
    tray: &mut Tray,
    tx: &Sender<KnobEvent>,
    shared: &Shared,
    config: &mut Config,
    config_path: Option<&Path>,
) -> ExitCode {
    let mut shown = shared.mode();
    let mut settings_child: Option<Child> = None;
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid MSG.
        match unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 {
            0 => return ExitCode::SUCCESS,
            -1 => {
                log::error!("GetMessageW failed");
                return ExitCode::FAILURE;
            }
            _ => {}
        }
        // SAFETY: msg was filled by GetMessageW. Thread messages (WM_WAKE) have
        // no window and dispatch to nothing.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if shared.take_reload() {
            reload(tray, tx, shared, config, config_path);
        }

        if shared.take_quit() {
            log::info!("quit requested by dialed uninstall");
            return ExitCode::SUCCESS;
        }

        if shared.is_down() {
            log::error!("keyboard hook stopped, exiting");
            return ExitCode::FAILURE;
        }

        let mode = shared.mode();
        if mode != shown {
            shown = mode;
            tray.set_mode(mode);
            config.last_mode = mode;
            save_last_mode(mode, config_path);
        }

        // Unhandled tray events would pile up in tray-icon's channel.
        while TrayIconEvent::receiver().try_recv().is_ok() {}

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            match tray.command(&event.id) {
                Some(TrayCommand::SelectMode(m)) => {
                    // muda toggled the radio item itself; show the real mode
                    // until the worker reports the change.
                    tray.set_mode(shown);
                    if tx.send(KnobEvent::SetMode(m)).is_err() {
                        log::error!("worker is gone, exiting");
                        return ExitCode::FAILURE;
                    }
                }
                Some(TrayCommand::ToggleAutostart) => {
                    let on = !autostart::is_enabled();
                    match autostart::set_enabled(on) {
                        Ok(()) => log::info!("autostart {}", if on { "on" } else { "off" }),
                        Err(e) => log::warn!("changing autostart failed: {e}"),
                    }
                    tray.set_autostart(autostart::is_enabled());
                }
                Some(TrayCommand::OpenSettings) => {
                    open_settings(&mut settings_child);
                }
                Some(TrayCommand::Quit) => {
                    log::info!("quit from the tray menu");
                    return ExitCode::SUCCESS;
                }
                None => {}
            }
        }
    }
}

/// Starts `dialed settings` unless one is still running. The window finds the
/// reload window by its class when it has saved.
fn open_settings(child: &mut Option<Child>) {
    if let Some(c) = child {
        match c.try_wait() {
            Ok(None) => {
                log::info!("settings window is already open");
                return;
            }
            Ok(Some(_)) => {}
            Err(e) => log::warn!("checking the settings window failed: {e}"),
        }
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            log::warn!("cannot find the exe path, settings not started: {e}");
            return;
        }
    };
    match std::process::Command::new(exe)
        .arg("settings")
        .spawn()
    {
        Ok(c) => *child = Some(c),
        Err(e) => log::warn!("starting the settings window failed: {e}"),
    }
}

/// Reads config.toml again and applies it to the worker, tray and overlay.
fn reload(
    tray: &mut Tray,
    tx: &Sender<KnobEvent>,
    shared: &Shared,
    config: &mut Config,
    config_path: Option<&Path>,
) {
    let Some(path) = config_path else { return };
    let mut new = crate::config::load(path);
    let mut current = shared.mode();
    if !new.enabled_modes.contains(&current) {
        // The worker makes the same switch and reports it.
        current = new.enabled_modes[0];
    }
    new.last_mode = current;
    let event = KnobEvent::Configure {
        settings: new.mode_settings(),
        window_ms: new.window_ms,
    };
    if tx.send(event).is_err() {
        log::warn!("worker is gone, config not applied");
        return;
    }
    tray.set_modes(&new.enabled_modes, current);
    shared.set_overlay_pos(new.overlay_position);
    tray.set_autostart(autostart::is_enabled());
    log::info!(
        "config reloaded: modes {:?}, speed {}, window {} ms, reverse {}",
        new.enabled_modes,
        new.scroll_speed,
        new.window_ms,
        new.reverse
    );
    *config = new;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_text_has_icon_and_label() {
        assert_eq!(overlay_text(Mode::Volume), "🔊 Volym");
        assert_eq!(overlay_text(Mode::HScroll), "↔ Sidled");
    }

    #[test]
    fn shared_mode_round_trips_every_mode() {
        // Thread id 0 is never valid, so wake() fails quietly.
        let shared = Shared::new(Mode::Zoom, 0);
        assert_eq!(shared.mode(), Mode::Zoom);
        for m in Mode::ALL {
            shared.set_mode(m);
            assert_eq!(shared.mode(), m);
        }
        assert!(!shared.is_down());
        shared.set_down();
        assert!(shared.is_down());
    }

    #[test]
    fn autostart_rewrite_only_for_other_exe() {
        let exe = Path::new(r"H:\dev\dialed\dialed.exe");
        assert!(!needs_rewrite(r#""H:\dev\dialed\dialed.exe""#, exe));
        assert!(!needs_rewrite(r#" "h:\DEV\dialed\Dialed.exe" "#, exe));
        assert!(needs_rewrite(r#""C:\old\dialed.exe""#, exe));
        assert!(needs_rewrite("", exe));
    }
}
