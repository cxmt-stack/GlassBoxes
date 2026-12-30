//! GlassBoxes: glass boxes on the Windows desktop that hold real folders.
//!
//! Built like Smooth: plain Win32 windows, DWM for the blur and rounded
//! corners, Direct2D + DirectWrite for drawing, DirectComposition to put it
//! on screen. No browser engine, so it stays small in memory.

#![windows_subsystem = "windows"]

mod app;
mod boxwin;
mod config;
mod desktop;
mod dock;
mod drop;
mod gfx;
mod menu;
mod settings;
mod shell;
mod surface;
mod theme;

use windows::Win32::Foundation::*;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Waits until Explorer's desktop window (and its icon view) exists, for at
/// most 30 seconds. Returns at once when Explorer is already up.
fn wait_for_desktop() {
    let start = std::time::Instant::now();
    unsafe {
        while FindWindowW(w!("Progman"), PCWSTR::null()).is_err() && start.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let view = || -> bool {
            let Ok(p) = FindWindowW(w!("Progman"), PCWSTR::null()) else { return false };
            if FindWindowExW(Some(p), None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
                return true;
            }
            let mut worker: Option<HWND> = None;
            while let Ok(w) = FindWindowExW(None, worker, w!("WorkerW"), PCWSTR::null()) {
                if FindWindowExW(Some(w), None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
                    return true;
                }
                worker = Some(w);
            }
            false
        };
        let t = std::time::Instant::now();
        while !view() && t.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    if start.elapsed().as_millis() > 100 {
        config::log(&format!("waited {:?} for the desktop", start.elapsed()));
    }
}

fn main() {
    unsafe {
        // Off-screen render of the settings pages, for checking the layout.
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--snapshot") {
            let dir = std::path::PathBuf::from(args.get(i + 1).cloned().unwrap_or_else(|| ".".into()));
            let _ = OleInitialize(None);
            let cfg = app::load_config();
            if gfx::init(cfg.settings.font, cfg.settings.text_size).is_ok() {
                for (mode, tag) in [(config::ThemeMode::Dark, "dark"), (config::ThemeMode::Light, "light")] {
                    app::start_headless(&cfg, mode);
                    if let Err(e) = settings::snapshot(&dir, tag) {
                        config::log(&format!("snapshot failed: {e}"));
                    }
                    if let Err(e) = menu::snapshot(&dir, tag) {
                        config::log(&format!("menu snapshot failed: {e}"));
                    }
                }
            }
            return;
        }
        // Off-screen pictures of sample boxes, for the README.
        if let Some(i) = args.iter().position(|a| a == "--snapshot-boxes" || a == "--snapshot-pill") {
            let pill = args[i] == "--snapshot-pill";
            let dir = std::path::PathBuf::from(args.get(i + 1).cloned().unwrap_or_else(|| ".".into()));
            let demo = std::path::PathBuf::from(args.get(i + 2).cloned().unwrap_or_else(|| ".".into()));
            let _ = OleInitialize(None);
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let mut cfg = config::Config::default();
            cfg.settings.tile_names = false; // names are separate windows
            if pill {
                cfg.settings.dock = config::DockSide::Top;
            }
            if gfx::init(cfg.settings.font, cfg.settings.text_size).is_ok() {
                app::start_headless(&cfg, config::ThemeMode::Dark);
                let r = if pill { boxwin::snapshot_pill(&dir, &demo) } else { boxwin::snapshot_demo(&dir, &demo) };
                if let Err(e) = r {
                    config::log(&format!("box snapshot failed: {e}"));
                }
            }
            return;
        }
        // One copy at a time.
        let _mutex = CreateMutexW(None, true, w!("Local\\GlassBoxes.SingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Already running: starting it again opens its settings (but
            // not when it's the sign-in task firing).
            if std::env::args().any(|a| a == "--startup") {
                return;
            }
            if let Ok(ctl) = FindWindowW(w!("GlassBoxes.Control"), PCWSTR::null()) {
                if std::env::args().any(|a| a == "--reset-graphics") {
                    // Test hook: make the running copy rebuild its graphics.
                    let _ = PostMessageW(Some(ctl), WM_APP + 51, WPARAM(0), LPARAM(0));
                } else {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                    let _ = PostMessageW(Some(ctl), WM_APP + 50, WPARAM(0), LPARAM(WM_LBUTTONUP as isize));
                }
            }
            return;
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // Started at sign-in, we can be ahead of Explorer: boxes sit on its
        // desktop window, so wait (briefly) for it to exist.
        wait_for_desktop();
        // OLE (not just COM) is needed for drag and drop.
        if let Err(e) = OleInitialize(None) {
            config::log(&format!("OleInitialize failed: {e}"));
            return;
        }
        let cfg = app::load_config();
        if let Err(e) = gfx::init(cfg.settings.font, cfg.settings.text_size) {
            config::log(&format!("graphics init failed: {e}"));
            return;
        }
        if let Err(e) = app::start(cfg) {
            config::log(&format!("start failed: {e}"));
            return;
        }
        if std::env::args().any(|a| a == "--settings") {
            settings::open(None);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
