// SPDX-License-Identifier: MIT
//! The on-screen display: a small bar at the bottom of the screen for volume, microphone, brightness and device
//! changes. It never takes focus, lets clicks through, and fades out by itself.

use lbf_ui::layout::Rect;
use std::cell::RefCell;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Volume { level: u32, muted: bool },
    Mic { muted: bool },
    Brightness { level: u32 },
    Device { name: String },
}

const TIMER_FADE: usize = 1;
const SHOW_MS: u32 = 1400;

struct State {
    kind: Kind,
    alpha: u8,
    shown_at: std::time::Instant,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static HWND_OSD: RefCell<isize> = const { RefCell::new(0) };
}

/// Segoe Fluent Icons (Windows 11) or Segoe MDL2 Assets (Windows 10) glyphs.
fn glyph(k: &Kind) -> char {
    match k {
        Kind::Volume { muted: true, .. } | Kind::Volume { level: 0, .. } => '\u{E74F}',
        Kind::Volume { level, .. } if *level < 34 => '\u{E993}',
        Kind::Volume { level, .. } if *level < 67 => '\u{E994}',
        Kind::Volume { .. } => '\u{E995}',
        Kind::Mic { muted: true } => '\u{EC54}',
        Kind::Mic { muted: false } => '\u{E720}',
        Kind::Brightness { .. } => '\u{E706}',
        Kind::Device { .. } => '\u{E7F5}',
    }
}

fn icon_font() -> &'static str {
    // The Windows 11 font exists from build 22000; older systems have MDL2.
    if lbf_win::os::OsVersion::get().is_windows_11() { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" }
}

/// Shows (or updates) the display.
pub fn show(k: Kind) {
    let hwnd = HWND_OSD.with(|h| *h.borrow());
    let hwnd = if hwnd == 0 { create() } else { HWND(hwnd as *mut _) };
    if hwnd.is_invalid() {
        return;
    }
    // Names of devices are long: they get more room.
    let width = if matches!(k, Kind::Device { .. }) { 380 } else { 260 };
    STATE.with(|s| *s.borrow_mut() = Some(State { kind: k, alpha: 240, shown_at: std::time::Instant::now() }));
    // Bottom centre of the monitor the pointer is on, above the taskbar.
    let (cx, cy) = lbf_ui::window::cursor_pos();
    let area = lbf_ui::window::work_area_at(cx, cy);
    // SAFETY: our own window; shown without activation.
    unsafe {
        // On the pointer's monitor first, so the window reports that monitor's DPI.
        let _ = SetWindowPos(hwnd, None, area.x + area.w / 2, area.y + area.h / 2, 1, 1, SWP_NOACTIVATE | SWP_NOZORDER);
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32;
        let s = |v: i32| v * dpi / 96;
        let r = Rect::new(area.x + (area.w - s(width)) / 2, area.bottom() - s(64) - s(48), s(width), s(64));
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 240, LWA_ALPHA);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.x, r.y, r.w, r.h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(hwnd), None, true);
        SetTimer(Some(hwnd), TIMER_FADE, 30, None);
    }
}

/// What the display currently shows (tests).
pub fn current() -> Option<Kind> {
    STATE.with(|s| s.borrow().as_ref().map(|st| st.kind.clone()))
}

fn create() -> HWND {
    // SAFETY: class registration and window creation for our process.
    unsafe {
        let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            lpszClassName: w!("LBF.Controls.OSD"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        let h = CreateWindowExW(ex, w!("LBF.Controls.OSD"), w!("LBF Controls OSD"), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst.into()), None)
            .unwrap_or_default();
        if !h.is_invalid() {
            // The process mirrors new windows for Persian; this one lays itself out (and a mirrored DC would flip the
            // double-buffered image), so it stays unmirrored.
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32 & !WS_EX_LAYOUTRTL.0;
            SetWindowLongW(h, GWL_EXSTYLE, ex as i32);
            // Rounded corners on Windows 11.
            let pref: i32 = 2; // DWMWCP_ROUND
            let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                h,
                windows::Win32::Graphics::Dwm::DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                4,
            );
        }
        HWND_OSD.with(|x| *x.borrow_mut() = h.0 as isize);
        h
    }
}

fn paint(hwnd: HWND, dc: HDC) {
    let Some(kind) = current() else { return };
    let pal = lbf_ui::theme::palette();
    let mut rc = RECT::default();
    // SAFETY: GDI drawing on our window's DC; objects released here.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32;
        let s = |v: i32| v * dpi / 96;
        let bg = CreateSolidBrush(pal.bg);
        FillRect(dc, &rc, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));
        let rtl = lbf_i18n::is_rtl();
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, pal.fg);
        // Icon.
        let face = lbf_win::wide(icon_font());
        let ifont =
            CreateFontW(-s(22), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, PCWSTR(face.as_ptr()));
        let old = SelectObject(dc, HGDIOBJ(ifont.0));
        let mut g: Vec<u16> = glyph(&kind).to_string().encode_utf16().collect();
        let icon_x = if rtl { w - s(52) } else { s(14) };
        let mut ir = RECT { left: icon_x, top: 0, right: icon_x + s(38), bottom: h };
        DrawTextW(dc, &mut g, &mut ir, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(ifont.0));
        // Text font for numbers and names.
        let tface = lbf_win::wide("Segoe UI");
        let tfont =
            CreateFontW(-s(15), 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, PCWSTR(tface.as_ptr()));
        let old = SelectObject(dc, HGDIOBJ(tfont.0));
        let (x0, x1) = if rtl { (s(16), w - s(60)) } else { (s(60), w - s(16)) };
        let level = match &kind {
            Kind::Volume { level, muted } => Some((*level, *muted)),
            Kind::Brightness { level } => Some((*level, false)),
            _ => None,
        };
        match (&kind, level) {
            (_, Some((lv, muted))) => {
                // Bar + number ("42" in the UI's digits), filled from the reading side.
                let num_w = s(40);
                let (bx0, bx1, nx0, nx1) = if rtl { (x0 + num_w, x1, x0, x0 + num_w - s(6)) } else { (x0, x1 - num_w, x1 - num_w + s(6), x1) };
                let bar_h = s(6);
                let by = (h - bar_h) / 2;
                // The track: a quarter of the way from the background to the text colour.
                let mix = |a: COLORREF, b: COLORREF| {
                    let ch = |sh: u32| (((a.0 >> sh) & 0xFF) * 3 + ((b.0 >> sh) & 0xFF)) / 4;
                    COLORREF(ch(0) | ch(8) << 8 | ch(16) << 16)
                };
                let track = CreateSolidBrush(mix(pal.bg, pal.fg));
                FillRect(dc, &RECT { left: bx0, top: by, right: bx1, bottom: by + bar_h }, track);
                let _ = DeleteObject(HGDIOBJ(track.0));
                let fill_w = (bx1 - bx0) * lv.min(100) as i32 / 100;
                let fill = CreateSolidBrush(if muted { pal.muted } else { pal.accent });
                let fr = if rtl {
                    RECT { left: bx1 - fill_w, top: by, right: bx1, bottom: by + bar_h }
                } else {
                    RECT { left: bx0, top: by, right: bx0 + fill_w, bottom: by + bar_h }
                };
                FillRect(dc, &fr, fill);
                let _ = DeleteObject(HGDIOBJ(fill.0));
                let mut t: Vec<u16> = lbf_i18n::num(lv).encode_utf16().collect();
                let mut nr = RECT { left: nx0, top: 0, right: nx1, bottom: h };
                DrawTextW(dc, &mut t, &mut nr, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);
            }
            (Kind::Mic { muted }, None) => {
                let mut t: Vec<u16> = lbf_i18n::tr(if *muted { "osd-mic-off" } else { "osd-mic-on" }).encode_utf16().collect();
                let mut nr = RECT { left: x0, top: 0, right: x1, bottom: h };
                DrawTextW(
                    dc,
                    &mut t,
                    &mut nr,
                    DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX | if rtl { DT_RIGHT | DT_RTLREADING } else { DT_LEFT },
                );
            }
            (Kind::Device { name }, None) => {
                let mut t: Vec<u16> = name.encode_utf16().collect();
                let mut nr = RECT { left: x0, top: 0, right: x1, bottom: h };
                DrawTextW(
                    dc,
                    &mut t,
                    &mut nr,
                    DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX | if rtl { DT_RIGHT | DT_RTLREADING } else { DT_LEFT },
                );
            }
            _ => {}
        }
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(tfont.0));
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure for our own class.
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                // Double-buffered (no flicker while the level changes quickly).
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let mem = CreateCompatibleDC(Some(dc));
                let bmp = CreateCompatibleBitmap(dc, rc.right, rc.bottom);
                let old = SelectObject(mem, HGDIOBJ(bmp.0));
                paint(hwnd, mem);
                let _ = BitBlt(dc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_TIMER if wp.0 == TIMER_FADE => {
                let done = STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    let Some(st) = s.as_mut() else { return true };
                    if st.shown_at.elapsed().as_millis() < SHOW_MS as u128 {
                        return false;
                    }
                    st.alpha = st.alpha.saturating_sub(24);
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), st.alpha, LWA_ALPHA);
                    st.alpha == 0
                });
                if done {
                    let _ = KillTimer(Some(hwnd), TIMER_FADE);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
