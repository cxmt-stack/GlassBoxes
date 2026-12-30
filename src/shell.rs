//! Everything that talks to the Windows shell: folder listings, icons,
//! change notifications, moving files, context menus and the folder picker.

use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub const WM_APP_ICON: u32 = WM_APP + 1;
pub const WM_APP_CHANGED: u32 = WM_APP + 2;
pub const WM_APP_DROP: u32 = WM_APP + 3;

pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

fn display_name(path: &Path) -> String {
    let w = wide(path);
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_DISPLAYNAME,
        )
    };
    if ok != 0 {
        let len = info.szDisplayName.iter().position(|&c| c == 0).unwrap_or(0);
        if len > 0 {
            return String::from_utf16_lossy(&info.szDisplayName[..len]);
        }
    }
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Folder contents, sorted as the settings say. System files (desktop.ini)
/// are always skipped; hidden files only when `show_hidden` is off.
pub fn list(folder: &Path, s: &crate::config::Settings) -> Vec<Entry> {
    use crate::config::SortBy;
    let mut out = Vec::new();
    let mut keys = Vec::new();
    let Ok(rd) = std::fs::read_dir(folder) else { return out };
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        let attrs = md.file_attributes();
        if attrs & FILE_ATTRIBUTE_SYSTEM.0 != 0 || (!s.show_hidden && attrs & FILE_ATTRIBUTE_HIDDEN.0 != 0) {
            continue;
        }
        let path = e.path();
        let mut name = display_name(&path);
        // Shortcuts never show an extension, as on the desktop.
        for ext in [".lnk", ".url"] {
            if name.to_ascii_lowercase().ends_with(ext) {
                name.truncate(name.len() - ext.len());
            }
        }
        let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
        keys.push((ext, md.last_write_time(), md.file_size()));
        out.push(Entry { path, name, is_dir: md.is_dir() });
    }
    let mut idx: Vec<usize> = (0..out.len()).collect();
    idx.sort_by(|&i, &j| {
        let (a, b) = (&out[i], &out[j]);
        let dirs = if s.folders_first { b.is_dir.cmp(&a.is_dir) } else { std::cmp::Ordering::Equal };
        let by_name = || a.name.to_lowercase().cmp(&b.name.to_lowercase());
        let key = match s.sort {
            SortBy::Name => by_name(),
            SortBy::Type => keys[i].0.cmp(&keys[j].0).then_with(by_name),
            SortBy::Modified => keys[j].1.cmp(&keys[i].1).then_with(by_name), // newest first
            SortBy::Size => keys[j].2.cmp(&keys[i].2).then_with(by_name),     // biggest first
        };
        dirs.then(key)
    });
    let mut slots: Vec<Option<Entry>> = out.into_iter().map(Some).collect();
    idx.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// Icon pixels: top-down premultiplied BGRA.
pub struct IconPixels {
    pub path: PathBuf,
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

fn load_icon(path: &Path, size: i32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        // A shortcut to a Store app (Claude, ChatGPT...) holds only the app's
        // id. Asking Windows through the shortcut can give the blank "unknown
        // file" page once the app has updated, so ask for the app itself.
        repair_link(path);
        let src = match store_app_id(path) {
            Some(id) => format!("shell:AppsFolder\\{id}"),
            None => path.to_string_lossy().into_owned(),
        };
        let w: Vec<u16> = src.encode_utf16().chain(std::iter::once(0)).collect();
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None).ok()?;
        let fac: IShellItemImageFactory = item.cast().ok()?;
        let hb = fac
            .GetImage(SIZE { cx: size, cy: size }, SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK)
            .ok()?;
        let mut bm = BITMAP::default();
        GetObjectW(
            HGDIOBJ(hb.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut _),
        );
        let (bw, bh) = (bm.bmWidth, bm.bmHeight.abs());
        if bw <= 0 || bh <= 0 {
            let _ = DeleteObject(HGDIOBJ(hb.0));
            return None;
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bw,
                biHeight: -bh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (bw * bh * 4) as usize];
        let hdc = GetDC(None);
        let rows = GetDIBits(
            hdc,
            hb,
            0,
            bh as u32,
            Some(px.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, hdc);
        let _ = DeleteObject(HGDIOBJ(hb.0));
        if rows == 0 {
            return None;
        }
        // Thumbnails of photos often come without alpha: make them opaque.
        if px.chunks_exact(4).all(|p| p[3] == 0) {
            for p in px.chunks_exact_mut(4) {
                p[3] = 255;
            }
        }
        Some((bw as u32, bh as u32, px))
    }
}

/// Loads icons off the UI thread and posts each one back as it is ready.
pub fn load_icons(hwnd: HWND, paths: Vec<PathBuf>, size: i32) {
    if paths.is_empty() {
        return;
    }
    let hwnd = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        // Store apps' icons (Claude, ChatGPT...) can fail while the shell is
        // still starting up, so the ones that fail are tried again a few
        // times, a little later each time.
        let mut todo = paths;
        for wait in [0u64, 1500, 4000, 10000, 30000] {
            if todo.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(wait));
            let mut failed = Vec::new();
            for path in todo {
                let got = load_icon(&path, size);
                let Some((w, h, px)) = got else {
                    failed.push(path);
                    continue;
                };
                let msg = Box::into_raw(Box::new(IconPixels { path, w, h, px }));
                if PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_APP_ICON,
                    WPARAM(0),
                    LPARAM(msg as isize),
                )
                .is_err()
                {
                    drop(Box::from_raw(msg));
                    CoUninitialize();
                    return; // window is gone
                }
            }
            todo = failed;
        }
        CoUninitialize();
    });
}

/// Watches a folder and posts WM_APP_CHANGED when something changes in it.
pub struct Watcher {
    stop: HANDLE,
}

impl Watcher {
    pub fn start(hwnd: HWND, folder: &Path) -> Option<Watcher> {
        unsafe {
            let stop = CreateEventW(None, true, false, PCWSTR::null()).ok()?;
            let w = wide(folder);
            let change = FindFirstChangeNotificationW(
                PCWSTR(w.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_ATTRIBUTES
                    | FILE_NOTIFY_CHANGE_LAST_WRITE,
            );
            let Ok(change) = change else {
                let _ = CloseHandle(stop);
                return None;
            };
            let (hwnd, stop_raw, change_raw) = (hwnd.0 as isize, stop.0 as isize, change.0 as isize);
            std::thread::spawn(move || {
                let handles = [HANDLE(change_raw as *mut _), HANDLE(stop_raw as *mut _)];
                loop {
                    let r = WaitForMultipleObjects(&handles, false, INFINITE);
                    if r != WAIT_OBJECT_0 {
                        break;
                    }
                    let _ = PostMessageW(
                        Some(HWND(hwnd as *mut _)),
                        WM_APP_CHANGED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                    if FindNextChangeNotification(handles[0]).is_err() {
                        break;
                    }
                }
                let _ = FindCloseChangeNotification(handles[0]);
                let _ = CloseHandle(handles[1]);
            });
            Some(Watcher { stop })
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // The watcher thread closes the handle once it sees the event.
        unsafe {
            let _ = SetEvent(self.stop);
        }
    }
}

/// Opens a web address in the default browser.
pub fn open_url(hwnd: HWND, url: &str) {
    let w: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        ShellExecuteW(Some(hwnd), w!("open"), PCWSTR(w.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

pub fn open(hwnd: HWND, path: &Path) {
    let w = wide(path);
    let dir = path.parent().map(wide).unwrap_or_else(|| vec![0]);
    unsafe {
        // Boxes never take focus, so Windows wouldn't let the app they start
        // come to the front either: it would only flash on the taskbar. The
        // click was ours, so we may pass the right to the app (or to the
        // copy already running, for apps that allow only one).
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        ShellExecuteW(
            Some(hwnd),
            w!("open"),
            PCWSTR(w.as_ptr()),
            PCWSTR::null(),
            PCWSTR(dir.as_ptr()),
            SW_SHOWNORMAL,
        );
    }
}

pub fn desktop_dir() -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Moves (or copies) files into `dest` through the shell, so you get the
/// normal progress, conflict and undo behaviour of Explorer.
pub fn transfer(hwnd: HWND, paths: &[PathBuf], dest: &Path, copy: bool) -> Result<()> {
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOwnerWindow(hwnd)?;
        op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR)?;
        let dw = wide(dest);
        let dest_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(dw.as_ptr()), None)?;
        let mut any = false;
        for p in paths {
            if p.parent() == Some(dest) {
                continue; // already here
            }
            let pw = wide(p);
            let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(pw.as_ptr()), None)
            else {
                continue;
            };
            if copy {
                op.CopyItem(&item, &dest_item, PCWSTR::null(), None)?;
            } else {
                op.MoveItem(&item, &dest_item, PCWSTR::null(), None)?;
            }
            any = true;
        }
        if any {
            op.PerformOperations()?;
        }
        Ok(())
    }
}

/// Lets you drag a file out of a box onto the desktop, Explorer or another box.
pub fn drag_out(hwnd: HWND, path: &Path) {
    unsafe {
        let w = wide(path);
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None) else {
            return;
        };
        let Ok(data) = item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else { return };
        let _ = SHDoDragDrop(
            Some(hwnd),
            &data,
            None,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
        );
    }
}

/// Paths in a dragged data object (CF_HDROP), if it carries files.
pub fn hdrop_paths(data: &IDataObject) -> Vec<PathBuf> {
    let mut out = Vec::new();
    unsafe {
        let fmt = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let Ok(mut med) = data.GetData(&fmt) else { return out };
        let hdrop = HDROP(med.u.hGlobal.0);
        let n = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..n {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(hdrop, i, Some(&mut buf));
            buf.truncate(len);
            out.push(PathBuf::from(String::from_utf16_lossy(&buf)));
        }
        ReleaseStgMedium(&mut med);
    }
    out
}

pub const CMD_SHELL_LAST: u32 = 0x7FFF;

/// Shows Explorer's own right-click menu for a file, with our extra entries
/// (ids above CMD_SHELL_LAST) on top. Returns one of our ids if chosen.
pub fn item_menu(hwnd: HWND, path: &Path, pt: POINT, extra: &[(u32, &str)]) -> Option<u32> {
    unsafe {
        let w = wide(path);
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None).ok()?;
        let cm: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject).ok()?;
        let menu = CreatePopupMenu().ok()?;
        for (i, (id, text)) in extra.iter().enumerate() {
            let t = wide(text);
            let _ = InsertMenuW(menu, i as u32, MF_BYPOSITION | MF_STRING, *id as usize, PCWSTR(t.as_ptr()));
        }
        let first = if extra.is_empty() {
            0
        } else {
            let _ = InsertMenuW(menu, extra.len() as u32, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null());
            extra.len() as u32 + 1
        };
        let _ = cm.QueryContextMenu(menu, first, 1, CMD_SHELL_LAST, CMF_NORMAL | CMF_CANRENAME);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        )
        .0 as u32;
        let mut chosen = None;
        if cmd > CMD_SHELL_LAST {
            chosen = Some(cmd);
        } else if cmd >= 1 {
            let info = CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                hwnd,
                lpVerb: PCSTR((cmd - 1) as usize as *const u8),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            let _ = cm.InvokeCommand(&info);
        }
        let _ = DestroyMenu(menu);
        chosen
    }
}

/// Opens Explorer at the file's folder with the file selected.
pub fn locate(path: &Path) {
    unsafe {
        let w = wide(path);
        let pidl = ILCreateFromPathW(PCWSTR(w.as_ptr()));
        if !pidl.is_null() {
            let _ = SHOpenFolderAndSelectItems(pidl, None, 0);
            ILFree(Some(pidl));
        }
    }
}

/// The shell's own name for what a shortcut points to, such as
/// `::{645FF040-...}` for the Recycle Bin or an app id for a Store app.
fn link_parsing_name(link: &IShellLinkW) -> Option<String> {
    unsafe {
        let pidl = link.GetIDList().ok()?;
        if pidl.is_null() {
            return None;
        }
        let name = SHGetNameFromIDList(pidl, SIGDN_DESKTOPABSOLUTEPARSING);
        ILFree(Some(pidl));
        let name = name.ok()?;
        let s = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        s
    }
}

/// Apps that update themselves into a new folder per version (Roblox,
/// WPS Office...) leave shortcuts pointing at a folder that's gone or
/// emptied. This finds the same file in a sibling folder, newest first:
/// ...\Versions\version-old\RobloxPlayerBeta.exe becomes
/// ...\Versions\version-new\RobloxPlayerBeta.exe.
fn find_moved(p: &Path) -> Option<PathBuf> {
    let mut level = p.parent()?;
    for _ in 0..4 {
        let parent = level.parent()?;
        if parent.parent().is_none() {
            return None; // never search a whole drive
        }
        let rest = p.strip_prefix(level).ok()?;
        if let Ok(rd) = std::fs::read_dir(parent) {
            let mut found: Vec<(std::time::SystemTime, PathBuf)> = rd
                .flatten()
                .filter(|e| e.path() != level && e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path().join(rest))
                .filter(|c| c.exists())
                .map(|c| (std::fs::metadata(&c).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), c))
                .collect();
            found.sort_by(|a, b| b.0.cmp(&a.0));
            if let Some((_, c)) = found.into_iter().next() {
                return Some(c);
            }
        }
        level = parent;
    }
    None
}

/// Fills in %VARIABLES% like %LOCALAPPDATA%.
fn expand(s: &str) -> String {
    let mut out = String::new();
    let mut parts = s.split('%');
    out.push_str(parts.next().unwrap_or(""));
    let rest: Vec<&str> = parts.collect();
    let mut i = 0;
    while i < rest.len() {
        if i + 1 < rest.len() {
            match std::env::var(rest[i]) {
                Ok(v) if !rest[i].is_empty() => {
                    out.push_str(&v);
                    out.push_str(rest[i + 1]);
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        out.push('%');
        out.push_str(rest[i]);
        i += 1;
    }
    out
}

fn str_of(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Mends a shortcut whose program or icon moved to a new version folder,
/// so it opens again and shows its real icon. Returns true if it changed.
pub fn repair_link(path: &Path) -> bool {
    let Some(link) = load_link(path) else { return false };
    unsafe {
        let mut buf = [0u16; 1024];
        let _ = link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32);
        let target = str_of(&buf);
        let mut ibuf = [0u16; 1024];
        let mut index = 0i32;
        let _ = link.GetIconLocation(&mut ibuf, &mut index);
        let icon = str_of(&ibuf);
        let mut wbuf = [0u16; 1024];
        let _ = link.GetWorkingDirectory(&mut wbuf);
        let workdir = str_of(&wbuf);

        let moved = |s: &str| -> Option<PathBuf> {
            if s.is_empty() {
                return None;
            }
            let p = PathBuf::from(expand(s));
            if p.exists() { None } else { find_moved(&p) }
        };
        let new_target = moved(&target);
        let new_icon = moved(&icon);
        if new_target.is_none() && new_icon.is_none() {
            return false;
        }
        let set = |p: &Path| -> Vec<u16> { wide(p) };
        if let Some(t) = &new_target {
            let _ = link.SetPath(PCWSTR(set(t).as_ptr()));
            // The working folder usually is the old program's folder.
            let old_dir = PathBuf::from(expand(&target)).parent().map(|d| d.to_path_buf());
            if workdir.is_empty() || old_dir.is_some_and(|d| PathBuf::from(expand(&workdir)) == d) {
                if let Some(d) = t.parent() {
                    let _ = link.SetWorkingDirectory(PCWSTR(set(d).as_ptr()));
                }
            }
        }
        if let Some(i) = &new_icon {
            let _ = link.SetIconLocation(PCWSTR(set(i).as_ptr()), index);
        } else if new_target.is_some() && !icon.is_empty() && !PathBuf::from(expand(&icon)).exists() {
            let _ = link.SetIconLocation(PCWSTR::null(), 0);
        }
        let Ok(file) = link.cast::<IPersistFile>() else { return false };
        let ok = file.Save(PCWSTR(set(path).as_ptr()), true).is_ok();
        if ok {
            crate::config::log(&format!("repaired shortcut {}", path.display()));
        }
        ok
    }
}

/// The app id (like "Claude_pzs8sxrjxfjjc!Claude") of a shortcut to a
/// Store app, which has no file to point at.
fn store_app_id(path: &Path) -> Option<String> {
    let link = load_link(path)?;
    unsafe {
        let mut buf = [0u16; 260];
        let _ = link.GetPath(&mut buf, std::ptr::null_mut(), 0);
        if buf[0] != 0 {
            return None; // an ordinary shortcut to a file
        }
    }
    let id = link_parsing_name(&link)?.rsplit('\\').next()?.to_string();
    id.contains('!').then_some(id)
}

fn load_link(path: &Path) -> Option<IShellLinkW> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    if ext != "lnk" {
        return None;
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        let w = wide(path);
        file.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        Some(link)
    }
}

const RECYCLE_BIN: &str = "{645FF040-5081-101B-9F08-00AA002F954E}";

/// True for a shortcut to the Recycle Bin.
pub fn is_recycle_bin_link(path: &Path) -> bool {
    load_link(path).and_then(|l| link_parsing_name(&l)).is_some_and(|n| n.to_ascii_uppercase().contains(RECYCLE_BIN))
}

/// Empties the Recycle Bin, with Windows' own "are you sure" question.
pub fn empty_recycle_bin(hwnd: HWND) {
    unsafe {
        let _ = SHEmptyRecycleBinW(Some(hwnd), PCWSTR::null(), 0);
    }
}

/// Saves a shortcut to a shell item (the Recycle Bin, This PC, Control
/// Panel...) in `folder`, named after it. Returns the new file's name.
pub fn make_link(item: &IShellItem, folder: &Path) -> Option<String> {
    unsafe {
        let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let display = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        let clean: String = display?.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
        let mut file = folder.join(format!("{clean}.lnk"));
        let mut n = 2;
        while file.exists() {
            file = folder.join(format!("{clean} ({n}).lnk"));
            n += 1;
        }
        let pidl = SHGetIDListFromObject(item).ok()?;
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let ok = link.SetIDList(pidl).is_ok();
        ILFree(Some(pidl));
        if !ok {
            return None;
        }
        let pf: IPersistFile = link.cast().ok()?;
        let w = wide(&file);
        pf.Save(PCWSTR(w.as_ptr()), true).ok()?;
        file.file_name().map(|n| n.to_string_lossy().into_owned())
    }
}

/// Where a shortcut (.lnk) points, if that's a file or folder that exists.
/// Store apps and web links have no location, so they give None.
pub fn shortcut_target(path: &Path) -> Option<PathBuf> {
    let link = load_link(path)?;
    unsafe {
        let mut buf = [0u16; 1024];
        let _ = link.GetPath(&mut buf, std::ptr::null_mut(), 0);
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if n > 0 {
            let target = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
            if target.exists() {
                return Some(target);
            }
        }
        // A Store-style app (like Claude or ChatGPT) has no file path, only
        // an app id: find the folder Windows installed its package in.
        let aumid = link_parsing_name(&link)?.rsplit('\\').next()?.to_string();
        package_folder(aumid.split('!').next()?)
    }
}

/// The install folder of the newest package in a package family
/// (the part of an app id before the "!").
fn package_folder(family: &str) -> Option<PathBuf> {
    use windows::Win32::Storage::Packaging::Appx::*;
    if !family.contains('_') {
        return None;
    }
    let fam: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let (mut count, mut len) = (0u32, 0u32);
        let _ = FindPackagesByPackageFamily(PCWSTR(fam.as_ptr()), PACKAGE_FILTER_HEAD, &mut count, None, &mut len, None, None);
        if count == 0 || len == 0 {
            return None;
        }
        let mut names = vec![PWSTR::null(); count as usize];
        let mut buf = vec![0u16; len as usize];
        let r = FindPackagesByPackageFamily(
            PCWSTR(fam.as_ptr()),
            PACKAGE_FILTER_HEAD,
            &mut count,
            Some(names.as_mut_ptr()),
            &mut len,
            Some(PWSTR(buf.as_mut_ptr())),
            None,
        );
        if r != ERROR_SUCCESS {
            return None;
        }
        let full = PCWSTR(names.first()?.0);
        let mut plen = 0u32;
        let _ = GetPackagePathByFullName(full, &mut plen, None);
        let mut path = vec![0u16; plen.max(1) as usize];
        if GetPackagePathByFullName(full, &mut plen, Some(PWSTR(path.as_mut_ptr()))) != ERROR_SUCCESS {
            return None;
        }
        let n = path.iter().position(|&c| c == 0).unwrap_or(path.len());
        let p = PathBuf::from(String::from_utf16_lossy(&path[..n]));
        p.exists().then_some(p)
    }
}

pub fn properties(hwnd: HWND, path: &Path) {
    let w = wide(path);
    unsafe {
        let _ = SHObjectProperties(Some(hwnd), SHOP_FILEPATH, PCWSTR(w.as_ptr()), PCWSTR::null());
    }
}

/// Sends a file to the Recycle Bin, with Explorer's usual confirmation.
pub fn recycle(hwnd: HWND, path: &Path) -> Result<()> {
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOwnerWindow(hwnd)?;
        op.SetOperationFlags(FOF_ALLOWUNDO)?;
        let w = wide(path);
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)?;
        op.DeleteItem(&item, None)?;
        op.PerformOperations()
    }
}

/// Runs a shell file operation on its own thread, so a slow move or a
/// "file in use" prompt never freezes the boxes. The folder watcher
/// refreshes the boxes when it's done.
fn in_background(hwnd: HWND, job: impl FnOnce(HWND) -> Result<()> + Send + 'static) {
    let raw = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        if let Err(e) = job(HWND(raw as *mut _)) {
            crate::config::log(&format!("file operation failed: {e}"));
        }
        CoUninitialize();
    });
}

pub fn transfer_async(hwnd: HWND, paths: Vec<PathBuf>, dest: PathBuf, copy: bool) {
    in_background(hwnd, move |h| transfer(h, &paths, &dest, copy));
}

pub fn recycle_async(hwnd: HWND, path: PathBuf) {
    in_background(hwnd, move |h| recycle(h, &path));
}
