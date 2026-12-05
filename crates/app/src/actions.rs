//! Executing items: open, run as administrator, reveal in Explorer, copy
//! path, and the native shell context menu.

use crate::util::{WStr, log, wide};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, IContextMenu, IShellFolder,
    SEE_MASK_NOASYNC, SHBindToParent, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx};
use windows::core::{PCSTR, PCWSTR};

/// `CMINVOKECOMMANDINFOEX` carries UTF-16 verbs (not exported by windows-rs).
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;

/// `ShellExecuteExW` with an optional verb (`runas` for elevation).
pub fn shell_execute(hwnd: HWND, target: &str, args: &str, verb: Option<&str>, dir: Option<&str>) -> bool {
    let file = WStr::new(target);
    let params = WStr::new(args);
    let verb_w = verb.map(WStr::new);
    let dir_w = dir.map(WStr::new);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        hwnd,
        lpVerb: verb_w.as_ref().map_or(PCWSTR::null(), WStr::pcwstr),
        lpFile: file.pcwstr(),
        lpParameters: if args.is_empty() { PCWSTR::null() } else { params.pcwstr() },
        lpDirectory: dir_w.as_ref().map_or(PCWSTR::null(), WStr::pcwstr),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: all strings outlive the call.
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => true,
        Err(e) => {
            log(&format!("open {target}: {e}"));
            false
        }
    }
}

pub fn open(hwnd: HWND, target: &str, args: &str, admin: bool) -> bool {
    let dir = std::path::Path::new(target).parent().map(|p| p.to_string_lossy().into_owned()).filter(|d| !d.is_empty());
    shell_execute(hwnd, target, args, if admin { Some("runas") } else { None }, dir.as_deref())
}

/// Parse a path into an absolute PIDL (free with `CoTaskMemFree`).
fn pidl(path: &str) -> Option<*mut ITEMIDLIST> {
    let p = WStr::new(path);
    let mut out: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: out-param receives a CoTaskMem allocation on success.
    unsafe { SHParseDisplayName(p.pcwstr(), None, &mut out, 0, None).ok()? };
    (!out.is_null()).then_some(out)
}

/// Open the containing folder with the item selected.
pub fn reveal(path: &str) -> bool {
    let Some(p) = pidl(path) else { return false };
    // SAFETY: valid absolute PIDL; freed below.
    let ok = unsafe { SHOpenFolderAndSelectItems(p, None, 0).is_ok() };
    // SAFETY: allocated by SHParseDisplayName.
    unsafe { CoTaskMemFree(Some(p as *const _)) };
    ok
}

pub fn copy_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let w = wide(text);
    // SAFETY: standard clipboard sequence; the HGLOBAL is owned by the
    // clipboard after SetClipboardData succeeds.
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = (|| -> windows::core::Result<()> {
            let h: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2)?;
            let dst = GlobalLock(h) as *mut u16;
            std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
            let _ = GlobalUnlock(h);
            SetClipboardData(13 /* CF_UNICODETEXT */, HANDLE(h.0))?;
            Ok(())
        })()
        .is_ok();
        let _ = CloseClipboard();
        ok
    }
}

/// Show the Explorer context menu of `path` at screen point `pt`.
pub fn context_menu(hwnd: HWND, path: &str, pt: POINT) -> bool {
    let Some(abs) = pidl(path) else { return false };
    let result = (|| -> windows::core::Result<bool> {
        // SAFETY: COM calls on interfaces obtained here; the menu is destroyed below.
        unsafe {
            let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
            let folder: IShellFolder = SHBindToParent(abs, Some(&mut child))?;
            let children = [child as *const ITEMIDLIST];
            let cm: IContextMenu = folder.GetUIObjectOf(hwnd, &children, None)?;
            let menu = CreatePopupMenu()?;
            cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL)?;
            let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, hwnd, None).0;
            if cmd > 0 {
                let verb = (cmd - 1) as usize;
                let info = CMINVOKECOMMANDINFOEX {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                    fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                    hwnd,
                    lpVerb: PCSTR(verb as *const u8),
                    lpVerbW: PCWSTR(verb as *const u16),
                    nShow: SW_SHOWNORMAL.0,
                    ptInvoke: pt,
                    ..Default::default()
                };
                cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO)?;
            }
            let _ = DestroyMenu(menu);
            Ok(cmd > 0)
        }
    })();
    // SAFETY: allocated by SHParseDisplayName.
    unsafe { CoTaskMemFree(Some(abs as *const _)) };
    result.unwrap_or_else(|e| {
        log(&format!("context menu {path}: {e}"));
        false
    })
}

/// `mkdir name` / `touch name` in `folder`; returns the new path.
pub fn create_in(folder: &str, name: &str, dir: bool) -> std::io::Result<String> {
    let name = if name.trim().is_empty() { if dir { "New folder" } else { "New file.txt" } } else { name.trim() };
    let p = std::path::Path::new(folder).join(name);
    if dir {
        std::fs::create_dir_all(&p)?;
    } else {
        std::fs::OpenOptions::new().create_new(true).write(true).open(&p)?;
    }
    Ok(p.to_string_lossy().into_owned())
}

/// Drag `path` out of our window (drop into Explorer, editors, mail, ...).
/// Runs the OLE drag loop; returns once the drop finished or was cancelled.
pub fn begin_drag(hwnd: HWND, path: &str) -> bool {
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
    use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName, SHDoDragDrop};
    let p = WStr::new(path);
    // SAFETY: COM calls on interfaces created here; OLE is initialised on the UI thread.
    let r = unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItem>(p.pcwstr(), None)
            .and_then(|item| item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject))
            .and_then(|data| SHDoDragDrop(hwnd, &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK))
    };
    r.map_err(|e| log(&format!("drag {path}: {e}"))).is_ok()
}
