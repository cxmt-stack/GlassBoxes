//! Showing and hiding Explorer's own desktop icons. Only the icon list is
//! hidden: the files stay on the desktop, and quitting shows them again.

use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

fn find_defview() -> Option<HWND> {
    unsafe {
        // Usually under Progman; after the wallpaper changes it can move
        // under one of the WorkerW windows.
        if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
            if let Ok(v) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), PCWSTR::null()) {
                return Some(v);
            }
        }
        let mut worker: Option<HWND> = None;
        loop {
            let Ok(w) = FindWindowExW(None, worker, w!("WorkerW"), PCWSTR::null()) else { return None };
            if let Ok(v) = FindWindowExW(Some(w), None, w!("SHELLDLL_DefView"), PCWSTR::null()) {
                return Some(v);
            }
            worker = Some(w);
        }
    }
}

pub fn set_icons_visible(visible: bool) {
    unsafe {
        let Some(view) = find_defview() else { return };
        if let Ok(list) = FindWindowExW(Some(view), None, w!("SysListView32"), PCWSTR::null()) {
            let _ = ShowWindow(list, if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}
