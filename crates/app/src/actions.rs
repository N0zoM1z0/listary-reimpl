//! Executing items: open, run as administrator, reveal in Explorer, copy
//! path, and the native shell context menu.

use crate::util::{WStr, log, wide};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IContextMenu, IShellFolder,
    SEE_MASK_NOASYNC, SHBindToParent, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;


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
/// The shell's `IContextMenu` for `path` (loads its shell extensions).
pub fn shell_context_menu(hwnd: HWND, path: &str) -> windows::core::Result<IContextMenu> {
    let abs = pidl(path).ok_or_else(|| windows::core::Error::new(windows::Win32::Foundation::E_INVALIDARG, "bad path"))?;
    // SAFETY: COM calls on interfaces obtained here; the PIDL is freed below.
    let r = unsafe {
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        SHBindToParent(abs, Some(&mut child)).and_then(|folder: IShellFolder| {
            let children = [child as *const ITEMIDLIST];
            folder.GetUIObjectOf::<_, IContextMenu>(hwnd, &children, None)
        })
    };
    // SAFETY: allocated by SHParseDisplayName.
    unsafe { CoTaskMemFree(Some(abs as *const _)) };
    r
}

/// Put files on the clipboard like Explorer's Copy / Cut (`CF_HDROP` plus
/// "Preferred DropEffect"), ready to paste into any folder.
pub fn copy_files(hwnd: HWND, paths: &[&str], cut: bool) -> bool {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    use windows::Win32::UI::Shell::DROPFILES;
    let mut list: Vec<u16> = Vec::new();
    for p in paths {
        list.extend(p.encode_utf16());
        list.push(0);
    }
    list.push(0);
    let header = std::mem::size_of::<DROPFILES>();
    // SAFETY: standard clipboard sequence; each HGLOBAL belongs to the
    // clipboard once SetClipboardData succeeds.
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = (|| -> windows::core::Result<()> {
            let h: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, header + list.len() * 2)?;
            let base = GlobalLock(h) as *mut u8;
            let df = DROPFILES { pFiles: header as u32, fWide: true.into(), ..Default::default() };
            std::ptr::write_unaligned(base as *mut DROPFILES, df);
            std::ptr::copy_nonoverlapping(list.as_ptr(), base.add(header) as *mut u16, list.len());
            let _ = GlobalUnlock(h);
            SetClipboardData(15 /* CF_HDROP */, HANDLE(h.0))?;
            let fmt = RegisterClipboardFormatW(windows::core::w!("Preferred DropEffect"));
            let e: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, 4)?;
            *(GlobalLock(e) as *mut u32) = if cut { 2 /* DROPEFFECT_MOVE */ } else { 5 /* COPY | LINK */ };
            let _ = GlobalUnlock(e);
            SetClipboardData(fmt, HANDLE(e.0))?;
            Ok(())
        })()
        .is_ok();
        let _ = CloseClipboard();
        ok
    }
}

/// Run a user action (`Settings::actions`) on `path`.
pub fn run_action(hwnd: HWND, action: &lr_settings::model::ActionCommand, path: &str) -> bool {
    let args = lr_settings::model::expand_action(&action.parameters, path);
    let program = crate::portable::expand_env(&action.path);
    shell_execute(hwnd, &program, &args, if action.run_as_admin { Some("runas") } else { None }, None)
}

type Task = Box<dyn FnOnce() + Send>;

static LAUNCHER: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Task>>> = std::sync::OnceLock::new();

/// Run `f` on the launch thread (STA): opening files, revealing them and
/// saving history must not hold up the UI while the shell starts programs.
pub fn in_background(f: impl FnOnce() + Send + 'static) {
    let tx = LAUNCHER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Task>();
        std::thread::Builder::new()
            .name("launch".into())
            .spawn(move || {
                // SAFETY: per-thread COM initialisation for ShellExecuteEx & co.
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE);
                }
                while let Ok(task) = rx.recv() {
                    task();
                }
            })
            .expect("spawn launch thread");
        std::sync::Mutex::new(tx)
    });
    let _ = tx.lock().unwrap().send(Box::new(f));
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
