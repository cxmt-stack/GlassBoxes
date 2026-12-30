//! One glass box on the desktop: a borderless window with a DWM blur
//! behind it, rounded corners, and Direct2D content shown through
//! DirectComposition. Its look and behaviour follow the app settings.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Ole::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;
use windows_numerics::Vector2;

use crate::app;
use crate::config::{BoxCfg, IconSize, Motion, Settings, TitleClick};
use crate::drop::{DropJob, DropTarget};
use crate::gfx::gfx;
use crate::shell::{self, IconPixels, WM_APP_CHANGED, WM_APP_DROP, WM_APP_ICON, Watcher};
use crate::surface::{self, Surface, client_size};
use crate::theme::{Palette, hex, with_alpha};

const PAD: f32 = 8.0;
const EDGE: f32 = 7.0;
const MIN_W: f32 = 180.0;
const MIN_H: f32 = 120.0;

const TIMER_ANIM: usize = 1;
const TIMER_REFRESH: usize = 2;

const L: u8 = 1;
const T: u8 = 2;
const R: u8 = 4;
const B: u8 = 8;

/// Sizes that depend on the icon, text and corner settings (in DIPs).
#[derive(Clone, Copy)]
struct Metrics {
    header: f32,
    icon: f32,
    cell_w: f32,
    cell_h: f32,
    label_w: f32,
    label_h: f32,
    radius: f32,
    tile: f32,
}

fn metrics(s: &Settings) -> Metrics {
    let label_px = gfx().fonts().label_px;
    let icon = icon_dip(s);
    let lines = s.label_lines.min(2) as f32;
    // Names need room; without them icons can pack tightly.
    let label_w = if lines > 0.0 { (icon + 34.0).max(58.0) } else { icon + 14.0 };
    let label_h = (label_px * 1.36 * lines).ceil();
    let cell_h = 9.0 + icon + if lines > 0.0 { 6.0 + label_h } else { 0.0 } + 10.0;
    Metrics {
        header: (label_px / 11.5 * 38.0).round(),
        icon,
        cell_w: label_w + 6.0,
        cell_h,
        label_w,
        label_h,
        radius: surface::corner_radius(s),
        tile: tile_size_dip(s),
    }
}

fn layer_params(opacity: f32) -> D2D1_LAYER_PARAMETERS1 {
    D2D1_LAYER_PARAMETERS1 {
        contentBounds: rect(-1e6, -1e6, 2e6, 2e6),
        geometricMask: std::mem::ManuallyDrop::new(None),
        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        maskTransform: windows_numerics::Matrix3x2::identity(),
        opacity,
        opacityBrush: std::mem::ManuallyDrop::new(None),
        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
    }
}

/// A rolled-up box is a square tile showing its first four icons.
fn tile_dip(m: &Metrics) -> f32 {
    m.tile
}

/// The icon size the settings ask for, in DIPs.
pub fn icon_dip(s: &Settings) -> f32 {
    if s.icon_px > 0.0 {
        s.icon_px.clamp(ICON_MIN, ICON_MAX)
    } else {
        match s.icon_size {
            IconSize::Small => 28.0,
            IconSize::Medium => 40.0,
            IconSize::Large => 52.0,
            IconSize::Huge => 68.0,
        }
    }
}

/// The tile size the settings ask for, in DIPs.
pub fn tile_size_dip(s: &Settings) -> f32 {
    if s.tile_size > 0.0 { s.tile_size.clamp(TILE_MIN, TILE_MAX) } else { (icon_dip(s) + 32.0).max(64.0) }
}

/// Icons shown in each section of the top pill.
pub const PILL_MAX: u8 = 4;

pub const ICON_MIN: f32 = 16.0;
pub const ICON_MAX: f32 = 96.0;
pub const TILE_MIN: f32 = 44.0;
pub const TILE_MAX: f32 = 140.0;

/// The name under a tile: a small see-through window of its own, so the
/// text sits on the wallpaper like a desktop icon's label.
struct Label {
    hwnd: HWND,
    surf: Option<Surface>,
}

const LABEL_CLASS: PCWSTR = w!("GlassBoxes.Label");

/// Height of a tile's name, in DIPs: two lines of the label font.
fn name_h_dip() -> f32 {
    (gfx().fonts().label_px * 1.36 * 2.0).ceil() + 6.0
}

struct Item {
    path: PathBuf,
    name: String,
    layout: Option<IDWriteTextLayout>,
    icon: Option<ID2D1Bitmap1>,
    /// 0..1, eased: drives the tile highlight.
    hover: f32,
    /// Spring value and velocity: drives the icon lift (may overshoot).
    pop: f32,
    pop_v: f32,
    press: f32,
    /// Where the icon is drawn (content coordinates), sliding towards its slot.
    px: f32,
    py: f32,
    vx: f32,
    vy: f32,
    placed: bool,
}

enum Drag {
    None,
    Move { cursor: POINT, rect: RECT },
    Resize { edges: u8, cursor: POINT, rect: RECT },
    Press { idx: usize, at: POINT },
    /// Rearranging: the icon follows the pointer (`pt`, client DIPs) and the
    /// others make room at `target`. `grab` is where the icon was held.
    Reorder { idx: usize, target: usize, grab: (f32, f32), pt: (f32, f32) },
    /// A docked box carried by its title: to another slot, or out.
    /// `lifted` once the pointer has really moved, so a click with a
    /// pixel of wobble doesn't pull the box out of its slot.
    Dock { cursor: POINT, rect: RECT, lifted: bool },
}

pub struct BoxWin {
    pub hwnd: HWND,
    pub folder: PathBuf,
    pub title: Option<String>,
    pub color: Option<u32>,
    pub collapsed: bool,
    /// Full height in pixels, kept while rolled up.
    full_h: i32,
    /// Full width in pixels, kept while rolled up into a tile.
    full_w: i32,
    /// Current animated width while rolling up or down (free boxes).
    roll_w: f32,
    /// Current animated height in pixels while rolling up or down.
    roll_h: f32,
    surf: Option<Surface>,
    m: Metrics,
    items: Vec<Item>,
    scroll: f32,
    scroll_to: f32,
    hover_idx: Option<usize>,
    selected: Option<usize>,
    hover_box: f32,
    inside: bool,
    drop_t: f32,
    drop_on: bool,
    drag: Drag,
    animating: bool,
    last: Instant,
    dpi: u32,
    /// Custom order (file names), empty when following the Sort setting.
    order: Vec<String>,
    /// Slot kept open while files are dragged over the box from outside.
    gap: Option<usize>,
    /// Files just dropped, to be placed at this slot once they arrive.
    pending: Option<(Vec<String>, usize, Instant)>,
    /// Renaming in place: the text so far, and whether it is all selected
    /// (the next key replaces it).
    editing: Option<(String, bool)>,
    /// In the side dock, which places it; see `app::reflow`.
    pub docked: bool,
    /// Where the title bar was pressed, to tell a click from a drag.
    title_press: Option<POINT>,
    label: Option<Label>,
    /// With a dock on each edge: belongs to the right-hand one.
    pub dock_right: bool,
    /// The window is cut to a region (very round corners in a side dock).
    shaped: std::cell::Cell<bool>,
    /// Icons shown in the top pill; 0 = the Settings default.
    pub pill_icons: u8,
    /// Where the dock wants it (x, y, width in pixels) and where it is
    /// now on the way there.
    dock_target: Option<(i32, i32, i32)>,
    dock_cur: (f32, f32, f32),
    _watcher: Option<Watcher>,
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: rect(x, y, w, h), radiusX: r, radiusY: r }
}

fn approach(v: &mut f32, target: f32, k: f32, eps: f32) -> bool {
    *v += (target - *v) * k;
    if (*v - target).abs() < eps {
        *v = target;
        false
    } else {
        true
    }
}

/// Under-damped spring: overshoots slightly, then settles.
fn spring(x: &mut f32, v: &mut f32, target: f32, dt: f32, speed: f32) -> bool {
    spring_with(x, v, target, dt, speed, 0.5, 0.002, 0.02)
}

#[allow(clippy::too_many_arguments)]
fn spring_with(x: &mut f32, v: &mut f32, target: f32, dt: f32, speed: f32, damping: f32, eps: f32, veps: f32) -> bool {
    let k = 320.0 * speed * speed;
    let c = 2.0 * k.sqrt() * damping;
    let steps = (dt / (1.0 / 240.0)).ceil().max(1.0) as i32;
    let h = dt / steps as f32;
    for _ in 0..steps {
        let a = k * (target - *x) - c * *v;
        *v += a * h;
        *x += *v * h;
    }
    if (*x - target).abs() < eps && v.abs() < veps {
        *x = target;
        *v = 0.0;
        false
    } else {
        true
    }
}

fn lo(l: isize) -> i32 {
    (l & 0xffff) as i16 as i32
}
fn hi(l: isize) -> i32 {
    ((l >> 16) & 0xffff) as i16 as i32
}

const CLASS: PCWSTR = w!("GlassBoxes.Box");

fn register_class() {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

/// Keeps a saved rectangle on a screen that still exists.
fn on_screen(cfg: &BoxCfg) -> RECT {
    let r = RECT { left: cfg.x, top: cfg.y, right: cfg.x + cfg.w, bottom: cfg.y + cfg.h };
    unsafe {
        if !MonitorFromRect(&r, MONITOR_DEFAULTTONULL).is_invalid() {
            return r;
        }
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let w = cfg.w.min(wa.right - wa.left);
        let h = cfg.h.min(wa.bottom - wa.top);
        RECT { left: wa.left + 40, top: wa.top + 40, right: wa.left + 40 + w, bottom: wa.top + 40 + h }
    }
}

thread_local! {
    /// Making boxes for an off-screen picture: their windows stay hidden.
    static HEADLESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn create(cfg: &BoxCfg) -> Result<*mut BoxWin> {
    let headless = HEADLESS.with(|h| h.get());
    register_class();
    let r = on_screen(cfg);
    let s = app::settings();
    let m = metrics(&s);
    unsafe {
        // Owned by the desktop window so the box lives on the desktop layer.
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok();
        let scale = windows::Win32::UI::HiDpi::GetDpiForSystem() as f32 / 96.0;
        let tile = (tile_dip(&m) * scale).round() as i32;
        // A saved height too small to be a box (left by older versions)
        // goes back to the default.
        let full_h = if (r.bottom - r.top) < (MIN_H * scale) as i32 { (270.0 * scale) as i32 } else { r.bottom - r.top };
        let start_h = if cfg.collapsed { tile } else { full_h };
        let start_w = if cfg.collapsed { tile } else { r.right - r.left };
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE,
            CLASS,
            w!("GlassBoxes"),
            WS_POPUP,
            r.left,
            r.top,
            start_w,
            start_h,
            progman,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?;
        let dpi = GetDpiForWindow(hwnd).max(96);
        let surf = Surface::new(hwnd)?;

        let bx = Box::new(BoxWin {
            hwnd,
            folder: cfg.folder.clone(),
            title: cfg.title.clone(),
            color: cfg.color,
            collapsed: cfg.collapsed,
            full_h,
            roll_h: start_h as f32,
            full_w: r.right - r.left,
            roll_w: start_w as f32,
            surf: Some(surf),
            m,
            items: Vec::new(),
            scroll: 0.0,
            scroll_to: 0.0,
            hover_idx: None,
            selected: None,
            hover_box: 0.0,
            inside: false,
            drop_t: 0.0,
            drop_on: false,
            drag: Drag::None,
            animating: false,
            last: Instant::now(),
            dpi,
            order: cfg.order.clone(),
            gap: None,
            pending: None,
            editing: None,
            docked: cfg.docked,
            title_press: None,
            label: None,
            dock_right: cfg.dock_right,
            pill_icons: cfg.pill_icons.min(PILL_MAX),
            shaped: std::cell::Cell::new(false),
            dock_target: None,
            dock_cur: (0.0, 0.0, 0.0),
            _watcher: if headless { None } else { Watcher::start(hwnd, &cfg.folder) },
        });
        let ptr = Box::into_raw(bx);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);

        if !headless {
            let dt = DropTarget::create(hwnd, cfg.folder.clone());
            let _ = RegisterDragDrop(hwnd, &dt);
        }

        (*ptr).update_glass();
        if cfg.collapsed {
            // Start at the closed shape this layout uses (tile or pill section).
            let (w, h) = (*ptr).closed_size();
            (*ptr).roll_w = w as f32;
            (*ptr).roll_h = h as f32;
            (*ptr).set_size(w, h);
        }
        (*ptr).refresh();
        (*ptr).render();
        if !headless {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        Ok(ptr)
    }
}

/// A soft stand-in for a wallpaper behind the glass: big blurred colour blobs.
unsafe fn wallpaper(dc: &ID2D1DeviceContext, dark: bool, width: f32, height: f32) {
    let rgba = crate::theme::rgba;
    unsafe {
            let blobs: [(f32, f32, f32, D2D1_COLOR_F); 4] = if dark {
                [
                    (0.15, 0.2, 0.55, rgba(0.35, 0.22, 0.85, 0.85)),
                    (0.85, 0.3, 0.5, rgba(0.10, 0.45, 0.95, 0.75)),
                    (0.5, 1.0, 0.6, rgba(0.85, 0.25, 0.65, 0.55)),
                    (0.95, 0.95, 0.4, rgba(0.10, 0.70, 0.75, 0.45)),
                ]
            } else {
                [
                    (0.15, 0.2, 0.55, rgba(0.62, 0.55, 1.0, 0.85)),
                    (0.85, 0.3, 0.5, rgba(0.45, 0.75, 1.0, 0.85)),
                    (0.5, 1.0, 0.6, rgba(1.0, 0.65, 0.85, 0.7)),
                    (0.95, 0.95, 0.4, rgba(0.55, 0.95, 0.90, 0.6)),
                ]
            };
            for (bx, by, br, c) in blobs {
                let stops = [
                    D2D1_GRADIENT_STOP { position: 0.0, color: c },
                    D2D1_GRADIENT_STOP { position: 1.0, color: with_alpha(c, 0.0) },
                ];
                if let Ok(coll) = dc.CreateGradientStopCollection(
                    &stops,
                    D2D1_COLOR_SPACE_SRGB,
                    D2D1_COLOR_SPACE_SRGB,
                    D2D1_BUFFER_PRECISION_8BPC_UNORM,
                    D2D1_EXTEND_MODE_CLAMP,
                    D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED,
                ) {
                    let r = br * width.max(height);
                    let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                        center: Vector2 { X: bx * width, Y: by * height },
                        gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
                        radiusX: r,
                        radiusY: r,
                    };
                    if let Ok(gb) = dc.CreateRadialGradientBrush(&props, None, &coll) {
                        dc.FillRectangle(&rect(0.0, 0.0, width, height), &gb);
                    }
                }
            }
    }
}

/// Draws the Top pill for the README, off-screen: a row of sections with
/// one box open as a drop-down under its section, in dark and light.
pub fn snapshot_pill(dir: &std::path::Path, demo: &std::path::Path) -> Result<()> {
    HEADLESS.with(|h| h.set(true));
    let sc = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
    let s = app::settings();
    let bw = s.dock_width.clamp(crate::dock::MIN_W, crate::dock::MAX_W);
    let mk = |name: &str, collapsed: bool, color: Option<u32>| BoxCfg {
        folder: demo.join(name),
        x: 0,
        y: 0,
        w: (bw * sc).round() as i32,
        h: (250.0 * sc).round() as i32,
        collapsed,
        color,
        docked: true,
        ..Default::default()
    };
    // The first is the open drop-down; the rest stay closed in the pill.
    let open = create(&mk("Apps", false, None))?;
    let mut closed = Vec::new();
    for (n, c) in [("Tools", Some(0x3B82F6)), ("Files", Some(0x22C55E)), ("Games", Some(0xF97316)), ("Web", None)] {
        closed.push(create(&mk(n, true, c))?);
    }
    let until = Instant::now() + std::time::Duration::from_millis(3500);
    unsafe {
        let mut msg = MSG::default();
        while Instant::now() < until {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let (sw, sh) = unsafe { (*closed[0]).size_dip() };
    let (ow, oh) = unsafe { (*open).size_dip() };
    let pad = (sh * 0.3).round();
    let n = closed.len() + 1;
    let pill_w = pad * 2.0 + sw * n as f32;
    let width = pill_w.max(ow) + 120.0;
    let px0 = ((width - pill_w) * 0.5).round();
    let py0 = 28.0;
    // The open box drops down under the middle section.
    let mid = n / 2;
    let slot_x = px0 + pad + sw * mid as f32;
    let ox = (slot_x + sw * 0.5 - ow * 0.5).clamp(24.0, width - ow - 24.0);
    let oy = py0 + sh + crate::dock::GAP;
    let height = oy + oh + 36.0;
    for (mode, tag) in [(crate::config::ThemeMode::Dark, "dark"), (crate::config::ThemeMode::Light, "light")] {
        let pal = crate::theme::palette(mode, &s);
        let dark = tag == "dark";
        let rgba = crate::theme::rgba;
        let back = if dark { rgba(0.07, 0.08, 0.14, 1.0) } else { rgba(0.80, 0.85, 0.94, 1.0) };
        let file = dir.join(format!("pill-{tag}.bmp"));
        crate::settings::offscreen(&file, width, height, back, |dc| unsafe {
            wallpaper(dc, dark, width, height);
            let br = &gfx().brush;
            // The pill itself, drawn as the dock draws it.
            let rad = crate::dock::radius(pill_w, sh, 1.0);
            br.SetColor(&pal.tint);
            dc.FillRoundedRectangle(&rrect(px0, py0, pill_w, sh, rad), br);
            br.SetColor(&pal.border);
            dc.DrawRoundedRectangle(&rrect(px0 + 0.5, py0 + 0.5, pill_w - 1.0, sh - 1.0, (rad - 0.5).max(0.0)), br, 1.0, None);
            // The open box's section: lit, with a dot.
            let hr = (rad - 5.0).clamp(3.0, (sh - 10.0) * 0.5);
            br.SetColor(&pal.selected);
            dc.FillRoundedRectangle(&rrect(slot_x + 3.0, py0 + 5.0, sw - 6.0, sh - 10.0, hr), br);
            br.SetColor(&with_alpha(pal.title, 0.8));
            dc.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: slot_x + sw * 0.5, Y: py0 + sh * 0.5 }, radiusX: 2.5, radiusY: 2.5 }, br);
            for (i, &b) in closed.iter().enumerate() {
                let slot = if i < mid { i } else { i + 1 };
                let x = px0 + pad + sw * slot as f32;
                // A hairline between sections.
                if slot > 0 {
                    br.SetColor(&with_alpha(pal.sep, pal.sep.a * 1.4));
                    dc.FillRectangle(&rect(x, py0 + sh * 0.28, 1.0, sh * 0.44), br);
                }
                dc.SetTransform(&windows_numerics::Matrix3x2::translation(x, py0));
                (*b).draw(dc, &pal, &s);
                dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            }
            dc.SetTransform(&windows_numerics::Matrix3x2::translation(ox, oy));
            (*open).draw(dc, &pal, &s);
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
        })?;
    }
    unsafe {
        let _ = DestroyWindow((*open).hwnd);
        for b in closed {
            let _ = DestroyWindow((*b).hwnd);
        }
    }
    Ok(())
}

/// Draws sample boxes for the README, off-screen: a few open boxes and a
/// row of tiles over a soft wallpaper, in dark and light, to BMP files.
/// `demo` holds one folder per box. Nothing is shown on screen.
pub fn snapshot_demo(dir: &std::path::Path, demo: &std::path::Path) -> Result<()> {
    HEADLESS.with(|h| h.set(true));
    let sc = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
    let px = |v: f32| (v * sc).round() as i32;
    let cfg = |name: &str, w: f32, h: f32, collapsed: bool, color: Option<u32>| BoxCfg {
        folder: demo.join(name),
        x: 0,
        y: 0,
        w: px(w),
        h: px(h),
        collapsed,
        color,
        ..Default::default()
    };
    // Open boxes, then tiles.
    let open = [("Apps", 360.0, 250.0, None), ("Tools", 300.0, 250.0, Some(0x3B82F6)), ("Files", 300.0, 250.0, Some(0x22C55E))];
    let mut wins = Vec::new();
    for (n, w, h, c) in open {
        wins.push((create(&cfg(n, w, h, false, c))?, false));
    }
    for (n, c) in [("Apps", None), ("Tools", Some(0x3B82F6)), ("Files", Some(0x22C55E)), ("Games", Some(0xF97316))] {
        wins.push((create(&cfg(n, 300.0, 300.0, true, c))?, true));
    }
    // Let icons load and animations settle.
    let until = Instant::now() + std::time::Duration::from_millis(3500);
    unsafe {
        let mut msg = MSG::default();
        while Instant::now() < until {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let s = app::settings();
    let (gap, pad) = (24.0, 40.0);
    // Lay out: open boxes in a row, tiles in a row under them.
    let mut x = pad;
    let mut places = Vec::new();
    let mut row_h: f32 = 0.0;
    for &(b, tile) in &wins {
        if tile {
            continue;
        }
        let (w, h) = unsafe { (*b).size_dip() };
        places.push((b, x, pad));
        x += w + gap;
        row_h = row_h.max(h);
    }
    let width = x - gap + pad;
    let mut tx = pad;
    let ty = pad + row_h + gap + 8.0;
    let mut tile_h: f32 = 0.0;
    for &(b, tile) in &wins {
        if !tile {
            continue;
        }
        let (w, h) = unsafe { (*b).size_dip() };
        places.push((b, tx, ty));
        tx += w + gap * 0.75;
        tile_h = tile_h.max(h);
    }
    let height = ty + tile_h + pad;
    for (mode, tag) in [(crate::config::ThemeMode::Dark, "dark"), (crate::config::ThemeMode::Light, "light")] {
        let pal = crate::theme::palette(mode, &s);
        let dark = tag == "dark";
        let rgba = crate::theme::rgba;
        let back = if dark { rgba(0.07, 0.08, 0.14, 1.0) } else { rgba(0.80, 0.85, 0.94, 1.0) };
        let file = dir.join(format!("boxes-{tag}.bmp"));
        crate::settings::offscreen(&file, width, height, back, |dc| unsafe {
            wallpaper(dc, dark, width, height);
            for &(b, x, y) in &places {
                dc.SetTransform(&windows_numerics::Matrix3x2::translation(x, y));
                (*b).draw(dc, &pal, &s);
            }
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
        })?;
    }
    for (b, _) in wins {
        unsafe {
            let _ = DestroyWindow((*b).hwnd);
        }
    }
    Ok(())
}

unsafe fn get(hwnd: HWND) -> Option<&'static mut BoxWin> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut BoxWin;
    if p.is_null() { None } else { Some(unsafe { &mut *p }) }
}

/// Text on the clipboard, for pasting a name.
fn clipboard_text(hwnd: HWND) -> Option<String> {
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let mut out = None;
        if let Ok(h) = GetClipboardData(13) {
            // CF_UNICODETEXT
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if !p.is_null() {
                let mut n = 0;
                while *p.add(n) != 0 && n < 4096 {
                    n += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                let _ = GlobalUnlock(g);
            }
        }
        let _ = CloseClipboard();
        out
    }
}

fn file_name(p: &std::path::Path) -> Option<String> {
    p.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Opens a gap at the slot under `pt` (screen pixels) while files are
/// dragged over the box, or closes it with `None`.
pub fn set_drop_point(hwnd: HWND, pt: Option<POINT>) {
    if let Some(b) = unsafe { get(hwnd) } {
        let gap = pt.map(|p| {
            let mut c = p;
            unsafe {
                let _ = ScreenToClient(hwnd, &mut c);
            }
            let (x, y) = b.to_dip(c.x, c.y);
            b.slot_at(x, y).min(b.items.len())
        });
        if gap != b.gap {
            b.gap = gap;
            b.kick();
        }
    }
}

/// Files were dropped at `pt`: place them in that slot once they arrive.
/// For files already in this box it just rearranges them.
pub fn place_dropped(hwnd: HWND, names: Vec<String>, pt: POINT) {
    if let Some(b) = unsafe { get(hwnd) } {
        let mut c = pt;
        unsafe {
            let _ = ScreenToClient(hwnd, &mut c);
        }
        let (x, y) = b.to_dip(c.x, c.y);
        b.gap = None;
        let at = b.slot_at(x, y).min(b.items.len());
        b.pending = Some((names, at, Instant::now()));
        b.refresh();
    }
}

pub fn set_drop_hover(hwnd: HWND, on: bool) {
    if let Some(b) = unsafe { get(hwnd) } {
        b.drop_on = on;
        b.kick();
    }
}

impl BoxWin {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn size_dip(&self) -> (f32, f32) {
        let (w, h) = client_size(self.hwnd);
        (w as f32 / self.scale(), h as f32 / self.scale())
    }

    pub fn window_rect(&self) -> RECT {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        r
    }

    /// The name shown in the title bar.
    pub fn display_title(&self) -> String {
        self.title.clone().unwrap_or_else(|| {
            self.folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.folder.to_string_lossy().into_owned())
        })
    }

    /// What gets saved for this box.
    pub fn cfg(&self) -> BoxCfg {
        let r = self.window_rect();
        let (x, y, mut w) = match self.dock_target {
            Some(t) if self.docked => t,
            _ => (r.left, r.top, r.right - r.left),
        };
        if self.collapsed {
            w = self.full_w; // a tile keeps the width it opens to
        }
        BoxCfg {
            folder: self.folder.clone(),
            x,
            y,
            w,
            h: self.full_h,
            title: self.title.clone(),
            color: self.color,
            collapsed: self.collapsed,
            order: self.order.clone(),
            docked: self.docked,
            dock_right: self.dock_right,
            pill_icons: self.pill_icons,
        }
    }

    // ---- side dock ----

    /// Height this box takes in the dock once any roll-up has finished.
    pub fn stack_h(&self) -> i32 {
        if !self.collapsed { self.open_h() } else { self.tile_h() }
    }

    /// In the top row's long pill, where a closed box is one section.
    pub fn pill_mode(&self) -> bool {
        self.docked && app::settings().dock == crate::config::DockSide::Top
    }

    /// How many icons this box shows in the top pill: its own choice, or
    /// the Settings default.
    pub fn pill_count(&self) -> usize {
        let n = if self.pill_icons > 0 { self.pill_icons } else { app::settings().pill_icons };
        n.clamp(1, PILL_MAX) as usize
    }

    /// A pill section in DIPs: (width, height, icon size, icon gap, side pad).
    /// Icons side by side; the Tile size setting sets the pill's height.
    fn seg_dip(&self) -> (f32, f32, f32, f32, f32) {
        self.seg_dip_n(self.pill_count())
    }

    fn seg_dip_n(&self, n: usize) -> (f32, f32, f32, f32, f32) {
        let h = (tile_dip(&self.m) * 0.62).max(36.0).round();
        let icon = (h * 0.56).round();
        let gap = (icon * 0.34).round();
        let pad = (icon * 0.6).round();
        (icon * n as f32 + gap * (n as f32 - 1.0) + pad * 2.0, h, icon, gap, pad)
    }

    /// A pill section holding `n` icons, in pixels.
    pub fn section_size(&self, n: usize) -> (i32, i32) {
        let (w, h, ..) = self.seg_dip_n(n);
        let sc = self.scale();
        ((w * sc).round() as i32, (h * sc).round() as i32)
    }

    /// Size of the closed box in pixels: a square tile, or a pill section.
    pub fn closed_size(&self) -> (i32, i32) {
        if self.pill_mode() {
            self.section_size(self.pill_count())
        } else {
            let t = self.tile_px();
            (t, t)
        }
    }

    /// Glass while open; a closed pill section has none of its own, so the
    /// pill behind shows through as one piece.
    pub fn update_glass(&self) {
        if self.pill_mode() && self.collapsed {
            surface::glass_off(self.hwnd);
        } else {
            surface::apply_glass(self.hwnd, &app::pal(), &app::settings());
        }
        self.apply_shape();
    }

    /// In a side dock the Roundness setting shapes the boxes too: soft
    /// corners at 0, round tiles and capsule-shaped boxes at 1.
    fn side_round(&self) -> bool {
        self.docked && !self.pill_mode() && app::settings().dock != crate::config::DockSide::Off
    }

    /// Corner radius in DIPs for a box `w` x `h` DIPs.
    fn corner_r(&self, w: f32, h: f32) -> f32 {
        let base = self.m.radius;
        if !self.side_round() {
            return base;
        }
        // Tiles and open boxes have their own roundness; while a box
        // opens or closes it moves from one to the other.
        let s = app::settings();
        let open = self.open_amount();
        let t = (s.tile_round + (s.box_round - s.tile_round) * open).clamp(0.0, 1.0);
        let full = w.min(h) * 0.5;
        base + (full - base).max(0.0) * t
    }

    /// How much further in than usual something at height `y` (DIPs from
    /// the top) has to sit to stay clear of the round corners.
    fn corner_inset(&self, y: f32, w: f32, h: f32) -> f32 {
        let at = |r: f32| if y < r { r - (r * r - (r - y) * (r - y)).max(0.0).sqrt() } else { 0.0 };
        (at(self.corner_r(w, h)) - at(self.m.radius)).max(0.0)
    }

    /// Cuts the window (and so its blur) to the rounded shape when it's
    /// rounder than DWM's own corners; otherwise leaves it to DWM.
    fn apply_shape(&self) {
        let r = self.window_rect();
        let (pw, ph) = (r.right - r.left, r.bottom - r.top);
        let sc = self.scale();
        let rad = self.corner_r(pw as f32 / sc, ph as f32 / sc);
        unsafe {
            if self.side_round() && rad > self.m.radius + 0.5 && pw > 0 && ph > 0 {
                surface::corners_off(self.hwnd);
                let d = (rad * sc * 2.0).round() as i32;
                let rgn = CreateRoundRectRgn(0, 0, pw + 1, ph + 1, d, d);
                let _ = SetWindowRgn(self.hwnd, Some(rgn), true);
                self.shaped.set(true);
            } else if self.shaped.get() {
                let _ = SetWindowRgn(self.hwnd, None, true);
                self.shaped.set(false);
            }
        }
    }

    /// Height of the tile with its name (if names are shown), in pixels.
    pub fn tile_h(&self) -> i32 {
        let h = self.closed_size().1;
        if app::settings().tile_names {
            h + (name_h_dip() * self.scale()).round() as i32
        } else {
            h
        }
    }

    /// Side of the square tile a rolled-up box becomes, in pixels.
    pub fn tile_px(&self) -> i32 {
        (tile_dip(&self.m) * self.scale()).round() as i32
    }

    pub fn is_tile(&self) -> bool {
        self.collapsed
    }

    /// Which dock it sits in.
    pub fn dock_side(&self) -> crate::config::DockSide {
        crate::dock::side_for(self.dock_right)
    }

    /// Being carried by its title bar right now.
    pub fn is_dock_dragging(&self) -> bool {
        matches!(self.drag, Drag::Dock { .. } | Drag::Move { .. })
    }

    /// Sends the box to its place in the dock.
    pub fn dock_to(&mut self, x: i32, y: i32, w: i32, instant: bool) {
        if self.is_dock_dragging() {
            return; // it follows the pointer until let go
        }
        // Start from where the window really is, in case it was nudged.
        let r = self.window_rect();
        let (fx, fy, fw) = (r.left as f32, r.top as f32, (r.right - r.left) as f32);
        let (cx, cy, cw) = self.dock_cur;
        if self.dock_target.is_none() || (cx.round() - fx).abs() > 1.0 || (cy.round() - fy).abs() > 1.0 || (cw.round() - fw).abs() > 1.0 {
            self.dock_cur = (fx, fy, fw);
        }
        self.dock_target = Some((x, y, w));
        if instant || app::settings().motion == Motion::Off {
            self.dock_cur = (x as f32, y as f32, w as f32);
            self.place();
        }
        self.kick();
    }

    pub fn set_docked(&mut self, on: bool) {
        if self.docked && !on && !self.collapsed {
            // Leaving the dock open: keep the dock's width.
            let r = self.window_rect();
            self.full_w = r.right - r.left;
        }
        self.roll_w = self.window_rect().right as f32 - self.window_rect().left as f32;
        self.docked = on;
        if !on {
            self.dock_target = None;
        }
        self.update_glass();
    }

    /// After leaving the dock from the menu: sit just beside it.
    pub fn step_out_of_dock(&mut self) {
        if !crate::dock::enabled() {
            return;
        }
        let side = self.dock_side();
        let pr = crate::dock::panel_rect(side);
        let r = self.window_rect();
        let w = r.right - r.left;
        let gap = (16.0 * self.scale()) as i32;
        let (x, y) = match side {
            crate::config::DockSide::Left => (pr.right + gap, r.top),
            crate::config::DockSide::Top => (r.left, pr.bottom + gap),
            _ => (pr.left - gap - w, r.top),
        };
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Puts the window where the dock animation has got to.
    fn place(&self) {
        let (x, y, w) = self.dock_cur;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                x.round() as i32,
                y.round() as i32,
                w.round() as i32,
                self.roll_h.round() as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn to_dip(&self, x: i32, y: i32) -> (f32, f32) {
        (x as f32 / self.scale(), y as f32 / self.scale())
    }

    fn grid(&self) -> (usize, f32, f32) {
        let m = &self.m;
        let (w, _) = self.size_dip();
        let avail = (w - PAD * 2.0).max(m.cell_w);
        let cols = ((avail / m.cell_w).floor() as usize).max(1);
        let cell_w = avail / cols as f32;
        let n = self.items.len() + self.gap.is_some() as usize;
        let rows = n.div_ceil(cols);
        (cols, cell_w, rows as f32 * m.cell_h + PAD)
    }

    fn max_scroll(&self) -> f32 {
        let (_, h) = self.size_dip();
        let (_, _, content) = self.grid();
        (content - (h - self.m.header)).max(0.0)
    }

    /// Which slot each item sits in: its index, unless something is being
    /// dragged and the others are making room.
    fn slots(&self) -> Vec<usize> {
        let n = self.items.len();
        match self.drag {
            Drag::Reorder { idx, target, .. } => (0..n)
                .map(|i| {
                    if i == idx {
                        return target;
                    }
                    let j = if i > idx { i - 1 } else { i };
                    if j >= target { j + 1 } else { j }
                })
                .collect(),
            _ => match self.gap {
                Some(g) => (0..n).map(|i| if i >= g { i + 1 } else { i }).collect(),
                None => (0..n).collect(),
            },
        }
    }

    /// The slot under a point (client DIPs).
    fn slot_at(&self, x: f32, y: f32) -> usize {
        let (cols, cell_w, _) = self.grid();
        let c = ((x - PAD) / cell_w).floor().clamp(0.0, cols as f32 - 1.0) as usize;
        let r = ((y - self.m.header - PAD * 0.5 + self.scroll) / self.m.cell_h).floor().max(0.0) as usize;
        r * cols + c
    }

    fn slot_xy(&self, slot: usize, cols: usize, cell_w: f32) -> (f32, f32) {
        (PAD + (slot % cols) as f32 * cell_w, PAD * 0.5 + (slot / cols) as f32 * self.m.cell_h)
    }

    /// Puts items that have never been drawn straight into their slots.
    fn place_new(&mut self) {
        let (cols, cell_w, _) = self.grid();
        let slots = self.slots();
        for i in 0..self.items.len() {
            if !self.items[i].placed {
                let (x, y) = self.slot_xy(slots[i], cols, cell_w);
                let it = &mut self.items[i];
                (it.px, it.py, it.placed) = (x, y, true);
            }
        }
    }

    pub fn has_custom_order(&self) -> bool {
        !self.order.is_empty()
    }

    /// Forgets the custom order and goes back to the Sort setting.
    pub fn reset_order(&mut self) {
        self.order.clear();
        self.refresh();
        app::save();
    }

    fn hit_item(&self, x: f32, y: f32) -> Option<usize> {
        if y < self.m.header || self.collapsed {
            return None;
        }
        let (cols, cell_w, _) = self.grid();
        let cx = x - PAD;
        let cy = y - self.m.header - PAD * 0.5 + self.scroll;
        if cx < 0.0 || cy < 0.0 {
            return None;
        }
        let (c, r) = ((cx / cell_w) as usize, (cy / self.m.cell_h) as usize);
        if c >= cols {
            return None;
        }
        let i = r * cols + c;
        // Only the visible tile counts, not the gap between tiles.
        let (lx, ly) = (cx - c as f32 * cell_w, cy - r as f32 * self.m.cell_h);
        (i < self.items.len() && lx > 3.0 && lx < cell_w - 3.0 && ly < self.m.cell_h - 4.0).then_some(i)
    }

    fn edges_at(&self, x: f32, y: f32) -> u8 {
        if app::settings().lock {
            return 0;
        }
        let (w, h) = self.size_dip();
        if self.collapsed {
            return 0; // a tile isn't resized; open it first
        }
        let fit = app::settings().fit_boxes;
        if self.docked {
            // In the dock only the height changes; the width is the dock's.
            return if !fit && y > h - EDGE { B } else { 0 };
        }
        let mut e = 0;
        if x < EDGE {
            e |= L;
        }
        if x > w - EDGE {
            e |= R;
        }
        if !self.collapsed && !fit {
            if y < EDGE {
                e |= T;
            }
            if y > h - EDGE {
                e |= B;
            }
            // Generous grab area in the bottom-right corner.
            if x > w - EDGE * 2.2 && y > h - EDGE * 2.2 {
                e = R | B;
            }
        }
        e
    }

    fn make_layout(&self, name: &str) -> Option<IDWriteTextLayout> {
        if self.m.label_h <= 0.0 {
            return None;
        }
        let g = gfx();
        let text: Vec<u16> = name.encode_utf16().collect();
        unsafe { g.dw.CreateTextLayout(&text, &g.fonts().label, self.m.label_w, self.m.label_h).ok() }
    }

    fn icon_px(&self) -> i32 {
        ((self.m.icon * 1.2).max(48.0) * self.scale()).round() as i32
    }

    pub fn refresh(&mut self) {
        let entries = shell::list(&self.folder, &app::settings());
        let sel_path = self.selected.and_then(|i| self.items.get(i)).map(|it| it.path.clone());
        let mut old: HashMap<PathBuf, Item> = self.items.drain(..).map(|it| (it.path.clone(), it)).collect();
        let mut need = Vec::new();
        for e in entries {
            let item = match old.remove(&e.path) {
                Some(mut it) => {
                    if it.name != e.name {
                        it.layout = self.make_layout(&e.name);
                        it.name = e.name;
                    }
                    it
                }
                None => {
                    need.push(e.path.clone());
                    Item {
                        layout: self.make_layout(&e.name),
                        path: e.path,
                        name: e.name,
                        icon: None,
                        hover: 0.0,
                        pop: 0.0,
                        pop_v: 0.0,
                        press: 0.0,
                        px: 0.0,
                        py: 0.0,
                        vx: 0.0,
                        vy: 0.0,
                        placed: false,
                    }
                }
            };
            self.items.push(item);
        }
        // Your own order first; anything new goes after, in Sort order.
        if !self.order.is_empty() {
            let pos: HashMap<&str, usize> = self.order.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
            let key = |it: &Item| file_name(&it.path).and_then(|n| pos.get(n.as_str()).copied()).unwrap_or(usize::MAX);
            let mut keyed: Vec<(usize, Item)> = self.items.drain(..).map(|it| (key(&it), it)).collect();
            keyed.sort_by_key(|(k, _)| *k); // stable: unknown items keep Sort order
            self.items = keyed.into_iter().map(|(_, it)| it).collect();
        }
        // Files just dropped land where you let go of them.
        if let Some((names, at, when)) = self.pending.take() {
            if when.elapsed().as_secs() < 10 {
                let (mut moved, mut rest): (Vec<Item>, Vec<Item>) =
                    self.items.drain(..).partition(|it| file_name(&it.path).is_some_and(|n| names.contains(&n)));
                if moved.is_empty() {
                    self.items = rest;
                    self.pending = Some((names, at, when)); // not arrived yet
                } else {
                    moved.sort_by_key(|it| file_name(&it.path).and_then(|n| names.iter().position(|x| *x == n)));
                    let at = at.min(rest.len());
                    rest.splice(at..at, moved);
                    self.items = rest;
                    self.order = self.items.iter().filter_map(|it| file_name(&it.path)).collect();
                    app::save();
                }
            }
        }
        self.selected = sel_path.and_then(|p| self.items.iter().position(|it| it.path == p));
        self.hover_idx = None;
        let max = self.max_scroll();
        self.scroll_to = self.scroll_to.clamp(0.0, max);
        self.place_new();
        shell::load_icons(self.hwnd, need, self.icon_px());
        self.kick();
        if app::settings().fit_boxes && self.docked {
            app::reflow(false); // its height follows its items now
        }
    }

    /// Re-reads every setting: sizes, fonts, glass, sorting.
    pub fn apply_settings(&mut self) {
        let s = app::settings();
        let old_icon = self.m.icon;
        self.m = metrics(&s);
        self.update_glass();
        for i in 0..self.items.len() {
            let name = self.items[i].name.clone();
            self.items[i].layout = self.make_layout(&name);
        }
        if (old_icon - self.m.icon).abs() > 0.1 {
            // Reload icons at the new size so they stay sharp.
            let paths = self.items.iter().map(|it| it.path.clone()).collect();
            shell::load_icons(self.hwnd, paths, self.icon_px());
        }
        if self.collapsed {
            let (w, h) = self.closed_size();
            self.roll_h = h as f32;
            self.roll_w = w as f32;
            self.set_size(w, h);
        }
        self.refresh();
        self.render();
    }

    /// Moves this box to a freshly made graphics device.
    pub fn rebuild_graphics(&mut self) {
        self.surf = None;
        self.surf = Surface::new(self.hwnd).ok();
        if self.surf.is_none() {
            crate::config::log("box surface could not be rebuilt");
        }
        for i in 0..self.items.len() {
            let name = self.items[i].name.clone();
            self.items[i].icon = None;
            self.items[i].layout = self.make_layout(&name);
        }
        let paths = self.items.iter().map(|it| it.path.clone()).collect();
        shell::load_icons(self.hwnd, paths, self.icon_px());
        // Timers may have stopped while drawing failed; restart cleanly.
        self.animating = false;
        self.kick();
        self.render();
    }

    /// Turns the title into a text field, right in the box.
    pub fn start_rename(&mut self) {
        if self.collapsed {
            self.toggle_collapse(); // the name is on the open box's title bar
        }
        self.editing = Some((self.display_title(), true));
        unsafe {
            // Boxes never take focus on their own; take it just for typing.
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
        self.render();
    }

    /// Ends renaming: `keep` saves the new name, otherwise it is dropped.
    fn finish_rename(&mut self, keep: bool) {
        if let Some((text, _)) = self.editing.take() {
            if keep {
                app::rename_box(self.hwnd, text);
            }
        }
        self.render();
    }

    fn edit_char(&mut self, c: u32) {
        let Some((text, all)) = self.editing.as_mut() else { return };
        match c {
            13 => return self.finish_rename(true), // Enter
            27 => return self.finish_rename(false), // Esc
            1 => *all = true,                        // Ctrl+A
            8 => {
                // Backspace
                if *all {
                    text.clear();
                } else {
                    text.pop();
                }
                *all = false;
            }
            22 => {
                // Ctrl+V
                if let Some(clip) = clipboard_text(self.hwnd) {
                    if *all {
                        text.clear();
                    }
                    text.extend(clip.chars().filter(|c| !c.is_control()));
                    *all = false;
                }
            }
            c if c >= 32 => {
                if let Some(ch) = char::from_u32(c) {
                    if *all {
                        text.clear();
                    }
                    text.push(ch);
                    *all = false;
                }
            }
            _ => {}
        }
        if text.chars().count() > 60 {
            *text = text.chars().take(60).collect();
        }
        self.render();
    }

    pub fn set_title(&mut self, title: Option<String>) {
        self.title = title.filter(|t| !t.trim().is_empty());
        self.render();
    }

    pub fn set_color(&mut self, color: Option<u32>) {
        self.color = color;
        self.render();
    }

    pub fn toggle_collapse(&mut self) {
        // The full size is kept up to date by resizing, so don't read it
        // back from the window here: mid-animation that would save a
        // half-open height.
        self.collapsed = !self.collapsed;
        self.hover_idx = None;
        self.update_glass();
        self.kick();
        if self.docked && !self.collapsed && app::settings().dock == crate::config::DockSide::Top {
            // A drop-down: one open at a time, above the other tiles.
            app::opened_in_top(self.hwnd);
        }
        if self.docked {
            app::reflow(false); // the boxes below slide up or down with it
        }
        app::save();
    }

    fn set_size(&self, w: i32, h: i32) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    fn take_icon(&mut self, px: Box<IconPixels>) {
        let Some(item) = self.items.iter_mut().find(|it| it.path == px.path) else { return };
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let bmp = unsafe {
            gfx().dc.CreateBitmap(
                D2D_SIZE_U { width: px.w, height: px.h },
                Some(px.px.as_ptr() as *const c_void),
                px.w * 4,
                &props,
            )
        };
        if let Ok(b) = bmp {
            item.icon = Some(b);
            self.kick();
        }
    }

    /// Starts the animation clock if it isn't running.
    pub fn kick(&mut self) {
        if !self.animating {
            self.animating = true;
            self.last = Instant::now();
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_ANIM, 8, None);
            }
        }
    }

    fn tick(&mut self) -> bool {
        let s = app::settings();
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32().clamp(0.001, 0.05);
        self.last = now;
        let sp = s.speed.factor();
        let off = s.motion == Motion::Off;
        let k = |rate: f32| if off { 1.0 } else { 1.0 - (-dt * rate * sp).exp() };
        let (fast, slow) = (k(16.0), k(9.0));
        let mut busy = false;
        let hover_idx = self.hover_idx;
        let pressed = match self.drag {
            Drag::Press { idx, .. } => Some(idx),
            _ => None,
        };
        for (i, it) in self.items.iter_mut().enumerate() {
            let h = if Some(i) == hover_idx { 1.0 } else { 0.0 };
            busy |= approach(&mut it.hover, h, fast, 0.003);
            match s.motion {
                Motion::Springy => busy |= spring(&mut it.pop, &mut it.pop_v, h, dt, sp),
                _ => it.pop = it.hover,
            }
            let p = if pressed == Some(i) { 1.0 } else { 0.0 };
            busy |= approach(&mut it.press, p, fast, 0.003);
        }
        // While rearranging: keep going, scroll near the edges, follow the pointer.
        if let Drag::Reorder { idx, grab, pt, .. } = self.drag {
            busy = true;
            let (_, h) = self.size_dip();
            if pt.1 > h - 28.0 {
                self.scroll_to += 420.0 * dt;
            } else if pt.1 < self.m.header + 16.0 {
                self.scroll_to -= 420.0 * dt;
            }
            let n = self.items.len();
            let target = self.slot_at(pt.0, pt.1).min(n.saturating_sub(1));
            self.drag = Drag::Reorder { idx, target, grab, pt };
        }
        // Slide every icon towards its slot; the held one sits under the pointer.
        let (cols, cell_w, _) = self.grid();
        let slots = self.slots();
        let held = match self.drag {
            Drag::Reorder { idx, grab, pt, .. } => Some((idx, pt.0 - grab.0, pt.1 - self.m.header + self.scroll - grab.1)),
            _ => None,
        };
        for i in 0..self.items.len() {
            let (tx, ty) = match held {
                Some((h, hx, hy)) if h == i => (hx, hy),
                _ => self.slot_xy(slots[i], cols, cell_w),
            };
            let it = &mut self.items[i];
            if !it.placed || off || held.is_some_and(|(h, ..)| h == i) {
                (it.px, it.py, it.vx, it.vy, it.placed) = (tx, ty, 0.0, 0.0, true);
                continue;
            }
            if s.motion == Motion::Springy {
                busy |= spring_with(&mut it.px, &mut it.vx, tx, dt, sp * 0.85, 0.72, 0.3, 3.0);
                busy |= spring_with(&mut it.py, &mut it.vy, ty, dt, sp * 0.85, 0.72, 0.3, 3.0);
            } else {
                busy |= approach(&mut it.px, tx, k(14.0), 0.3);
                busy |= approach(&mut it.py, ty, k(14.0), 0.3);
            }
        }
        busy |= approach(&mut self.hover_box, if self.inside { 1.0 } else { 0.0 }, slow, 0.003);
        busy |= approach(&mut self.drop_t, if self.drop_on { 1.0 } else { 0.0 }, fast, 0.003);
        let max = self.max_scroll();
        self.scroll_to = self.scroll_to.clamp(0.0, max);
        busy |= approach(&mut self.scroll, self.scroll_to, k(18.0), 0.25);

        // Roll up / down, and slide to its place in the dock. Both use the
        // same easing, so a box below a rolling one keeps the same gap.
        let rk = k(14.0);
        let mut moved = false;
        let mut ease = |v: &mut f32, t: f32| {
            if (*v - t).abs() > 0.5 {
                *v += (t - *v) * rk;
                if (*v - t).abs() < 1.0 {
                    *v = t;
                } else {
                    busy = true;
                }
                moved = true;
            }
        };
        let (cw, ch) = self.closed_size();
        let target_h = if self.collapsed { ch as f32 } else { self.open_h() as f32 };
        let target_w = if self.collapsed { cw as f32 } else { self.full_w as f32 };
        let rolled = {
            let before = (self.roll_h, self.roll_w);
            ease(&mut self.roll_h, target_h);
            if !self.docked {
                ease(&mut self.roll_w, target_w);
            }
            before != (self.roll_h, self.roll_w)
        };
        let in_dock = self.dock_target.filter(|_| self.docked && !self.is_dock_dragging());
        if let Some((tx, ty, tw)) = in_dock {
            ease(&mut self.dock_cur.0, tx as f32);
            ease(&mut self.dock_cur.1, ty as f32);
            ease(&mut self.dock_cur.2, tw as f32);
        }
        if moved {
            if in_dock.is_some() {
                self.place();
            } else if rolled {
                self.set_size(self.roll_w.round() as i32, self.roll_h.round() as i32);
            }
        }
        busy
    }

    pub fn render(&mut self) {
        let pal = app::pal();
        let s = app::settings();
        // Borrow the surface out while drawing, so `draw` can read `self`.
        let Some(mut surf) = self.surf.take() else { return };
        surf.paint(self.dpi, |dc| unsafe { self.draw(dc, &pal, &s) });
        self.surf = Some(surf);
        self.render_label();
    }

    /// Height when open, in pixels: the size you gave it, or, with "show
    /// the whole folder" on, just tall enough for every item (up to most
    /// of the screen, past which it scrolls).
    pub fn open_h(&self) -> i32 {
        let s = app::settings();
        if !s.fit_boxes {
            return self.full_h;
        }
        let sc = self.scale();
        let m = &self.m;
        let w_px = if self.docked && self.dock_side() == crate::config::DockSide::Top {
            (s.dock_width.clamp(crate::dock::MIN_W, crate::dock::MAX_W) * crate::dock::scale()).round() as i32
        } else if self.docked && crate::dock::enabled() {
            let pr = crate::dock::panel_rect(self.dock_side());
            pr.right - pr.left - 2 * (crate::dock::PAD * crate::dock::scale()).round() as i32
        } else {
            self.full_w
        };
        let avail = (w_px as f32 / sc - PAD * 2.0).max(m.cell_w);
        let cols = ((avail / m.cell_w).floor() as usize).max(1);
        let rows = self.items.len().max(1).div_ceil(cols);
        let want = m.header + rows as f32 * m.cell_h + PAD + 4.0;
        let wa = unsafe {
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            mi.rcWork
        };
        let cap = (wa.bottom - wa.top) as f32 * 0.85;
        (want * sc).min(cap).round() as i32
    }

    /// 0 = a tile, 1 = fully open.
    fn open_amount(&self) -> f32 {
        let (_, h) = self.size_dip();
        let tile = self.closed_size().1 as f32 / self.scale();
        let full = self.open_h() as f32 / self.scale();
        if full > tile + 1.0 {
            ((h - tile) / (full - tile)).clamp(0.0, 1.0)
        } else if self.collapsed {
            0.0
        } else {
            1.0
        }
    }

    /// Where the name goes: centred under the tile, a little wider than it.
    fn label_rect(&self) -> RECT {
        let r = self.window_rect();
        let sc = self.scale();
        let lw = ((tile_dip(&self.m) + 20.0).max(self.m.label_w + 8.0) * sc).round() as i32;
        let lh = (name_h_dip() * sc).round() as i32;
        let cx = (r.left + r.right) / 2;
        RECT { left: cx - lw / 2, top: r.bottom + (2.0 * sc) as i32, right: cx - lw / 2 + lw, bottom: r.bottom + (2.0 * sc) as i32 + lh }
    }

    /// Shows, moves and draws the name under the tile, or hides it.
    fn render_label(&mut self) {
        let s = app::settings();
        let open = self.open_amount();
        if !s.tile_names || open >= 0.999 {
            if let Some(l) = &self.label {
                unsafe {
                    let _ = ShowWindow(l.hwnd, SW_HIDE);
                }
            }
            return;
        }
        if self.label.is_none() {
            self.label = make_label(self.hwnd);
        }
        let lr = self.label_rect();
        let title = self.display_title();
        let pal = app::pal();
        let dpi = self.dpi;
        let sc = self.scale();
        let alpha = (1.0 - open * 1.6).clamp(0.0, 1.0);
        let Some(l) = self.label.as_mut() else { return };
        unsafe {
            let mut cur = RECT::default();
            let _ = GetWindowRect(l.hwnd, &mut cur);
            let resized = (cur.right - cur.left) != (lr.right - lr.left) || (cur.bottom - cur.top) != (lr.bottom - lr.top);
            let _ = SetWindowPos(
                l.hwnd,
                None,
                lr.left,
                lr.top,
                lr.right - lr.left,
                lr.bottom - lr.top,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if resized {
                if let Some(sf) = l.surf.as_mut() {
                    sf.resize(l.hwnd);
                }
            }
        }
        let (w, h) = ((lr.right - lr.left) as f32 / sc, (lr.bottom - lr.top) as f32 / sc);
        let Some(surf) = l.surf.as_mut() else { return };
        surf.paint(dpi, |dc| unsafe {
            let g = gfx();
            let br = &g.brush;
            let text: Vec<u16> = title.encode_utf16().collect();
            let Ok(lay) = g.dw.CreateTextLayout(&text, &g.fonts().label, w - 4.0, h - 2.0) else { return };
            let o = Vector2 { X: 2.0, Y: 1.0 };
            // A soft shadow keeps it readable on any wallpaper.
            let mut sh = if pal.shadow.a > 0.0 { pal.shadow } else { D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.55 } };
            sh.a *= alpha;
            br.SetColor(&sh);
            dc.DrawTextLayout(Vector2 { X: o.X, Y: o.Y + 1.0 }, &lay, br, D2D1_DRAW_TEXT_OPTIONS_CLIP);
            let mut c = if pal.dark { pal.label } else { pal.title };
            c.a *= alpha;
            br.SetColor(&c);
            dc.DrawTextLayout(o, &lay, br, D2D1_DRAW_TEXT_OPTIONS_CLIP);
        });
    }

    /// Keeps the name under the tile while the box moves.
    fn move_label(&self) {
        if let Some(l) = &self.label {
            let lr = self.label_rect();
            unsafe {
                let _ = SetWindowPos(l.hwnd, None, lr.left, lr.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    unsafe fn draw(&self, dc: &ID2D1DeviceContext, pal: &Palette, s: &Settings) {
        let g = gfx();
        let f = g.fonts();
        let br = &g.brush;
        let m = self.m;
        let (w, h) = self.size_dip();
        let rad = self.corner_r(w, h);
        let fill = |r: &D2D1_ROUNDED_RECT, c: D2D1_COLOR_F| unsafe {
            br.SetColor(&c);
            dc.FillRoundedRectangle(r, br);
        };
        unsafe {
            // Glass tint over the DWM blur; it lifts a little on hover.
            // A closed pill section has no background of its own: the long
            // pill behind it is the glass. It fades in as the box opens.
            let pill = self.pill_mode();
            let bg = if pill { self.open_amount() } else { 1.0 };
            if pill {
                dc.PushLayer(&layer_params(bg), None);
            }
            let mut tint = pal.tint;
            tint.a = (tint.a + pal.tint_hover * self.hover_box).min(1.0);
            fill(&rrect(0.0, 0.0, w, h, rad), tint);
            if let Some(c) = self.color {
                fill(&rrect(0.0, 0.0, w, h, rad), hex(c, if pal.dark { 0.16 } else { 0.20 }));
            }

            // Sheen across the top, like light catching the glass.
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: pal.sheen },
                D2D1_GRADIENT_STOP { position: 1.0, color: with_alpha(pal.sheen, 0.0) },
            ];
            if let Ok(coll) = dc.CreateGradientStopCollection(
                &stops,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_BUFFER_PRECISION_8BPC_UNORM,
                D2D1_EXTEND_MODE_CLAMP,
                D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED,
            ) {
                let lp = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: 0.0, Y: 0.0 },
                    endPoint: Vector2 { X: 0.0, Y: m.header * 1.6 },
                };
                if let Ok(gb) = dc.CreateLinearGradientBrush(&lp, None, &coll) {
                    dc.FillRoundedRectangle(&rrect(0.0, 0.0, w, (m.header * 1.6).min(h), rad), &gb);
                }
            }

            if pill {
                dc.PopLayer();
            }

            // How open the box is: 0 = a tile, 1 = fully open. The box's
            // contents fade in as it opens and the tile preview fades out.
            let tile = self.closed_size().1 as f32 / self.scale();
            let full = self.open_h() as f32 / self.scale();
            let open = if full > tile + 1.0 { ((h - tile) / (full - tile)).clamp(0.0, 1.0) } else if self.collapsed { 0.0 } else { 1.0 };
            let layer = |opacity: f32| D2D1_LAYER_PARAMETERS1 {
                contentBounds: rect(-1e6, -1e6, 2e6, 2e6),
                geometricMask: std::mem::ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: windows_numerics::Matrix3x2::identity(),
                opacity,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            let content_faded = open < 0.999;
            if content_faded {
                // Fade fast near the tile end so text doesn't smear over it.
                dc.PushLayer(&layer((open * 1.6 - 0.3).clamp(0.0, 1.0)), None);
            }

            // Header: colour dot, name, item count. With very round corners
            // they move in so the curve doesn't cut them off.
            let inset = self.corner_inset(m.header * 0.3, w, h).round();
            let mut tx = 14.0 + inset;
            if let Some(c) = self.color {
                br.SetColor(&hex(c, 1.0));
                let e = D2D1_ELLIPSE { point: Vector2 { X: 18.0 + inset, Y: m.header * 0.5 }, radiusX: 4.0, radiusY: 4.0 };
                dc.FillEllipse(&e, br);
                tx = 29.0 + inset;
            }
            let count_w = if s.show_count { 50.0 } else { 0.0 };
            let field_w = (w - tx - 14.0 - inset - count_w).max(10.0);
            if let Some((text, all)) = &self.editing {
                // The title as a text field: tinted box, accent outline, caret.
                let field = rect(tx - 7.0, 6.0, field_w + 14.0, m.header - 12.0);
                fill(&rrect(field.left, field.top, field.right - field.left, field.bottom - field.top, 6.0), pal.hover);
                br.SetColor(&pal.accent);
                dc.DrawRoundedRectangle(
                    &rrect(field.left, field.top, field.right - field.left, field.bottom - field.top, 6.0),
                    br,
                    1.4,
                    None,
                );
                let wtext: Vec<u16> = text.encode_utf16().collect();
                let text_w = g
                    .dw
                    .CreateTextLayout(&wtext, &f.title, 4000.0, m.header)
                    .ok()
                    .map(|lay| {
                        let mut mt = DWRITE_TEXT_METRICS::default();
                        let _ = lay.GetMetrics(&mut mt);
                        mt.widthIncludingTrailingWhitespace
                    })
                    .unwrap_or(0.0);
                // Keep the end of a long name (where you type) in view.
                let shift = (text_w - field_w + 4.0).max(0.0);
                dc.PushAxisAlignedClip(&field, D2D1_ANTIALIAS_MODE_ALIASED);
                if *all && !text.is_empty() {
                    br.SetColor(&with_alpha(pal.accent, 0.35));
                    dc.FillRectangle(&rect(tx - shift - 1.0, 10.0, text_w + 2.0, m.header - 20.0), br);
                }
                br.SetColor(&pal.title);
                dc.DrawText(
                    &wtext,
                    &f.title,
                    &rect(tx - shift, 0.0, text_w + 50.0, m.header),
                    br,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                if !*all {
                    br.SetColor(&pal.title);
                    dc.FillRectangle(&rect(tx - shift + text_w + 1.0, 11.0, 1.5, m.header - 22.0), br);
                }
                dc.PopAxisAlignedClip();
            } else {
                let title: Vec<u16> = self.display_title().encode_utf16().collect();
                br.SetColor(&pal.title);
                dc.DrawText(
                    &title,
                    &f.title,
                    &rect(tx, 0.0, field_w, m.header),
                    br,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            if s.show_count {
                let label = self.items.len().to_string();
                let count: Vec<u16> = label.encode_utf16().collect();
                br.SetColor(&pal.sub);
                dc.DrawText(
                    &count,
                    &f.count,
                    &rect(w - 60.0 - inset, 0.0, 46.0, m.header),
                    br,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            if h > m.header + 2.0 {
                br.SetColor(&pal.sep);
                let li = self.corner_inset(m.header, w, h).round();
                dc.FillRectangle(&rect(12.0 + li, m.header - 1.0, (w - 24.0 - li * 2.0).max(0.0), 1.0), br);

                // Items, clipped below the header.
                dc.PushAxisAlignedClip(&rect(0.0, m.header, w, h - m.header), D2D1_ANTIALIAS_MODE_ALIASED);
                let (_, cell_w, _) = self.grid();
                let held = match self.drag {
                    Drag::Reorder { idx, .. } => Some(idx),
                    _ => None,
                };
                // One icon tile. `lift` > 0 for the one being dragged.
                let draw_item = |it: &Item, x: f32, y: f32, sel: f32, lift: f32| {
                    let mut a = (pal.hover.a * it.hover).max(pal.selected.a * sel) + pal.hover.a * 0.6 * it.press;
                    if lift > 0.0 {
                        a = pal.selected.a * 1.4;
                    }
                    if a > 0.001 {
                        let c = if sel > 0.0 || lift > 0.0 { pal.selected } else { pal.hover };
                        fill(&rrect(x + 3.0, y, cell_w - 6.0, m.cell_h - 4.0, (m.radius - 1.0).max(0.0)), with_alpha(c, a));
                    }
                    let cx = x + cell_w * 0.5;
                    // Icons rise and grow on hover (springy settings overshoot), dip when pressed,
                    // and lift right up while being dragged.
                    let sz = m.icon * (1.0 + 0.08 * it.pop - 0.05 * it.press + 0.14 * lift);
                    let top = y + 9.0 - 2.5 * it.pop - 3.0 * lift + (m.icon - sz) * 0.5;
                    if let Some(ic) = &it.icon {
                        let d = rect(cx - sz * 0.5, top, sz, sz);
                        dc.DrawBitmap(ic, Some(&d), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                    }
                    if let Some(lay) = &it.layout {
                        let o = Vector2 { X: cx - m.label_w * 0.5, Y: y + 9.0 + m.icon + 6.0 };
                        if pal.shadow.a > 0.0 && pal.tint.a < 0.85 {
                            br.SetColor(&pal.shadow);
                            dc.DrawTextLayout(Vector2 { X: o.X, Y: o.Y + 1.0 }, lay, br, D2D1_DRAW_TEXT_OPTIONS_CLIP);
                        }
                        br.SetColor(&pal.label);
                        dc.DrawTextLayout(o, lay, br, D2D1_DRAW_TEXT_OPTIONS_CLIP);
                    }
                };
                for (i, it) in self.items.iter().enumerate() {
                    if held == Some(i) {
                        continue;
                    }
                    let (x, y) = (it.px, m.header + it.py - self.scroll);
                    if y + m.cell_h < m.header || y > h {
                        continue;
                    }
                    let sel = if self.selected == Some(i) && held.is_none() { 1.0 } else { 0.0 };
                    draw_item(it, x, y, sel, 0.0);
                }
                dc.PopAxisAlignedClip();
                // The held icon floats above everything, even the title bar.
                if let Some(it) = held.and_then(|i| self.items.get(i)) {
                    draw_item(it, it.px, m.header + it.py - self.scroll, 0.0, 1.0);
                }

                if self.items.is_empty() {
                    let hint: Vec<u16> = "Drag files here".encode_utf16().collect();
                    br.SetColor(&pal.sub);
                    dc.DrawText(
                        &hint,
                        &f.hint,
                        &rect(0.0, m.header, w, h - m.header),
                        br,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }

                // Thin scrollbar, shown while the pointer is over the box.
                let max = self.max_scroll();
                if max > 0.0 && self.hover_box > 0.01 {
                    let view = h - m.header - 8.0;
                    let total = view + max;
                    let bar_h = (view * view / total).max(24.0);
                    let bar_y = m.header + 4.0 + (view - bar_h) * (self.scroll / max);
                    fill(&rrect(w - 6.0, bar_y, 3.0, bar_h, 1.5), with_alpha(pal.sub, 0.5 * self.hover_box));
                }
            }

            if content_faded {
                dc.PopLayer();
            }

            // A section of the top pill: its icons in a line, a soft pill
            // highlight on hover, and a hairline between sections.
            if pill && open < 0.999 {
                let fade = (1.0 - open * 1.6).clamp(0.0, 1.0);
                dc.PushLayer(&layer(fade), None);
                let (_, sh, icon, gap, pad) = self.seg_dip();
                if self.hover_box > 0.001 {
                    // As round as the pill it sits in.
                    let r = (crate::dock::radius(f32::MAX, sh, 1.0) - 5.0).clamp(3.0, (sh - 10.0) * 0.5);
                    fill(&rrect(3.0, 5.0, w - 6.0, sh - 10.0, r), with_alpha(pal.hover, pal.hover.a * 1.4 * self.hover_box));
                }
                let first = crate::dock::panel_rect(crate::config::DockSide::Top).left + (sh * 0.3 * self.scale()) as i32 + 2;
                if self.window_rect().left > first {
                    br.SetColor(&with_alpha(pal.sep, pal.sep.a * 1.4));
                    dc.FillRectangle(&rect(0.0, sh * 0.28, 1.0, sh * 0.44), br);
                }
                let grow = 1.0 + 0.06 * self.hover_box;
                // Only real icons: a box with fewer shows them centred, and an
                // empty one a single faint square.
                let shown = self.items.len().clamp(1, self.pill_count());
                let used = shown as f32 * icon + (shown - 1) as f32 * gap;
                let x0 = pad + ((w - pad * 2.0) - used) * 0.5;
                for k in 0..shown {
                    let x = x0 + k as f32 * (icon + gap);
                    let y = (sh - icon) * 0.5;
                    let sz = icon * grow;
                    let d = rect(x + (icon - sz) * 0.5, y + (icon - sz) * 0.5, sz, sz);
                    match self.items.get(k).and_then(|it| it.icon.as_ref()) {
                        Some(ic) => dc.DrawBitmap(ic, Some(&d), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None),
                        None => fill(&rrect(d.left, d.top, sz, sz, sz * 0.3), with_alpha(pal.sub, 0.10)),
                    }
                }
                dc.PopLayer();
            }

            // The tile: the first four icons in a 2 x 2 grid, like a folder
            // on a phone's home screen.
            if !pill && open < 0.999 {
                let fade = (1.0 - open * 1.6).clamp(0.0, 1.0);
                dc.PushLayer(&layer(fade), None);
                let side = w.min(h).min(tile);
                let (ox, oy) = ((w - side) * 0.5, 0.0);
                let pad = side * 0.15;
                let gap = side * 0.07;
                let cell = (side - pad * 2.0 - gap) * 0.5;
                let grow = 1.0 + 0.05 * self.hover_box;
                for k in 0..4 {
                    let (cx, cy) = ((k % 2) as f32, (k / 2) as f32);
                    let x = ox + pad + cx * (cell + gap);
                    let y = oy + pad + cy * (cell + gap);
                    let sz = cell * grow;
                    let d = rect(x + (cell - sz) * 0.5, y + (cell - sz) * 0.5, sz, sz);
                    match self.items.get(k).and_then(|it| it.icon.as_ref()) {
                        Some(ic) => dc.DrawBitmap(ic, Some(&d), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None),
                        None => fill(&rrect(d.left, d.top, sz, sz, sz * 0.22), with_alpha(pal.sub, 0.12)),
                    }
                }
                dc.PopLayer();
            }

            // Drop highlight in the accent colour.
            if self.drop_t > 0.001 {
                fill(&rrect(0.0, 0.0, w, h, rad), with_alpha(pal.accent, 0.14 * self.drop_t));
                br.SetColor(&with_alpha(pal.accent, 0.9 * self.drop_t));
                dc.DrawRoundedRectangle(&rrect(1.0, 1.0, w - 2.0, h - 2.0, (rad - 1.0).max(0.0)), br, 2.0, None);
            }

            // Hairline edge.
            let mut edge = pal.border;
            edge.a += 0.08 * self.hover_box;
            if pill {
                edge.a *= bg;
            }
            br.SetColor(&edge);
            dc.DrawRoundedRectangle(&rrect(0.5, 0.5, w - 1.0, h - 1.0, (rad - 0.5).max(0.0)), br, 1.0, None);
        }
    }

    /// Lines the box up with screen edges and neighbouring boxes.
    fn snap_move(&self, mut x: i32, mut y: i32, w: i32, h: i32) -> (i32, i32) {
        if !app::settings().snap {
            return (x, y);
        }
        let s = self.scale();
        let th = (10.0 * s) as i32;
        let gap = (12.0 * s) as i32;
        let mut xs = Vec::new(); // candidate left edges
        let mut ys = Vec::new();
        unsafe {
            let r = RECT { left: x, top: y, right: x + w, bottom: y + h };
            let mon = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                let wa = mi.rcWork;
                xs.extend([wa.left + gap, wa.right - gap - w]);
                ys.extend([wa.top + gap, wa.bottom - gap - h]);
            }
        }
        for o in app::other_rects(self.hwnd) {
            xs.extend([o.right + gap, o.left - gap - w, o.left, o.right - w]);
            ys.extend([o.bottom + gap, o.top - gap - h, o.top, o.bottom - h]);
        }
        if let Some(&bx) = xs.iter().filter(|&&c| (c - x).abs() <= th).min_by_key(|&&c| (c - x).abs()) {
            x = bx;
        }
        if let Some(&by) = ys.iter().filter(|&&c| (c - y).abs() <= th).min_by_key(|&&c| (c - y).abs()) {
            y = by;
        }
        (x, y)
    }

    fn on_mouse_move(&mut self, x: i32, y: i32) {
        if !self.inside {
            self.inside = true;
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        let mut cur = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cur);
        }
        match self.drag {
            Drag::Move { cursor, rect } => {
                let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
                let (nx, ny) = self.snap_move(rect.left + cur.x - cursor.x, rect.top + cur.y - cursor.y, w, h);
                unsafe {
                    let _ = SetWindowPos(self.hwnd, None, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
                // Over the dock? Open a gap there for it.
                let lim = (4.0 * self.scale()) as i32;
                if (cur.x - cursor.x).abs() > lim || (cur.y - cursor.y).abs() > lim {
                    app::dock_hover(self.hwnd, cur, false);
                }
                return;
            }
            Drag::Dock { cursor, rect, lifted } => {
                let lim = (4.0 * self.scale()) as i32;
                if !lifted {
                    if (cur.x - cursor.x).abs() <= lim && (cur.y - cursor.y).abs() <= lim {
                        return; // still just a click
                    }
                    self.drag = Drag::Dock { cursor, rect, lifted: true };
                }
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        rect.left + cur.x - cursor.x,
                        rect.top + cur.y - cursor.y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                app::dock_hover(self.hwnd, cur, true);
                return;
            }
            Drag::Resize { edges, cursor, rect } => {
                let (dx, dy) = (cur.x - cursor.x, cur.y - cursor.y);
                let s = self.scale();
                let (mw, mh) = ((MIN_W * s) as i32, (MIN_H * s) as i32);
                let mut r = rect;
                if edges & L != 0 {
                    r.left = (rect.left + dx).min(rect.right - mw);
                }
                if edges & R != 0 {
                    r.right = (rect.right + dx).max(rect.left + mw);
                }
                if edges & T != 0 {
                    r.top = (rect.top + dy).min(rect.bottom - mh);
                }
                if edges & B != 0 {
                    r.bottom = (rect.bottom + dy).max(rect.top + mh);
                }
                if !self.collapsed && app::settings().fit_boxes {
                    // Only the width is yours; the height fits the items.
                    if !self.docked {
                        self.full_w = r.right - r.left;
                        self.roll_w = self.full_w as f32;
                    }
                    r.bottom = r.top + self.open_h();
                    self.roll_h = (r.bottom - r.top) as f32;
                } else if !self.collapsed {
                    self.full_h = r.bottom - r.top;
                    self.roll_h = self.full_h as f32;
                    if !self.docked {
                        self.full_w = r.right - r.left;
                        self.roll_w = self.full_w as f32;
                    }
                }
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                if self.docked {
                    app::reflow(false); // boxes below follow the new height
                }
                return;
            }
            Drag::Press { idx, at } => {
                let lim = (4.0 * self.scale()) as i32;
                if (cur.x - at.x).abs() > lim || (cur.y - at.y).abs() > lim {
                    // Pick the icon up: it follows the pointer, the rest make room.
                    let (dx, dy) = self.to_dip(x, y);
                    let it = &self.items[idx];
                    let (sx, sy) = (it.px, self.m.header + it.py - self.scroll);
                    self.drag = Drag::Reorder { idx, target: idx, grab: (dx - sx, dy - sy), pt: (dx, dy) };
                    self.hover_idx = None;
                    self.kick();
                    return;
                }
            }
            Drag::Reorder { idx, grab, .. } => {
                let r = self.window_rect();
                if cur.x < r.left || cur.x >= r.right || cur.y < r.top || cur.y >= r.bottom {
                    // Carried past the edge: hand over to a normal file drag,
                    // so it can go to the desktop, Explorer or another box.
                    self.drag = Drag::None;
                    let path = self.items[idx].path.clone();
                    let hwnd = self.hwnd;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    shell::drag_out(hwnd, &path);
                    // The modal drag loop may have changed things; re-fetch.
                    // The drag also cancels our mouse-leave tracking, so start
                    // fresh, or the hover highlight would stick.
                    if let Some(b) = unsafe { get(hwnd) } {
                        b.inside = false;
                        b.hover_idx = None;
                        b.kick();
                    }
                    return;
                }
                let (dx, dy) = self.to_dip(x, y);
                let target = self.slot_at(dx, dy).min(self.items.len().saturating_sub(1));
                self.drag = Drag::Reorder { idx, target, grab, pt: (dx, dy) };
                self.kick();
                return;
            }
            Drag::None => {}
        }
        let (dx, dy) = self.to_dip(x, y);
        self.hover_idx = self.hit_item(dx, dy);
        self.kick();
    }

    fn on_down(&mut self, x: i32, y: i32) {
        let (dx, dy) = self.to_dip(x, y);
        if self.editing.is_some() {
            // Clicking the title keeps typing; clicking anything else saves.
            if dy < self.m.header {
                return;
            }
            self.finish_rename(true);
        }
        let mut cur = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cur);
            SetCapture(self.hwnd);
        }
        let rect = self.window_rect();
        let edges = self.edges_at(dx, dy);
        self.title_press = ((dy < self.m.header || self.collapsed) && edges == 0).then_some(cur);
        let locked = app::settings().lock;
        self.drag = if edges != 0 {
            Drag::Resize { edges, cursor: cur, rect }
        } else if let Some(i) = self.hit_item(dx, dy) {
            self.selected = Some(i);
            Drag::Press { idx: i, at: cur }
        } else {
            self.selected = None;
            if locked {
                Drag::None
            } else if self.docked && crate::dock::enabled() {
                Drag::Dock { cursor: cur, rect, lifted: false }
            } else {
                Drag::Move { cursor: cur, rect }
            }
        };
        self.kick();
    }

    fn on_up(&mut self) {
        let was = std::mem::replace(&mut self.drag, Drag::None);
        unsafe {
            let _ = ReleaseCapture();
        }
        // A click on the title (pressed and let go without dragging).
        let title_click = self.title_press.take().is_some_and(|at| {
            let mut cur = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut cur);
            }
            let lim = (4.0 * self.scale()) as i32;
            (cur.x - at.x).abs() <= lim && (cur.y - at.y).abs() <= lim
        });
        match was {
            Drag::Move { cursor, .. } | Drag::Dock { cursor, .. } => {
                let mut cur = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cur);
                }
                let lim = (4.0 * self.scale()) as i32;
                let moved = (cur.x - cursor.x).abs() > lim || (cur.y - cursor.y).abs() > lim;
                if crate::dock::enabled() && moved {
                    app::dock_release(self.hwnd); // docks, re-slots or frees it
                } else {
                    // Just a click: close any gap and settle back in place.
                    app::dock_cancel();
                    app::save();
                }
            }
            Drag::Resize { .. } => app::save(),
            Drag::Reorder { idx, target, .. } => {
                // Drop it into the gap and remember the new order.
                if target != idx && idx < self.items.len() {
                    let it = self.items.remove(idx);
                    self.items.insert(target.min(self.items.len()), it);
                    self.order = self.items.iter().filter_map(|it| file_name(&it.path)).collect();
                    app::save();
                }
                self.selected = Some(target.min(self.items.len().saturating_sub(1)));
            }
            Drag::Press { idx, .. } if app::settings().single_click => {
                if let Some(it) = self.items.get(idx) {
                    let p = it.path.clone();
                    shell::open(self.hwnd, &p);
                }
            }
            _ => {}
        }
        if title_click && app::settings().title_single {
            self.title_action();
        }
        self.kick();
    }

    /// Rolls the box up or down, or opens its folder, per the setting.
    fn title_action(&mut self) {
        match app::settings().title_click {
            TitleClick::RollUp => self.toggle_collapse(),
            TitleClick::OpenFolder => {
                let f = self.folder.clone();
                shell::open(self.hwnd, &f);
            }
        }
    }

    fn on_double(&mut self, x: i32, y: i32) {
        let (dx, dy) = self.to_dip(x, y);
        if dy < self.m.header || self.collapsed {
            if app::settings().title_single {
                // Each click of a double-click counts on its own.
                self.on_down(x, y);
            } else {
                self.title_action();
            }
        } else if app::settings().single_click {
            // The first click already opened it; treat this as a new press.
            self.on_down(x, y);
        } else if let Some(i) = self.hit_item(dx, dy) {
            let p = self.items[i].path.clone();
            shell::open(self.hwnd, &p);
        }
    }

    fn cursor_for(&self, x: f32, y: f32) -> PCWSTR {
        if matches!(self.drag, Drag::Move { .. }) {
            return IDC_SIZEALL;
        }
        let e = match self.drag {
            Drag::Resize { edges, .. } => edges,
            _ => self.edges_at(x, y),
        };
        match e {
            x if x == L | T || x == R | B => IDC_SIZENWSE,
            x if x == R | T || x == L | B => IDC_SIZENESW,
            L | R => IDC_SIZEWE,
            T | B => IDC_SIZENS,
            _ => IDC_ARROW,
        }
    }
}

const F_OPEN: u32 = 1;
const F_LOCATE: u32 = 2;
const F_DESKTOP: u32 = 3;
const F_DELETE: u32 = 4;
const F_PROPS: u32 = 5;
const F_MORE: u32 = 6;
const F_TARGET: u32 = 0x9100;
const F_EMPTY_BIN: u32 = 0x9101;

/// Right-click menu for a file, in the same glass style as the box menu.
/// "More options" opens Explorer's full menu, as Windows 11 does.
fn file_menu(hwnd: HWND, path: &std::path::Path, pt: POINT) {
    use crate::menu::{Icon, Item};
    // For a shortcut: the folder of the program it opens.
    let target = shell::shortcut_target(path);
    let mut items = vec![
        Item::new(F_OPEN, "Open", Icon::Open),
        Item::new(F_LOCATE, "Show in folder", Icon::Locate),
    ];
    if target.is_some() {
        items.push(Item::new(F_TARGET, "Open file location", Icon::Locate));
    }
    let bin = shell::is_recycle_bin_link(path);
    if bin {
        items.push(Item::new(F_EMPTY_BIN, "Empty Recycle Bin", Icon::Trash));
    }
    items.extend([
        Item::new(F_DESKTOP, "Move to Desktop", Icon::Desktop),
        Item::sep(),
        Item::new(F_DELETE, "Delete", Icon::Trash).danger(),
        Item::new(F_PROPS, "Properties", Icon::Info),
        Item::sep(),
        Item::new(F_MORE, "More options", Icon::More),
    ]);
    match crate::menu::show(items, pt) {
        F_OPEN => shell::open(hwnd, path),
        F_LOCATE => shell::locate(path),
        F_EMPTY_BIN => shell::empty_recycle_bin(hwnd),
        F_TARGET => {
            if let Some(t) = &target {
                if t.is_dir() {
                    shell::open(hwnd, t); // a Store app's install folder
                } else {
                    shell::locate(t); // its folder, with the program selected
                }
            }
        }
        F_DESKTOP => {
            if let Some(d) = shell::desktop_dir() {
                shell::transfer_async(hwnd, vec![path.to_path_buf()], d, false);
            }
        }
        F_DELETE => {
            shell::recycle_async(hwnd, path.to_path_buf());
        }
        F_PROPS => shell::properties(hwnd, path),
        F_MORE => {
            let _ = shell::item_menu(hwnd, path, pt, &[]);
        }
        _ => {}
    }
}

impl Drop for BoxWin {
    fn drop(&mut self) {
        unsafe {
            let _ = RevokeDragDrop(self.hwnd);
        }
    }
}

thread_local! {
    /// Set while a box is being lifted on purpose, so its z-order rule
    /// lets the move through.
    static RAISING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Lifts a box above every other GlassBoxes window, but still under every
/// other program: just below the first window above it that isn't ours.
pub fn raise_above_boxes(hwnd: HWND) {
    unsafe {
        let me = windows::Win32::System::Threading::GetCurrentProcessId();
        let mut h = hwnd;
        let mut above = None;
        for _ in 0..500 {
            match GetWindow(h, GW_HWNDPREV) {
                Ok(p) => {
                    let mut pid = 0;
                    GetWindowThreadProcessId(p, Some(&mut pid));
                    if pid != me {
                        above = Some(p);
                        break;
                    }
                    h = p;
                }
                Err(_) => break,
            }
        }
        let Some(above) = above else { return };
        RAISING.with(|r| r.set(true));
        let res = SetWindowPos(hwnd, Some(above), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        RAISING.with(|r| r.set(false));
        if let Err(e) = res {
            crate::config::log(&format!("could not lift a box: {e}"));
        }
    }
}

fn make_label(owner: HWND) -> Option<Label> {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    unsafe {
        if !DONE.with(|d| d.replace(true)) {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(label_proc),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
                lpszClassName: LABEL_CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
        // Owned by its box: it goes when the box goes, and stays above it.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE,
            LABEL_CLASS,
            w!("GlassBoxes label"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            Some(owner),
            None,
            Some(GetModuleHandleW(None).ok()?.into()),
            None,
        )
        .ok()?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, owner.0 as isize);
        let none = 0xFFFF_FFFEu32;
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_BORDER_COLOR,
            &none as *const u32 as *const c_void,
            4,
        );
        let corner = windows::Win32::Graphics::Dwm::DWMWCP_DONOTROUND;
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            std::mem::size_of_val(&corner) as u32,
        );
        let surf = Surface::new(hwnd).ok();
        Some(Label { hwnd, surf })
    }
}

/// Clicking the name opens the box, like clicking the tile.
extern "system" fn label_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let owner = HWND(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut c_void);
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONUP => {
                if let Some(b) = get(owner) {
                    b.toggle_collapse();
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                app::show_menu(owner, pt, true);
                LRESULT(0)
            }
            WM_WINDOWPOSCHANGING => {
                // Just above its box, never over other programs.
                let pos = &mut *(lp.0 as *mut WINDOWPOS);
                match GetWindow(owner, GW_HWNDPREV) {
                    Ok(above) if above == hwnd => pos.flags |= SWP_NOZORDER,
                    Ok(above) => {
                        pos.hwndInsertAfter = above;
                        pos.flags &= !SWP_NOZORDER;
                    }
                    Err(_) => pos.flags |= SWP_NOZORDER,
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let Some(b) = get(hwnd) else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        match msg {
            WM_TIMER if wp.0 == TIMER_ANIM => {
                let busy = b.tick();
                b.render();
                if !busy {
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                    b.animating = false;
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_REFRESH => {
                let _ = KillTimer(Some(hwnd), TIMER_REFRESH);
                b.refresh();
                LRESULT(0)
            }
            WM_APP_CHANGED => {
                // Debounce bursts of file-system events.
                SetTimer(Some(hwnd), TIMER_REFRESH, 120, None);
                LRESULT(0)
            }
            WM_APP_ICON => {
                b.take_icon(Box::from_raw(lp.0 as *mut IconPixels));
                LRESULT(0)
            }
            WM_APP_DROP => {
                let job = Box::from_raw(lp.0 as *mut DropJob);
                let folder = b.folder.clone();
                shell::transfer_async(hwnd, job.paths, folder, job.copy);
                LRESULT(0)
            }
            WM_MOVE => {
                b.move_label();
                LRESULT(0)
            }
            WM_SIZE => {
                if let Some(sf) = b.surf.as_mut() {
                    sf.resize(hwnd);
                }
                b.apply_shape();
                b.render();
                LRESULT(0)
            }
            WM_DPICHANGED => {
                b.dpi = (wp.0 & 0xffff) as u32;
                if let Some(sf) = b.surf.as_mut() {
                    sf.forget_target();
                }
                if matches!(b.drag, Drag::None) {
                    let r = &*(lp.0 as *const RECT);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                b.render();
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                b.on_mouse_move(lo(lp.0), hi(lp.0));
                LRESULT(0)
            }
            0x02A3 => {
                // WM_MOUSELEAVE
                b.inside = false;
                b.hover_idx = None;
                b.kick();
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                b.on_down(lo(lp.0), hi(lp.0));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                b.on_up();
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                if matches!(b.drag, Drag::Reorder { .. }) {
                    // Lost the mouse mid-drag (e.g. Alt+Tab): put it back.
                    b.drag = Drag::None;
                    b.kick();
                }
                if let Drag::Dock { lifted, .. } = b.drag {
                    b.drag = Drag::None;
                    if lifted {
                        app::dock_release(hwnd);
                    } else {
                        app::dock_cancel();
                    }
                    b.kick();
                }
                if matches!(b.drag, Drag::Move { .. } | Drag::Resize { .. }) {
                    b.drag = Drag::None;
                    app::save();
                    b.kick();
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                if b.editing.is_some() {
                    if let Some((_, all)) = b.editing.as_mut() {
                        *all = true; // double-click the name: select it all
                    }
                    b.render();
                } else {
                    b.on_double(lo(lp.0), hi(lp.0));
                }
                LRESULT(0)
            }
            WM_CHAR => {
                b.edit_char(wp.0 as u32);
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                if b.editing.is_some() {
                    b.finish_rename(true);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let (x, y) = b.to_dip(lo(lp.0), hi(lp.0));
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                if let Some(i) = b.hit_item(x, y) {
                    b.selected = Some(i);
                    b.kick();
                    let path = b.items[i].path.clone();
                    file_menu(hwnd, &path, pt);
                } else {
                    app::show_menu(hwnd, pt, true);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = hi(wp.0 as isize) as f32 / 120.0;
                b.scroll_to = (b.scroll_to - delta * 64.0).clamp(0.0, b.max_scroll());
                b.kick();
                LRESULT(0)
            }
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                let (x, y) = b.to_dip(pt.x, pt.y);
                if let Ok(c) = LoadCursorW(None, b.cursor_for(x, y)) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_WINDOWPOSCHANGING => {
                // Stay on the desktop layer, beneath every normal window.
                // GLASSBOXES_ONTOP=1 floats boxes above windows, for screenshots.
                let pos = &mut *(lp.0 as *mut WINDOWPOS);
                let on_top = std::env::var_os("GLASSBOXES_ONTOP").is_some();
                if pos.flags & SWP_NOZORDER != SET_WINDOW_POS_FLAGS(0) || RAISING.with(|r| r.get()) {
                    // Only moving or resizing (or lifted on purpose): keep it.
                } else if on_top {
                    pos.hwndInsertAfter = HWND_TOPMOST;
                    pos.flags &= !SWP_NOZORDER;
                } else if let Some(panel) = crate::dock::top_panel() {
                    // Just above the dock panel, which keeps the very bottom.
                    match GetWindow(panel, GW_HWNDPREV) {
                        Ok(above) if above == hwnd => pos.flags |= SWP_NOZORDER,
                        Ok(above) => {
                            pos.hwndInsertAfter = above;
                            pos.flags &= !SWP_NOZORDER;
                        }
                        Err(_) => pos.flags |= SWP_NOZORDER,
                    }
                } else {
                    pos.hwndInsertAfter = HWND_BOTTOM;
                    pos.flags &= !SWP_NOZORDER;
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                app::forget(hwnd);
                drop(Box::from_raw(b as *mut BoxWin));
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
