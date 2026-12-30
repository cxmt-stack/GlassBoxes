//! Glass pop-up menus in Smooth's style: a rounded, blurred panel with line
//! icons, a soft hover highlight and glass submenus. Drawn with Direct2D,
//! replacing Windows' classic menus.

use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;
use windows_numerics::{Matrix3x2, Vector2};

use crate::app;
use crate::config::Motion;
use crate::gfx::gfx;
use crate::surface::{self, Surface};
use crate::theme::{Palette, hex, rgba, with_alpha};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Icon {
    None,
    Rename,
    Palette,
    RollUp,
    Unroll,
    Trash,
    Remove,
    Add,
    Grid,
    Theme,
    Lock,
    Settings,
    Quit,
    Open,
    Locate,
    Desktop,
    Info,
    More,
    Auto,
    Moon,
    Sliders,
    Image,
    Sun,
    /// A colour dot (0xRRGGBB), or a crossed circle for "none".
    Dot(Option<u32>),
}

#[derive(Clone)]
pub struct Item {
    pub id: u32,
    pub text: String,
    pub icon: Icon,
    pub checked: bool,
    pub sep: bool,
    pub danger: bool,
    pub sub: Vec<Item>,
}

impl Item {
    pub fn new(id: u32, text: &str, icon: Icon) -> Item {
        Item { id, text: text.into(), icon, checked: false, sep: false, danger: false, sub: Vec::new() }
    }
    pub fn sep() -> Item {
        Item { sep: true, ..Item::new(0, "", Icon::None) }
    }
    pub fn checked(mut self, on: bool) -> Item {
        self.checked = on;
        self
    }
    pub fn danger(mut self) -> Item {
        self.danger = true;
        self
    }
    pub fn sub(mut self, items: Vec<Item>) -> Item {
        self.sub = items;
        self
    }
}

const PAD: f32 = 6.0;
const ROW: f32 = 34.0;
const SEP: f32 = 11.0;
const RADIUS: f32 = 10.0;

struct MenuWin {
    hwnd: HWND,
    surf: Option<Surface>,
    items: Vec<Item>,
    tops: Vec<f32>,
    w: f32,
    h: f32,
    dpi: u32,
    hover: Option<usize>,
    anim: Vec<f32>,
    open_t: f32,
}

struct State {
    root: MenuWin,
    sub: Option<MenuWin>,
    sub_owner: Option<usize>,
    /// The menu the keyboard is acting on.
    in_sub: bool,
    result: u32,
    done: bool,
    last: Instant,
    animating: bool,
}

thread_local! {
    static ACTIVE: std::cell::Cell<*mut State> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}
fn rr(r: D2D_RECT_F, rad: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: r, radiusX: rad, radiusY: rad }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

const CLASS: PCWSTR = w!("GlassBoxes.Menu");

fn register() {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

fn text_width(t: &str) -> f32 {
    let g = gfx();
    let f = g.fonts();
    unsafe {
        let Ok(lay) = g.dw.CreateTextLayout(&wide(t), &f.ui, 2000.0, 40.0) else { return 100.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = lay.GetMetrics(&mut m);
        m.widthIncludingTrailingWhitespace
    }
}

fn work_area(pt: POINT) -> RECT {
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        mi.rcWork
    }
}

impl MenuWin {
    /// `anchor` is the screen point to open at; `beside` is the item row a
    /// submenu hangs from (screen pixels), so it can flip to the left.
    fn create(items: Vec<Item>, anchor: POINT, beside: Option<RECT>, activate: bool) -> Option<MenuWin> {
        register();
        let mut tops = Vec::new();
        let mut y = PAD;
        let mut text_w: f32 = 0.0;
        for it in &items {
            tops.push(y);
            y += if it.sep { SEP } else { ROW };
            if !it.sep {
                text_w = text_w.max(text_width(&it.text));
            }
        }
        let has_icons = items.iter().any(|i| i.icon != Icon::None);
        let w = ((if has_icons { 46.0 } else { 16.0 }) + text_w + 44.0).max(190.0).ceil();
        let h = y + PAD;
        unsafe {
            let wa = work_area(anchor);
            let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem();
            let k = dpi as f32 / 96.0;
            let (pw, ph) = ((w * k) as i32, (h * k) as i32);
            let (mut x, mut y) = (anchor.x, anchor.y);
            if let Some(b) = beside {
                x = b.right - (4.0 * k) as i32;
                y = b.top - (PAD * k) as i32;
                if x + pw > wa.right {
                    x = b.left - pw + (4.0 * k) as i32;
                }
            } else if x + pw > wa.right {
                x -= pw;
            }
            if y + ph > wa.bottom {
                y = if beside.is_some() { wa.bottom - ph } else { y - ph };
            }
            x = x.max(wa.left);
            y = y.max(wa.top);
            let mut ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP;
            if !activate {
                ex |= WS_EX_NOACTIVATE;
            }
            let hwnd = CreateWindowExW(
                ex,
                CLASS,
                w!(""),
                WS_POPUP,
                x,
                y,
                pw,
                ph,
                None,
                None,
                Some(GetModuleHandleW(None).ok()?.into()),
                None,
            )
            .ok()?;
            let dpi = GetDpiForWindow(hwnd).max(96);
            if dpi != windows::Win32::UI::HiDpi::GetDpiForSystem() {
                let k = dpi as f32 / 96.0;
                let _ = SetWindowPos(hwnd, None, 0, 0, (w * k) as i32, (h * k) as i32, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            // Menus always use frosted glass with round corners, whatever the boxes use.
            let mut s = app::settings();
            s.glass = crate::config::Glass::Acrylic;
            s.corners = crate::config::Corners::Round;
            surface::apply_glass(hwnd, &app::pal(), &s);
            let surf = Surface::new(hwnd).ok()?;
            let n = items.len();
            let mut m = MenuWin { hwnd, surf: Some(surf), items, tops, w, h, dpi, hover: None, anim: vec![0.0; n], open_t: 0.0 };
            if app::settings().motion == Motion::Off {
                m.open_t = 1.0;
            }
            m.render();
            let _ = ShowWindow(hwnd, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            Some(m)
        }
    }

    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn screen_rect(&self) -> RECT {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        r
    }

    /// Screen rectangle of one row, for hanging a submenu off it.
    fn row_rect(&self, i: usize) -> RECT {
        let r = self.screen_rect();
        let k = self.scale();
        RECT {
            left: r.left,
            right: r.right,
            top: r.top + (self.tops[i] * k) as i32,
            bottom: r.top + ((self.tops[i] + ROW) * k) as i32,
        }
    }

    fn hit(&self, pt: POINT) -> Option<Option<usize>> {
        let r = self.screen_rect();
        if pt.x < r.left || pt.x >= r.right || pt.y < r.top || pt.y >= r.bottom {
            return None; // outside this menu
        }
        let y = (pt.y - r.top) as f32 / self.scale();
        for (i, it) in self.items.iter().enumerate() {
            if !it.sep && y >= self.tops[i] && y < self.tops[i] + ROW {
                return Some(Some(i));
            }
        }
        Some(None)
    }

    fn step(&mut self, dir: i32) {
        let n = self.items.len() as i32;
        let mut i = self.hover.map(|h| h as i32).unwrap_or(if dir > 0 { -1 } else { n });
        for _ in 0..n {
            i = (i + dir).rem_euclid(n);
            if !self.items[i as usize].sep {
                self.hover = Some(i as usize);
                return;
            }
        }
    }

    fn tick(&mut self, dt: f32) -> bool {
        let s = app::settings();
        let off = s.motion == Motion::Off;
        let k = if off { 1.0 } else { 1.0 - (-dt * 22.0 * s.speed.factor()).exp() };
        let mut busy = false;
        let mut go = |v: &mut f32, t: f32| {
            *v += (t - *v) * k;
            if (*v - t).abs() < 0.004 {
                *v = t;
            } else {
                busy = true;
            }
        };
        for i in 0..self.anim.len() {
            let t = if self.hover == Some(i) { 1.0 } else { 0.0 };
            go(&mut self.anim[i], t);
        }
        go(&mut self.open_t, 1.0);
        busy
    }

    fn render(&mut self) {
        let pal = app::pal();
        let Some(mut surf) = self.surf.take() else { return };
        surf.paint(self.dpi, |dc| unsafe { self.draw(dc, &pal) });
        self.surf = Some(surf);
    }

    unsafe fn draw(&self, dc: &ID2D1DeviceContext, pal: &Palette) {
        let g = gfx();
        let f = g.fonts();
        let br = &g.brush;
        let (w, h) = (self.w, self.h);
        let t = self.open_t;
        let fade = |c: D2D1_COLOR_F| with_alpha(c, c.a * t);
        unsafe {
            let mut base = Matrix3x2::identity();
            dc.GetTransform(&mut base);
            let mut tint = pal.tint;
            tint.a = tint.a.max(if pal.dark { 0.55 } else { 0.62 });
            br.SetColor(&tint);
            dc.FillRoundedRectangle(&rr(rect(0.0, 0.0, w, h), RADIUS), br);

            // Content eases in, sliding down a touch.
            dc.SetTransform(&(Matrix3x2::translation(0.0, (1.0 - t) * -5.0) * base));
            let ink = pal.title;
            let hl = if pal.dark { rgba(1.0, 1.0, 1.0, 0.10) } else { rgba(0.0, 0.0, 0.0, 0.07) };
            for (i, it) in self.items.iter().enumerate() {
                let y = self.tops[i];
                if it.sep {
                    br.SetColor(&fade(pal.sep));
                    dc.FillRectangle(&rect(12.0, y + SEP / 2.0, w - 24.0, 1.0), br);
                    continue;
                }
                let a = self.anim[i];
                if a > 0.001 {
                    br.SetColor(&fade(with_alpha(hl, hl.a * a)));
                    dc.FillRoundedRectangle(&rr(rect(PAD, y, w - PAD * 2.0, ROW), 6.0), br);
                }
                let c = if it.danger { rgba(0.95, 0.35, 0.35, 1.0) } else { ink };
                let has_icon = it.icon != Icon::None;
                if has_icon {
                    draw_icon(dc, br, it.icon, 16.0, y + (ROW - 16.0) / 2.0, fade(with_alpha(c, 0.92)), t);
                }
                let tx = if has_icon || self.items.iter().any(|i| i.icon != Icon::None) { 46.0 } else { 16.0 };
                br.SetColor(&fade(c));
                dc.DrawText(
                    &wide(&it.text),
                    &f.ui,
                    &rect(tx, y, w - tx - 36.0, ROW),
                    br,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                let rx = w - 30.0;
                if !it.sub.is_empty() {
                    br.SetColor(&fade(pal.sub));
                    let cy = y + ROW / 2.0;
                    dc.DrawLine(Vector2 { X: rx + 5.0, Y: cy - 4.5 }, Vector2 { X: rx + 9.5, Y: cy }, br, 1.4, None);
                    dc.DrawLine(Vector2 { X: rx + 9.5, Y: cy }, Vector2 { X: rx + 5.0, Y: cy + 4.5 }, br, 1.4, None);
                } else if it.checked {
                    br.SetColor(&fade(pal.accent));
                    let (x0, y0) = (rx + 1.0, y + (ROW - 16.0) / 2.0);
                    dc.DrawLine(Vector2 { X: x0 + 2.5, Y: y0 + 8.5 }, Vector2 { X: x0 + 6.0, Y: y0 + 12.0 }, br, 1.8, None);
                    dc.DrawLine(Vector2 { X: x0 + 6.0, Y: y0 + 12.0 }, Vector2 { X: x0 + 13.0, Y: y0 + 4.5 }, br, 1.8, None);
                }
            }
            dc.SetTransform(&base);
            br.SetColor(&pal.border);
            dc.DrawRoundedRectangle(&rr(rect(0.5, 0.5, w - 1.0, h - 1.0), RADIUS - 0.5), br, 1.0, None);
        }
    }
}

impl Drop for MenuWin {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Line icons on a 16×16 grid, drawn with 1.3px strokes.
pub(crate) unsafe fn draw_icon(dc: &ID2D1DeviceContext, br: &ID2D1SolidColorBrush, icon: Icon, x: f32, y: f32, c: D2D1_COLOR_F, t: f32) {
    let p = |a: f32, b: f32| Vector2 { X: x + a, Y: y + b };
    let sw = 1.3;
    unsafe {
        br.SetColor(&c);
        let line = |pts: &[(f32, f32)]| {
            for w in pts.windows(2) {
                dc.DrawLine(p(w[0].0, w[0].1), p(w[1].0, w[1].1), br, sw, None);
            }
        };
        let circle = |cx: f32, cy: f32, r: f32| {
            dc.DrawEllipse(&D2D1_ELLIPSE { point: p(cx, cy), radiusX: r, radiusY: r }, br, sw, None);
        };
        let dot = |cx: f32, cy: f32, r: f32| {
            dc.FillEllipse(&D2D1_ELLIPSE { point: p(cx, cy), radiusX: r, radiusY: r }, br);
        };
        let rrect = |l: f32, tp: f32, w: f32, h: f32, r: f32| {
            dc.DrawRoundedRectangle(&rr(rect(x + l, y + tp, w, h), r), br, sw, None);
        };
        match icon {
            Icon::None => {}
            Icon::Open => {
                line(&[(1.5, 12.5), (1.5, 3.5), (5.5, 3.5), (7.0, 5.0), (14.5, 5.0), (14.5, 12.5), (1.5, 12.5)]);
                line(&[(1.5, 7.5), (14.5, 7.5)]);
            }
            Icon::Rename => {
                line(&[(3.0, 13.0), (3.6, 10.2), (10.8, 3.0), (13.0, 5.2), (5.8, 12.4), (3.0, 13.0)]);
                line(&[(9.4, 4.4), (11.6, 6.6)]);
            }
            Icon::Palette => {
                circle(8.0, 8.0, 6.2);
                dot(5.2, 6.5, 1.1);
                dot(8.5, 4.6, 1.1);
                dot(11.0, 7.6, 1.1);
                dot(6.6, 10.6, 1.1);
            }
            Icon::RollUp => {
                line(&[(2.5, 2.5), (13.5, 2.5)]);
                line(&[(4.0, 10.5), (8.0, 6.5), (12.0, 10.5)]);
            }
            Icon::Unroll => {
                line(&[(2.5, 13.5), (13.5, 13.5)]);
                line(&[(4.0, 5.5), (8.0, 9.5), (12.0, 5.5)]);
            }
            Icon::Trash => {
                line(&[(2.5, 4.0), (13.5, 4.0)]);
                line(&[(6.0, 4.0), (6.5, 2.0), (9.5, 2.0), (10.0, 4.0)]);
                line(&[(4.0, 4.0), (4.8, 14.0), (11.2, 14.0), (12.0, 4.0)]);
                line(&[(6.8, 6.8), (7.0, 11.5)]);
                line(&[(9.2, 6.8), (9.0, 11.5)]);
            }
            Icon::Remove => {
                rrect(1.5, 1.5, 13.0, 13.0, 3.0);
                line(&[(5.0, 8.0), (11.0, 8.0)]);
            }
            Icon::Add => {
                rrect(1.5, 1.5, 13.0, 13.0, 3.0);
                line(&[(8.0, 5.0), (8.0, 11.0)]);
                line(&[(5.0, 8.0), (11.0, 8.0)]);
            }
            Icon::Grid => {
                rrect(1.5, 1.5, 5.5, 5.5, 1.5);
                rrect(9.0, 1.5, 5.5, 5.5, 1.5);
                rrect(1.5, 9.0, 5.5, 5.5, 1.5);
                rrect(9.0, 9.0, 5.5, 5.5, 1.5);
            }
            Icon::Theme | Icon::Auto => {
                circle(8.0, 8.0, 6.2);
                dc.PushAxisAlignedClip(&rect(x + 8.0, y, 8.0, 16.0), D2D1_ANTIALIAS_MODE_ALIASED);
                dot(8.0, 8.0, 6.2);
                dc.PopAxisAlignedClip();
            }
            Icon::Moon => {
                // Crescent: a large outer arc and a smaller inner arc.
                if let Ok(fac) = dc.GetFactory() {
                    if let Ok(geo) = fac.CreatePathGeometry() {
                        if let Ok(sink) = geo.Open() {
                            sink.BeginFigure(p(10.0, 2.2), D2D1_FIGURE_BEGIN_HOLLOW);
                            sink.AddArc(&D2D1_ARC_SEGMENT {
                                point: p(13.8, 10.5),
                                size: D2D_SIZE_F { width: 6.3, height: 6.3 },
                                rotationAngle: 0.0,
                                sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                                arcSize: D2D1_ARC_SIZE_LARGE,
                            });
                            sink.AddArc(&D2D1_ARC_SEGMENT {
                                point: p(10.0, 2.2),
                                size: D2D_SIZE_F { width: 5.0, height: 5.0 },
                                rotationAngle: 0.0,
                                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                                arcSize: D2D1_ARC_SIZE_SMALL,
                            });
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            let _ = sink.Close();
                            dc.DrawGeometry(&geo, br, sw, None);
                        }
                    }
                }
            }
            Icon::Sliders => {
                line(&[(2.0, 4.5), (14.0, 4.5)]);
                line(&[(2.0, 11.5), (14.0, 11.5)]);
                dot(10.5, 4.5, 2.2);
                dot(5.5, 11.5, 2.2);
            }
            Icon::Image => {
                rrect(1.5, 2.5, 13.0, 11.0, 2.5);
                line(&[(2.5, 12.0), (6.5, 8.0), (9.0, 10.5), (10.5, 9.0), (13.5, 12.0)]);
                dot(10.8, 5.8, 1.2);
            }
            Icon::Sun => {
                circle(8.0, 8.0, 3.0);
                for i in 0..8 {
                    let a = i as f32 * std::f32::consts::PI / 4.0;
                    let (s, co) = a.sin_cos();
                    line(&[(8.0 + co * 5.0, 8.0 + s * 5.0), (8.0 + co * 6.8, 8.0 + s * 6.8)]);
                }
            }
            Icon::Lock => {
                rrect(3.0, 7.0, 10.0, 7.5, 2.0);
                dc.PushAxisAlignedClip(&rect(x, y, 16.0, 5.6), D2D1_ANTIALIAS_MODE_ALIASED);
                circle(8.0, 5.6, 3.0);
                dc.PopAxisAlignedClip();
                line(&[(5.0, 5.6), (5.0, 7.0)]);
                line(&[(11.0, 5.6), (11.0, 7.0)]);
            }
            Icon::Settings => {
                circle(8.0, 8.0, 2.4);
                circle(8.0, 8.0, 5.0);
                for i in 0..8 {
                    let a = i as f32 * std::f32::consts::PI / 4.0 + 0.2;
                    let (s, co) = a.sin_cos();
                    line(&[(8.0 + co * 5.0, 8.0 + s * 5.0), (8.0 + co * 6.9, 8.0 + s * 6.9)]);
                }
            }
            Icon::Quit => {
                line(&[(3.5, 3.5), (12.5, 12.5)]);
                line(&[(12.5, 3.5), (3.5, 12.5)]);
            }
            Icon::Locate => {
                line(&[(1.5, 12.5), (1.5, 3.5), (5.5, 3.5), (7.0, 5.0), (14.5, 5.0), (14.5, 7.0)]);
                line(&[(1.5, 12.5), (7.0, 12.5)]);
                circle(11.0, 10.5, 2.6);
                line(&[(12.9, 12.4), (14.8, 14.3)]);
            }
            Icon::Desktop => {
                rrect(1.5, 2.5, 13.0, 9.0, 1.5);
                line(&[(5.5, 14.0), (10.5, 14.0)]);
                line(&[(8.0, 11.5), (8.0, 14.0)]);
            }
            Icon::Info => {
                circle(8.0, 8.0, 6.2);
                line(&[(8.0, 7.2), (8.0, 11.5)]);
                dot(8.0, 4.9, 0.9);
            }
            Icon::More => {
                dot(3.5, 8.0, 1.2);
                dot(8.0, 8.0, 1.2);
                dot(12.5, 8.0, 1.2);
            }
            Icon::Dot(Some(col)) => {
                br.SetColor(&with_alpha(hex(col, 1.0), t));
                dot(8.0, 8.0, 6.0);
            }
            Icon::Dot(None) => {
                circle(8.0, 8.0, 5.6);
                line(&[(4.2, 11.8), (11.8, 4.2)]);
            }
        }
    }
}

impl State {
    fn close(&mut self, result: u32) {
        self.result = result;
        self.done = true;
    }

    fn kick(&mut self) {
        if !self.animating {
            self.animating = true;
            self.last = Instant::now();
            unsafe {
                SetTimer(Some(self.root.hwnd), 1, 8, None);
            }
        }
    }

    fn open_sub(&mut self, i: usize) {
        if self.sub_owner == Some(i) {
            return;
        }
        self.sub = None;
        self.sub_owner = None;
        self.in_sub = false;
        let items = self.root.items[i].sub.clone();
        if items.is_empty() {
            return;
        }
        let row = self.root.row_rect(i);
        if let Some(m) = MenuWin::create(items, POINT { x: row.right, y: row.top }, Some(row), false) {
            self.sub = Some(m);
            self.sub_owner = Some(i);
        }
        self.kick();
    }

    fn close_sub(&mut self) {
        self.sub = None;
        self.sub_owner = None;
        self.in_sub = false;
    }

    fn mouse_move(&mut self, pt: POINT) {
        if let Some(sub) = self.sub.as_mut() {
            if let Some(h) = sub.hit(pt) {
                sub.hover = h;
                self.in_sub = true;
                self.root.hover = self.sub_owner;
                self.kick();
                return;
            }
        }
        match self.root.hit(pt) {
            Some(h) => {
                self.in_sub = false;
                if self.root.hover != h {
                    self.root.hover = h;
                    if let Some(s) = self.sub.as_mut() {
                        s.hover = None;
                    }
                }
                match h {
                    Some(i) if !self.root.items[i].sub.is_empty() => self.open_sub(i),
                    Some(_) => self.close_sub(),
                    None => {}
                }
            }
            None => {
                // Pointer left both menus: keep an open submenu's owner lit.
                if self.sub.is_none() {
                    self.root.hover = None;
                }
            }
        }
        self.kick();
    }

    fn click(&mut self, pt: POINT, down: bool) {
        if let Some(sub) = &self.sub {
            if let Some(h) = sub.hit(pt) {
                if let (false, Some(i)) = (down, h) {
                    let id = sub.items[i].id;
                    self.close(id);
                }
                return;
            }
        }
        match self.root.hit(pt) {
            Some(Some(i)) => {
                if !down {
                    if self.root.items[i].sub.is_empty() {
                        let id = self.root.items[i].id;
                        self.close(id);
                    } else {
                        self.open_sub(i);
                    }
                }
            }
            Some(None) => {}
            None => {
                if down {
                    self.close(0); // clicked elsewhere
                }
            }
        }
    }

    fn key(&mut self, vk: u16) {
        let target_is_sub = self.in_sub && self.sub.is_some();
        match VIRTUAL_KEY(vk) {
            VK_ESCAPE => {
                if target_is_sub {
                    self.close_sub();
                } else {
                    self.close(0);
                }
            }
            VK_DOWN | VK_UP => {
                let d = if VIRTUAL_KEY(vk) == VK_DOWN { 1 } else { -1 };
                if target_is_sub {
                    self.sub.as_mut().unwrap().step(d);
                } else {
                    self.root.step(d);
                    self.close_sub();
                }
            }
            VK_RIGHT => {
                if let (false, Some(i)) = (target_is_sub, self.root.hover) {
                    self.open_sub(i);
                    if let Some(s) = self.sub.as_mut() {
                        s.step(1);
                        self.in_sub = true;
                    }
                }
            }
            VK_LEFT => {
                if target_is_sub {
                    self.close_sub();
                }
            }
            VK_RETURN | VK_SPACE => {
                if target_is_sub {
                    let s = self.sub.as_ref().unwrap();
                    if let Some(i) = s.hover {
                        let id = s.items[i].id;
                        self.close(id);
                    }
                } else if let Some(i) = self.root.hover {
                    if self.root.items[i].sub.is_empty() {
                        let id = self.root.items[i].id;
                        self.close(id);
                    } else {
                        self.open_sub(i);
                        if let Some(s) = self.sub.as_mut() {
                            s.step(1);
                            self.in_sub = true;
                        }
                    }
                }
            }
            _ => {}
        }
        self.kick();
    }
}

/// Shows a menu at a screen point and waits for a choice. Returns the
/// chosen item's id, or 0 if the menu was dismissed.
pub fn show(items: Vec<Item>, pt: POINT) -> u32 {
    if items.is_empty() || !ACTIVE.with(|a| a.get()).is_null() {
        return 0;
    }
    let Some(root) = MenuWin::create(items, pt, None, true) else { return 0 };
    let state = Box::into_raw(Box::new(State {
        root,
        sub: None,
        sub_owner: None,
        in_sub: false,
        result: 0,
        done: false,
        last: Instant::now(),
        animating: false,
    }));
    ACTIVE.with(|a| a.set(state));
    unsafe {
        let st = &mut *state;
        let _ = SetForegroundWindow(st.root.hwnd);
        SetCapture(st.root.hwnd);
        st.kick();
        let mut msg = MSG::default();
        while !(*state).done {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                PostQuitMessage(msg.wParam.0 as i32); // keep WM_QUIT for the main loop
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        ACTIVE.with(|a| a.set(std::ptr::null_mut()));
        let b = Box::from_raw(state);
        if GetCapture() == b.root.hwnd {
            let _ = ReleaseCapture();
        }
        b.result
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let p = ACTIVE.with(|a| a.get());
        if p.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let st = &mut *p;
        let screen_pt = || {
            let mut pt = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
            let _ = ClientToScreen(hwnd, &mut pt);
            pt
        };
        match msg {
            WM_TIMER => {
                let now = Instant::now();
                let dt = (now - st.last).as_secs_f32().clamp(0.001, 0.05);
                st.last = now;
                let mut busy = st.root.tick(dt);
                st.root.render();
                if let Some(s) = st.sub.as_mut() {
                    busy |= s.tick(dt);
                    s.render();
                }
                if !busy {
                    let _ = KillTimer(Some(st.root.hwnd), 1);
                    st.animating = false;
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                st.mouse_move(screen_pt());
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                st.click(screen_pt(), true);
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                st.click(screen_pt(), false);
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                st.key(wp.0 as u16);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                if HWND(lp.0 as *mut _) != st.root.hwnd {
                    st.close(0);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xffff) as u32 == WA_INACTIVE {
                    st.close(0);
                }
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Draws sample menus to BMP files for `--snapshot`: the box menu with its
/// Colour submenu open beside it, the file menu, and the Theme submenu.
pub fn snapshot(dir: &std::path::Path, tag: &str) -> Result<()> {
    let pal = app::pal();
    let back = if pal.dark { rgba(0.16, 0.20, 0.30, 1.0) } else { rgba(0.72, 0.78, 0.86, 1.0) };
    let build = |items: Vec<Item>, hover: Option<usize>| {
        let mut tops = Vec::new();
        let mut y = PAD;
        let mut tw: f32 = 0.0;
        for it in &items {
            tops.push(y);
            y += if it.sep { SEP } else { ROW };
            if !it.sep {
                tw = tw.max(text_width(&it.text));
            }
        }
        let w = (46.0 + tw + 44.0).max(190.0).ceil();
        let n = items.len();
        let mut anim = vec![0.0; n];
        if let Some(h) = hover {
            anim[h] = 1.0;
        }
        MenuWin { hwnd: HWND::default(), surf: None, items, tops, w, h: y + PAD, dpi: 96, hover, anim, open_t: 1.0 }
    };
    let box_menu = build(app::menu_items(None, false), Some(3));
    let mut with_box = app::menu_items(None, false);
    // Stand-in for a box's own entries, so the sample shows the full menu.
    let colours: Vec<Item> = std::iter::once(Item::new(1, "None", Icon::Dot(None)))
        .chain(crate::theme::SWATCHES.iter().map(|(n, c)| Item::new(2, n, Icon::Dot(Some(*c)))))
        .enumerate()
        .map(|(i, it)| it.checked(i == 3))
        .collect();
    let mut head = vec![
        Item::new(1, "Open folder", Icon::Open),
        Item::new(1, "Rename", Icon::Rename),
        Item::new(1, "Colour", Icon::Palette).sub(colours.clone()),
        Item::new(1, "Roll up", Icon::RollUp),
        Item::new(1, "Remove box", Icon::Remove),
        Item::sep(),
    ];
    head.append(&mut with_box);
    let full = build(head, Some(2));
    let sub = build(colours, Some(5));
    let file = build(
        vec![
            Item::new(1, "Open", Icon::Open),
            Item::new(1, "Show in folder", Icon::Locate),
            Item::new(1, "Move to Desktop", Icon::Desktop),
            Item::sep(),
            Item::new(1, "Delete", Icon::Trash).danger(),
            Item::new(1, "Properties", Icon::Info),
            Item::sep(),
            Item::new(1, "More options", Icon::More),
        ],
        Some(1),
    );
    let theme = build(app::menu_items(None, false)[3].sub.clone(), Some(1));
    let gap = 24.0;
    let sub_y = full.tops[2] - PAD;
    let total_w = gap + full.w - 4.0 + sub.w + gap + file.w + gap + box_menu.w - 4.0 + theme.w + gap;
    let total_h = gap * 2.0 + full.h.max(sub_y + sub.h).max(box_menu.h);
    crate::settings::offscreen(&dir.join(format!("{tag}-menus.bmp")), total_w, total_h, back, |dc| unsafe {
        let at = |x: f32, y: f32| dc.SetTransform(&Matrix3x2::translation(x, y));
        at(gap, gap);
        full.draw(dc, &pal);
        at(gap + full.w - 4.0, gap + sub_y);
        sub.draw(dc, &pal);
        let fx = gap + full.w - 4.0 + sub.w + gap;
        at(fx, gap);
        file.draw(dc, &pal);
        at(fx + file.w + gap, gap);
        box_menu.draw(dc, &pal);
        at(fx + file.w + gap + box_menu.w - 4.0, gap + box_menu.tops[3] - PAD);
        theme.draw(dc, &pal);
        dc.SetTransform(&Matrix3x2::identity());
    })
}
