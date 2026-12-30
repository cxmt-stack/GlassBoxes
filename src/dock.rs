//! The side dock: a tall glass panel on the left or right edge of the
//! screen (or one on each) that docked boxes stack inside, one under another.
//!
//! The panel ignores the mouse completely (clicks fall through to the
//! desktop), so it can't be dragged or resized by accident: its side,
//! width and visibility are changed only from Settings.

use std::cell::RefCell;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::app;
use crate::config::{self, DockSide};
use crate::gfx::gfx;
use crate::surface::{self, Surface, client_size};
use crate::theme::with_alpha;

const CLASS: PCWSTR = w!("GlassBoxes.Dock");
/// Space between the panel and the screen edges (DIPs).
pub const MARGIN: f32 = 12.0;
/// Space between the panel's edge and the boxes inside it.
pub const PAD: f32 = 10.0;
/// Space between stacked boxes.
pub const GAP: f32 = 10.0;
pub const MIN_W: f32 = 220.0;
pub const MAX_W: f32 = 560.0;

const WM_APP_SYNC: u32 = WM_APP + 70;

struct Panel {
    side: DockSide,
    hwnd: HWND,
    surf: Option<Surface>,
}

thread_local! {
    static PANELS: RefCell<Vec<Panel>> = const { RefCell::new(Vec::new()) };
}

pub fn scale() -> f32 {
    unsafe { GetDpiForSystem() as f32 / 96.0 }
}

/// The edges that have a dock: none, one, or both.
pub fn sides() -> Vec<DockSide> {
    match app::settings().dock {
        DockSide::Off => vec![],
        DockSide::Both => vec![DockSide::Left, DockSide::Right],
        DockSide::Top => vec![DockSide::Top],
        side => vec![side],
    }
}

pub fn enabled() -> bool {
    app::settings().dock != DockSide::Off
}

/// The dock a box belongs to, given its own preference (used in Both).
pub fn side_for(right: bool) -> DockSide {
    match app::settings().dock {
        DockSide::Both => {
            if right {
                DockSide::Right
            } else {
                DockSide::Left
            }
        }
        side => side,
    }
}

/// The panel's rectangle on one edge, in screen pixels. It fills the
/// height of the primary screen's work area.
pub fn panel_rect(side: DockSide) -> RECT {
    let s = app::settings();
    let wa = unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        mi.rcWork
    };
    let sc = scale();
    let m = (MARGIN * sc).round() as i32;
    if side == DockSide::Top {
        // Just wide enough for the row of tiles, centred like the Mac's Dock.
        // One long pill around the sections, with rounded ends.
        let (rw, rh) = app::top_row_size();
        let pad = top_pad(rh);
        let w = (rw + 2 * pad).min(wa.right - wa.left - 2 * m);
        let left = (wa.left + wa.right) / 2 - w / 2;
        // Slid up out of sight by however hidden it is (auto-hide).
        let top = wa.top + m - app::top_hide_offset();
        return RECT { left, top, right: left + w, bottom: top + rh };
    }
    let w = (s.dock_width.clamp(MIN_W, MAX_W) * sc).round() as i32;
    let left = if side == DockSide::Left { wa.left + m } else { wa.right - m - w };
    RECT { left, top: wa.top + m, right: left + w, bottom: wa.bottom - m }
}

/// Room at each rounded end of the top pill, before the first section.
pub fn top_pad(pill_h: i32) -> i32 {
    (pill_h as f32 * 0.3).round() as i32
}

/// The screen's work area (primary monitor), in pixels.
pub fn work_area() -> RECT {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        mi.rcWork
    }
}

fn panel_hwnd(side: DockSide) -> Option<HWND> {
    PANELS.with(|p| p.try_borrow().ok().and_then(|p| p.iter().find(|p| p.side == side).map(|p| p.hwnd)))
}

/// The highest of the panel windows: boxes are kept just above it, so
/// they sit above every panel.
pub fn top_panel() -> Option<HWND> {
    let all: Vec<HWND> = PANELS.with(|p| p.try_borrow().map(|p| p.iter().map(|p| p.hwnd).collect()).unwrap_or_default());
    match all.as_slice() {
        [] => None,
        [one] => Some(*one),
        [a, b, ..] => unsafe {
            // Walk down from `a`: if `b` turns up, `a` is the higher one.
            let mut h = *a;
            for _ in 0..200 {
                match GetWindow(h, GW_HWNDNEXT) {
                    Ok(n) if n == *b => return Some(*a),
                    Ok(n) => h = n,
                    Err(_) => break,
                }
            }
            Some(*b)
        },
    }
}

/// Shows, moves, restyles or hides the panels to match the settings.
pub fn sync() {
    let s = app::settings();
    let sides = sides();
    for side in [DockSide::Left, DockSide::Right, DockSide::Top] {
        // The top row's pill is the glass its sections sit on: always shown.
        let want = ((s.dock_panel || side == DockSide::Top) && sides.contains(&side)).then(|| panel_rect(side));
        match (want, panel_hwnd(side)) {
            (None, Some(h)) => unsafe {
                let _ = DestroyWindow(h);
            },
            (Some(r), None) => {
                if let Err(e) = create(side, r) {
                    config::log(&format!("dock panel failed: {e}"));
                }
            }
            (Some(r), Some(h)) => unsafe {
                surface::apply_glass(h, &app::pal(), &s);
                let _ = SetWindowPos(h, Some(HWND_BOTTOM), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
                shape(h, side);
                render(h);
            },
            (None, None) => {}
        }
    }
}

fn register_class() {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

fn create(side: DockSide, r: RECT) -> Result<()> {
    register_class();
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok();
        // Side panels are layered + transparent: the mouse goes straight
        // through them. The top pill takes clicks (to close a drop-down).
        let see_through = if side == DockSide::Top { WINDOW_EX_STYLE(0) } else { WS_EX_LAYERED | WS_EX_TRANSPARENT };
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE | see_through,
            CLASS,
            w!("GlassBoxes dock"),
            WS_POPUP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            progman,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?;
        if side == DockSide::Top {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 1);
        } else {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        }
        surface::apply_glass(hwnd, &app::pal(), &app::settings());
        let surf = match Surface::new(hwnd) {
            Ok(s) => Some(s),
            Err(e) => {
                config::log(&format!("dock surface failed: {e}"));
                None
            }
        };
        PANELS.with(|p| p.borrow_mut().push(Panel { side, hwnd, surf }));
        shape(hwnd, side);
        render(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    // Lift every box back above the panel.
    app::restack();
    Ok(())
}

/// Corner radius of a dock panel `w` x `h` (in units of `unit` per DIP)
/// from the Roundness setting: soft corners at 0, round ends (a pill) at 1.
pub fn radius(w: f32, h: f32, unit: f32) -> f32 {
    let t = app::settings().round_now();
    let full = w.min(h) * 0.5;
    let soft = (SOFT_R * unit).min(full);
    soft + (full - soft) * t
}

/// Corners at Roundness 0, in DIPs.
const SOFT_R: f32 = 12.0;

/// Each panel is cut to its rounded shape, so the blur has the same
/// corners as the drawing.
fn shape(hwnd: HWND, _side: DockSide) {
    let (w, h) = client_size(hwnd);
    let sc = unsafe { GetDpiForWindow(hwnd).max(96) } as f32 / 96.0;
    let d = (radius(w as f32, h as f32, sc) * 2.0).round() as i32;
    unsafe {
        surface::corners_off(hwnd);
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
        let _ = SetWindowRgn(hwnd, Some(rgn), true);
    }
}

fn render(hwnd: HWND) {
    let pal = app::pal();
    // Where the open box's section is (screen x, width), to light it up.
    let open_slot = app::top_open_slot();
    PANELS.with(|p| {
        let Ok(mut p) = p.try_borrow_mut() else { return };
        let Some(p) = p.iter_mut().find(|p| p.hwnd == hwnd) else { return };
        let top = p.side == DockSide::Top;
        let Some(surf) = p.surf.as_mut() else { return };
        let dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
        let sc = dpi as f32 / 96.0;
        let (w, h) = client_size(hwnd);
        let (w, h) = (w as f32 / sc, h as f32 / sc);
        let rad = radius(w, h, 1.0);
        surf.paint(dpi, |dc| unsafe {
            let br = &gfx().brush;
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h },
                radiusX: rad,
                radiusY: rad,
            };
            // A softer tint than the boxes, so they stand out on top of it.
            br.SetColor(&with_alpha(pal.tint, if top { pal.tint.a } else { pal.tint.a * 0.6 }));
            dc.FillRoundedRectangle(&rr, br);
            br.SetColor(&pal.border);
            let inner = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 },
                radiusX: (rad - 0.5).max(0.0),
                radiusY: (rad - 0.5).max(0.0),
            };
            dc.DrawRoundedRectangle(&inner, br, 1.0, None);
            if let (true, Some((sx, sw))) = (top, open_slot) {
                let mut wr = RECT::default();
                let _ = GetWindowRect(hwnd, &mut wr);
                let x = (sx - wr.left) as f32 / sc;
                let ww = sw as f32 / sc;
                let hr = (rad - 5.0).clamp(3.0, (h - 10.0) * 0.5);
                let r = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: x + 3.0, top: 5.0, right: x + ww - 3.0, bottom: h - 5.0 },
                    radiusX: hr,
                    radiusY: hr,
                };
                br.SetColor(&pal.selected);
                dc.FillRoundedRectangle(&r, br);
                // A small dot, like an open app in a dock.
                br.SetColor(&with_alpha(pal.title, 0.8));
                let e = D2D1_ELLIPSE {
                    point: windows_numerics::Vector2 { X: x + ww * 0.5, Y: h * 0.5 },
                    radiusX: 2.5,
                    radiusY: 2.5,
                };
                dc.FillEllipse(&e, br);
            }
        });
    });
}

/// Moves the panels to a freshly made graphics device.
pub fn rebuild_graphics() {
    let all: Vec<HWND> = PANELS.with(|p| {
        let Ok(mut p) = p.try_borrow_mut() else { return Vec::new() };
        for p in p.iter_mut() {
            p.surf = None;
            p.surf = Surface::new(p.hwnd).ok();
        }
        p.iter().map(|p| p.hwnd).collect()
    });
    for h in all {
        render(h);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => {
                if GetWindowLongPtrW(hwnd, GWLP_USERDATA) == 1 {
                    LRESULT(HTCLIENT as isize)
                } else {
                    LRESULT(HTTRANSPARENT as isize)
                }
            }
            WM_SETCURSOR => {
                if let Ok(c) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            WM_LBUTTONUP => {
                // A click on the pill itself (an empty section or its ends)
                // closes the open drop-down.
                app::top_pill_click();
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                app::show_menu(hwnd, pt, false);
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_SIZE => {
                PANELS.with(|p| {
                    if let Ok(mut p) = p.try_borrow_mut() {
                        if let Some(sf) = p.iter_mut().find(|p| p.hwnd == hwnd).and_then(|p| p.surf.as_mut()) {
                            sf.resize(hwnd);
                        }
                    }
                });
                render(hwnd);
                LRESULT(0)
            }
            WM_WINDOWPOSCHANGING => {
                // Always the lowest window on the desktop, under every box.
                let pos = &mut *(lp.0 as *mut WINDOWPOS);
                if pos.flags & SWP_NOZORDER == SET_WINDOW_POS_FLAGS(0) {
                    pos.hwndInsertAfter = HWND_BOTTOM;
                }
                LRESULT(0)
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_DPICHANGED => {
                // The work area may have moved (taskbar, resolution).
                let _ = PostMessageW(Some(hwnd), WM_APP_SYNC, WPARAM(0), LPARAM(0));
                if msg == WM_DPICHANGED {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_APP_SYNC => {
                sync();
                app::reflow(false);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                PANELS.with(|p| {
                    if let Ok(mut p) = p.try_borrow_mut() {
                        p.retain(|p| p.hwnd != hwnd);
                    }
                });
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
