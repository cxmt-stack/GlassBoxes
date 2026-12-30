//! The settings window, in the spirit of Smooth's: a glass panel with pages
//! down the side, drawn with Direct2D like the boxes. Every change applies
//! straight away and is saved.

use std::collections::HashMap;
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
use windows_numerics::Vector2;

use crate::app;
use crate::config::*;
use crate::gfx::gfx;
use crate::menu::{Icon, draw_icon};
use crate::surface::{self, Surface, client_size};
use crate::theme::{Palette, SWATCHES, hex, mix, rgba, windows_accent, with_alpha};

const W: f32 = 880.0;
const H: f32 = 640.0;
/// Height of the page title strip above the scrolling settings.
const HEAD: f32 = 76.0;
const NAV_W: f32 = 232.0;
const ROW_H: f32 = 56.0;
/// Space between setting cards.
const ROW_GAP: f32 = 8.0;
/// Your details for the About page.
const AUTHOR: &str = "Comet";
const AUTHOR_GITHUB: &str = "cxmt-stack";
const AUTHOR_DISCORD: &str = "cxmt";
const CTRL_W: f32 = 330.0;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Page {
    Look,
    Icons,
    Behaviour,
    Boxes,
    Desktop,
    About,
}

const PAGES: [(Page, &str, Icon); 6] = [
    (Page::Look, "Look", Icon::Palette),
    (Page::Icons, "Icons & text", Icon::Image),
    (Page::Behaviour, "Behaviour", Icon::Sliders),
    (Page::Boxes, "Boxes", Icon::Grid),
    (Page::Desktop, "Desktop", Icon::Desktop),
    (Page::About, "About", Icon::Info),
];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Field {
    Theme,
    Glass,
    Tint,
    Accent,
    Corners,
    Motion,
    Speed,
    TextSize,
    Font,
    Labels,
    Count,
    Open,
    TitleClick,
    TitleClicks,
    Sort,
    FoldersFirst,
    Hidden,
    Snap,
    Lock,
    HideIcons,
    Startup,
    Dock,
    DockWidth,
    DockRound,
    TileRound,
    DockPanel,
    TileFlow,
    TileNames,
    TopHide,
    PillIcons,
    IconPx,
    TileSize,
    Fit,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Ctl {
    Nav(Page),
    Close,
    Seg(Field, usize),
    Toggle(Field),
    Slider(Field),
    Swatch(Field, Option<u32>),
    AddBox,
    OpenRoot,
    BoxName(usize),
    BoxColor(usize, Option<u32>),
    BoxRoll(usize),
    BoxOpen(usize),
    BoxRemove(usize),
    /// About page: 0 = your GitHub, 1 = copy your Discord name, 2 = Smooth.
    Link(u8),
}

enum Kind {
    Header(String),
    Row { label: String, sub: Option<String> },
    Nav { text: String, icon: Icon, selected: bool },
    Close,
    Seg { field: Field, options: Vec<&'static str>, selected: usize },
    Toggle { on: bool },
    Slider { value: f32 },
    Swatch { color: Option<u32>, system: bool, selected: bool },
    Button { text: String },
    Field { text: String },
    Card,
    Text { text: String, sub: bool },
}

struct Widget {
    rect: D2D_RECT_F,
    ctl: Option<Ctl>,
    kind: Kind,
    /// Scrolls with the page content (everything except the frame and nav).
    scrolls: bool,
}

pub struct SettingsWin {
    hwnd: HWND,
    surf: Option<Surface>,
    dpi: u32,
    page: Page,
    widgets: Vec<Widget>,
    hover: Option<Ctl>,
    anim: HashMap<Ctl, f32>,
    knob: HashMap<Field, f32>,
    seg_pos: HashMap<Field, f32>,
    scroll: f32,
    scroll_to: f32,
    content_h: f32,
    dragging: Option<Field>,
    moving: Option<(POINT, RECT)>,
    editing: Option<(usize, String)>,
    animating: bool,
    last: Instant,
    /// Size used when drawing off screen for `--snapshot`.
    fixed: Option<(f32, f32)>,
}

thread_local! {
    static WIN: std::cell::Cell<*mut SettingsWin> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}
fn rrect(r: D2D_RECT_F, rad: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: r, radiusX: rad, radiusY: rad }
}
fn inside(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

const CLASS: PCWSTR = w!("GlassBoxes.Settings");

/// Opens the settings window, or brings it forward if it is already open.
pub fn open(page: Option<Page>) {
    let existing = WIN.with(|w| w.get());
    if !existing.is_null() {
        unsafe {
            let s = &mut *existing;
            if let Some(p) = page {
                s.page = p;
                s.scroll = 0.0;
                s.scroll_to = 0.0;
            }
            s.render();
            let _ = ShowWindow(s.hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(s.hwnd);
        }
        return;
    }
    if let Err(e) = create(page.unwrap_or(Page::Look)) {
        crate::config::log(&format!("settings window failed: {e}"));
    }
}

/// Redraws the settings window (if open) after something changed elsewhere.
pub fn refresh() {
    let p = WIN.with(|w| w.get());
    if !p.is_null() {
        unsafe {
            apply_panel_glass((*p).hwnd); // follows theme changes
            (*p).render()
        };
    }
}

fn create(page: Page) -> Result<()> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        if !DONE.with(|d| d.replace(true)) {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: app::app_icon(GetSystemMetrics(SM_CXICON)).unwrap_or_default(),
                hIconSm: app::app_icon(GetSystemMetrics(SM_CXSMICON)).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
        // Centre on the screen under the mouse.
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let scale = windows::Win32::UI::HiDpi::GetDpiForSystem() as f32 / 96.0;
        let (w, h) = ((W * scale) as i32, (H * scale) as i32);
        let x = wa.left + ((wa.right - wa.left) - w) / 2;
        let y = wa.top + ((wa.bottom - wa.top) - h) / 2;
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            w!("GlassBoxes settings"),
            WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst),
            None,
        )?;
        let dpi = GetDpiForWindow(hwnd).max(96);
        if dpi as f32 / 96.0 != scale {
            let k = dpi as f32 / 96.0;
            let _ = SetWindowPos(hwnd, None, 0, 0, (W * k) as i32, (H * k) as i32, SWP_NOMOVE | SWP_NOZORDER);
        }
        apply_panel_glass(hwnd);
        let surf = Surface::new(hwnd)?;
        let win = Box::new(SettingsWin {
            hwnd,
            surf: Some(surf),
            dpi,
            page,
            widgets: Vec::new(),
            hover: None,
            anim: HashMap::new(),
            knob: HashMap::new(),
            seg_pos: HashMap::new(),
            scroll: 0.0,
            scroll_to: 0.0,
            content_h: 0.0,
            dragging: None,
            moving: None,
            editing: None,
            animating: false,
            last: Instant::now(),
            fixed: None,
        });
        let ptr = Box::into_raw(win);
        WIN.with(|w| w.set(ptr));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        (*ptr).render();
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        Ok(())
    }
}

fn seg_index<T: PartialEq + Copy>(all: &[T], v: T) -> usize {
    all.iter().position(|&x| x == v).unwrap_or(0)
}

impl SettingsWin {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn size_dip(&self) -> (f32, f32) {
        if let Some(f) = self.fixed {
            return f;
        }
        let (w, h) = client_size(self.hwnd);
        (w as f32 / self.scale(), h as f32 / self.scale())
    }

    /// Lays out the current page. Rebuilt on every frame: it is cheap.
    fn build(&mut self) {
        let s = app::settings();
        let mode = app::theme_mode();
        let (w, _) = self.size_dip();
        let mut ws: Vec<Widget> = Vec::new();
        let fixed = |rect, ctl, kind| Widget { rect, ctl, kind, scrolls: false };

        ws.push(fixed(rect(w - 52.0, 20.0, 36.0, 36.0), Some(Ctl::Close), Kind::Close));
        for (i, (p, name, icon)) in PAGES.iter().enumerate() {
            ws.push(fixed(
                rect(14.0, 84.0 + i as f32 * 48.0, NAV_W - 30.0, 42.0),
                Some(Ctl::Nav(*p)),
                Kind::Nav { text: name.to_string(), icon: *icon, selected: *p == self.page },
            ));
        }

        let x0 = NAV_W + 28.0;
        let cw = w - x0 - 28.0;
        let cx = x0 + cw - 16.0 - CTRL_W;
        let mut y = HEAD - 4.0;
        let mut rows: Vec<Widget> = Vec::new();
        let header = |rows: &mut Vec<Widget>, y: &mut f32, t: &str| {
            *y += 6.0;
            rows.push(Widget { rect: rect(x0, *y, cw, 30.0), ctl: None, kind: Kind::Header(t.into()), scrolls: true });
            *y += 32.0;
        };
        let row = |rows: &mut Vec<Widget>, ctl: Widget, y: &mut f32, label: &str, sub: Option<&str>| {
            rows.push(Widget {
                rect: rect(x0, *y, cw, ROW_H),
                ctl: None,
                kind: Kind::Row { label: label.into(), sub: sub.map(Into::into) },
                scrolls: true,
            });
            rows.push(ctl);
            *y += ROW_H + ROW_GAP;
        };
        let seg = |y: f32, field: Field, options: Vec<&'static str>, selected: usize| Widget {
            rect: rect(cx, y + (ROW_H - 32.0) / 2.0, CTRL_W, 32.0),
            ctl: None,
            kind: Kind::Seg { field, options, selected },
            scrolls: true,
        };
        let toggle = |y: f32, field: Field, on: bool| Widget {
            rect: rect(cx + CTRL_W - 44.0, y + (ROW_H - 24.0) / 2.0, 44.0, 24.0),
            ctl: Some(Ctl::Toggle(field)),
            kind: Kind::Toggle { on },
            scrolls: true,
        };

        match self.page {
            Page::Look => {
                header(&mut rows, &mut y, "Theme and glass");
                let t = seg_index(&[ThemeMode::Auto, ThemeMode::Dark, ThemeMode::Light], mode);
                row(&mut rows, seg(y, Field::Theme, vec!["Match Windows", "Dark", "Light"], t), &mut y, "Theme", None);
                let g = seg_index(&[Glass::Acrylic, Glass::Blur, Glass::Clear, Glass::Solid], s.glass);
                row(&mut rows, seg(y, Field::Glass, vec!["Frosted", "Blur", "Clear", "Solid"], g), &mut y, "Glass", Some("How the wallpaper shows through"));
                let sl = Widget {
                    rect: rect(cx, y + (ROW_H - 24.0) / 2.0, CTRL_W - 54.0, 24.0),
                    ctl: Some(Ctl::Slider(Field::Tint)),
                    kind: Kind::Slider { value: s.tint / 0.95 },
                    scrolls: true,
                };
                row(&mut rows, sl, &mut y, "Tint", Some("Lighter or deeper glass"));
                rows.push(Widget {
                    rect: rect(cx + CTRL_W - 46.0, y - ROW_H - ROW_GAP, 46.0, ROW_H),
                    ctl: None,
                    kind: Kind::Text { text: format!("{}%", (s.tint * 100.0).round()), sub: true },
                    scrolls: true,
                });
                let c = seg_index(&[Corners::Round, Corners::Small, Corners::Square], s.corners);
                row(&mut rows, seg(y, Field::Corners, vec!["Round", "Small", "Square"], c), &mut y, "Corners", None);

                header(&mut rows, &mut y, "Accent colour");
                rows.push(Widget {
                    rect: rect(x0, y, cw, ROW_H),
                    ctl: None,
                    kind: Kind::Row { label: "Accent".into(), sub: Some("Drop highlight, switches and sliders".into()) },
                    scrolls: true,
                });
                let mut sx = cx;
                let sy = y + (ROW_H - 26.0) / 2.0;
                rows.push(Widget {
                    rect: rect(sx, sy, 26.0, 26.0),
                    ctl: Some(Ctl::Swatch(Field::Accent, None)),
                    kind: Kind::Swatch { color: None, system: true, selected: s.accent.is_none() },
                    scrolls: true,
                });
                sx += 33.0;
                for (_, c) in SWATCHES {
                    rows.push(Widget {
                        rect: rect(sx, sy, 26.0, 26.0),
                        ctl: Some(Ctl::Swatch(Field::Accent, Some(c))),
                        kind: Kind::Swatch { color: Some(c), system: false, selected: s.accent == Some(c) },
                        scrolls: true,
                    });
                    sx += 33.0;
                }
                y += ROW_H + ROW_GAP;

                header(&mut rows, &mut y, "Motion");
                let m = seg_index(&[Motion::Springy, Motion::Smooth, Motion::Off], s.motion);
                row(&mut rows, seg(y, Field::Motion, vec!["Springy", "Smooth", "Off"], m), &mut y, "Style", Some("How hover and roll-up animate"));
                let sp = seg_index(&[Speed::Slow, Speed::Normal, Speed::Fast], s.speed);
                row(&mut rows, seg(y, Field::Speed, vec!["Slow", "Normal", "Fast"], sp), &mut y, "Speed", None);
            }
            Page::Icons => {
                header(&mut rows, &mut y, "Icons");
                let icon = crate::boxwin::icon_dip(&s);
                let (lo, hi) = (crate::boxwin::ICON_MIN, crate::boxwin::ICON_MAX);
                let sl = Widget {
                    rect: rect(cx, y + (ROW_H - 24.0) / 2.0, CTRL_W - 54.0, 24.0),
                    ctl: Some(Ctl::Slider(Field::IconPx)),
                    kind: Kind::Slider { value: (icon - lo) / (hi - lo) },
                    scrolls: true,
                };
                row(&mut rows, sl, &mut y, "Icon size", Some("Smaller icons fit more in a box"));
                rows.push(Widget {
                    rect: rect(cx + CTRL_W - 46.0, y - ROW_H - ROW_GAP, 46.0, ROW_H),
                    ctl: None,
                    kind: Kind::Text { text: format!("{}", icon.round()), sub: true },
                    scrolls: true,
                });
                row(&mut rows, toggle(y, Field::Fit, s.fit_boxes), &mut y, "Show the whole folder", Some("Open boxes grow to fit every item"));
                let l = (s.label_lines.min(2)) as usize;
                row(&mut rows, seg(y, Field::Labels, vec!["Hidden", "1 line", "2 lines"], l), &mut y, "Labels", Some("Names under the icons"));
                row(&mut rows, toggle(y, Field::Count, s.show_count), &mut y, "Item count", Some("Number of items in the title bar"));
                header(&mut rows, &mut y, "Text");
                let t = seg_index(&[TextSize::Small, TextSize::Normal, TextSize::Large], s.text_size);
                row(&mut rows, seg(y, Field::TextSize, vec!["Small", "Normal", "Large"], t), &mut y, "Text size", None);
                let f = seg_index(&[Font::Segoe, Font::Classic, Font::Rounded, Font::Mono], s.font);
                row(&mut rows, seg(y, Field::Font, vec!["Segoe", "Classic", "Bahnschrift", "Cascadia"], f), &mut y, "Font", None);
            }
            Page::Behaviour => {
                header(&mut rows, &mut y, "Opening");
                row(&mut rows, seg(y, Field::Open, vec!["Double-click", "Single click"], s.single_click as usize), &mut y, "Open items with", None);
                let tc = seg_index(&[TitleClick::RollUp, TitleClick::OpenFolder], s.title_click);
                row(&mut rows, seg(y, Field::TitleClick, vec!["Roll up", "Open folder"], tc), &mut y, "Clicking a title", Some("Roll up shows only the title bar"));
                row(&mut rows, seg(y, Field::TitleClicks, vec!["Double-click", "Single click"], s.title_single as usize), &mut y, "Title needs", None);
                header(&mut rows, &mut y, "Order");
                let so = seg_index(&[SortBy::Name, SortBy::Type, SortBy::Modified, SortBy::Size], s.sort);
                row(&mut rows, seg(y, Field::Sort, vec!["Name", "Type", "Newest", "Largest"], so), &mut y, "Sort by", Some("Boxes you've rearranged keep your order"));
                row(&mut rows, toggle(y, Field::FoldersFirst, s.folders_first), &mut y, "Folders first", None);
                row(&mut rows, toggle(y, Field::Hidden, s.show_hidden), &mut y, "Show hidden files", None);
                header(&mut rows, &mut y, "Arranging");
                row(&mut rows, toggle(y, Field::Snap, s.snap), &mut y, "Snap into line", Some("Boxes line up with edges and each other"));
                row(&mut rows, toggle(y, Field::Lock, s.lock), &mut y, "Lock boxes", Some("Stops moving and resizing"));
            }
            Page::Boxes => {
                header(&mut rows, &mut y, "Your boxes");
                let boxes = app::box_list();
                for (i, b) in boxes.iter().enumerate() {
                    let card_h = 122.0;
                    rows.push(Widget { rect: rect(x0, y, cw, card_h - 10.0), ctl: None, kind: Kind::Card, scrolls: true });
                    let name = match &self.editing {
                        Some((e, t)) if *e == i => t.clone(),
                        _ => b.title.clone(),
                    };
                    rows.push(Widget {
                        rect: rect(x0 + 14.0, y + 12.0, cw - 28.0 - 3.0 * 92.0, 32.0),
                        ctl: Some(Ctl::BoxName(i)),
                        kind: Kind::Field { text: name },
                        scrolls: true,
                    });
                    let mut bx = x0 + cw - 14.0 - 3.0 * 88.0;
                    for (ctl, text) in [
                        (Ctl::BoxOpen(i), "Open"),
                        (Ctl::BoxRoll(i), if b.collapsed { "Unroll" } else { "Roll up" }),
                        (Ctl::BoxRemove(i), "Remove"),
                    ] {
                        rows.push(Widget { rect: rect(bx, y + 12.0, 82.0, 32.0), ctl: Some(ctl), kind: Kind::Button { text: text.into() }, scrolls: true });
                        bx += 88.0;
                    }
                    rows.push(Widget {
                        rect: rect(x0 + 16.0, y + 48.0, cw - 32.0, 22.0),
                        ctl: None,
                        kind: Kind::Text { text: b.folder.to_string_lossy().into_owned(), sub: true },
                        scrolls: true,
                    });
                    let mut sx = x0 + 14.0;
                    let sy = y + 76.0;
                    rows.push(Widget {
                        rect: rect(sx, sy, 24.0, 24.0),
                        ctl: Some(Ctl::BoxColor(i, None)),
                        kind: Kind::Swatch { color: None, system: false, selected: b.color.is_none() },
                        scrolls: true,
                    });
                    sx += 31.0;
                    for (_, c) in SWATCHES {
                        rows.push(Widget {
                            rect: rect(sx, sy, 24.0, 24.0),
                            ctl: Some(Ctl::BoxColor(i, Some(c))),
                            kind: Kind::Swatch { color: Some(c), system: false, selected: b.color == Some(c) },
                            scrolls: true,
                        });
                        sx += 31.0;
                    }
                    y += card_h;
                }
                let bw = 150.0;
                rows.push(Widget { rect: rect(x0, y + 4.0, bw, 34.0), ctl: Some(Ctl::AddBox), kind: Kind::Button { text: "Add box".into() }, scrolls: true });
                rows.push(Widget {
                    rect: rect(x0 + bw + 8.0, y + 4.0, 210.0, 34.0),
                    ctl: Some(Ctl::OpenRoot),
                    kind: Kind::Button { text: "Open GlassBoxes folder".into() },
                    scrolls: true,
                });
                y += 50.0;
                rows.push(Widget {
                    rect: rect(x0, y, cw, 22.0),
                    ctl: None,
                    kind: Kind::Text { text: "Click a name to rename it. Removing a box keeps its folder and files.".into(), sub: true },
                    scrolls: true,
                });
                y += 30.0;
            }
            Page::Desktop => {
                header(&mut rows, &mut y, "Side dock");
                let d = seg_index(&[DockSide::Off, DockSide::Left, DockSide::Right, DockSide::Both, DockSide::Top], s.dock);
                row(&mut rows, seg(y, Field::Dock, vec!["Off", "Left", "Right", "Both", "Top"], d), &mut y, "Side dock", Some("Line boxes up along the screen's edges"));
                let span = crate::dock::MAX_W - crate::dock::MIN_W;
                let sl = Widget {
                    rect: rect(cx, y + (ROW_H - 24.0) / 2.0, CTRL_W - 54.0, 24.0),
                    ctl: Some(Ctl::Slider(Field::DockWidth)),
                    kind: Kind::Slider { value: (s.dock_width - crate::dock::MIN_W) / span },
                    scrolls: true,
                };
                row(&mut rows, sl, &mut y, "Dock width", Some("Every docked box takes this width"));
                rows.push(Widget {
                    rect: rect(cx + CTRL_W - 46.0, y - ROW_H - ROW_GAP, 46.0, ROW_H),
                    ctl: None,
                    kind: Kind::Text { text: format!("{}", s.dock_width.round()), sub: true },
                    scrolls: true,
                });
                // A 0-100% slider with its value beside it.
                let pct = |rows: &mut Vec<Widget>, y: &mut f32, field: Field, v: f32, label: &str, sub: &str| {
                    let v = v.clamp(0.0, 1.0);
                    let sl = Widget {
                        rect: rect(cx, *y + (ROW_H - 24.0) / 2.0, CTRL_W - 54.0, 24.0),
                        ctl: Some(Ctl::Slider(field)),
                        kind: Kind::Slider { value: v },
                        scrolls: true,
                    };
                    row(rows, sl, y, label, Some(sub));
                    rows.push(Widget {
                        rect: rect(cx + CTRL_W - 46.0, *y - ROW_H - ROW_GAP, 46.0, ROW_H),
                        ctl: None,
                        kind: Kind::Text { text: format!("{}%", (v * 100.0).round()), sub: true },
                        scrolls: true,
                    });
                };
                if s.dock == DockSide::Top {
                    pct(&mut rows, &mut y, Field::DockRound, s.dock_round, "Roundness", "From soft corners to a pill");
                } else {
                    pct(&mut rows, &mut y, Field::DockRound, s.box_round, "Box roundness", "Open boxes and the panel behind");
                    pct(&mut rows, &mut y, Field::TileRound, s.tile_round, "Tile roundness", "Closed boxes: up to a circle");
                }
                if s.dock == DockSide::Top {
                    row(&mut rows, seg(y, Field::TopHide, vec!["Always show", "Show on hover"], s.top_autohide as usize), &mut y, "Pill", Some("Hide until you point at the top"));
                    let n = s.pill_icons.clamp(1, crate::boxwin::PILL_MAX) as usize - 1;
                    row(&mut rows, seg(y, Field::PillIcons, vec!["1", "2", "3", "4"], n), &mut y, "Icons per box", Some("Right-click a box to set its own"));
                }
                // The top row's pill always shows, so this is for the side docks.
                if s.dock != DockSide::Top {
                    row(&mut rows, toggle(y, Field::DockPanel, s.dock_panel), &mut y, "Glass panel behind", Some("Clicks pass through it to the desktop"));
                }

                header(&mut rows, &mut y, "Closed boxes");
                // The top row is always one line across, so this only
                // applies to the side docks.
                if s.dock != DockSide::Top {
                    let tf = seg_index(&[TileFlow::Horizontal, TileFlow::Vertical], s.tile_flow);
                    row(&mut rows, seg(y, Field::TileFlow, vec!["Horizontal", "Vertical"], tf), &mut y, "Line up", Some("How tiles sit in the dock"));
                }
                row(&mut rows, toggle(y, Field::TileNames, s.tile_names), &mut y, "Show names", Some("The box's name under its tile"));
                let tile = crate::boxwin::tile_size_dip(&s);
                let (lo, hi) = (crate::boxwin::TILE_MIN, crate::boxwin::TILE_MAX);
                let sl = Widget {
                    rect: rect(cx, y + (ROW_H - 24.0) / 2.0, CTRL_W - 54.0, 24.0),
                    ctl: Some(Ctl::Slider(Field::TileSize)),
                    kind: Kind::Slider { value: (tile - lo) / (hi - lo) },
                    scrolls: true,
                };
                row(&mut rows, sl, &mut y, "Tile size", None);
                rows.push(Widget {
                    rect: rect(cx + CTRL_W - 46.0, y - ROW_H - ROW_GAP, 46.0, ROW_H),
                    ctl: None,
                    kind: Kind::Text { text: format!("{}", tile.round()), sub: true },
                    scrolls: true,
                });

                header(&mut rows, &mut y, "Desktop");
                row(&mut rows, toggle(y, Field::HideIcons, s.hide_desktop_icons), &mut y, "Hide desktop icons", Some("Show only your boxes on the desktop"));
                row(&mut rows, toggle(y, Field::Startup, app::starts_with_windows()), &mut y, "Start with Windows", Some("Open GlassBoxes when you sign in"));
                header(&mut rows, &mut y, "Folders");
                rows.push(Widget { rect: rect(x0, y + 8.0, 150.0, 34.0), ctl: Some(Ctl::AddBox), kind: Kind::Button { text: "Add box".into() }, scrolls: true });
                rows.push(Widget {
                    rect: rect(x0 + 158.0, y + 8.0, 210.0, 34.0),
                    ctl: Some(Ctl::OpenRoot),
                    kind: Kind::Button { text: "Open GlassBoxes folder".into() },
                    scrolls: true,
                });
                y += 56.0;
                rows.push(Widget {
                    rect: rect(x0, y, cw, 22.0),
                    ctl: None,
                    kind: Kind::Text { text: "Settings are saved in %USERPROFILE%\\GlassBoxes\\.glassboxes".into(), sub: true },
                    scrolls: true,
                });
                y += 30.0;
            }
            Page::About => {
                // A button on the right of a row.
                let link = |y: f32, ctl: Ctl, t: &str| Widget {
                    rect: rect(cx + CTRL_W - 200.0, y + (ROW_H - 34.0) / 2.0, 200.0, 34.0),
                    ctl: Some(ctl),
                    kind: Kind::Button { text: t.into() },
                    scrolls: true,
                };
                let value = |y: f32, t: &str| Widget {
                    rect: rect(cx, y, CTRL_W, ROW_H),
                    ctl: None,
                    kind: Kind::Text { text: t.into(), sub: true },
                    scrolls: true,
                };
                header(&mut rows, &mut y, "GlassBoxes");
                row(&mut rows, value(y, &format!("Version {}", env!("CARGO_PKG_VERSION"))), &mut y, "GlassBoxes", Some("Glass boxes for your desktop"));
                header(&mut rows, &mut y, "Made by");
                row(&mut rows, value(y, ""), &mut y, AUTHOR, Some("Creator of GlassBoxes"));
                let gh = if AUTHOR_GITHUB.is_empty() { "Not set".to_string() } else { format!("github.com/{AUTHOR_GITHUB}") };
                row(&mut rows, link(y, Ctl::Link(0), &gh), &mut y, "GitHub", Some("Opens the profile in your browser"));
                let dc = if AUTHOR_DISCORD.is_empty() { "Not set" } else { AUTHOR_DISCORD };
                row(&mut rows, link(y, Ctl::Link(1), dc), &mut y, "Discord", Some("Click to copy the username"));
                header(&mut rows, &mut y, "Credits");
                row(&mut rows, link(y, Ctl::Link(2), "github.com/fursonek/smooth"), &mut y, "Inspired by Smooth", Some("By fursonek and the Smooth contributors"));
                row(&mut rows, value(y, "GPL-3.0"), &mut y, "Licence", Some("Free software: share and change it"));
            }
        }

        // Each row draws its own card, so no grouping is needed.
        let grouped = rows;

        // Turn segmented controls into one clickable widget per option.
        let mut expanded = Vec::new();
        for wdg in grouped {
            if let Kind::Seg { field, options, .. } = &wdg.kind {
                let n = options.len() as f32;
                let sw = (wdg.rect.right - wdg.rect.left) / n;
                for i in 0..options.len() {
                    expanded.push(Widget {
                        rect: rect(wdg.rect.left + i as f32 * sw, wdg.rect.top, sw, 32.0),
                        ctl: Some(Ctl::Seg(*field, i)),
                        kind: Kind::Text { text: String::new(), sub: false },
                        scrolls: true,
                    });
                }
            }
            expanded.push(wdg);
        }
        self.content_h = y - HEAD + 16.0;
        ws.extend(expanded);
        self.widgets = ws;
    }

    fn hit(&self, x: f32, y: f32) -> Option<Ctl> {
        for wdg in self.widgets.iter().rev() {
            let Some(ctl) = wdg.ctl else { continue };
            let yy = if wdg.scrolls {
                if y < HEAD {
                    continue;
                }
                y + self.scroll
            } else {
                y
            };
            if inside(&wdg.rect, x, yy) {
                return Some(ctl);
            }
        }
        None
    }

    fn kick(&mut self) {
        if !self.animating {
            self.animating = true;
            self.last = Instant::now();
            unsafe {
                SetTimer(Some(self.hwnd), 1, 8, None);
            }
        }
    }

    fn tick(&mut self) -> bool {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32().clamp(0.001, 0.05);
        self.last = now;
        let s = app::settings();
        let off = s.motion == Motion::Off;
        let k = if off { 1.0 } else { 1.0 - (-dt * 16.0 * s.speed.factor()).exp() };
        let mut busy = false;
        let mut step = |v: &mut f32, t: f32| {
            *v += (t - *v) * k;
            if (*v - t).abs() < 0.003 {
                *v = t;
            } else {
                busy = true;
            }
        };
        let ids: Vec<Ctl> = self.widgets.iter().filter_map(|w| w.ctl).collect();
        for id in ids {
            let t = if self.hover == Some(id) { 1.0 } else { 0.0 };
            let v = self.anim.entry(id).or_insert(0.0);
            step(v, t);
        }
        let mut targets = Vec::new();
        for w in &self.widgets {
            match (&w.kind, w.ctl) {
                (Kind::Toggle { on }, Some(Ctl::Toggle(f))) => targets.push((true, f, if *on { 1.0 } else { 0.0 })),
                (Kind::Seg { field, selected, .. }, _) => targets.push((false, *field, *selected as f32)),
                _ => {}
            }
        }
        for (is_knob, f, t) in targets {
            let map = if is_knob { &mut self.knob } else { &mut self.seg_pos };
            let v = map.entry(f).or_insert(t);
            step(v, t);
        }
        let (_, h) = self.size_dip();
        let max = (self.content_h - (h - HEAD)).max(0.0);
        self.scroll_to = self.scroll_to.clamp(0.0, max);
        let sk = if off { 1.0 } else { 1.0 - (-dt * 18.0).exp() };
        self.scroll += (self.scroll_to - self.scroll) * sk;
        if (self.scroll - self.scroll_to).abs() < 0.3 {
            self.scroll = self.scroll_to;
        } else {
            busy = true;
        }
        busy
    }

    fn render(&mut self) {
        self.build();
        let pal = app::pal();
        let Some(mut surf) = self.surf.take() else { return };
        surf.paint(self.dpi, |dc| unsafe { self.draw(dc, &pal) });
        self.surf = Some(surf);
    }

    unsafe fn draw(&self, dc: &ID2D1DeviceContext, pal: &Palette) {
        let g = gfx();
        let f = g.fonts();
        let br = &g.brush;
        let s = app::settings();
        let _ = &s;
        let rad = 8.0; // matches the rounded corners DWM gives the window
        let (w, h) = self.size_dip();
        let ink = pal.title;
        let sub = pal.sub;
        let acc = pal.accent;
        let surface_c = if pal.dark { rgba(1.0, 1.0, 1.0, 0.045) } else { rgba(1.0, 1.0, 1.0, 0.50) };
        // The same soft highlight the glass menus use.
        let hl = if pal.dark { rgba(1.0, 1.0, 1.0, 0.10) } else { rgba(0.0, 0.0, 0.0, 0.07) };
        let control_c = if pal.dark { rgba(1.0, 1.0, 1.0, 0.08) } else { rgba(0.0, 0.0, 0.0, 0.06) };
        let pill_c = if pal.dark { rgba(1.0, 1.0, 1.0, 0.20) } else { rgba(1.0, 1.0, 1.0, 0.95) };
        let set = |c: D2D1_COLOR_F| unsafe { br.SetColor(&c) };
        let text = |t: &str, fmt: &IDWriteTextFormat, r: D2D_RECT_F, c: D2D1_COLOR_F| unsafe {
            br.SetColor(&c);
            dc.DrawText(&wide(t), fmt, &r, br, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        };
        let a = |c: &Option<Ctl>| c.and_then(|c| self.anim.get(&c).copied()).unwrap_or(0.0);

        unsafe {
            // Panel: deep frosted glass, a little darker than the menus.
            let mut tint = pal.tint;
            tint.a = tint.a.max(if pal.dark { 0.72 } else { 0.66 });
            set(tint);
            dc.FillRoundedRectangle(&rrect(rect(0.0, 0.0, w, h), rad), br);

            // The app's mark and name at the top of the sidebar: four
            // rounded tiles, like boxes on a desktop.
            let (lx, ly, t) = (24.0, 26.0, 11.0);
            for (i, a) in [1.0f32, 0.75, 0.75, 1.0].iter().enumerate() {
                let (cx, cy) = (lx + (i % 2) as f32 * (t + 3.0), ly + (i / 2) as f32 * (t + 3.0));
                set(with_alpha(acc, *a));
                dc.FillRoundedRectangle(&rrect(rect(cx, cy, t, t), 3.5), br);
            }
            text("GlassBoxes", &f.ui_strong, rect(60.0, 20.0, NAV_W - 70.0, 22.0), ink);
            text(&format!("by {AUTHOR}"), &f.ui_sub, rect(60.0, 41.0, NAV_W - 70.0, 16.0), sub);
            set(pal.sep);
            dc.FillRectangle(&rect(NAV_W - 1.0, 0.0, 1.0, h), br);

            // The page's name as its title.
            let title = PAGES.iter().find(|(p, ..)| *p == self.page).map(|(_, n, _)| *n).unwrap_or("");
            text(title, &f.ui_big, rect(NAV_W + 28.0, 14.0, 400.0, 44.0), ink);

            // Fixed widgets first (nav, close), then the scrolling page.
            for pass in [false, true] {
                if pass {
                    dc.PushAxisAlignedClip(&rect(NAV_W, HEAD, w - NAV_W, h - HEAD), D2D1_ANTIALIAS_MODE_ALIASED);
                    dc.SetTransform(&windows_numerics::Matrix3x2::translation(0.0, -self.scroll));
                }
                for wd in self.widgets.iter().filter(|wd| wd.scrolls == pass) {
                    let r = wd.rect;
                    let hv = a(&wd.ctl);
                    match &wd.kind {
                        Kind::Close => {
                            set(with_alpha(hl, hl.a * hv));
                            dc.FillRoundedRectangle(&rrect(r, 6.0), br);
                            let (mx, my) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
                            draw_icon(dc, br, Icon::Quit, mx - 8.0, my - 8.0, with_alpha(ink, 0.8 + 0.2 * hv), 1.0);
                        }
                        Kind::Nav { text: t, icon, selected } => {
                            let k = if *selected { 1.0 } else { 0.6 * hv };
                            if k > 0.001 {
                                set(with_alpha(hl, hl.a * k * if *selected { 0.7 } else { 1.0 }));
                                dc.FillRoundedRectangle(&rrect(r, 10.0), br);
                            }
                            if *selected {
                                // The open page wears an accent outline.
                                set(acc);
                                dc.DrawRoundedRectangle(&rrect(rect(r.left + 1.0, r.top + 1.0, r.right - r.left - 2.0, r.bottom - r.top - 2.0), 9.0), br, 2.0, None);
                            }
                            let c = if *selected { ink } else { with_alpha(ink, 0.82 + 0.18 * hv) };
                            let my = (r.top + r.bottom) / 2.0;
                            draw_icon(dc, br, *icon, r.left + 14.0, my - 8.0, c, 1.0);
                            text(t, &f.ui, rect(r.left + 46.0, r.top, r.right - r.left - 50.0, r.bottom - r.top), c);
                        }
                        Kind::Header(t) => text(t, &f.ui_head, rect(r.left + 4.0, r.top + 4.0, 400.0, 24.0), sub),
                        Kind::Row { label, sub: sl, .. } => {
                            // Every setting sits on its own soft card.
                            set(surface_c);
                            dc.FillRoundedRectangle(&rrect(r, 10.0), br);
                            match sl {
                                Some(st) => {
                                    text(label, &f.ui, rect(r.left + 16.0, r.top + 8.0, 260.0, 22.0), ink);
                                    text(st, &f.ui_sub, rect(r.left + 16.0, r.top + 28.0, 260.0, 18.0), sub);
                                }
                                None => text(label, &f.ui, rect(r.left + 16.0, r.top, 260.0, ROW_H), ink),
                            }
                        }
                        Kind::Seg { field, options, .. } => {
                            set(control_c);
                            dc.FillRoundedRectangle(&rrect(r, 10.0), br);
                            let n = options.len() as f32;
                            let sw = (r.right - r.left) / n;
                            let pos = self.seg_pos.get(field).copied().unwrap_or(0.0);
                            let pr = rect(r.left + pos * sw + 2.0, r.top + 2.0, sw - 4.0, 28.0);
                            set(pill_c);
                            dc.FillRoundedRectangle(&rrect(pr, 8.0), br);
                            for (i, o) in options.iter().enumerate() {
                                let hv = self.anim.get(&Ctl::Seg(*field, i)).copied().unwrap_or(0.0);
                                let near = 1.0 - (pos - i as f32).abs().min(1.0);
                                let c = mix(with_alpha(ink, 0.70 + 0.2 * hv), ink, near);
                                text(o, &f.ui_center, rect(r.left + i as f32 * sw, r.top, sw, 32.0), c);
                            }
                        }
                        Kind::Toggle { .. } => {
                            let field = match wd.ctl {
                                Some(Ctl::Toggle(f)) => f,
                                _ => continue,
                            };
                            let k = self.knob.get(&field).copied().unwrap_or(0.0);
                            let track = mix(with_alpha(control_c, (control_c.a * 2.2).min(1.0)), acc, k);
                            set(track);
                            dc.FillRoundedRectangle(&rrect(r, 12.0), br);
                            let kx = r.left + 12.0 + k * 20.0;
                            set(rgba(0.0, 0.0, 0.0, 0.18));
                            dc.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: kx, Y: r.top + 12.5 }, radiusX: 9.0, radiusY: 9.0 }, br);
                            // White when off, dark on the accent when on.
                            set(mix(rgba(1.0, 1.0, 1.0, 1.0), rgba(0.07, 0.07, 0.09, 1.0), if pal.dark { k } else { 0.0 }));
                            let kr = 8.0 + hv * 1.0;
                            dc.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: kx, Y: r.top + 12.0 }, radiusX: kr, radiusY: kr }, br);
                        }
                        Kind::Slider { value } => {
                            let cy = (r.top + r.bottom) / 2.0;
                            let tw = r.right - r.left - 16.0;
                            let x = r.left + 8.0 + tw * value.clamp(0.0, 1.0);
                            set(with_alpha(control_c, (control_c.a * 2.0).min(1.0)));
                            dc.FillRoundedRectangle(&rrect(rect(r.left + 8.0, cy - 2.0, tw, 4.0), 2.0), br);
                            set(acc);
                            dc.FillRoundedRectangle(&rrect(rect(r.left + 8.0, cy - 2.0, x - r.left - 8.0, 4.0), 2.0), br);
                            set(rgba(0.0, 0.0, 0.0, 0.2));
                            dc.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: x, Y: cy + 0.6 }, radiusX: 9.0, radiusY: 9.0 }, br);
                            set(rgba(1.0, 1.0, 1.0, 1.0));
                            let kr = 8.0 + hv * 1.5;
                            dc.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: x, Y: cy }, radiusX: kr, radiusY: kr }, br);
                        }
                        Kind::Swatch { color, system, selected } => {
                            let c = D2D1_ELLIPSE {
                                point: Vector2 { X: (r.left + r.right) / 2.0, Y: (r.top + r.bottom) / 2.0 },
                                radiusX: (r.right - r.left) / 2.0 - 3.0 + hv,
                                radiusY: (r.right - r.left) / 2.0 - 3.0 + hv,
                            };
                            match (color, system) {
                                (Some(col), _) => {
                                    set(hex(*col, 1.0));
                                    dc.FillEllipse(&c, br);
                                }
                                (None, true) => {
                                    set(windows_accent());
                                    dc.FillEllipse(&c, br);
                                    set(rgba(1.0, 1.0, 1.0, 0.9));
                                    let d = D2D1_ELLIPSE { point: c.point, radiusX: 3.0, radiusY: 3.0 };
                                    dc.FillEllipse(&d, br);
                                }
                                (None, false) => {
                                    set(with_alpha(sub, 0.8));
                                    dc.DrawEllipse(&c, br, 1.4, None);
                                    let k = c.radiusX * 0.7;
                                    dc.DrawLine(
                                        Vector2 { X: c.point.X - k, Y: c.point.Y + k },
                                        Vector2 { X: c.point.X + k, Y: c.point.Y - k },
                                        br,
                                        1.4,
                                        None,
                                    );
                                }
                            }
                            if *selected {
                                set(ink);
                                let ring = D2D1_ELLIPSE {
                                    point: c.point,
                                    radiusX: (r.right - r.left) / 2.0 + 0.5,
                                    radiusY: (r.right - r.left) / 2.0 + 0.5,
                                };
                                dc.DrawEllipse(&ring, br, 2.0, None);
                            }
                        }
                        Kind::Button { text: t } => {
                            set(with_alpha(control_c, control_c.a * 1.3));
                            dc.FillRoundedRectangle(&rrect(r, 8.0), br);
                            set(with_alpha(hl, hl.a * hv));
                            dc.FillRoundedRectangle(&rrect(r, 8.0), br);
                            text(t, &f.ui_center, r, ink);
                        }
                        Kind::Field { text: t } => {
                            let editing = matches!((&self.editing, wd.ctl), (Some((e, _)), Some(Ctl::BoxName(i))) if *e == i);
                            set(with_alpha(control_c, control_c.a * (1.0 + 0.8 * hv)));
                            dc.FillRoundedRectangle(&rrect(r, 8.0), br);
                            if editing {
                                set(acc);
                                dc.DrawRoundedRectangle(&rrect(r, 8.0), br, 1.6, None);
                            }
                            let tr = rect(r.left + 12.0, r.top, r.right - r.left - 24.0, r.bottom - r.top);
                            text(t, &f.ui, tr, ink);
                            if editing {
                                // Caret after the text.
                                if let Ok(lay) = g.dw.CreateTextLayout(&wide(t), &f.ui, 1000.0, 32.0) {
                                    let mut m = DWRITE_TEXT_METRICS::default();
                                    let _ = lay.GetMetrics(&mut m);
                                    let cx = (tr.left + m.widthIncludingTrailingWhitespace + 1.0).min(tr.right);
                                    set(acc);
                                    dc.FillRectangle(&rect(cx, r.top + 8.0, 1.5, 16.0), br);
                                }
                            }
                        }
                        Kind::Card => {
                            set(surface_c);
                            dc.FillRoundedRectangle(&rrect(r, 8.0), br);
                        }
                        Kind::Text { text: t, sub: is_sub } => {
                            if !t.is_empty() {
                                let fmt = if *is_sub { &f.ui_sub } else { &f.ui };
                                text(t, fmt, r, if *is_sub { sub } else { ink });
                            }
                        }
                    }
                }
                if pass {
                    dc.SetTransform(&windows_numerics::Matrix3x2::identity());
                    dc.PopAxisAlignedClip();
                }
            }

            // Edge.
            set(pal.border);
            dc.DrawRoundedRectangle(&rrect(rect(0.5, 0.5, w - 1.0, h - 1.0), (rad - 0.5).max(0.0)), br, 1.0, None);
        }
    }

    fn slider_value(&self, field: Field, x: f32) -> f32 {
        for wd in &self.widgets {
            if wd.ctl == Some(Ctl::Slider(field)) {
                let r = wd.rect;
                return ((x - r.left - 8.0) / (r.right - r.left - 16.0)).clamp(0.0, 1.0);
            }
        }
        0.0
    }

    fn commit_edit(&mut self) {
        if let Some((i, t)) = self.editing.take() {
            app::set_box_title(i, t);
        }
    }

    fn click(&mut self, ctl: Ctl, x: f32) {
        if !matches!(ctl, Ctl::BoxName(_)) {
            self.commit_edit();
        }
        match ctl {
            Ctl::Close => unsafe {
                let _ = DestroyWindow(self.hwnd);
                return;
            },
            Ctl::Nav(p) => {
                self.page = p;
                self.scroll = 0.0;
                self.scroll_to = 0.0;
                self.seg_pos.clear();
                self.knob.clear();
            }
            Ctl::Seg(field, i) => apply_seg(field, i),
            Ctl::Toggle(field) => apply_toggle(field),
            Ctl::Slider(field) => {
                self.dragging = Some(field);
                unsafe {
                    SetCapture(self.hwnd);
                }
                let v = self.slider_value(field, x);
                set_slider(field, v);
            }
            Ctl::Swatch(_, c) => app::update(|s| s.accent = c),
            Ctl::AddBox => app::add_new_box(),
            Ctl::OpenRoot => app::open_root(self.hwnd),
            Ctl::BoxName(i) => {
                if self.editing.as_ref().map(|(e, _)| *e) != Some(i) {
                    self.commit_edit();
                    let name = app::box_list().get(i).map(|b| b.title.clone()).unwrap_or_default();
                    self.editing = Some((i, name));
                }
            }
            Ctl::BoxColor(i, c) => app::set_box_color(i, c),
            Ctl::BoxRoll(i) => app::toggle_box_roll(i),
            Ctl::BoxOpen(i) => app::open_box_folder(i, self.hwnd),
            Ctl::BoxRemove(i) => app::remove_box(i),
            Ctl::Link(0) if !AUTHOR_GITHUB.is_empty() => crate::shell::open_url(self.hwnd, &format!("https://github.com/{AUTHOR_GITHUB}")),
            Ctl::Link(1) if !AUTHOR_DISCORD.is_empty() => set_clipboard(self.hwnd, AUTHOR_DISCORD),
            Ctl::Link(2) => crate::shell::open_url(self.hwnd, "https://github.com/fursonek/smooth"),
            Ctl::Link(_) => {}
        }
        self.kick();
        self.render();
    }
}

/// Puts text on the clipboard.
fn set_clipboard(hwnd: HWND, t: &str) {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    let w = wide(t);
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
            let p = GlobalLock(g) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                let _ = GlobalUnlock(g);
                let _ = SetClipboardData(13, Some(HANDLE(g.0))); // CF_UNICODETEXT
            }
        }
        let _ = CloseClipboard();
    }
}

fn set_slider(field: Field, v: f32) {
    match field {
        Field::Tint => app::update(|s| s.tint = (v * 0.95 * 100.0).round() / 100.0),
        Field::IconPx => {
            let (lo, hi) = (crate::boxwin::ICON_MIN, crate::boxwin::ICON_MAX);
            // Steps of 2 so dragging doesn't reload icons on every pixel.
            app::update(|s| s.icon_px = ((lo + v * (hi - lo)) / 2.0).round() * 2.0)
        }
        Field::TileSize => {
            let (lo, hi) = (crate::boxwin::TILE_MIN, crate::boxwin::TILE_MAX);
            app::update(|s| s.tile_size = ((lo + v * (hi - lo)) / 2.0).round() * 2.0)
        }
        Field::TileRound => app::update(|s| s.tile_round = (v * 20.0).round() / 20.0),
        Field::DockRound => app::update(|s| {
            let v = (v * 20.0).round() / 20.0;
            if s.dock == crate::config::DockSide::Top {
                s.dock_round = v
            } else {
                s.box_round = v
            }
        }),
        Field::DockWidth => {
            let (lo, hi) = (crate::dock::MIN_W, crate::dock::MAX_W);
            app::update(|s| s.dock_width = (lo + v * (hi - lo)).round())
        }
        _ => {}
    }
}

fn apply_seg(field: Field, i: usize) {
    match field {
        Field::TopHide => app::update(|s| s.top_autohide = i == 1),
        Field::PillIcons => app::update(|s| s.pill_icons = i as u8 + 1),
        Field::TileFlow => app::update(|s| s.tile_flow = [TileFlow::Horizontal, TileFlow::Vertical][i]),
        Field::Dock => app::update(|s| s.dock = [DockSide::Off, DockSide::Left, DockSide::Right, DockSide::Both, DockSide::Top][i]),
        Field::Theme => app::set_theme([ThemeMode::Auto, ThemeMode::Dark, ThemeMode::Light][i]),
        Field::Glass => app::update(|s| s.glass = [Glass::Acrylic, Glass::Blur, Glass::Clear, Glass::Solid][i]),
        Field::Corners => app::update(|s| s.corners = [Corners::Round, Corners::Small, Corners::Square][i]),
        Field::Motion => app::update(|s| s.motion = [Motion::Springy, Motion::Smooth, Motion::Off][i]),
        Field::Speed => app::update(|s| s.speed = [Speed::Slow, Speed::Normal, Speed::Fast][i]),
        Field::TextSize => app::update(|s| s.text_size = [TextSize::Small, TextSize::Normal, TextSize::Large][i]),
        Field::Font => app::update(|s| s.font = [Font::Segoe, Font::Classic, Font::Rounded, Font::Mono][i]),
        Field::Labels => app::update(|s| s.label_lines = i as u8),
        Field::Open => app::update(|s| s.single_click = i == 1),
        Field::TitleClick => app::update(|s| s.title_click = [TitleClick::RollUp, TitleClick::OpenFolder][i]),
        Field::TitleClicks => app::update(|s| s.title_single = i == 1),
        Field::Sort => app::update(|s| s.sort = [SortBy::Name, SortBy::Type, SortBy::Modified, SortBy::Size][i]),
        _ => {}
    }
}

fn apply_toggle(field: Field) {
    match field {
        Field::Count => app::update(|s| s.show_count = !s.show_count),
        Field::FoldersFirst => app::update(|s| s.folders_first = !s.folders_first),
        Field::Hidden => app::update(|s| s.show_hidden = !s.show_hidden),
        Field::Snap => app::update(|s| s.snap = !s.snap),
        Field::Lock => app::update(|s| s.lock = !s.lock),
        Field::HideIcons => app::update(|s| s.hide_desktop_icons = !s.hide_desktop_icons),
        Field::Startup => app::toggle_startup(),
        Field::DockPanel => app::update(|s| s.dock_panel = !s.dock_panel),
        Field::TileNames => app::update(|s| s.tile_names = !s.tile_names),
        Field::Fit => app::update(|s| s.fit_boxes = !s.fit_boxes),
        _ => {}
    }
}

fn lo(l: isize) -> i32 {
    (l & 0xffff) as i16 as i32
}
fn hi(l: isize) -> i32 {
    ((l >> 16) & 0xffff) as i16 as i32
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWin;
        if p.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let s = &mut *p;
        let dip = |l: isize| (lo(l) as f32 / s.scale(), hi(l) as f32 / s.scale());
        match msg {
            WM_TIMER => {
                let busy = s.tick();
                s.render();
                if !busy {
                    let _ = KillTimer(Some(hwnd), 1);
                    s.animating = false;
                }
                LRESULT(0)
            }
            WM_SIZE => {
                if let Some(sf) = s.surf.as_mut() {
                    sf.resize(hwnd);
                }
                s.render();
                LRESULT(0)
            }
            WM_DPICHANGED => {
                s.dpi = (wp.0 & 0xffff) as u32;
                if let Some(sf) = s.surf.as_mut() {
                    sf.forget_target();
                }
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = dip(lp.0);
                let mut cur = POINT::default();
                let _ = GetCursorPos(&mut cur);
                if let Some((start, r)) = s.moving {
                    let _ = SetWindowPos(hwnd, None, r.left + cur.x - start.x, r.top + cur.y - start.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
                } else if let Some(field) = s.dragging {
                    let v = s.slider_value(field, x);
                    set_slider(field, v);
                    s.render();
                } else {
                    let h = s.hit(x, y);
                    if h != s.hover {
                        s.hover = h;
                        s.kick();
                    }
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                LRESULT(0)
            }
            0x02A3 => {
                // WM_MOUSELEAVE
                s.hover = None;
                s.kick();
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = dip(lp.0);
                match s.hit(x, y) {
                    Some(ctl) => s.click(ctl, x),
                    None => {
                        s.commit_edit();
                        if y < HEAD {
                            let mut cur = POINT::default();
                            let _ = GetCursorPos(&mut cur);
                            let mut r = RECT::default();
                            let _ = GetWindowRect(hwnd, &mut r);
                            s.moving = Some((cur, r));
                            SetCapture(hwnd);
                        }
                        s.render();
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if s.dragging.take().is_some() || s.moving.take().is_some() {
                    let _ = ReleaseCapture();
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = hi(wp.0 as isize) as f32 / 120.0;
                s.scroll_to -= delta * 60.0;
                s.kick();
                LRESULT(0)
            }
            WM_CHAR => {
                let c = wp.0 as u32;
                if let Some((_, t)) = s.editing.as_mut() {
                    match c {
                        8 => {
                            t.pop();
                        }
                        13 => s.commit_edit(),
                        27 => s.editing = None,
                        1 => t.clear(), // Ctrl+A: start over
                        c if c >= 32 => {
                            if let Some(ch) = char::from_u32(c) {
                                if t.chars().count() < 60 {
                                    t.push(ch);
                                }
                            }
                        }
                        _ => {}
                    }
                    s.render();
                } else if c == 27 {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xffff) as u32 == WA_INACTIVE {
                    s.commit_edit();
                    s.render();
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                s.commit_edit();
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                WIN.with(|w| w.set(std::ptr::null_mut()));
                drop(Box::from_raw(p));
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}


/// Draws every settings page to BMP files in `dir`, without opening a
/// window. Used to check the layout: `GlassBoxes.exe --snapshot <dir>`.
pub fn snapshot(dir: &std::path::Path, tag: &str) -> Result<()> {
    let g = gfx();
    let dpi = 144u32;
    let k = dpi as f32 / 96.0;
    let size = D2D_SIZE_U { width: (W * k) as u32, height: (H * k) as u32 };
    let fmt = D2D1_PIXEL_FORMAT {
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
    };
    let props = |opts| D2D1_BITMAP_PROPERTIES1 { pixelFormat: fmt, dpiX: dpi as f32, dpiY: dpi as f32, bitmapOptions: opts, ..Default::default() };
    let mut win = SettingsWin {
        hwnd: HWND::default(),
        surf: None,
        dpi,
        page: Page::Look,
        widgets: Vec::new(),
        hover: None,
        anim: HashMap::new(),
        knob: HashMap::new(),
        seg_pos: HashMap::new(),
        scroll: 0.0,
        scroll_to: 0.0,
        content_h: 0.0,
        dragging: None,
        moving: None,
        editing: None,
        animating: false,
        last: Instant::now(),
        fixed: Some((W, H)),
    };
    let pal = app::pal();
    unsafe {
        let target = g.dc.CreateBitmap(size, None, 0, &props(D2D1_BITMAP_OPTIONS_TARGET))?;
        let cpu = g.dc.CreateBitmap(size, None, 0, &props(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW))?;
        for (page, name, _) in PAGES {
            win.page = page;
            win.build();
            win.tick(); // settle switches and segment pills
            win.knob.clear();
            win.seg_pos.clear();
            for _ in 0..200 {
                win.last = Instant::now() - std::time::Duration::from_millis(50);
                if !win.tick() {
                    break;
                }
            }
            win.build();
            g.dc.SetTarget(&target);
            g.dc.SetDpi(dpi as f32, dpi as f32);
            g.dc.BeginDraw();
            // Stand-in for the blurred wallpaper.
            let back = if pal.dark { rgba(0.16, 0.20, 0.30, 1.0) } else { rgba(0.72, 0.78, 0.86, 1.0) };
            g.dc.Clear(Some(&back));
            win.draw(&g.dc, &pal);
            g.dc.EndDraw(None, None)?;
            g.dc.SetTarget(None);
            cpu.CopyFromBitmap(None, &target, None)?;
            let m = cpu.Map(D2D1_MAP_OPTIONS_READ)?;
            let (w, h) = (size.width as usize, size.height as usize);
            let mut px = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                let line = std::slice::from_raw_parts(m.bits.add(row * m.pitch as usize), w * 4);
                px.extend_from_slice(line);
            }
            cpu.Unmap()?;
            let file = dir.join(format!("{tag}-{}.bmp", name.split(' ').next().unwrap_or(name).to_lowercase()));
            write_bmp(&file, w as u32, h as u32, &px);
        }
    }
    Ok(())
}

fn write_bmp(path: &std::path::Path, w: u32, h: u32, bgra: &[u8]) {
    let mut out = Vec::with_capacity(54 + bgra.len());
    let size = 54 + bgra.len() as u32;
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes()); // top-down
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);
    out.extend_from_slice(bgra);
    let _ = std::fs::write(path, out);
}

/// Draws something into an off-screen bitmap and saves it as a BMP file.
pub fn offscreen(path: &std::path::Path, w: f32, h: f32, back: D2D1_COLOR_F, draw: impl FnOnce(&ID2D1DeviceContext)) -> Result<()> {
    let g = gfx();
    let dpi = 144u32;
    let k = dpi as f32 / 96.0;
    let size = D2D_SIZE_U { width: (w * k).ceil() as u32, height: (h * k).ceil() as u32 };
    let fmt = D2D1_PIXEL_FORMAT {
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
    };
    let props = |opts| D2D1_BITMAP_PROPERTIES1 { pixelFormat: fmt, dpiX: dpi as f32, dpiY: dpi as f32, bitmapOptions: opts, ..Default::default() };
    unsafe {
        let target = g.dc.CreateBitmap(size, None, 0, &props(D2D1_BITMAP_OPTIONS_TARGET))?;
        let cpu = g.dc.CreateBitmap(size, None, 0, &props(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW))?;
        g.dc.SetTarget(&target);
        g.dc.SetDpi(dpi as f32, dpi as f32);
        g.dc.BeginDraw();
        g.dc.Clear(Some(&back));
        draw(&g.dc);
        g.dc.EndDraw(None, None)?;
        g.dc.SetTarget(None);
        cpu.CopyFromBitmap(None, &target, None)?;
        let m = cpu.Map(D2D1_MAP_OPTIONS_READ)?;
        let (pw, ph) = (size.width as usize, size.height as usize);
        let mut px = Vec::with_capacity(pw * ph * 4);
        for row in 0..ph {
            px.extend_from_slice(std::slice::from_raw_parts(m.bits.add(row * m.pitch as usize), pw * 4));
        }
        cpu.Unmap()?;
        write_bmp(path, size.width, size.height, &px);
    }
    Ok(())
}

/// The settings window always uses the menus' frosted glass and round
/// corners, whatever the boxes are set to.
fn apply_panel_glass(hwnd: HWND) {
    let mut s = app::settings();
    s.glass = Glass::Acrylic;
    s.corners = Corners::Round;
    surface::apply_glass(hwnd, &app::pal(), &s);
}

/// Moves the settings window (if open) to a freshly made graphics device.
pub fn rebuild_graphics() {
    let p = WIN.with(|w| w.get());
    if !p.is_null() {
        unsafe {
            let s = &mut *p;
            s.surf = None;
            s.surf = Surface::new(s.hwnd).ok();
            s.animating = false;
            s.render();
        }
    }
}
