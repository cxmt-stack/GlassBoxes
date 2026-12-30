//! One shared Direct3D / Direct2D / DirectComposition / DirectWrite stack
//! for every window. No browser engine: Windows draws everything.

use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::*;

use crate::config::{Font, TextSize};

/// Text styles. Box styles follow the font settings; `ui_*` styles are for
/// the settings window and always use Segoe UI Variable.
#[derive(Clone)]
pub struct Fonts {
    pub title: IDWriteTextFormat,
    pub count: IDWriteTextFormat,
    pub label: IDWriteTextFormat,
    pub hint: IDWriteTextFormat,
    pub label_px: f32,
    pub ui: IDWriteTextFormat,
    pub ui_sub: IDWriteTextFormat,
    pub ui_head: IDWriteTextFormat,
    pub ui_big: IDWriteTextFormat,
    pub ui_center: IDWriteTextFormat,
    /// Semibold, for names in the settings sidebar.
    pub ui_strong: IDWriteTextFormat,
}

pub struct Gfx {
    pub d3d: ID3D11Device,
    pub dxgi: IDXGIFactory2,
    pub dc: ID2D1DeviceContext,
    pub dcomp: IDCompositionDevice,
    pub dw: IDWriteFactory,
    pub brush: ID2D1SolidColorBrush,
    fonts: RefCell<Fonts>,
}

thread_local! {
    static GFX: Cell<*const Gfx> = const { Cell::new(std::ptr::null()) };
}

/// The UI thread's graphics stack. Only valid after `init`.
pub fn gfx() -> &'static Gfx {
    GFX.with(|g| unsafe { &*g.get() })
}

pub fn init(font: Font, size: TextSize) -> Result<()> {
    let g = Box::leak(Box::new(Gfx::new(font, size)?));
    GFX.with(|c| c.set(g));
    Ok(())
}

/// Replaces the whole graphics stack after the device was lost. Returns
/// the old one, to drop once every window has moved to the new one.
pub fn reinit(font: Font, size: TextSize) -> Result<Option<Box<Gfx>>> {
    let g = Box::leak(Box::new(Gfx::new(font, size)?));
    let old = GFX.with(|c| c.replace(g));
    Ok((!old.is_null()).then(|| unsafe { Box::from_raw(old as *mut Gfx) }))
}

fn make_device(kind: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    let mut dev = None;
    unsafe {
        D3D11CreateDevice(
            None,
            kind,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )?;
    }
    dev.ok_or_else(|| Error::from(windows::Win32::Foundation::E_FAIL))
}

fn format(dw: &IDWriteFactory, family: &str, size: f32, weight: DWRITE_FONT_WEIGHT) -> Result<IDWriteTextFormat> {
    let fam: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        dw.CreateTextFormat(
            PCWSTR(fam.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!(""),
        )
    }
}

fn trimmed(dw: &IDWriteFactory, f: &IDWriteTextFormat) -> Result<()> {
    unsafe {
        let ell = dw.CreateEllipsisTrimmingSign(f)?;
        let trim = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        f.SetTrimming(&trim, &ell)
    }
}

fn build_fonts(dw: &IDWriteFactory, font: Font, size: TextSize) -> Result<Fonts> {
    let k = match size {
        TextSize::Small => 0.9,
        TextSize::Normal => 1.0,
        TextSize::Large => 1.15,
    };
    let fam = font.family();
    let ui = "Segoe UI Variable Text";
    unsafe {
        let title = format(dw, fam, 13.0 * k, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        title.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        title.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        trimmed(dw, &title)?;

        let count = format(dw, fam, 11.5 * k, DWRITE_FONT_WEIGHT_NORMAL)?;
        count.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        count.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
        count.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;

        let label_px = 11.5 * k;
        let label = format(dw, fam, label_px, DWRITE_FONT_WEIGHT_NORMAL)?;
        label.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        label.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
        trimmed(dw, &label)?;

        let hint = format(dw, fam, 12.0 * k, DWRITE_FONT_WEIGHT_NORMAL)?;
        hint.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        hint.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let ui_f = format(dw, ui, 13.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        ui_f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        ui_f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        trimmed(dw, &ui_f)?;

        let ui_sub = format(dw, ui, 11.5, DWRITE_FONT_WEIGHT_NORMAL)?;
        ui_sub.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        ui_sub.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        trimmed(dw, &ui_sub)?;

        let ui_head = format(dw, ui, 11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        ui_head.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let ui_strong = format(dw, ui, 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        ui_strong.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        ui_strong.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;

        let ui_big = format(dw, ui, 22.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        ui_big.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let ui_center = format(dw, ui, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        ui_center.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        ui_center.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        ui_center.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        trimmed(dw, &ui_center)?;

        Ok(Fonts { title, count, label, hint, label_px, ui: ui_f, ui_sub, ui_head, ui_big, ui_center, ui_strong })
    }
}

impl Gfx {
    fn new(font: Font, size: TextSize) -> Result<Self> {
        unsafe {
            let d3d = make_device(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| make_device(D3D_DRIVER_TYPE_WARP))?;
            let dxgi_dev: IDXGIDevice = d3d.cast()?;
            let dxgi: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dev = d2d.CreateDevice(&dxgi_dev)?;
            let dc = dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            // Text on a see-through surface must be greyscale, not ClearType.
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_dev)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fonts = RefCell::new(build_fonts(&dw, font, size)?);
            let brush = dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
            Ok(Self { d3d, dxgi, dc, dcomp, dw, brush, fonts })
        }
    }

    /// False once the GPU device or the compositor connection is lost
    /// (driver reset, GPU change, Windows restarting its compositor...).
    pub fn healthy(&self) -> bool {
        unsafe {
            self.d3d.GetDeviceRemovedReason().is_ok()
                && self.dcomp.CheckDeviceState().map(|b| b.as_bool()).unwrap_or(false)
        }
    }

    pub fn fonts(&self) -> Fonts {
        self.fonts.borrow().clone()
    }

    pub fn set_font(&self, font: Font, size: TextSize) {
        match build_fonts(&self.dw, font, size) {
            Ok(f) => *self.fonts.borrow_mut() = f,
            Err(e) => crate::config::log(&format!("font change failed: {e}")),
        }
    }
}
