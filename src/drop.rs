//! OLE drop target: files dragged onto a box move into its folder.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::*;
use windows_core::implement;

use crate::boxwin;
use crate::shell::{self, WM_APP_DROP};

pub struct DropJob {
    pub paths: Vec<PathBuf>,
    pub copy: bool,
}

#[implement(IDropTarget)]
pub struct DropTarget {
    hwnd: HWND,
    folder: PathBuf,
    helper: Option<IDropTargetHelper>,
    paths: RefCell<Vec<PathBuf>>,
    /// Things with no file behind them (the Recycle Bin, This PC...):
    /// dropping one makes a shortcut to it, as Explorer does.
    links: RefCell<Vec<IShellItem>>,
    effect: Cell<DROPEFFECT>,
}

impl DropTarget {
    pub fn create(hwnd: HWND, folder: PathBuf) -> IDropTarget {
        let helper = unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
        DropTarget {
            hwnd,
            folder,
            helper,
            paths: RefCell::new(Vec::new()),
            links: RefCell::new(Vec::new()),
            effect: Cell::new(DROPEFFECT_NONE),
        }
        .into()
    }

    /// True when every dragged file already lives in this box's folder:
    /// dropping just rearranges them.
    fn same_folder(&self) -> bool {
        let paths = self.paths.borrow();
        !paths.is_empty() && paths.iter().all(|p| p.parent() == Some(self.folder.as_path()))
    }

    fn choose(&self, keys: MODIFIERKEYS_FLAGS, allowed: DROPEFFECT) -> DROPEFFECT {
        if self.paths.borrow().is_empty() {
            let link_ok = !self.links.borrow().is_empty() && allowed.0 & DROPEFFECT_LINK.0 != 0;
            return if link_ok { DROPEFFECT_LINK } else { DROPEFFECT_NONE };
        }
        if self.same_folder() {
            return if allowed.0 & DROPEFFECT_MOVE.0 != 0 { DROPEFFECT_MOVE } else { DROPEFFECT_NONE };
        }
        let want_copy = keys.0 & MK_CONTROL.0 != 0;
        if want_copy && allowed.0 & DROPEFFECT_COPY.0 != 0 {
            DROPEFFECT_COPY
        } else if allowed.0 & DROPEFFECT_MOVE.0 != 0 {
            DROPEFFECT_MOVE
        } else if allowed.0 & DROPEFFECT_COPY.0 != 0 {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        }
    }
}

fn pt(p: &POINTL) -> POINT {
    POINT { x: p.x, y: p.y }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        p: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        unsafe {
            let paths = data.as_ref().map(shell::hdrop_paths).unwrap_or_default();
            let mut links = Vec::new();
            if paths.is_empty() {
                if let Some(d) = data.as_ref() {
                    if let Ok(arr) = SHCreateShellItemArrayFromDataObject::<_, IShellItemArray>(d) {
                        for i in 0..arr.GetCount().unwrap_or(0) {
                            if let Ok(it) = arr.GetItemAt(i) {
                                links.push(it);
                            }
                        }
                    }
                }
            }
            *self.paths.borrow_mut() = paths;
            *self.links.borrow_mut() = links;
            let e = self.choose(keys, *effect);
            *effect = e;
            self.effect.set(e);
            if let (Some(h), Some(d)) = (&self.helper, data.as_ref()) {
                let _ = h.DragEnter(self.hwnd, d, &pt(p), e);
            }
            boxwin::set_drop_hover(self.hwnd, e != DROPEFFECT_NONE);
            boxwin::set_drop_point(self.hwnd, (e != DROPEFFECT_NONE).then(|| pt(p)));
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, p: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            let e = self.choose(keys, *effect);
            *effect = e;
            self.effect.set(e);
            if let Some(h) = &self.helper {
                let _ = h.DragOver(&pt(p), e);
            }
            boxwin::set_drop_point(self.hwnd, (e != DROPEFFECT_NONE).then(|| pt(p)));
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        unsafe {
            if let Some(h) = &self.helper {
                let _ = h.DragLeave();
            }
        }
        self.paths.borrow_mut().clear();
        self.links.borrow_mut().clear();
        boxwin::set_drop_hover(self.hwnd, false);
        boxwin::set_drop_point(self.hwnd, None);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        p: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        unsafe {
            let e = self.choose(keys, *effect);
            if let (Some(h), Some(d)) = (&self.helper, data.as_ref()) {
                let _ = h.Drop(d, &pt(p), e);
            }
            boxwin::set_drop_hover(self.hwnd, false);
            let same = self.same_folder();
            let paths = std::mem::take(&mut *self.paths.borrow_mut());
            let links = std::mem::take(&mut *self.links.borrow_mut());
            if e == DROPEFFECT_LINK && !links.is_empty() {
                let names: Vec<String> = links.iter().filter_map(|it| shell::make_link(it, &self.folder)).collect();
                if !names.is_empty() {
                    boxwin::place_dropped(self.hwnd, names, pt(p));
                }
            }
            if e != DROPEFFECT_NONE && !paths.is_empty() {
                // They land in the slot where they were let go.
                let names = paths.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
                boxwin::place_dropped(self.hwnd, names, pt(p));
            }
            if e != DROPEFFECT_NONE && !paths.is_empty() && !same {
                // Do the move after the drag finishes, so the source isn't held up.
                let job = Box::into_raw(Box::new(DropJob { paths, copy: e == DROPEFFECT_COPY }));
                if PostMessageW(Some(self.hwnd), WM_APP_DROP, WPARAM(0), LPARAM(job as isize)).is_err() {
                    drop(Box::from_raw(job));
                }
            }
            // We move the files ourselves, so the source must not delete anything.
            *effect = DROPEFFECT_NONE;
        }
        Ok(())
    }
}
