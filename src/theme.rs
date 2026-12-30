//! Dark and light palettes, built from the theme, tint and accent settings.

use crate::config::{Glass, Settings, ThemeMode};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::{BOOL, w};

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Glass tint laid over the blurred wallpaper.
    pub tint: D2D1_COLOR_F,
    /// Extra tint added while the pointer is over the box.
    pub tint_hover: f32,
    pub sheen: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub title: D2D1_COLOR_F,
    pub label: D2D1_COLOR_F,
    pub sub: D2D1_COLOR_F,
    pub hover: D2D1_COLOR_F,
    pub selected: D2D1_COLOR_F,
    pub sep: D2D1_COLOR_F,
    pub shadow: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    /// ABGR colour handed to the DWM blur itself.
    pub acrylic: u32,
}

/// Colour tags offered for boxes and the accent picker (0xRRGGBB).
pub const SWATCHES: [(&str, u32); 9] = [
    ("Blue", 0x3B82F6),
    ("Teal", 0x14B8A6),
    ("Green", 0x22C55E),
    ("Yellow", 0xEAB308),
    ("Orange", 0xF97316),
    ("Red", 0xEF4444),
    ("Pink", 0xEC4899),
    ("Purple", 0x8B5CF6),
    ("Grey", 0x94A3B8),
];

pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

pub fn hex(c: u32, a: f32) -> D2D1_COLOR_F {
    rgba(
        ((c >> 16) & 0xff) as f32 / 255.0,
        ((c >> 8) & 0xff) as f32 / 255.0,
        (c & 0xff) as f32 / 255.0,
        a,
    )
}

pub fn with_alpha(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a, ..c }
}

pub fn mix(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

pub fn system_is_dark() -> bool {
    let mut value: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    err.is_ok() && value == 0
}

pub fn windows_accent() -> D2D1_COLOR_F {
    let mut argb = 0u32;
    let mut opaque = BOOL(0);
    if unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) }.is_ok() {
        hex(argb & 0xff_ffff, 1.0)
    } else {
        hex(0x3B82F6, 1.0)
    }
}

pub fn palette(mode: ThemeMode, s: &Settings) -> Palette {
    let dark = match mode {
        ThemeMode::Auto => system_is_dark(),
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
    };
    let accent = s.accent.map(|c| hex(c, 1.0)).unwrap_or_else(windows_accent);
    let tint_a = match s.glass {
        Glass::Solid => 0.97,
        _ => s.tint.clamp(0.0, 0.95),
    };
    if dark {
        Palette {
            dark,
            tint: rgba(0.07, 0.07, 0.09, tint_a),
            tint_hover: 0.08,
            sheen: rgba(1.0, 1.0, 1.0, 0.07),
            border: rgba(1.0, 1.0, 1.0, 0.16),
            title: rgba(1.0, 1.0, 1.0, 0.95),
            label: rgba(1.0, 1.0, 1.0, 0.93),
            sub: rgba(1.0, 1.0, 1.0, 0.55),
            hover: rgba(1.0, 1.0, 1.0, 0.11),
            selected: rgba(1.0, 1.0, 1.0, 0.18),
            sep: rgba(1.0, 1.0, 1.0, 0.09),
            shadow: rgba(0.0, 0.0, 0.0, 0.45),
            accent,
            acrylic: 0x2018_1412,
        }
    } else {
        Palette {
            dark,
            tint: rgba(0.97, 0.97, 0.99, (tint_a * 1.12).min(0.97)),
            tint_hover: 0.10,
            sheen: rgba(1.0, 1.0, 1.0, 0.30),
            border: rgba(1.0, 1.0, 1.0, 0.60),
            title: rgba(0.06, 0.06, 0.08, 0.92),
            label: rgba(0.06, 0.06, 0.08, 0.90),
            sub: rgba(0.06, 0.06, 0.08, 0.50),
            hover: rgba(0.0, 0.0, 0.0, 0.07),
            selected: rgba(0.0, 0.0, 0.0, 0.12),
            sep: rgba(0.0, 0.0, 0.0, 0.08),
            shadow: rgba(1.0, 1.0, 1.0, 0.0),
            accent,
            acrylic: 0x30F8_F6F4,
        }
    }
}
