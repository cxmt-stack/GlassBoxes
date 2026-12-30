//! App-wide state: the boxes, theme and settings, menus, tray icon, saving.

use std::cell::RefCell;
use std::path::PathBuf;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::boxwin::{self, BoxWin};
use crate::config::{self, BoxCfg, Config, DockSide, Settings, ThemeMode, TileFlow};
use crate::settings as ui;
use crate::shell::wide;
use crate::theme::{self, Palette, SWATCHES};
use crate::menu::{self, Icon, Item};
use crate::{desktop, dock, gfx};

pub const CMD_OPEN_FOLDER: u32 = 0x8001;
pub const CMD_ADD: u32 = 0x8002;
pub const CMD_REMOVE: u32 = 0x8003;
pub const CMD_OPEN_ROOT: u32 = 0x8004;
pub const CMD_SETTINGS: u32 = 0x8005;
pub const CMD_RENAME: u32 = 0x8006;
pub const CMD_ROLL: u32 = 0x8007;
pub const CMD_RESET_ORDER: u32 = 0x8008;
pub const CMD_THEME_AUTO: u32 = 0x8010;
pub const CMD_THEME_DARK: u32 = 0x8011;
pub const CMD_THEME_LIGHT: u32 = 0x8012;
pub const CMD_LOCK: u32 = 0x8013;
pub const CMD_STARTUP: u32 = 0x8020;
pub const CMD_DOCK_OFF: u32 = 0x8030;
pub const CMD_DOCK_LEFT: u32 = 0x8031;
pub const CMD_DOCK_RIGHT: u32 = 0x8032;
pub const CMD_DOCK_BOX: u32 = 0x8033;
pub const CMD_DOCK_BOTH: u32 = 0x8034;
pub const CMD_DOCK_TOP: u32 = 0x8035;
/// Icons in the top pill for one box: + 0 = the default, + 1..=4.
pub const CMD_PILL_ICONS: u32 = 0x8050;
pub const CMD_COLOR_NONE: u32 = 0x8040; // + 1..=9 for the swatches
pub const CMD_EXIT: u32 = 0x8099;

const WM_APP_TRAY: u32 = WM_APP + 50;
const WM_APP_RESET: u32 = WM_APP + 51;
const TIMER_HEALTH: usize = 1;
const TIMER_RETRY: usize = 2;
const TIMER_TOP: usize = 3;

struct State {
    mode: ThemeMode,
    settings: Settings,
    pal: Palette,
    boxes: Vec<*mut BoxWin>,
    ctl: HWND,
    taskbar_created: u32,
    quitting: bool,
    reset_pending: bool,
    /// Boxes shown on the settings page in `--snapshot` mode.
    preview: Vec<BoxCfg>,
    /// A box being dragged over a dock: its window, which dock, the slot
    /// it would drop into (among the other boxes there) and its height.
    dock_drag: Option<(HWND, DockSide, usize, i32)>,
    /// How hidden the top pill is: 0 = showing, 1 = slid out of sight.
    top_hide: f32,
    /// When the pointer left the pill, for auto-hide's short delay.
    top_away: Option<std::time::Instant>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(s.borrow_mut().as_mut().expect("app state")))
}

pub fn pal() -> Palette {
    with(|s| s.pal)
}

pub fn settings() -> Settings {
    with(|s| s.settings)
}

pub fn theme_mode() -> ThemeMode {
    with(|s| s.mode)
}

fn boxes() -> Vec<*mut BoxWin> {
    with(|s| s.boxes.clone())
}

fn nth(i: usize) -> Option<&'static mut BoxWin> {
    boxes().get(i).map(|&b| unsafe { &mut *b })
}

/// A box as the settings window lists it.
pub struct BoxInfo {
    pub title: String,
    pub folder: PathBuf,
    pub color: Option<u32>,
    pub collapsed: bool,
}

pub fn box_list() -> Vec<BoxInfo> {
    let preview = with(|s| s.preview.clone());
    if !preview.is_empty() {
        return preview
            .into_iter()
            .map(|b| BoxInfo {
                title: b.title.clone().unwrap_or_else(|| b.folder.file_name().unwrap_or_default().to_string_lossy().into_owned()),
                folder: b.folder,
                color: b.color,
                collapsed: b.collapsed,
            })
            .collect();
    }
    boxes()
        .into_iter()
        .map(|b| unsafe {
            BoxInfo {
                title: (*b).display_title(),
                folder: (*b).folder.clone(),
                color: (*b).color,
                collapsed: (*b).collapsed,
            }
        })
        .collect()
}

pub fn other_rects(me: HWND) -> Vec<RECT> {
    boxes()
        .into_iter()
        .filter_map(|b| unsafe { ((*b).hwnd != me).then(|| (*b).window_rect()) })
        .collect()
}

pub fn forget(hwnd: HWND) {
    with(|s| s.boxes.retain(|&b| unsafe { (*b).hwnd } != hwnd));
}

pub fn save() {
    let (mode, settings, quitting) = with(|s| (s.mode, s.settings, s.quitting));
    if quitting {
        return;
    }
    let boxes = boxes().into_iter().map(|b| unsafe { (*b).cfg() }).collect();
    config::save(&Config { theme: mode, settings, boxes });
}

/// Changes settings, applies them to every box at once, and saves.
pub fn update(f: impl FnOnce(&mut Settings)) {
    let (old, new, mode) = with(|s| {
        let old = s.settings;
        f(&mut s.settings);
        s.pal = theme::palette(s.mode, &s.settings);
        (old, s.settings, s.mode)
    });
    let _ = mode;
    if old == new {
        return;
    }
    if old.font != new.font || old.text_size != new.text_size {
        gfx::gfx().set_font(new.font, new.text_size);
    }
    if old.hide_desktop_icons != new.hide_desktop_icons {
        desktop::set_icons_visible(!new.hide_desktop_icons);
    }
    if old.dock != new.dock {
        // Turning the dock on gathers every box into it; turning it off
        // leaves them where they are, free to move again.
        let on = new.dock != DockSide::Off;
        if old.dock == DockSide::Off || !on {
            for b in boxes() {
                unsafe { (*b).set_docked(on) };
            }
        }
        if new.dock == DockSide::Both {
            split_between_docks(old.dock);
        }
    }
    for b in boxes() {
        unsafe { (*b).apply_settings() };
    }
    dock::sync();
    reflow(false);
    save();
}

// ---- the side dock ----

/// Going to docks on both edges: from free boxes, each goes to the side
/// of the screen it's on; from a single dock, the column is split in half.
fn split_between_docks(old: DockSide) {
    let list = boxes();
    let mid = {
        let l = dock::panel_rect(DockSide::Left);
        let r = dock::panel_rect(DockSide::Right);
        (l.left + r.right) / 2
    };
    if old == DockSide::Off {
        for &b in &list {
            let r = unsafe { (*b).window_rect() };
            unsafe { (*b).dock_right = (r.left + r.right) / 2 > mid };
        }
    }
    let rights = list.iter().filter(|&&b| unsafe { (*b).dock_right }).count();
    if old != DockSide::Off || rights == 0 || rights == list.len() {
        let half = list.len().div_ceil(2);
        for (i, &b) in list.iter().enumerate() {
            unsafe { (*b).dock_right = i >= half };
        }
    }
}

/// One place in a dock's layout: a box (or the gap kept for one being
/// dragged in, `None`) and its rectangle.
/// A tile's width: square, so its side (the gap kept while dragging
/// one in uses the first box's tile size, which is the same for all).
fn tile_w(b: Option<*mut BoxWin>) -> i32 {
    b.or_else(|| boxes().first().copied()).map(|b| unsafe { (*b).tile_px() }).unwrap_or(72)
}

struct Slot {
    b: Option<*mut BoxWin>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Flows a dock's boxes like a phone's home screen: rolled-up boxes are
/// tiles that sit side by side in rows, and an open box takes a whole row.
/// `skip` leaves one box out; `gap` keeps room at slot `at` for a box of
/// that kind (tile or not) and height.
fn dock_layout(side: DockSide, skip: Option<HWND>, gap: Option<(usize, bool, i32)>) -> Vec<Slot> {
    if side == DockSide::Top {
        return top_layout(skip, gap.map(|g| g.0));
    }
    let pr = dock::panel_rect(side);
    let sc = dock::scale();
    let pad = (dock::PAD * sc).round() as i32;
    let sp = (dock::GAP * sc).round() as i32;
    let (left, right) = (pr.left + pad, pr.right - pad);
    let vertical = settings().tile_flow == TileFlow::Vertical;
    let mut items: Vec<(Option<*mut BoxWin>, bool, i32)> = boxes()
        .into_iter()
        .filter(|&b| unsafe { (*b).docked && (*b).dock_side() == side && Some((*b).hwnd) != skip })
        .map(|b| unsafe { (Some(b), (*b).is_tile(), (*b).stack_h()) })
        .collect();
    if let Some((at, tile, h)) = gap {
        items.insert(at.min(items.len()), (None, tile, h));
    }
    let mut out = Vec::new();
    let (mut x, mut y, mut row_h) = (left, pr.top + pad, 0);
    for (b, tile, h) in items {
        if tile && vertical {
            // One per line, against the dock's outer edge. `h` includes the
            // name under the tile; the tile itself is square.
            let tw = tile_w(b);
            if x > left {
                (x, y, row_h) = (left, y + row_h + sp, 0);
            }
            let tx = if side == DockSide::Right { right - tw } else { left };
            out.push(Slot { b, x: tx, y, w: tw, h });
            y += h + sp;
        } else if tile {
            let tw = tile_w(b);
            if x > left && x + tw > right {
                (x, y, row_h) = (left, y + row_h + sp, 0);
            }
            out.push(Slot { b, x, y, w: tw, h });
            x += tw + sp;
            row_h = row_h.max(h);
        } else {
            if x > left {
                (x, y, row_h) = (left, y + row_h + sp, 0);
            }
            out.push(Slot { b, x: left, y, w: right - left, h });
            y += h + sp;
        }
    }
    out
}

/// Size of the top row in pixels: every tile side by side (plus room for
/// one being dragged in), and the tallest tile with its name.
pub fn top_row_size() -> (i32, i32) {
    let drag = with(|s| s.dock_drag);
    let list: Vec<*mut BoxWin> =
        boxes().into_iter().filter(|&b| unsafe { (*b).docked && (*b).dock_side() == DockSide::Top }).collect();
    let mut n = list.len();
    if let Some((h, side, ..)) = drag {
        let docked_here = list.iter().any(|&b| unsafe { (*b).hwnd } == h);
        if side == DockSide::Top && !docked_here {
            n += 1;
        }
    }
    let (sw, sh) = top_section();
    let mut w: i32 = list.iter().map(|&b| pill_w(b)).sum();
    if n > list.len() {
        w += drag_w().unwrap_or(sw);
    }
    (w.max(sw), sh)
}

/// Width of a box's section in the top pill, in pixels (boxes can show
/// different numbers of icons).
fn pill_w(b: *mut BoxWin) -> i32 {
    unsafe { (*b).section_size((*b).pill_count()).0 }
}

/// Width of the gap left for the box being dragged into the top pill.
fn drag_w() -> Option<i32> {
    let h = with(|s| s.dock_drag).map(|d| d.0)?;
    boxes().into_iter().find(|&b| unsafe { (*b).hwnd } == h).map(pill_w)
}

/// A section of the top pill, in pixels (every box's is the same size).
fn top_section() -> (i32, i32) {
    let b = boxes().into_iter().find(|&b| unsafe { (*b).pill_mode() }).or_else(|| boxes().first().copied());
    b.map(|b| unsafe {
        if (*b).pill_mode() || settings().dock == DockSide::Top {
            (*b).section_size(settings().pill_icons.clamp(1, crate::boxwin::PILL_MAX) as usize)
        } else {
            let t = (*b).tile_px();
            (t, t)
        }
    })
    .unwrap_or((180, 44))
}

/// The top row: tiles side by side, centred. An open box drops down from
/// its tile like a menu, centred under it and kept on the screen; the
/// other tiles stay where they are.
fn top_layout(skip: Option<HWND>, gap_at: Option<usize>) -> Vec<Slot> {
    let pr = dock::panel_rect(DockSide::Top);
    let wa = dock::work_area();
    let sc = dock::scale();
    let sp = (dock::GAP * sc).round() as i32;
    let m = (dock::MARGIN * sc).round() as i32;
    let bw = (settings().dock_width.clamp(dock::MIN_W, dock::MAX_W) * sc).round() as i32;
    let (sw, sh) = top_section();
    let pad = dock::top_pad(sh);
    let mut items: Vec<Option<*mut BoxWin>> = boxes()
        .into_iter()
        .filter(|&b| unsafe { (*b).docked && (*b).dock_side() == DockSide::Top && Some((*b).hwnd) != skip })
        .map(Some)
        .collect();
    if let Some(at) = gap_at {
        items.insert(at.min(items.len()), None);
    }
    let mut x = pr.left + pad;
    let mut out = Vec::new();
    let gap_w = drag_w().unwrap_or(sw);
    for b in items {
        let sw = b.map(pill_w).unwrap_or(gap_w);
        let open = b.is_some_and(|b| unsafe { !(*b).is_tile() });
        if open {
            // Drops down below the pill, centred under its section.
            let cx = x + sw / 2;
            let left = (cx - bw / 2).clamp(wa.left + m, (wa.right - m - bw).max(wa.left + m));
            let h = b.map(|b| unsafe { (*b).stack_h() }).unwrap_or(sh);
            // Below the names under the pill, if they're shown.
            let names = b.map(|b| unsafe { (*b).tile_h() - (*b).closed_size().1 }).unwrap_or(0);
            out.push(Slot { b, x: left, y: pr.bottom + names + sp, w: bw, h });
        } else {
            out.push(Slot { b, x, y: pr.top, w: sw, h: sh });
        }
        x += sw;
    }
    out
}

/// The open box's section in the top pill: (screen x, width).
pub fn top_open_slot() -> Option<(i32, i32)> {
    if settings().dock != DockSide::Top {
        return None;
    }
    let pr = dock::panel_rect(DockSide::Top);
    let (_, sh) = top_section();
    let mut x = pr.left + dock::top_pad(sh);
    for b in boxes() {
        unsafe {
            if !(*b).docked || (*b).dock_side() != DockSide::Top {
                continue;
            }
            if !(*b).is_tile() {
                return Some((x, pill_w(b)));
            }
        }
        x += pill_w(b);
    }
    None
}

/// A click on the pill's background closes the open drop-down.
pub fn top_pill_click() {
    for b in boxes() {
        unsafe {
            if (*b).docked && !(*b).is_tile() && (*b).dock_side() == DockSide::Top {
                (*b).toggle_collapse();
            }
        }
    }
}

/// How far the top pill is slid up, in pixels (auto-hide).
pub fn top_hide_offset() -> i32 {
    let hide = STATE.with(|s| s.try_borrow().ok().and_then(|s| s.as_ref().map(|s| s.top_hide)).unwrap_or(0.0));
    if hide <= 0.0 {
        return 0;
    }
    let sc = dock::scale();
    let (_, sh) = top_section();
    let names = boxes().first().map(|&b| unsafe { (*b).tile_h() - (*b).closed_size().1 }).unwrap_or(0);
    let travel = sh + names + (dock::MARGIN * sc) as i32 + (8.0 * sc) as i32;
    (travel as f32 * hide).round() as i32
}

/// Auto-hide for the top pill: slides it out of sight a moment after the
/// pointer leaves, and back when the pointer reaches the top of the screen.
/// It stays while a box is open.
fn top_hide_tick() {
    let s = settings();
    let hide = with(|st| st.top_hide);
    if s.dock != DockSide::Top || !s.top_autohide {
        if hide != 0.0 {
            with(|st| (st.top_hide, st.top_away) = (0.0, None));
            reflow(true);
        }
        return;
    }
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let wa = dock::work_area();
    let pr = dock::panel_rect(DockSide::Top);
    let sc = dock::scale();
    let any_open = boxes().into_iter().any(|b| unsafe { (*b).docked && !(*b).is_tile() && (*b).dock_side() == DockSide::Top });
    let reach = (60.0 * sc) as i32;
    let at_edge = pt.y <= wa.top + (3.0 * sc) as i32 && pt.x >= pr.left - reach && pt.x <= pr.right + reach;
    // Over the pill or the names under it, while it's out.
    let names = boxes().first().map(|&b| unsafe { (*b).tile_h() - (*b).closed_size().1 }).unwrap_or(0);
    let over = hide < 0.99
        && pt.x >= pr.left - reach / 2
        && pt.x <= pr.right + reach / 2
        && pt.y >= wa.top
        && pt.y <= pr.bottom + names + (16.0 * sc) as i32;
    let now = std::time::Instant::now();
    let target = if any_open || at_edge || over {
        with(|st| st.top_away = None);
        0.0
    } else {
        let away = with(|st| *st.top_away.get_or_insert(now));
        if now.duration_since(away).as_millis() > 650 { 1.0 } else { 0.0 }
    };
    if (hide - target).abs() < 0.001 {
        return;
    }
    let k = if s.motion == config::Motion::Off { 1.0 } else { (0.22 * s.speed.factor()).min(1.0) };
    let mut next = hide + (target - hide) * k;
    if (next - target).abs() < 0.01 {
        next = target;
    }
    with(|st| st.top_hide = next);
    reflow(true);
}

/// In the top row, opening one box closes the others and lifts it above
/// the tiles it spreads over.
pub fn opened_in_top(hwnd: HWND) {
    for b in boxes() {
        unsafe {
            if (*b).hwnd != hwnd && (*b).docked && !(*b).is_tile() && (*b).dock_side() == DockSide::Top {
                (*b).toggle_collapse();
            }
        }
    }
    boxwin::raise_above_boxes(hwnd);
}

/// Lays the docked boxes out inside each dock. Boxes move to their new
/// places (animated unless `instant`), so rolling one up or resizing it
/// slides the ones after it.
pub fn reflow(instant: bool) {
    let drag = with(|s| s.dock_drag);
    for side in dock::sides() {
        let skip = drag.map(|(h, ..)| h);
        let gap = drag.filter(|d| d.1 == side).and_then(|(h, _, at, dh)| {
            let tile = boxes().into_iter().find(|&b| unsafe { (*b).hwnd } == h).map(|b| unsafe { (*b).is_tile() })?;
            Some((at, tile, dh))
        });
        for slot in dock_layout(side, skip, gap) {
            if let Some(b) = slot.b {
                unsafe { (*b).dock_to(slot.x, slot.y, slot.w, instant) };
            }
        }
        if side == DockSide::Top {
            dock::sync(); // the row's panel grows and shrinks with it
        }
    }
}

/// Puts every box back above the dock panels.
pub fn restack() {
    for b in boxes() {
        unsafe {
            let _ = SetWindowPos((*b).hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// While a box is dragged: if the pointer is over a dock, open a gap
/// where it would land. Docked boxes get some slack before they leave.
pub fn dock_hover(hwnd: HWND, pt: POINT, docked: bool) {
    let sc = dock::scale();
    let slack = if docked { (70.0 * sc) as i32 } else { 0 };
    let Some(me) = boxes().into_iter().find(|&b| unsafe { (*b).hwnd } == hwnd) else { return };
    let over = dock::sides().into_iter().find(|&side| {
        let pr = dock::panel_rect(side);
        // A docked box only leaves its own dock with some slack; the other
        // dock takes it as soon as the pointer is over it.
        let sl = if docked && unsafe { (*me).dock_side() } == side { slack } else { 0 };
        pt.x >= pr.left - sl && pt.x < pr.right + sl && pt.y >= pr.top - sl && pt.y < pr.bottom + sl
    });
    let mut new = None;
    if let Some(side) = over {
        let h = unsafe { (*me).stack_h() };
        // Which slot: count the other boxes in that dock that come before
        // the pointer, reading the layout like text (rows, then left to right).
        let others = dock_layout(side, Some(hwnd), None);
        let at = if side == DockSide::Top {
            // Left to right along the row: the sections whose middle is
            // left of the pointer come before it.
            let (_, sh) = top_section();
            let mut x = dock::panel_rect(DockSide::Top).left + dock::top_pad(sh);
            let mut at = 0;
            for b in boxes() {
                unsafe {
                    if !(*b).docked || (*b).dock_side() != DockSide::Top || (*b).hwnd == hwnd {
                        continue;
                    }
                }
                let w = pill_w(b);
                if pt.x > x + w / 2 {
                    at += 1;
                }
                x += w;
            }
            at.min(others.len())
        } else {
            others.iter().filter(|p| pt.y >= p.y + p.h || (pt.y >= p.y && pt.x > p.x + p.w / 2)).count()
        };
        new = Some((hwnd, side, at, h));
    }
    let changed = with(|s| std::mem::replace(&mut s.dock_drag, new) != new);
    if changed {
        reflow(false);
    }
}

/// When a dragged box is let go: dock it in the open gap, or, if it was
/// carried away from the docks, leave it free where it is.
pub fn dock_release(hwnd: HWND) {
    let drag = with(|s| s.dock_drag.take());
    let Some(me) = boxes().into_iter().find(|&b| unsafe { (*b).hwnd } == hwnd) else { return };
    match drag {
        Some((h, side, at, _)) if h == hwnd && dock::enabled() => {
            unsafe {
                (*me).dock_right = side == DockSide::Right;
                (*me).set_docked(true);
            }
            // Move it in the list so it sits before the `at`-th other box
            // in that dock. Work out which boxes are in that dock first:
            // reading a box's side reads the settings, which can't happen
            // while the state is borrowed below.
            let others: Vec<*mut BoxWin> = boxes().into_iter().filter(|&b| b != me).collect();
            let pos = others
                .iter()
                .enumerate()
                .filter(|(_, b)| unsafe { (***b).docked && (***b).dock_side() == side })
                .nth(at)
                .map(|(i, _)| i)
                .unwrap_or(others.len());
            with(|s| {
                s.boxes = others;
                s.boxes.insert(pos.min(s.boxes.len()), me);
            });
        }
        _ => unsafe { (*me).set_docked(false) },
    }
    reflow(false);
    save();
    ui::refresh();
}

/// A press that turned out to be a click: forget any gap it opened.
pub fn dock_cancel() {
    with(|s| s.dock_drag = None);
    reflow(false);
}

/// Docks or frees one box (from its menu).
pub fn toggle_box_docked(hwnd: HWND) {
    if let Some(b) = boxes().into_iter().find(|&b| unsafe { (*b).hwnd } == hwnd) {
        unsafe {
            let on = !(*b).docked;
            if on && settings().dock == DockSide::Both {
                // Into the dock on the nearer side of the screen.
                let r = (*b).window_rect();
                let (l, rr) = (dock::panel_rect(DockSide::Left), dock::panel_rect(DockSide::Right));
                (*b).dock_right = (r.left + r.right) / 2 > (l.left + rr.right) / 2;
            }
            (*b).set_docked(on);
            if !on {
                // Step it out beside the dock so it's clearly free.
                (*b).step_out_of_dock();
            }
        }
        reflow(false);
        save();
    }
}

pub fn set_theme(mode: ThemeMode) {
    with(|s| {
        s.mode = mode;
        s.pal = theme::palette(mode, &s.settings);
    });
    restyle();
    save();
}

fn restyle() {
    for b in boxes() {
        unsafe { (*b).apply_settings() };
    }
    dock::sync();
    ui::refresh();
}

pub fn set_box_title(i: usize, title: String) {
    if let Some(b) = nth(i) {
        let folder_name = b.folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Typing the folder's own name (or nothing) goes back to the default.
        let t = title.trim().to_string();
        b.set_title(if t.is_empty() || t == folder_name { None } else { Some(t) });
        save();
    }
}

/// Renames the box with this window (from renaming in place).
pub fn rename_box(hwnd: HWND, title: String) {
    if let Some(i) = boxes().iter().position(|&b| unsafe { (*b).hwnd } == hwnd) {
        set_box_title(i, title);
        ui::refresh();
    }
}

pub fn set_box_color(i: usize, color: Option<u32>) {
    if let Some(b) = nth(i) {
        b.set_color(color);
        save();
    }
}

/// One box's own number of icons in the top pill (0 = the default).
fn set_box_pill(b: *mut BoxWin, n: u8) {
    unsafe {
        (*b).pill_icons = n;
        (*b).apply_settings();
    }
    dock::sync();
    reflow(false);
    save();
}

pub fn toggle_box_roll(i: usize) {
    if let Some(b) = nth(i) {
        b.toggle_collapse();
    }
    reflow(false);
}

pub fn open_box_folder(i: usize, owner: HWND) {
    if let Some(b) = nth(i) {
        let f = b.folder.clone();
        crate::shell::open(owner, &f);
    }
}

pub fn remove_box(i: usize) {
    if let Some(b) = nth(i) {
        unsafe {
            let _ = DestroyWindow(b.hwnd);
        }
        reflow(false);
        save();
    }
}

pub fn open_root(owner: HWND) {
    let root = config::boxes_root();
    let _ = std::fs::create_dir_all(&root);
    crate::shell::open(owner, &root);
}

fn default_config() -> Config {
    let root = config::boxes_root();
    let (mut x, y) = (48, 48);
    let mut boxes = Vec::new();
    let scale = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
    let (w, h) = ((300.0 * scale) as i32, (270.0 * scale) as i32);
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            // Start beside the desktop icons, which sit on the left.
            x = mi.rcWork.left + (mi.rcWork.right - mi.rcWork.left) / 3;
        }
    }
    let gap = (16.0 * scale) as i32;
    for name in ["Apps", "Games", "Work"] {
        boxes.push(BoxCfg { folder: root.join(name), x, y, w, h, ..Default::default() });
        x += w + gap;
    }
    Config { boxes, ..Default::default() }
}

fn add_box(cfg: &BoxCfg) {
    let _ = std::fs::create_dir_all(&cfg.folder);
    match boxwin::create(cfg) {
        Ok(b) => with(|s| s.boxes.push(b)),
        Err(e) => config::log(&format!("box for {} failed: {e}", cfg.folder.display())),
    }
}

/// Loads the config and starts graphics, so fonts match the settings.
pub fn load_config() -> Config {
    config::load().unwrap_or_else(default_config)
}

/// App state without any windows, for `--snapshot`. Never saves.
pub fn start_headless(cfg: &Config, mode: ThemeMode) {
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            mode,
            settings: cfg.settings,
            pal: theme::palette(mode, &cfg.settings),
            boxes: Vec::new(),
            ctl: HWND::default(),
            taskbar_created: 0,
            quitting: true,
            reset_pending: false,
            preview: cfg.boxes.clone(),
            dock_drag: None,
            top_hide: 0.0,
            top_away: None,
        })
    });
}

pub fn start(cfg: Config) -> Result<()> {
    let ctl = create_ctl_window()?;
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            mode: cfg.theme,
            settings: cfg.settings,
            pal: theme::palette(cfg.theme, &cfg.settings),
            boxes: Vec::new(),
            ctl,
            taskbar_created,
            quitting: false,
            reset_pending: false,
            preview: Vec::new(),
            dock_drag: None,
            top_hide: 0.0,
            top_away: None,
        })
    });
    for b in &cfg.boxes {
        add_box(b);
    }
    if cfg.settings.hide_desktop_icons {
        desktop::set_icons_visible(false);
    }
    repair_startup();
    dock::sync();
    reflow(true);
    if cfg.settings.dock == DockSide::Top {
        // An open drop-down sits above the row of tiles.
        for b in boxes() {
            unsafe {
                if (*b).docked && !(*b).is_tile() {
                    boxwin::raise_above_boxes((*b).hwnd);
                }
            }
        }
    }
    add_tray(ctl);
    save();
    // Check every couple of seconds that the graphics device is still alive.
    unsafe {
        SetTimer(Some(ctl), TIMER_HEALTH, 2000, None);
        // Watches the pointer for the top pill's auto-hide.
        SetTimer(Some(ctl), TIMER_TOP, 30, None);
    }
    Ok(())
}

/// Called when drawing fails because the graphics device went away.
/// The rebuild runs from the message loop, never in the middle of a draw.
pub fn graphics_lost() {
    let ready = STATE.with(|s| s.borrow().is_some());
    if !ready {
        return;
    }
    let (ctl, pending) = with(|s| (s.ctl, std::mem::replace(&mut s.reset_pending, true)));
    if !pending && !ctl.is_invalid() {
        unsafe {
            let _ = PostMessageW(Some(ctl), WM_APP_RESET, WPARAM(0), LPARAM(0));
        }
    }
}

fn reset_graphics() {
    config::log("graphics device lost; rebuilding");
    let s = settings();
    match gfx::reinit(s.font, s.text_size) {
        Ok(old) => {
            for b in boxes() {
                unsafe { (*b).rebuild_graphics() };
            }
            ui::rebuild_graphics();
            dock::rebuild_graphics();
            drop(old);
            with(|st| st.reset_pending = false);
            config::log("graphics rebuilt");
        }
        Err(e) => {
            // The GPU may still be coming back: try again shortly.
            config::log(&format!("graphics rebuild failed, retrying: {e}"));
            let ctl = with(|st| st.ctl);
            unsafe {
                SetTimer(Some(ctl), TIMER_RETRY, 1000, None);
            }
        }
    }
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("GlassBoxes");

pub fn starts_with_windows() -> bool {
    match STARTUP.load(std::sync::atomic::Ordering::Relaxed) {
        0 => run_value().is_some(), // not looked up yet
        v => v == 2,
    }
}

/// The command Windows runs at sign-in for GlassBoxes, if any.
fn run_value() -> Option<String> {
    let mut size = 0u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u16; (size as usize / 2).max(1)];
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
            .ok()
            .ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }
}

fn set_run_value() {
    if let Ok(exe) = std::env::current_exe() {
        let v = wide(format!("\"{}\"", exe.display()));
        unsafe {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_NAME,
                REG_SZ.0,
                Some(v.as_ptr() as *const _),
                (v.len() * 2) as u32,
            );
        }
    }
}

/// If starting with Windows is on but points at an old copy (GlassBoxes was
/// moved), point it at this one, so it still starts.
// ---- start with Windows ----
//
// GlassBoxes starts from a Task Scheduler task that runs the moment you
// sign in. The Run key that most apps use is held back by Windows for a
// while after the desktop appears, so boxes showed up seconds late.

const TASK: &str = "GlassBoxes";
/// Whether start-with-Windows is on: 0 = not looked up yet, 1 = off, 2 = on.
static STARTUP: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn schtasks(args: &[&str]) -> Option<std::process::Output> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("schtasks.exe")
        .args(args)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
}

/// The program the sign-in task starts, if there is a task.
fn task_exe() -> Option<String> {
    let out = schtasks(&["/Query", "/TN", TASK, "/XML"])?;
    if !out.status.success() {
        return None;
    }
    let xml = String::from_utf8_lossy(&out.stdout);
    let a = xml.find("<Command>")? + "<Command>".len();
    let b = xml[a..].find("</Command>")? + a;
    Some(xml[a..b].replace("&amp;", "&").trim_matches('"').to_string())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Makes (or replaces) the sign-in task for this copy of GlassBoxes.
fn create_task() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let user = format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default()
    );
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts GlassBoxes as soon as you sign in.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>"{exe}"</Command><Arguments>--startup</Arguments></Exec></Actions>
</Task>
"#,
        user = xml_escape(&user),
        exe = xml_escape(&exe.display().to_string()),
    );
    let path = config::app_dir().join("startup-task.xml");
    let mut bytes = vec![0xFF, 0xFE]; // UTF-16 LE
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&path, bytes).is_err() {
        return false;
    }
    let p = path.display().to_string();
    let ok = schtasks(&["/Create", "/TN", TASK, "/XML", &p, "/F"]).is_some_and(|o| o.status.success());
    let _ = std::fs::remove_file(&path);
    ok
}

fn delete_run_value() {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME);
    }
}

/// Runs off the UI thread at start: looks up whether start-with-Windows is
/// on, moves an old Run-key entry over to the sign-in task, and points the
/// task at this copy if it was moved.
fn repair_startup() {
    std::thread::spawn(|| {
        let exe = std::env::current_exe().map(|e| e.display().to_string()).unwrap_or_default();
        let task = task_exe();
        let run = run_value();
        let on = task.is_some() || run.is_some();
        STARTUP.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
        // A test copy run straight from the build folder leaves it alone: it
        // gets replaced on every build, so Windows should keep starting the
        // installed one.
        if !on || exe.to_ascii_lowercase().contains("\\target\\") {
            return;
        }
        let right = task.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(&exe));
        if !right {
            if create_task() {
                config::log(&format!("start-with-Windows: sign-in task now starts {exe}"));
                delete_run_value();
            } else {
                config::log("start-with-Windows: could not make the sign-in task; keeping the Run entry");
                set_run_value();
            }
        } else if run.is_some() {
            delete_run_value(); // the task does it now; two would open Settings
        }
    });
}

pub fn toggle_startup() {
    if starts_with_windows() {
        let _ = schtasks(&["/Delete", "/TN", TASK, "/F"]);
        delete_run_value();
        STARTUP.store(1, std::sync::atomic::Ordering::Relaxed);
    } else {
        if !create_task() {
            set_run_value();
        }
        STARTUP.store(2, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The items of the box / tray menu. `on_box` adds the ones for one box.
pub fn menu_items(this_box: Option<*mut BoxWin>, on_box: bool) -> Vec<Item> {
    let (mode, s) = with(|st| (st.mode, st.settings));
    let mut items = Vec::new();
    if let (true, Some(b)) = (on_box, this_box) {
        let (color, collapsed, custom, docked, pill) =
            unsafe { ((*b).color, (*b).collapsed, (*b).has_custom_order(), (*b).docked, (*b).pill_icons) };
        let mut colors = vec![Item::new(CMD_COLOR_NONE, "None", Icon::Dot(None)).checked(color.is_none())];
        for (i, (name, c)) in SWATCHES.iter().enumerate() {
            colors.push(Item::new(CMD_COLOR_NONE + 1 + i as u32, name, Icon::Dot(Some(*c))).checked(color == Some(*c)));
        }
        items.extend([
            Item::new(CMD_OPEN_FOLDER, "Open folder", Icon::Open),
            Item::new(CMD_RENAME, "Rename", Icon::Rename),
            Item::new(0, "Colour", Icon::Palette).sub(colors),
            if collapsed {
                Item::new(CMD_ROLL, "Unroll", Icon::Unroll)
            } else {
                Item::new(CMD_ROLL, "Roll up", Icon::RollUp)
            },
        ]);
        if custom {
            items.push(Item::new(CMD_RESET_ORDER, "Reset order", Icon::Sliders));
        }
        if s.dock == DockSide::Top && docked {
            let def = s.pill_icons.clamp(1, crate::boxwin::PILL_MAX);
            let mut sub = vec![Item::new(CMD_PILL_ICONS, &format!("Default ({def})"), Icon::None).checked(pill == 0)];
            for n in 1..=crate::boxwin::PILL_MAX {
                sub.push(Item::new(CMD_PILL_ICONS + n as u32, &n.to_string(), Icon::None).checked(pill == n));
            }
            items.push(Item::new(0, "Icons in pill", Icon::Grid).sub(sub));
        }
        if s.dock != DockSide::Off {
            items.push(if docked {
                Item::new(CMD_DOCK_BOX, "Take out of dock", Icon::Desktop)
            } else {
                Item::new(CMD_DOCK_BOX, "Put in dock", Icon::Desktop)
            });
        }
        items.extend([Item::new(CMD_REMOVE, "Remove box", Icon::Remove), Item::sep()]);
    }
    items.extend([
        Item::new(CMD_ADD, "Add box", Icon::Add),
        Item::new(CMD_OPEN_ROOT, "Open GlassBoxes folder", Icon::Grid),
        Item::sep(),
        Item::new(0, "Theme", Icon::Theme).sub(vec![
            Item::new(CMD_THEME_AUTO, "Match Windows", Icon::Auto).checked(mode == ThemeMode::Auto),
            Item::new(CMD_THEME_DARK, "Dark", Icon::Moon).checked(mode == ThemeMode::Dark),
            Item::new(CMD_THEME_LIGHT, "Light", Icon::Sun).checked(mode == ThemeMode::Light),
        ]),
        Item::new(0, "Side dock", Icon::Desktop).sub(vec![
            Item::new(CMD_DOCK_OFF, "Off", Icon::None).checked(s.dock == DockSide::Off),
            Item::new(CMD_DOCK_LEFT, "Left", Icon::None).checked(s.dock == DockSide::Left),
            Item::new(CMD_DOCK_RIGHT, "Right", Icon::None).checked(s.dock == DockSide::Right),
            Item::new(CMD_DOCK_BOTH, "Both sides", Icon::None).checked(s.dock == DockSide::Both),
            Item::new(CMD_DOCK_TOP, "Top", Icon::None).checked(s.dock == DockSide::Top),
        ]),
        Item::new(CMD_LOCK, "Lock boxes", Icon::Lock).checked(s.lock),
        Item::new(CMD_SETTINGS, "Settings", Icon::Settings),
        Item::sep(),
        Item::new(CMD_EXIT, "Quit", Icon::Quit),
    ]);
    items
}

/// The box / tray menu. `on_box` adds the entries that act on one box.
pub fn show_menu(hwnd: HWND, pt: POINT, on_box: bool) {
    let this_box = boxes().into_iter().find(|&b| unsafe { (*b).hwnd } == hwnd);
    let cmd = menu::show(menu_items(this_box, on_box), pt);
    let idx = this_box.and_then(|b| boxes().iter().position(|&x| x == b));
    match cmd {
        CMD_OPEN_FOLDER => {
            if let Some(i) = idx {
                open_box_folder(i, hwnd)
            }
        }
        CMD_RENAME => {
            if let Some(b) = this_box {
                unsafe { (*b).start_rename() };
            }
        }
        CMD_RESET_ORDER => {
            if let Some(b) = this_box {
                unsafe { (*b).reset_order() };
            }
        }
        CMD_ROLL => {
            if let Some(i) = idx {
                toggle_box_roll(i)
            }
        }
        c if (CMD_COLOR_NONE..=CMD_COLOR_NONE + SWATCHES.len() as u32).contains(&c) => {
            if let Some(i) = idx {
                let color = (c > CMD_COLOR_NONE).then(|| SWATCHES[(c - CMD_COLOR_NONE - 1) as usize].1);
                set_box_color(i, color);
            }
        }
        CMD_REMOVE => {
            if let Some(i) = idx {
                remove_box(i)
            }
        }
        CMD_ADD => add_new_box(),
        CMD_OPEN_ROOT => open_root(hwnd),
        CMD_THEME_AUTO => set_theme(ThemeMode::Auto),
        CMD_THEME_DARK => set_theme(ThemeMode::Dark),
        CMD_THEME_LIGHT => set_theme(ThemeMode::Light),
        CMD_LOCK => update(|s| s.lock = !s.lock),
        CMD_DOCK_OFF => update(|s| s.dock = DockSide::Off),
        CMD_DOCK_LEFT => update(|s| s.dock = DockSide::Left),
        CMD_DOCK_RIGHT => update(|s| s.dock = DockSide::Right),
        CMD_DOCK_BOTH => update(|s| s.dock = DockSide::Both),
        CMD_DOCK_TOP => update(|s| s.dock = DockSide::Top),
        CMD_DOCK_BOX => toggle_box_docked(hwnd),
        c if (CMD_PILL_ICONS..=CMD_PILL_ICONS + crate::boxwin::PILL_MAX as u32).contains(&c) => {
            if let Some(b) = this_box {
                set_box_pill(b, (c - CMD_PILL_ICONS) as u8);
            }
        }
        CMD_STARTUP => toggle_startup(),
        CMD_SETTINGS => ui::open(None),
        CMD_EXIT => quit(),
        _ => {}
    }
    if cmd != 0 && cmd != CMD_EXIT {
        ui::refresh();
    }
}

/// Adds a plain, empty box. Its files live in a new folder, "New box"
/// (then "New box 2" and so on), in the GlassBoxes folder, so nothing is
/// lost if the app closes. No file dialog.
pub fn add_new_box() {
    let root = config::boxes_root();
    let _ = std::fs::create_dir_all(&root);
    let taken: Vec<PathBuf> = boxes().into_iter().map(|b| unsafe { (*b).folder.clone() }).collect();
    let folder = (1..)
        .map(|n| root.join(if n == 1 { "New box".to_string() } else { format!("New box {n}") }))
        .find(|p| !p.exists() && !taken.contains(p))
        .expect("a free folder name");
    if let Err(e) = std::fs::create_dir(&folder) {
        config::log(&format!("could not make {}: {e}", folder.display()));
        return;
    }
    let scale = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
    let (w, h) = ((300.0 * scale) as i32, (270.0 * scale) as i32);
    let (x, y) = free_spot(w, h, (16.0 * scale) as i32);
    // With the dock on, a new box joins the bottom of it.
    let docked = settings().dock != DockSide::Off;
    // In Both mode it joins the dock on the side the pointer is on.
    let dock_right = settings().dock == DockSide::Both && {
        let (l, r) = (dock::panel_rect(DockSide::Left), dock::panel_rect(DockSide::Right));
        x + w / 2 > (l.left + r.right) / 2
    };
    add_box(&BoxCfg { folder, x, y, w, h, docked, dock_right, ..Default::default() });
    reflow(false);
    save();
    ui::refresh();
}

/// Finds room for a new box: beside the pointer if that's clear, otherwise
/// the first gap in rows across the screen, so it doesn't cover another box.
fn free_spot(w: i32, h: i32, gap: i32) -> (i32, i32) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let wa = unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        mi.rcWork
    };
    let others: Vec<RECT> = boxes().into_iter().map(|b| unsafe { (*b).window_rect() }).collect();
    let clear = |x: i32, y: i32| {
        x >= wa.left
            && y >= wa.top
            && x + w <= wa.right
            && y + h <= wa.bottom
            && others.iter().all(|o| x + w + gap <= o.left || x >= o.right + gap || y + h + gap <= o.top || y >= o.bottom + gap)
    };
    let (cx, cy) = (pt.x - w / 2, pt.y - 20);
    if clear(cx, cy) {
        return (cx, cy);
    }
    let mut y = wa.top + gap;
    while y + h <= wa.bottom {
        let mut x = wa.left + gap;
        while x + w <= wa.right {
            if clear(x, y) {
                return (x, y);
            }
            x += gap * 2;
        }
        y += gap * 2;
    }
    (cx.clamp(wa.left, (wa.right - w).max(wa.left)), cy.clamp(wa.top, (wa.bottom - h).max(wa.top)))
}

fn quit() {
    save();
    let (ctl, list, hide) = with(|s| {
        s.quitting = true;
        (s.ctl, s.boxes.clone(), s.settings.hide_desktop_icons)
    });
    unsafe {
        if hide {
            desktop::set_icons_visible(true); // never leave the desktop empty
        }
        remove_tray(ctl);
        for b in list {
            let _ = DestroyWindow((*b).hwnd);
        }
        PostQuitMessage(0);
    }
}

// ---- hidden control window: tray icon and system broadcasts ----

const CTL_CLASS: PCWSTR = w!("GlassBoxes.Control");

fn create_ctl_window() -> Result<HWND> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(ctl_proc),
            hInstance: hinst,
            lpszClassName: CTL_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(WS_EX_TOOLWINDOW, CTL_CLASS, w!("GlassBoxes"), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst), None)
    }
}

/// A small glassy grid drawn in code, so the app needs no resource files.
fn make_icon() -> HICON {
    const N: i32 = 32;
    let mut px = vec![0u32; (N * N) as usize];
    let inside = |x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32| -> f32 {
        let cx = x.clamp(x0 + r, x1 - r);
        let cy = y.clamp(y0 + r, y1 - r);
        let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r;
        (0.5 - d).clamp(0.0, 1.0)
    };
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut a = 0.0f32;
            let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
            for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (x0, y0) = (3.0 + i as f32 * 14.0, 3.0 + j as f32 * 14.0);
                let c = inside(fx, fy, x0, y0, x0 + 12.0, y0 + 12.0, 3.5);
                if c > 0.0 {
                    let t = (fy / N as f32) * 0.6 + (i + j) as f32 * 0.12;
                    a = a.max(c);
                    r = 0.35 + 0.4 * t;
                    g = 0.62 + 0.2 * t;
                    b = 1.0;
                }
            }
            let pa = (a * 255.0) as u32;
            let pr = (r * a * 255.0) as u32;
            let pg = (g * a * 255.0) as u32;
            let pb = (b * a * 255.0) as u32;
            px[(y * N + x) as usize] = (pa << 24) | (pr << 16) | (pg << 8) | pb;
        }
    }
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: N,
                biHeight: -N,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        };
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
        let mask = CreateBitmap(N, N, 1, 1, None);
        let info = ICONINFO { fIcon: TRUE, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

fn tray_data(ctl: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: ctl,
        uID: 1,
        ..Default::default()
    };
    let tip = wide("GlassBoxes");
    nid.szTip[..tip.len()].copy_from_slice(&tip);
    nid
}

/// The app icon built into the exe (resource 1), at a given size.
pub fn app_icon(size: i32) -> Option<HICON> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let h = LoadImageW(Some(hinst), PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR).ok()?;
        Some(HICON(h.0))
    }
}

fn add_tray(ctl: HWND) {
    thread_local!(static ICON: HICON = {
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
        app_icon(size).unwrap_or_else(make_icon)
    });
    let mut nid = tray_data(ctl);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_APP_TRAY;
    nid.hIcon = ICON.with(|i| *i);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray(ctl: HWND) {
    let nid = tray_data(ctl);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

extern "system" fn ctl_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ready = STATE.with(|s| s.borrow().is_some());
        if !ready {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let tb = with(|s| s.taskbar_created);
        match msg {
            WM_APP_TRAY => {
                let m = (lp.0 & 0xffff) as u32;
                if m == WM_LBUTTONUP {
                    ui::open(None);
                } else if m == WM_RBUTTONUP {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    show_menu(hwnd, pt, false);
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_HEALTH => {
                if !gfx::gfx().healthy() {
                    graphics_lost();
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_TOP => {
                top_hide_tick();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_RETRY => {
                let _ = KillTimer(Some(hwnd), TIMER_RETRY);
                reset_graphics();
                LRESULT(0)
            }
            WM_APP_RESET => {
                reset_graphics();
                LRESULT(0)
            }
            WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED | WM_THEMECHANGED => {
                // Follow Windows when it switches between light and dark.
                with(|s| s.pal = theme::palette(s.mode, &s.settings));
                restyle();
                LRESULT(0)
            }
            m if m == tb && tb != 0 => {
                add_tray(hwnd); // Explorer restarted
                if settings().hide_desktop_icons {
                    desktop::set_icons_visible(false);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
