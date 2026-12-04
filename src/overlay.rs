//! Mode overlay: a small rounded dark box that shows the mode name for about
//! a second and fades out. Click-through, never takes focus, idle when hidden.

use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DT_CENTER, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC,
    GetMonitorInfoW, GetTextExtentPoint32W, HBRUSH, HFONT, HGDIOBJ, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PAINTSTRUCT, ReleaseDC, SelectObject,
    SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, HWND_TOPMOST, KillTimer, LWA_ALPHA, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes,
    SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_DESTROY, WM_ERASEBKGND,
    WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::config::OverlayPosition;

/// Full-opacity time before the fade starts.
pub const HOLD_MS: u64 = 700;
/// Linear fade time after the hold.
pub const FADE_MS: u64 = 300;
const MAX_ALPHA: u32 = 235;
const EDGE_MARGIN: i32 = 24;
const CURSOR_OFFSET: i32 = 16;
const PAD_X: i32 = 20;
const PAD_Y: i32 = 12;
const CORNER_RADIUS: i32 = 16;
const FONT_PT: i32 = 20;
const BASE_DPI: u32 = 96;
const TIMER_ID: usize = 1;
const TIMER_MS: u32 = 16;

const WM_SHOW: u32 = WM_APP + 1;
const WM_STOP: u32 = WM_APP + 2;

/// Simple rectangle in screen coordinates (like `RECT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Window alpha `elapsed_ms` after `show`; `None` once the overlay is gone.
pub fn alpha_at(elapsed_ms: u64) -> Option<u8> {
    if elapsed_ms < HOLD_MS {
        Some(MAX_ALPHA as u8)
    } else if elapsed_ms < HOLD_MS + FADE_MS {
        let left = (HOLD_MS + FADE_MS - elapsed_ms) as u32;
        Some((MAX_ALPHA * left / FADE_MS as u32) as u8)
    } else {
        None
    }
}

/// Scale a 96-dpi pixel value to `dpi`, rounding half up.
pub fn scale(px: i32, dpi: u32) -> i32 {
    ((px as i64 * dpi as i64 + BASE_DPI as i64 / 2).div_euclid(BASE_DPI as i64)) as i32
}

/// Font height in pixels (negative = character height) for `pt` at `dpi`.
fn font_height(pt: i32, dpi: u32) -> i32 {
    -((pt as i64 * dpi as i64 + 36) / 72) as i32
}

/// Top-left corner of the box. `work` is the work area of the monitor
/// holding the cursor; the result is always inside it (left/top win if the
/// box is larger than the area). All values are physical pixels; margin and
/// cursor offset are scaled with `dpi` (the monitor's).
pub fn place(
    pos: OverlayPosition,
    work: Rect,
    cursor: (i32, i32),
    size: (i32, i32),
    dpi: u32,
) -> (i32, i32) {
    let margin = scale(EDGE_MARGIN, dpi);
    let offset = scale(CURSOR_OFFSET, dpi);
    let (w, h) = size;
    let (x, y) = match pos {
        OverlayPosition::BottomRight => (
            work.right - margin - w,
            work.bottom - margin - h,
        ),
        OverlayPosition::Cursor => (cursor.0 + offset, cursor.1 + offset),
    };
    let x = x.min(work.right - w).max(work.left);
    let y = y.min(work.bottom - h).max(work.top);
    (x, y)
}

struct Pending {
    text: Vec<u16>,
    pos: OverlayPosition,
}

/// Handle to the overlay thread. Cheap to share between threads.
pub struct Overlay {
    hwnd: isize,
    pending: Arc<Mutex<Option<Pending>>>,
    thread: Option<JoinHandle<()>>,
}

impl Overlay {
    /// Spawn the "dialed-overlay" thread with a hidden window and message loop.
    pub fn start() -> io::Result<Overlay> {
        let pending: Arc<Mutex<Option<Pending>>> = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel::<io::Result<isize>>();
        let shared = Arc::clone(&pending);
        let thread = std::thread::Builder::new()
            .name("dialed-overlay".into())
            .spawn(move || run(shared, tx))?;
        match rx.recv() {
            Ok(Ok(hwnd)) => Ok(Overlay {
                hwnd,
                pending,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(io::Error::other("overlay thread ended before creating window")),
        }
    }

    /// Show `text` (restarts the fade). Never blocks on the UI thread.
    pub fn show(&self, text: &str, pos: OverlayPosition) {
        if let Ok(mut p) = self.pending.lock() {
            *p = Some(Pending {
                text: text.encode_utf16().collect(),
                pos,
            });
        }
        // SAFETY: posting to a window owned by our own thread; failure is harmless.
        unsafe {
            let _ = PostMessageW(Some(self.hwnd_raw()), WM_SHOW, WPARAM(0), LPARAM(0));
        }
    }

    /// Close the window, end the loop and join the thread.
    pub fn stop(mut self) {
        // SAFETY: as above.
        unsafe {
            let _ = PostMessageW(Some(self.hwnd_raw()), WM_STOP, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    fn hwnd_raw(&self) -> HWND {
        HWND(self.hwnd as *mut c_void)
    }
}

/// State owned by the overlay thread (window procedure is a free function).
struct State {
    pending: Arc<Mutex<Option<Pending>>>,
    font: HFONT,
    font_dpi: u32,
    text: Vec<u16>,
    shown_at: Instant,
    visible: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn run(pending: Arc<Mutex<Option<Pending>>>, tx: mpsc::Sender<io::Result<isize>>) {
    // SAFETY: plain Win32 window creation and message loop on this thread.
    unsafe {
        let hwnd = match create_window() {
            Ok(h) => h,
            Err(e) => {
                let _ = tx.send(Err(e));
                return;
            }
        };
        let font = make_font(BASE_DPI);
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                pending,
                font,
                font_dpi: BASE_DPI,
                text: Vec::new(),
                shown_at: Instant::now(),
                visible: false,
            });
        });
        let _ = tx.send(Ok(hwnd.0 as isize));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        STATE.with(|s| {
            if let Some(st) = s.borrow_mut().take() {
                let _ = DeleteObject(HGDIOBJ(st.font.0));
            }
        });
    }
}

unsafe fn create_window() -> io::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(io::Error::other)?;
        let class = w!("DialedOverlay");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        // 0 means failure, except when the class already exists (restart).
        let _ = RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE,
            class,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(io::Error::other)
    }
}

unsafe fn make_font(dpi: u32) -> HFONT {
    unsafe {
        CreateFontW(
            font_height(FONT_PT, dpi),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
            0,
            w!("Segoe UI"),
        )
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SHOW => {
                on_show(hwnd);
                LRESULT(0)
            }
            WM_STOP => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_TIMER => {
                on_timer(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                on_paint(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe fn on_show(hwnd: HWND) {
    unsafe {
        // Monitor under the cursor: its work area and DPI decide the layout.
        let mut cur = POINT::default();
        let _ = GetCursorPos(&mut cur);
        let mon = MonitorFromPoint(cur, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let r: RECT = mi.rcWork;
            Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            }
        } else {
            Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        };
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        let dpi = match GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) {
            Ok(()) if dpi_x > 0 => dpi_x,
            _ => BASE_DPI,
        };

        // Copy what we need out of STATE; the borrow must not live across
        // Win32 calls that can re-enter `wnd_proc`.
        let Some((mut font, font_dpi, text, pos)) = STATE.with(|s| {
            let mut guard = s.borrow_mut();
            let st = guard.as_mut()?;
            let p = st.pending.lock().ok().and_then(|mut g| g.take())?;
            st.text = p.text.clone();
            Some((st.font, st.font_dpi, p.text, p.pos))
        }) else {
            return;
        };

        // The font follows the DPI of the monitor we show on.
        if font_dpi != dpi {
            let new_font = make_font(dpi);
            if !new_font.is_invalid() {
                STATE.with(|s| {
                    if let Some(st) = s.borrow_mut().as_mut() {
                        st.font = new_font;
                        st.font_dpi = dpi;
                    }
                });
                let _ = DeleteObject(HGDIOBJ(font.0));
                font = new_font;
            }
        }

        // Measure the text with our font.
        let dc = GetDC(Some(hwnd));
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &text, &mut sz);
        SelectObject(dc, old);
        ReleaseDC(Some(hwnd), dc);
        let (w, h) = (sz.cx + 2 * scale(PAD_X, dpi), sz.cy + 2 * scale(PAD_Y, dpi));
        let (x, y) = place(pos, work, (cur.x, cur.y), (w, h), dpi);

        STATE.with(|s| {
            if let Some(st) = s.borrow_mut().as_mut() {
                st.shown_at = Instant::now();
                st.visible = true;
            }
        });
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), MAX_ALPHA as u8, LWA_ALPHA);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        // The window owns the region after SetWindowRgn.
        let r = scale(CORNER_RADIUS, dpi);
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r);
        SetWindowRgn(hwnd, Some(rgn), true);
        let _ = InvalidateRect(Some(hwnd), None, true);
        SetTimer(Some(hwnd), TIMER_ID, TIMER_MS, None);
    }
}

unsafe fn on_timer(hwnd: HWND) {
    unsafe {
        let Some(elapsed) = STATE.with(|s| {
            s.borrow()
                .as_ref()
                .map(|st| st.shown_at.elapsed().as_millis() as u64)
        }) else {
            return;
        };
        match alpha_at(elapsed) {
            Some(a) => {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), a, LWA_ALPHA);
            }
            None => {
                let _ = KillTimer(Some(hwnd), TIMER_ID);
                let _ = ShowWindow(hwnd, SW_HIDE);
                STATE.with(|s| {
                    if let Some(st) = s.borrow_mut().as_mut() {
                        st.visible = false;
                    }
                });
            }
        }
    }
}

unsafe fn on_paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        // #202020 as COLORREF (0x00BBGGRR).
        let brush: HBRUSH = CreateSolidBrush(COLORREF(0x0020_2020));
        FillRect(dc, &rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        STATE.with(|s| {
            if let Some(st) = s.borrow().as_ref() {
                let old = SelectObject(dc, HGDIOBJ(st.font.0));
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00FF_FFFF));
                let mut text = st.text.clone();
                DrawTextW(
                    dc,
                    &mut text,
                    &mut rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                SelectObject(dc, old);
            }
        });
        let _ = EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(pos: OverlayPosition, work: Rect, cursor: (i32, i32), size: (i32, i32)) -> (i32, i32) {
        super::place(pos, work, cursor, size, 96)
    }

    #[test]
    fn scale_rounds_half_up() {
        assert_eq!(scale(24, 96), 24);
        assert_eq!(scale(24, 144), 36);
        assert_eq!(scale(5, 144), 8); // 7.5
        assert_eq!(scale(7, 120), 9); // 8.75
        assert_eq!(scale(0, 192), 0);
        assert_eq!(scale(16, 192), 32);
    }

    #[test]
    fn font_height_is_negative_and_scales() {
        assert_eq!(font_height(20, 96), -27);
        assert_eq!(font_height(20, 144), -40);
    }

    #[test]
    fn place_scales_margin_and_offset() {
        assert_eq!(
            super::place(OverlayPosition::BottomRight, WORK, (0, 0), (200, 50), 144),
            (1920 - 36 - 200, 1040 - 36 - 50)
        );
        assert_eq!(
            super::place(OverlayPosition::Cursor, WORK, (500, 400), (200, 50), 144),
            (524, 424)
        );
    }

    const WORK: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    #[test]
    fn alpha_holds_then_fades_then_ends() {
        assert_eq!(alpha_at(0), Some(235));
        assert_eq!(alpha_at(699), Some(235));
        assert_eq!(alpha_at(700), Some(235));
        assert_eq!(alpha_at(850), Some(117));
        assert_eq!(alpha_at(999), Some(0));
        assert_eq!(alpha_at(1000), None);
        assert_eq!(alpha_at(5000), None);
    }

    #[test]
    fn alpha_never_increases() {
        let mut prev = 255u8;
        for t in 0..1000 {
            let a = alpha_at(t).unwrap();
            assert!(a <= prev);
            prev = a;
        }
    }

    #[test]
    fn bottom_right_uses_margin() {
        assert_eq!(
            place(OverlayPosition::BottomRight, WORK, (500, 500), (200, 50)),
            (1920 - 24 - 200, 1040 - 24 - 50)
        );
    }

    #[test]
    fn cursor_is_offset_from_pointer() {
        assert_eq!(
            place(OverlayPosition::Cursor, WORK, (500, 400), (200, 50)),
            (516, 416)
        );
    }

    #[test]
    fn cursor_near_edges_stays_inside() {
        assert_eq!(
            place(OverlayPosition::Cursor, WORK, (1900, 1030), (200, 50)),
            (1720, 990)
        );
        assert_eq!(
            place(OverlayPosition::Cursor, WORK, (-50, -50), (200, 50)),
            (0, 0)
        );
    }

    #[test]
    fn works_on_monitor_left_of_primary() {
        let left = Rect {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 880,
        };
        assert_eq!(
            place(OverlayPosition::BottomRight, left, (-100, 100), (200, 50)),
            (-224, 806)
        );
        assert_eq!(
            place(OverlayPosition::Cursor, left, (-10, 870), (200, 50)),
            (-200, 830)
        );
        assert_eq!(
            place(OverlayPosition::Cursor, left, (-1000, 0), (200, 50)),
            (-984, 16)
        );
    }

    #[test]
    fn box_larger_than_area_pins_to_top_left() {
        let tiny = Rect {
            left: 10,
            top: 20,
            right: 60,
            bottom: 70,
        };
        assert_eq!(
            place(OverlayPosition::BottomRight, tiny, (0, 0), (200, 200)),
            (10, 20)
        );
    }
}
