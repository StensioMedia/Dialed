//! The egui settings window, run as `dialed settings` (brief 5-window).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, HWND_MESSAGE, PostMessageW};
use windows::core::HSTRING;

use super::{theme, widgets};
use super::model::{Debounce, KnobForm, LightChange, LightView, QUICK_COLORS, plan, view};
use crate::config::{Config, OverlayPosition};
use crate::device::control::{self, DeviceError, Op, Outcome, SendMode, Step};
use crate::device::hid::{self, HidError};
use crate::device::protocol::{LightState, MAX_LEVEL, Rgb};
use crate::knob::modes::Mode;
use crate::{autostart, logger};

/// How often the worker checks whether the keyboard came or went.
const POLL: Duration = Duration::from_secs(2);
/// How long closing the window waits for the HID worker before giving up on it.
const JOIN_LIMIT: Duration = Duration::from_secs(5);

// ------------------------------------------------------------------ args

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub mode: SendMode,
}

/// Parses `[--dry-run|--offline]`. Returns the arguments and a
/// message for everything that was ignored (unknown flag, bad or missing value).
pub fn parse_args(args: &[String]) -> (Args, Vec<String>) {
    let mut out = Args { mode: SendMode::Send };
    let mut ignored = Vec::new();
    for a in args {
        match a.as_str() {
            "--offline" => out.mode = SendMode::Offline,
            "--dry-run" => {
                if out.mode != SendMode::Offline {
                    out.mode = SendMode::DryRun;
                }
            }
            other => ignored.push(format!("ignoring argument {other}")),
        }
    }
    (out, ignored)
}

// ---------------------------------------------------------------- worker

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Read,
    Apply(LightChange),
    Reset,
}

#[derive(Debug)]
enum Reply {
    Connected(bool),
    /// One request finished: the keyboard state afterwards, or a Swedish error text.
    Done(Result<LightState, String>),
}

/// Short Swedish text for the status line.
pub fn error_text(e: &DeviceError) -> String {
    match e {
        DeviceError::Hid(HidError::NotConnected) => "Tangentbordet hittas inte".to_string(),
        other => format!("Kunde inte skriva till tangentbordet: {other}"),
    }
}

fn hex(frame: &[u8]) -> String {
    control::hex_bytes(frame)
}

fn read_light(mode: SendMode, observer: &mut dyn FnMut(&Step)) -> Result<LightState, DeviceError> {
    match control::run(mode, Op::Read, observer).0? {
        Outcome::State(s) => Ok(s.light),
        other => Err(DeviceError::Hid(HidError::Io(format!(
            "unexpected answer to a read: {other:?}"
        )))),
    }
}

/// Runs one request against the keyboard. Only Read, the edits `plan` returns and Reset
/// are sent. Returns the state read afterwards.
fn handle(
    mode: SendMode,
    req: Request,
    observer: &mut dyn FnMut(&Step),
) -> Result<LightState, DeviceError> {
    match req {
        Request::Read => {}
        Request::Apply(change) => {
            let current = read_light(mode, observer)?;
            for e in plan(current.mode, change) {
                control::run(mode, Op::Edit(e), observer).0?;
            }
        }
        Request::Reset => {
            control::run(mode, Op::Reset, observer).0?;
        }
    }
    read_light(mode, observer)
}

fn log_step(step: &Step) {
    if let Step::Planned { frame, diff } = step {
        match diff {
            Some(d) => {
                let d: Vec<String> =
                    d.iter().map(|(i, a, b)| format!("[{i}] {a:02X}->{b:02X}")).collect();
                log::info!("planned frame {:02X}: {}", frame[0], d.join(" "));
            }
            None => log::info!("planned frame: {}", hex(&frame[..8])),
        }
    }
}

fn store_rgb(
    mode: SendMode,
    path: Option<&PathBuf>,
    light: &LightState,
    fallback: Option<crate::config::RgbConfig>,
) {
    // The offline keyboard is made up; its state must never reach the real config.
    if mode == SendMode::Offline {
        return;
    }
    let Some(path) = path else { return };
    let rgb = crate::config::RgbConfig::from(view(light, fallback));
    if let Err(e) = crate::config::update(path, |c| c.rgb = Some(rgb)) {
        log::warn!("saving the light state failed: {e}");
    }
}

fn is_connected(mode: SendMode) -> bool {
    mode == SendMode::Offline || hid::is_connected()
}

struct Worker {
    mode: SendMode,
    config_path: Option<PathBuf>,
    tx: Sender<Reply>,
    ctx: egui::Context,
}

impl Worker {
    fn send(&self, r: Reply) {
        let _ = self.tx.send(r);
        self.ctx.request_repaint();
    }

    fn do_request(&self, req: Request) {
        log::info!("request {req:?}");
        let result = handle(self.mode, req, &mut log_step);
        match result {
            Ok(light) => {
                let fallback = self.config_path.as_deref().map(crate::config::load).and_then(|c| c.rgb);
                store_rgb(self.mode, self.config_path.as_ref(), &light, fallback);
                self.send(Reply::Done(Ok(light)));
            }
            Err(e) => {
                log::warn!("request {req:?} failed: {e}");
                self.send(Reply::Done(Err(error_text(&e))));
            }
        }
    }

    fn run(self, rx: Receiver<Request>) {
        let mut connected = is_connected(self.mode);
        self.send(Reply::Connected(connected));
        if connected {
            self.do_request(Request::Read);
        }
        loop {
            match rx.recv_timeout(POLL) {
                Ok(req) => self.do_request(req),
                Err(RecvTimeoutError::Timeout) => {
                    let now = is_connected(self.mode);
                    if now != connected {
                        connected = now;
                        self.send(Reply::Connected(now));
                        if now {
                            self.do_request(Request::Read);
                        }
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }
}

/// Status line text. An error always comes first; it is never hidden by the mode text.
fn status_line(mode: SendMode, error: Option<&str>, connected: bool, inflight: usize) -> String {
    if let Some(e) = error {
        return e.to_string();
    }
    if mode == SendMode::DryRun {
        return "Testläge: bara läsningar skickas".to_string();
    }
    if !connected {
        "Tangentbordet hittas inte".to_string()
    } else if inflight > 0 {
        "Skickar…".to_string()
    } else {
        "Tangentbordet är anslutet".to_string()
    }
}

/// Waits up to `limit` for the worker to report that it finished, then joins it.
/// On timeout the thread is left behind so the process can still exit.
fn stop_worker(handle: JoinHandle<()>, done: &Receiver<()>, limit: Duration) {
    match done.recv_timeout(limit) {
        Ok(()) | Err(RecvTimeoutError::Disconnected) => {
            if handle.join().is_err() {
                log::warn!("the HID worker panicked");
            }
        }
        Err(RecvTimeoutError::Timeout) => {
            log::warn!("the HID worker did not stop within {limit:?}, leaving it");
        }
    }
}

// ------------------------------------------------------------------- app

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Light,
    Knob,
    General,
}

/// One short line on what turning the knob does in a mode.
fn mode_desc(m: Mode) -> &'static str {
    match m {
        Mode::Scroll => "Scrollar upp och ned",
        Mode::Volume => "Höjer och sänker ljudet",
        Mode::Zoom => "Zoomar in och ut (Ctrl + scroll)",
        Mode::HScroll => "Scrollar åt sidan",
        Mode::Frame => "Vänster- och högerpil",
    }
}

struct SettingsApp {
    mode: SendMode,
    config_path: Option<PathBuf>,
    start: Instant,
    req_tx: Option<Sender<Request>>,
    reply_rx: Receiver<Reply>,
    worker: Option<(JoinHandle<()>, Receiver<()>)>,
    /// Set when the worker thread could not be started; shown in the status line.
    start_error: Option<String>,

    connected: bool,
    inflight: usize,
    error: Option<String>,
    light: LightView,
    color_deb: Debounce<Rgb>,
    bright_deb: Debounce<u8>,

    form: KnobForm,
    save_deb: Debounce<()>,
    autostart: bool,
    confirm_reset: bool,
    confirm_uninstall: bool,
    /// Confirmed: `dialed uninstall --yes` starts once this window has saved and closed.
    uninstall_on_exit: bool,
    page: Page,
}

impl SettingsApp {
    fn new(ctx: &egui::Context, args: Args, config_path: Option<PathBuf>) -> Self {
        let cfg = config_path.as_deref().map(crate::config::load).unwrap_or_default();
        let (req_tx, req_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let worker = Worker {
            mode: args.mode,
            config_path: config_path.clone(),
            tx: reply_tx,
            ctx: ctx.clone(),
        };
        let (done_tx, done_rx) = mpsc::channel();
        let (worker, start_error) = match std::thread::Builder::new()
            .name("settings-hid".to_string())
            .spawn(move || {
                worker.run(req_rx);
                let _ = done_tx.send(());
            }) {
            Ok(h) => (Some((h, done_rx)), None),
            Err(e) => {
                log::error!("starting the HID worker failed: {e}");
                (None, Some(format!("Kunde inte starta tangentbordstråden: {e}")))
            }
        };
        let light = cfg.rgb.map(|r| LightView {
            on: r.on,
            color: Rgb { r: r.color[0], g: r.color[1], b: r.color[2] },
            brightness: r.brightness.min(MAX_LEVEL),
        });
        let has_worker = worker.is_some();
        Self {
            mode: args.mode,
            config_path,
            start: Instant::now(),
            req_tx: Some(req_tx),
            reply_rx,
            worker,
            error: None,
            start_error,
            connected: false,
            inflight: usize::from(has_worker), // the worker's first read
            light: light.unwrap_or(LightView {
                on: true,
                color: Rgb { r: 255, g: 255, b: 255 },
                brightness: MAX_LEVEL,
            }),
            color_deb: Debounce::new(),
            bright_deb: Debounce::new(),
            form: KnobForm::from_config(&cfg),
            save_deb: Debounce::new(),
            autostart: autostart::is_enabled(),
            confirm_reset: false,
            confirm_uninstall: false,
            uninstall_on_exit: false,
            page: Page::Light,
        }
    }

    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn request(&mut self, req: Request) {
        if let Some(tx) = &self.req_tx
            && tx.send(req).is_ok()
        {
            self.inflight += 1;
        }
    }

    fn drain_replies(&mut self) {
        while let Ok(r) = self.reply_rx.try_recv() {
            match r {
                Reply::Connected(c) => {
                    self.connected = c;
                    if !c {
                        self.error = None;
                    }
                }
                Reply::Done(res) => {
                    self.inflight = self.inflight.saturating_sub(1);
                    match res {
                        Ok(state) => {
                            self.error = None;
                            // Do not fight a slider the user is still dragging.
                            if !self.color_deb.is_pending() && !self.bright_deb.is_pending() {
                                let fb = self
                                    .config_path
                                    .as_deref()
                                    .map(crate::config::load)
                                    .and_then(|c| c.rgb);
                                self.light = view(&state, fb);
                            }
                        }
                        Err(text) => self.error = Some(text),
                    }
                }
            }
        }
    }

    /// Tells the tray to reload config.toml by posting to its message-only window.
    /// No such window means the tray is not running, which is not an error.
    fn post_reload(&self) {
        // SAFETY: FindWindowExW and PostMessageW take no pointers we own; a window that
        // disappears in between only makes the post fail.
        unsafe {
            let class = HSTRING::from(crate::RELOAD_CLASS);
            let Ok(hwnd) = FindWindowExW(Some(HWND_MESSAGE), None, &class, None) else {
                log::info!("no tray window found, nothing to tell");
                return;
            };
            if let Err(e) = PostMessageW(Some(hwnd), crate::WM_RELOAD, WPARAM(0), LPARAM(0)) {
                log::warn!("telling the tray to reload failed: {e}");
            }
        }
    }

    fn save_knob(&mut self) {
        let Some(path) = &self.config_path else { return };
        let form = self.form.clone();
        if let Err(e) = crate::config::update(path, |c| form.apply_to(c)) {
            log::warn!("saving the settings failed: {e}");
            self.error = Some(format!("Kunde inte spara inställningarna: {e}"));
            return;
        }
        self.post_reload();
    }

    fn poll_debounces(&mut self, ctx: &egui::Context) {
        let now = self.now_ms();
        if let Some(c) = self.color_deb.poll(now) {
            self.request(Request::Apply(LightChange::Color(c)));
        }
        if let Some(l) = self.bright_deb.poll(now) {
            self.request(Request::Apply(LightChange::Brightness(l)));
        }
        if self.save_deb.poll(now).is_some() {
            self.save_knob();
        }
        if self.color_deb.is_pending() || self.bright_deb.is_pending() || self.save_deb.is_pending()
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn status_text(&self) -> String {
        status_line(
            self.mode,
            self.start_error.as_deref().or(self.error.as_deref()),
            self.connected,
            self.inflight,
        )
    }

    fn light_ui(&mut self, ui: &mut egui::Ui) {
        widgets::page_title(ui, "Belysning");
        ui.add_space(10.0);
        self.info_bars(ui);
        let connected = self.connected;
        ui.add_enabled_ui(connected, |ui| {
            // Preview and power.
            widgets::card(ui, |ui| {
                ui.add_space(14.0);
                let preview = self.light.on.then(|| {
                    let c = self.light.color;
                    theme::at_brightness([c.r, c.g, c.b], self.light.brightness, MAX_LEVEL)
                });
                widgets::preview_strip(ui, preview);
                ui.add_space(6.0);
                widgets::row_divider(ui);
                let mut on = self.light.on;
                widgets::setting_row(ui, "På", None, widgets::TOGGLE_SIZE.x, true, |ui| {
                    if widgets::toggle(ui, &mut on).changed() {
                        self.light.on = on;
                        self.request(Request::Apply(LightChange::On(on)));
                    }
                });
            });
            ui.add_space(6.0);
            let lit = self.light.on;
            ui.add_enabled_ui(lit, |ui| {
                widgets::card(ui, |ui| {
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new("Färg").font(theme::font_row()).color(theme::dim(theme::TEXT, lit)));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let cur = [self.light.color.r, self.light.color.g, self.light.color.b];
                        let mut is_quick = false;
                        for (name, c) in QUICK_COLORS {
                            let rgb = [c.r, c.g, c.b];
                            let selected = rgb == cur;
                            is_quick |= selected;
                            if widgets::swatch(ui, rgb, selected).on_hover_text(name).clicked() {
                                self.light.color = c;
                                let now = self.now_ms();
                                self.color_deb.set(c, now);
                            }
                        }
                        let mut rgb = cur;
                        if widgets::custom_swatch(ui, &mut rgb, !is_quick) {
                            let c = Rgb { r: rgb[0], g: rgb[1], b: rgb[2] };
                            self.light.color = c;
                            let now = self.now_ms();
                            self.color_deb.set(c, now);
                        }
                    });
                    ui.add_space(10.0);
                });
                ui.add_space(6.0);
                widgets::card(ui, |ui| {
                    widgets::setting_row(ui, "Ljusstyrka", None, 250.0, lit, |ui| {
                        ui.add_sized(
                            [22.0, 20.0],
                            egui::Label::new(
                                egui::RichText::new(self.light.brightness.to_string())
                                    .font(theme::font_row())
                                    .color(theme::dim(theme::TEXT, lit)),
                            ),
                        );
                        let mut level = self.light.brightness;
                        let slider = egui::Slider::new(&mut level, 0..=MAX_LEVEL).show_value(false);
                        if ui.add(slider).changed() {
                            self.light.brightness = level;
                            let now = self.now_ms();
                            self.bright_deb.set(level, now);
                        }
                    });
                });
            });
            ui.add_space(6.0);
            widgets::card(ui, |ui| {
                ui.add_space(10.0);
                if widgets::button(ui, "Återställ till fabriksinställning", true).clicked() {
                    self.confirm_reset = true;
                }
                ui.add_space(10.0);
            });
        });
    }

    fn knob_ui(&mut self, ui: &mut egui::Ui) {
        widgets::page_title(ui, "Ratten");
        ui.add_space(8.0);
        self.info_bars(ui);
        let mut changed = false;
        let mut action: Option<(usize, i8)> = None;
        let n = self.form.modes.len();
        widgets::help_text(ui, "Ett tryck på ratten byter till nästa aktiva läge. Dubbeltryck = ljud av.");
        ui.add_space(6.0);
        widgets::card(ui, |ui| {
            for i in 0..n {
                if i > 0 {
                    widgets::row_divider(ui);
                }
                let row = self.form.modes[i];
                widgets::setting_row_ex(
                    ui,
                    Some(i + 1),
                    Mode::label(row.mode),
                    Some(mode_desc(row.mode)),
                    128.0,
                    row.enabled,
                    |ui| {
                        let mut checked = row.enabled;
                        if widgets::toggle(ui, &mut checked).changed() && self.form.toggle(i) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if ui.add_enabled_ui(i + 1 < n, |ui| widgets::chevron_button(ui, false)).inner.clicked() {
                            action = Some((i, 1));
                        }
                        if ui.add_enabled_ui(i > 0, |ui| widgets::chevron_button(ui, true)).inner.clicked() {
                            action = Some((i, -1));
                        }
                    },
                );
            }
        });
        match action {
            Some((i, -1)) => {
                self.form.move_up(i);
                changed = true;
            }
            Some((i, _)) => {
                self.form.move_down(i);
                changed = true;
            }
            None => {}
        }
        ui.add_space(6.0);
        widgets::card(ui, |ui| {
            widgets::setting_row(ui, "Scrollhastighet", None, 270.0, true, |ui| {
                ui.label(egui::RichText::new("Snabb").font(theme::font_desc()).color(theme::TEXT_3));
                let slider = egui::Slider::new(&mut self.form.scroll_speed, 1..=5).show_value(false);
                changed |= ui.add(slider).changed();
                ui.label(egui::RichText::new("Långsam").font(theme::font_desc()).color(theme::TEXT_3));
            });
            widgets::row_divider(ui);
            widgets::setting_row(
                ui,
                "Dubbeltrycksfönster",
                Some("Längsta tid mellan två tryck"),
                250.0,
                true,
                |ui| {
                    ui.add_sized(
                        [52.0, 20.0],
                        egui::Label::new(
                            egui::RichText::new(format!("{} ms", self.form.window_ms))
                                .font(theme::font_row())
                                .color(theme::TEXT),
                        ),
                    );
                    let range = crate::config::WINDOW_RANGE.0..=crate::config::WINDOW_RANGE.1;
                    let slider = egui::Slider::new(&mut self.form.window_ms, range).show_value(false);
                    changed |= ui.add(slider).changed();
                },
            );
            widgets::row_divider(ui);
            widgets::setting_row(
                ui,
                "Vänd riktning",
                Some("Byter håll på alla lägen, till exempel upp och ned"),
                widgets::TOGGLE_SIZE.x,
                true,
                |ui| {
                    let mut rev = self.form.reverse;
                    if widgets::toggle(ui, &mut rev).changed() {
                        self.form.reverse = rev;
                        changed = true;
                    }
                },
            );
        });
        if changed {
            let now = self.now_ms();
            self.save_deb.set((), now);
        }
    }

    fn general_ui(&mut self, ui: &mut egui::Ui) {
        widgets::page_title(ui, "Allmänt");
        ui.add_space(10.0);
        self.info_bars(ui);
        widgets::card(ui, |ui| {
            let mut on = self.autostart;
            widgets::setting_row(ui, "Starta med Windows", None, widgets::TOGGLE_SIZE.x, true, |ui| {
                if widgets::toggle(ui, &mut on).changed() {
                    match autostart::set_enabled(on) {
                        Ok(()) => {
                            self.autostart = on;
                            self.post_reload();
                        }
                        Err(e) => {
                            log::warn!("autostart change failed: {e}");
                            self.error = Some(format!("Kunde inte ändra autostart: {e}"));
                        }
                    }
                }
            });
        });
        ui.add_space(14.0);
        ui.label(egui::RichText::new("Overlay").font(theme::font_row()).color(theme::TEXT));
        ui.add_space(6.0);
        let mut changed = false;
        let w = (ui.available_width() - 8.0) / 2.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for (pos, label, spot) in [
                (OverlayPosition::BottomRight, "Nere till höger", widgets::PreviewSpot::BottomRight),
                (OverlayPosition::Cursor, "Vid pekaren", widgets::PreviewSpot::Cursor),
            ] {
                let selected = self.form.overlay_position == pos;
                if widgets::position_card(ui, w, label, spot, selected).clicked() && !selected {
                    self.form.overlay_position = pos;
                    changed = true;
                }
            }
        });
        if changed {
            let now = self.now_ms();
            self.save_deb.set((), now);
        }
        ui.add_space(14.0);
        widgets::card(ui, |ui| {
            widgets::setting_row(
                ui,
                "Avinstallera Dialed",
                Some("Tar bort Dialed, autostart och inställningar från datorn"),
                130.0,
                true,
                |ui| {
                    if widgets::button(ui, "Avinstallera", true).clicked() {
                        self.confirm_uninstall = true;
                    }
                },
            );
        });
    }

    /// Error and test-mode notices at the top of the content. An error comes first and is
    /// never hidden by the test-mode text (same rule as [`status_line`]).
    fn info_bars(&self, ui: &mut egui::Ui) {
        let text = self.status_text();
        if let Some(e) = self.start_error.as_deref().or(self.error.as_deref()) {
            widgets::info_bar(ui, widgets::InfoKind::Error, e);
        } else if self.mode == SendMode::DryRun {
            widgets::info_bar(ui, widgets::InfoKind::Warning, &text);
        } else if self.mode == SendMode::Offline {
            widgets::info_bar(ui, widgets::InfoKind::Warning, "Testläge: inget tangentbord används");
        } else if !self.connected {
            widgets::info_bar(ui, widgets::InfoKind::Warning, &text);
        } else {
            return;
        }
        ui.add_space(8.0);
    }

    fn sidebar_ui(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            ui.label(egui::RichText::new("Dialed").font(egui::FontId::new(20.0, theme::semibold())).color(theme::TEXT));
        });
        ui.add_space(18.0);
        for (page, icon, label) in [
            (Page::Light, widgets::Icon::Light, "Belysning"),
            (Page::Knob, widgets::Icon::Knob, "Ratten"),
            (Page::General, widgets::Icon::General, "Allmänt"),
        ] {
            if widgets::sidebar_item(ui, icon, label, self.page == page).clicked() {
                self.page = page;
            }
        }
        let (dot, label) = if self.mode != SendMode::Send {
            (theme::AMBER, "Testläge")
        } else if self.connected {
            (theme::GREEN, "Ansluten")
        } else {
            (theme::TEXT_3, "Inte ansluten")
        };
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label(
                    egui::RichText::new(concat!("Version ", env!("CARGO_PKG_VERSION")))
                        .font(theme::font_desc())
                        .color(theme::TEXT_3),
                );
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 16.0), egui::Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, dot);
                ui.label(egui::RichText::new(label).font(theme::font_row()).color(theme::TEXT_2));
            });
        });
    }

    fn confirm_uninstall_ui(&mut self, ctx: &egui::Context) {
        if !self.confirm_uninstall {
            return;
        }
        egui::Window::new("Avinstallera")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(320.0);
                ui.label(crate::uninstall::CONFIRM_TEXT);
                ui.horizontal(|ui| {
                    if widgets::button(ui, "Avbryt", false).clicked() {
                        self.confirm_uninstall = false;
                    }
                    if widgets::button(ui, "Ta bort", true).clicked() {
                        self.confirm_uninstall = false;
                        self.uninstall_on_exit = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
    }

    fn confirm_ui(&mut self, ctx: &egui::Context) {
        if !self.confirm_reset {
            return;
        }
        egui::Window::new("Återställ")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label("Tangentbordet återställs till fabriksinställningar. Fortsätta?");
                ui.horizontal(|ui| {
                    if widgets::button(ui, "Avbryt", false).clicked() {
                        self.confirm_reset = false;
                    }
                    if widgets::button(ui, "Återställ", true).clicked() {
                        self.confirm_reset = false;
                        self.color_deb.flush();
                        self.bright_deb.flush();
                        self.request(Request::Reset);
                    }
                });
            });
    }

    /// Window closing: write everything pending, then stop the worker.
    fn shutdown(&mut self) {
        if let Some(c) = self.color_deb.flush() {
            self.request(Request::Apply(LightChange::Color(c)));
        }
        if let Some(l) = self.bright_deb.flush() {
            self.request(Request::Apply(LightChange::Brightness(l)));
        }
        if self.save_deb.flush().is_some() {
            self.save_knob();
        }
        self.req_tx = None; // the worker finishes its queue, then stops
        if let Some((h, done)) = self.worker.take() {
            stop_worker(h, &done, JOIN_LIMIT);
        }
    }
}

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_replies();
        self.poll_debounces(&ctx);
        egui::Panel::left("sidebar")
            .exact_size(theme::SIDEBAR_W)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(theme::SIDEBAR).inner_margin(egui::Margin::symmetric(0, 14)))
            .show(ui, |ui| self.sidebar_ui(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(24, 16)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.page {
                    Page::Light => self.light_ui(ui),
                    Page::Knob => self.knob_ui(ui),
                    Page::General => self.general_ui(ui),
                });
            });
        self.confirm_ui(&ctx);
        self.confirm_uninstall_ui(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown();
        // After the shutdown, so no pending save recreates the folder being removed.
        if self.uninstall_on_exit {
            crate::uninstall::start_detached();
        }
    }
}

/// Entry point of `dialed settings [--dry-run|--offline]`.
pub fn run(args: &[String]) -> ExitCode {
    let config_path = Config::default_path();
    let log_path = config_path.as_deref().and_then(|p| p.parent()).map(|d| d.join("settings.log"));
    logger::init(log_path.as_deref(), log::LevelFilter::Info);
    let (args, ignored) = parse_args(args);
    for msg in ignored {
        log::warn!("{msg}");
    }
    log::info!("settings window starting ({:?})", args.mode);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Dialed – Inställningar")
            .with_inner_size(theme::WINDOW_SIZE)
            .with_resizable(false)
            .with_maximize_button(false),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Dialed – Inställningar",
        options,
        Box::new(move |cc| {
            super::fonts::install(&cc.egui_ctx)?;
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(SettingsApp::new(&cc.egui_ctx, args, config_path)))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("the settings window failed: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::protocol::data;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn args_defaults_and_flags() {
        assert_eq!(parse_args(&[]).0, Args { mode: SendMode::Send });
        assert_eq!(parse_args(&s(&["--dry-run"])).0.mode, SendMode::DryRun);
        assert_eq!(parse_args(&s(&["--offline"])).0.mode, SendMode::Offline);
        // offline wins over dry-run in either order
        assert_eq!(parse_args(&s(&["--offline", "--dry-run"])).0.mode, SendMode::Offline);
        assert_eq!(parse_args(&s(&["--dry-run", "--offline"])).0.mode, SendMode::Offline);
    }

    #[test]
    fn notify_flag_is_gone() {
        // `--notify` is no longer known: it and its value are ignored, the mode still parses.
        let (a, ign) = parse_args(&s(&["--notify", "1234", "--dry-run"]));
        assert_eq!(a.mode, SendMode::DryRun);
        assert_eq!(ign.len(), 2);
    }

    #[test]
    fn args_unknown_flags() {
        let (a, ign) = parse_args(&s(&["--wat"]));
        assert_eq!(a.mode, SendMode::Send);
        assert_eq!(ign.len(), 1);
    }

    #[test]
    fn status_error_comes_before_dry_run_text() {
        let dry = SendMode::DryRun;
        assert_eq!(status_line(dry, Some("Tangentbordet hittas inte"), true, 0), "Tangentbordet hittas inte");
        assert_eq!(status_line(dry, None, true, 0), "Testläge: bara läsningar skickas");
        assert_eq!(status_line(SendMode::Send, None, false, 0), "Tangentbordet hittas inte");
        assert_eq!(status_line(SendMode::Send, None, true, 1), "Skickar…");
        assert_eq!(status_line(SendMode::Send, None, true, 0), "Tangentbordet är anslutet");
    }

    #[test]
    fn offline_does_not_store_rgb() {
        let dir = std::env::temp_dir().join(format!("dialed-fixc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let (r, _) = planned(Request::Read);
        let light = r.unwrap();
        store_rgb(SendMode::Offline, Some(&path), &light, None);
        assert!(crate::config::load(&path).rgb.is_none());
        store_rgb(SendMode::DryRun, Some(&path), &light, None);
        assert!(crate::config::load(&path).rgb.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_worker_returns_within_limit_when_worker_hangs() {
        let (_keep_open, done) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let h = std::thread::spawn(move || {
            let _ = release_rx.recv();
        });
        let t = Instant::now();
        stop_worker(h, &done, Duration::from_millis(100));
        assert!(t.elapsed() < Duration::from_secs(2));
        let _ = release_tx.send(()); // let the thread end
    }

    #[test]
    fn stop_worker_joins_a_finished_worker() {
        let (tx, done) = mpsc::channel();
        let h = std::thread::spawn(move || {
            let _ = tx.send(());
        });
        stop_worker(h, &done, Duration::from_secs(2));
    }

    #[test]
    fn error_texts() {
        assert_eq!(
            error_text(&DeviceError::Hid(HidError::NotConnected)),
            "Tangentbordet hittas inte"
        );
        let t = error_text(&DeviceError::Hid(HidError::Io("x".into())));
        assert!(t.starts_with("Kunde inte skriva till tangentbordet: "), "{t}");
    }

    /// Planned write frames of one request against a fresh offline keyboard (mode 9).
    fn planned(req: Request) -> (Result<LightState, DeviceError>, Vec<crate::device::Payload>) {
        let mut frames = Vec::new();
        let r = handle(SendMode::Offline, req, &mut |st: &Step| {
            if let Step::Planned { frame, .. } = st {
                frames.push(**frame);
            }
        });
        (r, frames)
    }

    #[test]
    fn apply_color_switches_to_mode_1_first() {
        let (r, frames) = planned(Request::Apply(LightChange::Color(Rgb { r: 1, g: 2, b: 3 })));
        assert!(r.is_ok());
        assert!(frames.len() >= 2, "{} frames", frames.len());
        let first = data(&frames[0]);
        assert_eq!((first[9], first[10]), (0, 1)); // Mode(1)
        assert!(frames[1..].iter().any(|f| f[0] == 0x0A)); // colour table written
    }

    #[test]
    fn apply_off_gives_mode_0_frame() {
        let (r, frames) = planned(Request::Apply(LightChange::On(false)));
        assert!(r.is_ok());
        assert_eq!(frames.len(), 1);
        let p = data(&frames[0]);
        assert_eq!((p[9], p[10]), (0, 0));
    }

    #[test]
    fn apply_out_of_range_brightness_sends_nothing() {
        let (r, frames) = planned(Request::Apply(LightChange::Brightness(9)));
        assert!(r.is_ok());
        assert!(frames.is_empty());
    }

    #[test]
    fn read_and_reset_return_state() {
        let (r, frames) = planned(Request::Read);
        assert!(r.is_ok() && frames.is_empty());
        let (r, frames) = planned(Request::Reset);
        assert!(r.is_ok());
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0][0], 0x11);
    }
}
