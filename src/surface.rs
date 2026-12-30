//! What every glass window shares: a DirectComposition swap chain that
//! Direct2D draws into, and the DWM blur, corner and dark-mode attributes.

use std::ffi::c_void;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::*;
use windows_numerics::Matrix3x2;

use crate::config::{Corners, Glass, Settings};
use crate::gfx::gfx;
use crate::theme::Palette;

pub struct Surface {
    swap: IDXGISwapChain1,
    bmp: Option<ID2D1Bitmap1>,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
}

pub fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    (r.right - r.left, r.bottom - r.top)
}

impl Surface {
    pub fn new(hwnd: HWND) -> Result<Surface> {
        let g = gfx();
        let (w, h) = client_size(hwnd);
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w.max(1) as u32,
            Height: h.max(1) as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        unsafe {
            let swap = g.dxgi.CreateSwapChainForComposition(&g.d3d, &desc, None)?;
            let target = g.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = g.dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            g.dcomp.Commit()?;
            Ok(Surface { swap, bmp: None, _target: target, _visual: visual })
        }
    }

    /// Call after the window changes size or DPI.
    pub fn resize(&mut self, hwnd: HWND) {
        let (w, h) = client_size(hwnd);
        self.bmp = None;
        unsafe {
            gfx().dc.SetTarget(None);
            let _ = self.swap.ResizeBuffers(2, w.max(1) as u32, h.max(1) as u32, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0));
        }
    }

    pub fn forget_target(&mut self) {
        self.bmp = None;
    }

    /// Clears the surface and hands the shared device context to `draw`.
    pub fn paint(&mut self, dpi: u32, draw: impl FnOnce(&ID2D1DeviceContext)) {
        let g = gfx();
        unsafe {
            if self.bmp.is_none() {
                let Ok(surf) = self.swap.GetBuffer::<IDXGISurface>(0) else {
                    report_failure("GetBuffer", E_FAIL);
                    return;
                };
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: dpi as f32,
                    dpiY: dpi as f32,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                };
                self.bmp = g.dc.CreateBitmapFromDxgiSurface(&surf, Some(&props)).ok();
            }
            let Some(bmp) = &self.bmp else {
                report_failure("CreateBitmapFromDxgiSurface", E_FAIL);
                return;
            };
            let dc = &g.dc;
            dc.SetTarget(bmp);
            dc.SetDpi(dpi as f32, dpi as f32);
            dc.BeginDraw();
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            dc.SetTransform(&Matrix3x2::identity());
            draw(dc);
            let ended = dc.EndDraw(None, None);
            dc.SetTarget(None);
            if let Err(e) = ended {
                self.bmp = None;
                report_failure("EndDraw", e.code());
                return;
            }
            let hr = self.swap.Present(0, DXGI_PRESENT(0));
            if hr.is_err() {
                report_failure("Present", hr);
            }
        }
    }
}

pub fn corner_radius(s: &Settings) -> f32 {
    match s.corners {
        Corners::Round => 8.0,
        Corners::Small => 4.0,
        Corners::Square => 0.0,
    }
}

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    color: u32,
    anim: u32,
}
#[repr(C)]
struct CompositionData {
    attr: u32,
    data: *mut c_void,
    size: usize,
}
type SetWca = unsafe extern "system" fn(HWND, *mut CompositionData) -> BOOL;

fn dwm_set<T>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, v: &T) {
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, attr, v as *const T as *const c_void, std::mem::size_of::<T>() as u32);
    }
}

/// No blur and no rounded corners: for a window that only draws on top of
/// another glass window (a section of the top pill).
pub fn glass_off(hwnd: HWND) {
    dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_DONOTROUND);
    dwm_set(hwnd, DWMWA_BORDER_COLOR, &0xFFFF_FFFEu32);
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else { return };
        let Some(f) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else { return };
        let set: SetWca = std::mem::transmute(f);
        let mut accent = AccentPolicy { state: 0, flags: 0, color: 0, anim: 0 };
        let mut data = CompositionData {
            attr: 19,
            data: &mut accent as *mut _ as *mut c_void,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        let _ = set(hwnd, &mut data);
    }
}

/// Square corners from DWM: for a window that shapes itself with a region.
pub fn corners_off(hwnd: HWND) {
    dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_DONOTROUND);
}

/// Corners plus the blur DWM draws behind the window.
pub fn apply_glass(hwnd: HWND, pal: &Palette, s: &Settings) {
    let corner = match s.corners {
        Corners::Round => DWMWCP_ROUND,
        Corners::Small => DWMWCP_ROUNDSMALL,
        Corners::Square => DWMWCP_DONOTROUND,
    };
    dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner);
    dwm_set(hwnd, DWMWA_BORDER_COLOR, &0xFFFF_FFFEu32); // none: we draw our own
    dwm_set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL::from(pal.dark));
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else { return };
        let Some(f) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else { return };
        let set: SetWca = std::mem::transmute(f);
        // ACCENT_ENABLE_ACRYLICBLURBEHIND = 4, ACCENT_ENABLE_BLURBEHIND = 3, ACCENT_DISABLED = 0
        let state = match s.glass {
            Glass::Acrylic => 4,
            Glass::Blur => 3,
            Glass::Clear | Glass::Solid => 0,
        };
        let mut accent = AccentPolicy { state, flags: 0, color: pal.acrylic, anim: 0 };
        let mut data = CompositionData {
            attr: 19, // WCA_ACCENT_POLICY
            data: &mut accent as *mut _ as *mut c_void,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        let _ = set(hwnd, &mut data);
    }
}

/// Logs a failed draw (the first few only) and, if the graphics device has
/// really been lost, asks the app to rebuild it. Without this the boxes
/// would keep drawing into a dead device and look frozen.
fn report_failure(what: &str, hr: HRESULT) {
    thread_local!(static COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
    let n = COUNT.with(|c| {
        let n = c.get();
        c.set(n + 1);
        n
    });
    if n < 20 {
        crate::config::log(&format!("draw failed: {what} {hr:?}"));
    }
    if !gfx().healthy() {
        crate::app::graphics_lost();
    }
}
