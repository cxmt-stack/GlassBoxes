//! Saved layout and settings, stored as JSON in
//! %LOCALAPPDATA%\GlassBoxes\layout.json. Every field has a default, so an
//! older file (or one edited by hand) still loads.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Auto,
    Dark,
    Light,
}

/// How the box background is made.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Glass {
    /// Frosted acrylic: blur plus grain, like Smooth's "live" glass.
    #[default]
    Acrylic,
    /// Plain blur, lighter on the GPU.
    Blur,
    /// No blur: a tinted, see-through panel.
    Clear,
    /// No transparency at all.
    Solid,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Corners {
    #[default]
    Round,
    Small,
    Square,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum IconSize {
    Small,
    #[default]
    Medium,
    Large,
    Huge,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum TextSize {
    Small,
    #[default]
    Normal,
    Large,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Font {
    #[default]
    Segoe,
    Classic,
    Rounded,
    Mono,
}

impl Font {
    pub fn family(self) -> &'static str {
        match self {
            Font::Segoe => "Segoe UI Variable Text",
            Font::Classic => "Segoe UI",
            Font::Rounded => "Bahnschrift",
            Font::Mono => "Cascadia Code",
        }
    }
}

/// Animation feel, after Smooth's "style" setting.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Motion {
    /// Overshoots a little and settles, like a spring.
    #[default]
    Springy,
    /// Eases in without overshoot.
    Smooth,
    /// No animation.
    Off,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Speed {
    Slow,
    #[default]
    Normal,
    Fast,
}

impl Speed {
    pub fn factor(self) -> f32 {
        match self {
            Speed::Slow => 0.55,
            Speed::Normal => 1.0,
            Speed::Fast => 1.7,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum SortBy {
    #[default]
    Name,
    Type,
    Modified,
    Size,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum TitleClick {
    /// Double-clicking a title rolls the box up to just its title bar.
    #[default]
    RollUp,
    OpenFolder,
}

/// How rolled-up boxes (tiles) line up in a dock.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum TileFlow {
    /// Side by side in rows.
    #[default]
    Horizontal,
    /// One under another, along the dock's outer edge.
    Vertical,
}

/// The side dock: a column of boxes on one edge of the screen.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum DockSide {
    #[default]
    Off,
    Left,
    Right,
    /// A dock on each edge.
    Both,
    /// Tiles in a row across the top; boxes open as drop-downs.
    Top,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(default)]
pub struct Settings {
    pub glass: Glass,
    /// Strength of the glass tint, 0 = clear, 1 = nearly opaque.
    pub tint: f32,
    /// Accent colour as 0xRRGGBB, or None for the Windows accent.
    pub accent: Option<u32>,
    pub corners: Corners,
    pub icon_size: IconSize,
    pub text_size: TextSize,
    pub font: Font,
    /// 0 = no labels, 1 or 2 lines.
    pub label_lines: u8,
    pub show_count: bool,
    pub motion: Motion,
    pub speed: Speed,
    pub sort: SortBy,
    pub folders_first: bool,
    pub show_hidden: bool,
    pub single_click: bool,
    pub title_click: TitleClick,
    /// One click on a title does `title_click`; otherwise it takes two.
    pub title_single: bool,
    pub snap: bool,
    pub lock: bool,
    pub hide_desktop_icons: bool,
    pub dock: DockSide,
    /// Width of the dock panel in DIPs.
    pub dock_width: f32,
    /// Draw the glass panel behind the docked boxes.
    pub dock_panel: bool,
    pub tile_flow: TileFlow,
    /// Icon size in DIPs; 0 = use `icon_size`.
    pub icon_px: f32,
    /// Side of a rolled-up box's tile in DIPs; 0 = follow the icon size.
    pub tile_size: f32,
    /// Open boxes grow or shrink to show every item without scrolling.
    pub fit_boxes: bool,
    /// Show each rolled-up box's name under its tile.
    pub tile_names: bool,
    /// The top pill slides out of sight until the pointer reaches the top.
    pub top_autohide: bool,
    /// Icons shown in each section of the top pill (1 to 4).
    pub pill_icons: u8,
    /// How round the dock panels are: 0 = a box with soft corners,
    /// 1 = a full pill with round ends.
    pub dock_round: f32,
    /// In the side docks (Left, Right, Both): how round open boxes (and
    /// the panel behind) are, and how round closed tiles are.
    pub box_round: f32,
    pub tile_round: f32,
}

impl Settings {
    /// Roundness for the dock in use: the top pill's or the side docks'.
    pub fn round_now(&self) -> f32 {
        let r = if self.dock == DockSide::Top { self.dock_round } else { self.box_round };
        r.clamp(0.0, 1.0)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            glass: Glass::Acrylic,
            tint: 0.40,
            accent: None,
            corners: Corners::Round,
            icon_size: IconSize::Medium,
            text_size: TextSize::Normal,
            font: Font::Segoe,
            label_lines: 2,
            show_count: true,
            motion: Motion::Springy,
            speed: Speed::Normal,
            sort: SortBy::Name,
            folders_first: true,
            show_hidden: false,
            single_click: false,
            title_click: TitleClick::RollUp,
            title_single: true,
            snap: true,
            lock: false,
            hide_desktop_icons: false,
            dock: DockSide::Off,
            dock_width: 340.0,
            dock_panel: true,
            tile_flow: TileFlow::Horizontal,
            icon_px: 0.0,
            tile_size: 0.0,
            fit_boxes: false,
            tile_names: true,
            top_autohide: false,
            pill_icons: 2,
            dock_round: 1.0,
            box_round: 0.15,
            tile_round: 0.5,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct BoxCfg {
    pub folder: PathBuf,
    /// Window rectangle in physical pixels (virtual-screen coordinates).
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// Name shown in the title bar instead of the folder name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Colour tag as 0xRRGGBB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u32>,
    /// Rolled up to its title bar; `h` keeps the full height.
    #[serde(default)]
    pub collapsed: bool,
    /// Your own order of the items, by file name, once you've rearranged
    /// them. Empty means the box follows the Sort setting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
    /// Sits in the side dock (in the order boxes are listed).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub docked: bool,
    /// With docks on both edges: this box sits in the right-hand one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dock_right: bool,
    /// Icons this box shows in the top pill; 0 = the Settings default.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pill_icons: u8,
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Config {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub boxes: Vec<BoxCfg>,
}

/// Where GlassBoxes keeps its layout and log: a hidden `.glassboxes`
/// folder beside the box folders. Not in %LOCALAPPDATA%, because apps that
/// launch programs from a sandbox (such as the Claude desktop app) give
/// them a private copy of that folder, which split the layout in two.
pub fn app_dir() -> PathBuf {
    let dir = boxes_root().join(".glassboxes");
    if !dir.exists() && std::fs::create_dir_all(&dir).is_ok() {
        hide(&dir);
    }
    dir
}

fn hide(path: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
    let w: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetFileAttributesW(windows::core::PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_HIDDEN);
    }
}

/// Where older versions kept the layout, read once if there is no new one.
fn legacy_layout_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|b| PathBuf::from(b).join("GlassBoxes").join("layout.json"))
}

/// Where the default "Apps", "Games" and "Work" folders live. They are
/// ordinary folders, so their files stay put whether or not the app runs.
pub fn boxes_root() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("GlassBoxes")
}

fn layout_path() -> PathBuf {
    app_dir().join("layout.json")
}

pub fn load() -> Option<Config> {
    let text = std::fs::read_to_string(layout_path())
        .ok()
        .or_else(|| legacy_layout_path().and_then(|p| std::fs::read_to_string(p).ok()))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

pub fn save(cfg: &Config) {
    let dir = app_dir();
    let _ = std::fs::create_dir_all(&dir);
    let Ok(text) = serde_json::to_string_pretty(cfg) else { return };
    // Write then rename, so a crash mid-write never leaves a broken layout.
    let tmp = dir.join("layout.json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, layout_path());
    }
}

pub fn log(msg: &str) {
    use std::io::Write;
    let dir = app_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("log.txt"))
    {
        let _ = writeln!(f, "{msg}");
    }
}
