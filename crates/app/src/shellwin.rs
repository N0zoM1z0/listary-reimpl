//! Shell window introspection and navigation, out of process:
//! classify the foreground window, list folders open in Explorer (COM
//! `IShellWindows`) and in adapted file apps, and navigate Explorer windows,
//! common file dialogs, third-party file managers and adapted apps.

use crate::fileapps::{self, FileApp};
use crate::util::{WStr, from_wide};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{IShellWindows, IWebBrowser2, ShellWindows};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BSTR, Interface, VARIANT};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Explorer,
    FileDialog,
    Desktop,
    /// A third-party file manager from `Settings::integrations` (index).
    External(usize),
    /// A file app handled by a built-in adapter (`fileapps`).
    App(FileApp),
    Other,
}

impl WindowKind {
    /// File dialogs and dialog-like file apps: Quick Switch targets.
    pub fn is_dialog(self) -> bool {
        matches!(self, WindowKind::FileDialog) || matches!(self, WindowKind::App(a) if a.is_dialog())
    }

    /// Windows that folder results open in (instead of a new Explorer window).
    pub fn is_navigable(self) -> bool {
        matches!(self, WindowKind::Explorer | WindowKind::FileDialog | WindowKind::External(_) | WindowKind::App(_))
    }
}

static INTEGRATIONS: std::sync::RwLock<Vec<lr_settings::model::FileManagerIntegration>> = std::sync::RwLock::new(Vec::new());

/// Replace the configured third-party file manager integrations.
pub fn set_integrations(list: Vec<lr_settings::model::FileManagerIntegration>) {
    *INTEGRATIONS.write().unwrap() = list.into_iter().filter(|i| i.enabled).collect();
}

pub fn foreground() -> HWND {
    // SAFETY: plain query.
    unsafe { GetForegroundWindow() }
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: buffer sized as passed.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Depth-first search for a descendant of `class`.
pub fn find_descendant(parent: HWND, class: &str) -> Option<HWND> {
    struct Ctx<'a> {
        class: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> windows::Win32::Foundation::BOOL {
        // SAFETY: lp is the &mut Ctx passed below.
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        if class_name(hwnd) == ctx.class {
            ctx.found = Some(hwnd);
            return false.into();
        }
        true.into()
    }
    let mut ctx = Ctx { class, found: None };
    // SAFETY: callback only lives for the duration of the call.
    unsafe {
        let _ = EnumChildWindows(parent, Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

pub fn classify(hwnd: HWND) -> WindowKind {
    if hwnd.0.is_null() {
        return WindowKind::Other;
    }
    let class = class_name(hwnd);
    match class.as_str() {
        "CabinetWClass" | "ExploreWClass" => return WindowKind::Explorer,
        "Progman" | "WorkerW" => return WindowKind::Desktop,
        "#32770" if is_file_dialog(hwnd) => return WindowKind::FileDialog,
        _ => {}
    }
    if let Some(i) = INTEGRATIONS.read().unwrap().iter().position(|i| i.window_class.eq_ignore_ascii_case(&class)) {
        return WindowKind::External(i);
    }
    fileapps::detect(hwnd).map_or(WindowKind::Other, WindowKind::App)
}

/// Common file dialog: a `#32770` with a shell view and a file-name box.
fn is_file_dialog(hwnd: HWND) -> bool {
    find_descendant(hwnd, "SHELLDLL_DefView").is_some() && file_name_edit(hwnd).is_some()
}

/// Descendant (any depth) with control id `id`.
fn find_by_id(parent: HWND, id: i32) -> Option<HWND> {
    struct Ctx {
        id: i32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> windows::Win32::Foundation::BOOL {
        // SAFETY: lp is the &mut Ctx passed below.
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        // SAFETY: plain query.
        if unsafe { GetDlgCtrlID(hwnd) } == ctx.id {
            ctx.found = Some(hwnd);
            return false.into();
        }
        true.into()
    }
    let mut ctx = Ctx { id, found: None };
    // SAFETY: EnumChildWindows walks all descendants; callback used only during the call.
    unsafe {
        let _ = EnumChildWindows(parent, Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

/// The dialog's file-name edit control: inside the combo box with id
/// 0x47C (nested under `DUIViewWndClassName` in Vista-style dialogs), or the
/// legacy edit with id 0x480.
fn file_name_edit(dlg: HWND) -> Option<HWND> {
    // Save dialogs: FloatNotifySink > ComboBox (0x3E9) > Edit.
    if let Some(sink) = find_descendant(dlg, "FloatNotifySink") {
        if let Some(edit) = find_descendant(sink, "Edit") {
            return Some(edit);
        }
    }
    if let Some(combo) = find_by_id(dlg, 0x47C) {
        if class_name(combo) == "Edit" {
            return Some(combo);
        }
        if let Some(edit) = find_descendant(combo, "Edit") {
            return Some(edit);
        }
    }
    find_by_id(dlg, 0x480).filter(|h| class_name(*h) == "Edit")
}

/// Keyboard focus is in the item list (not in a rename box or address bar).
pub fn focus_in_item_view(top: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo};
    // SAFETY: plain queries.
    unsafe {
        let tid = GetWindowThreadProcessId(top, None);
        let mut gti = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if GetGUIThreadInfo(tid, &mut gti).is_err() || gti.hwndFocus.0.is_null() {
            return false;
        }
        let cls = class_name(gti.hwndFocus);
        if cls != "DirectUIHWND" && cls != "SysListView32" {
            return false;
        }
        let parent = GetParent(gti.hwndFocus).unwrap_or_default();
        class_name(parent) == "SHELLDLL_DefView"
    }
}

/// The foreground window covers its whole monitor (games, presentations).
pub fn foreground_is_fullscreen() -> bool {
    let fg = foreground();
    if fg.0.is_null() || classify(fg) == WindowKind::Desktop {
        return false;
    }
    // SAFETY: plain queries.
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        r.left <= mi.rcMonitor.left && r.top <= mi.rcMonitor.top && r.right >= mi.rcMonitor.right && r.bottom >= mi.rcMonitor.bottom
    }
}

/// A window showing a folder: Explorer, or an adapted file app.
#[derive(Clone, Debug)]
pub struct OpenFolder {
    pub hwnd: HWND,
    pub path: String,
    /// `None` for Explorer.
    pub app: Option<FileApp>,
}

fn shell_windows() -> Option<IShellWindows> {
    // SAFETY: COM is initialised on the UI thread at startup.
    unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok() }
}

/// `file:///C:/Some%20Dir` → `C:\Some Dir`.
pub fn file_url_to_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file:///").or_else(|| url.strip_prefix("file://"))?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'/' { b'\\' } else { bytes[i] });
        i += 1;
    }
    let s = String::from_utf8(out).ok()?;
    // UNC paths come as file://server/share.
    Some(if url.starts_with("file:///") { s } else { format!(r"\\{s}") })
}

/// File-system folders open in Explorer and in adapted file apps (Files,
/// OneCommander), most recently active first.
pub fn open_folders() -> Vec<OpenFolder> {
    let mut found = Vec::new();
    if let Some(sw) = shell_windows() {
        // SAFETY: COM calls on valid interfaces.
        unsafe {
            let count = sw.Count().unwrap_or(0);
            for i in 0..count {
                let Ok(disp) = sw.Item(&VARIANT::from(i)) else { continue };
                let Ok(wb) = disp.cast::<IWebBrowser2>() else { continue };
                let hwnd = HWND(wb.HWND().map(|h| h.0 as *mut _).unwrap_or(std::ptr::null_mut()));
                let url: BSTR = wb.LocationURL().unwrap_or_default();
                if let Some(path) = file_url_to_path(&url.to_string()) {
                    found.push(OpenFolder { hwnd, path, app: None });
                }
            }
        }
    }
    // Order by z-order (top-most first); pick up file-app windows on the way.
    let mut ordered = Vec::new();
    // SAFETY: walking top-level windows.
    unsafe {
        let mut w = GetTopWindow(None).unwrap_or_default();
        while !w.0.is_null() {
            if let Some(pos) = found.iter().position(|f| f.hwnd == w) {
                ordered.push(found.remove(pos));
            } else if IsWindowVisible(w).as_bool() {
                if let Some(app) = fileapps::detect(w).filter(|a| a.provides_folders()) {
                    if let Some(path) = fileapps::current_folder(w, app) {
                        ordered.push(OpenFolder { hwnd: w, path, app: Some(app) });
                    }
                }
            }
            w = GetWindow(w, GW_HWNDNEXT).unwrap_or_default();
        }
    }
    ordered.extend(found);
    ordered
}

/// The last [`open_folders`] result: (window, path, app), newest first.
type FolderSnapshot = Vec<(isize, String, Option<FileApp>)>;
static FOLDERS: std::sync::Mutex<Option<FolderSnapshot>> = std::sync::Mutex::new(None);
static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static REFRESH_TX: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<()>>> = std::sync::OnceLock::new();

/// Re-read the open folders on a background thread (asking Explorer over
/// COM can take long when it is busy); coalesced.
pub fn refresh_open_folders() {
    if REFRESHING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let tx = REFRESH_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("open-folders".into())
            .spawn(move || {
                // SAFETY: per-thread COM initialisation for IShellWindows.
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
                }
                while rx.recv().is_ok() {
                    while rx.try_recv().is_ok() {}
                    let snapshot: FolderSnapshot = open_folders().into_iter().map(|f| (f.hwnd.0 as isize, f.path, f.app)).collect();
                    *FOLDERS.lock().unwrap() = Some(snapshot);
                    REFRESHING.store(false, std::sync::atomic::Ordering::SeqCst);
                }
            })
            .expect("spawn open-folders thread");
        std::sync::Mutex::new(tx)
    });
    let _ = tx.lock().unwrap().send(());
}

/// [`open_folders`] without waiting for Explorer: the last background
/// snapshot (refreshed again now for next time). Menus use this; the
/// first call ever reads synchronously.
pub fn open_folders_cached() -> Vec<OpenFolder> {
    let snapshot = FOLDERS.lock().unwrap().clone();
    match snapshot {
        Some(v) => {
            refresh_open_folders();
            v.into_iter()
                // SAFETY: plain query.
                .filter(|(h, _, _)| unsafe { IsWindow(HWND(*h as *mut _)).as_bool() })
                .map(|(h, path, app)| OpenFolder { hwnd: HWND(h as *mut _), path, app })
                .collect()
        }
        None => {
            let v = open_folders();
            *FOLDERS.lock().unwrap() = Some(v.iter().map(|f| (f.hwnd.0 as isize, f.path.clone(), f.app)).collect());
            v
        }
    }
}

/// Folder shown by an Explorer window (one COM lookup, no window walk).
pub fn explorer_folder_of(hwnd: HWND) -> Option<String> {
    let sw = shell_windows()?;
    // SAFETY: COM calls on valid interfaces.
    unsafe {
        for i in 0..sw.Count().unwrap_or(0) {
            let Ok(disp) = sw.Item(&VARIANT::from(i)) else { continue };
            let Ok(wb) = disp.cast::<IWebBrowser2>() else { continue };
            if wb.HWND().map(|h| h.0 as *mut core::ffi::c_void) == Ok(hwnd.0) {
                return file_url_to_path(&wb.LocationURL().unwrap_or_default().to_string());
            }
        }
    }
    None
}

/// Navigate an Explorer window to `path`.
pub fn explorer_navigate(hwnd: HWND, path: &str) -> bool {
    let Some(sw) = shell_windows() else { return false };
    // SAFETY: COM calls on valid interfaces.
    unsafe {
        let count = sw.Count().unwrap_or(0);
        for i in 0..count {
            let Ok(disp) = sw.Item(&VARIANT::from(i)) else { continue };
            let Ok(wb) = disp.cast::<IWebBrowser2>() else { continue };
            if wb.HWND().map(|h| h.0 as *mut core::ffi::c_void) != Ok(hwnd.0) {
                continue;
            }
            let target = VARIANT::from(BSTR::from(path));
            return wb.Navigate2(&target, None, None, None, None).is_ok();
        }
    }
    false
}

/// Point a common file dialog at `path`: put the folder into the file-name
/// box, press OK (the dialog navigates instead of closing), then restore
/// whatever file name the user had typed.
pub fn dialog_navigate(dlg: HWND, path: &str) -> bool {
    if !dialog_can_open(path) {
        return false;
    }
    let Some(edit) = file_name_edit(dlg) else { return false };
    // SAFETY: cross-process WM_GETTEXT/WM_SETTEXT are marshalled by the system.
    unsafe {
        let mut buf = vec![0u16; 1024];
        let n = SendMessageW(edit, WM_GETTEXT, WPARAM(buf.len()), LPARAM(buf.as_mut_ptr() as isize)).0 as usize;
        let original = from_wide(&buf[..n.min(buf.len())]);
        let p = WStr::new(path);
        SendMessageW(edit, WM_SETTEXT, WPARAM(0), LPARAM(p.pcwstr().0 as isize));
        let ok = match GetDlgItem(dlg, 1) {
            Ok(button) => {
                SendMessageW(button, BM_CLICK, WPARAM(0), LPARAM(0));
                true
            }
            Err(_) => {
                SendMessageW(edit, WM_KEYDOWN, WPARAM(0x0D), LPARAM(0));
                SendMessageW(edit, WM_KEYUP, WPARAM(0x0D), LPARAM(0));
                true
            }
        };
        let o = WStr::new(&original);
        SendMessageW(edit, WM_SETTEXT, WPARAM(0), LPARAM(o.pcwstr().0 as isize));
        ok
    }
}

/// Whether a file dialog can show `path`. Quick Access / Home cannot
/// (Windows answers "catastrophic failure" in a message box), whatever
/// form the path takes.
pub fn dialog_can_open(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    !["{679f85cb-0220-4080-b29b-5540cc05aab6}", "{f874310e-b6b7-47dc-bc84-b9e6b38f5903}"].iter().any(|clsid| p.contains(clsid))
}

/// Put `name` in a file dialog's file-name box and confirm (open/save a file).
pub fn dialog_choose_file(dlg: HWND, full_path: &str) -> bool {
    let Some(edit) = file_name_edit(dlg) else { return false };
    let p = WStr::new(full_path);
    // SAFETY: as above.
    unsafe {
        SendMessageW(edit, WM_SETTEXT, WPARAM(0), LPARAM(p.pcwstr().0 as isize));
        if let Ok(button) = GetDlgItem(dlg, 1) {
            SendMessageW(button, BM_CLICK, WPARAM(0), LPARAM(0));
        }
    }
    true
}

/// Navigate whatever `hwnd` is (Explorer, file dialog, integrated file
/// manager) to `path`.
pub fn navigate(hwnd: HWND, path: &str) -> bool {
    match classify(hwnd) {
        WindowKind::Explorer => explorer_navigate(hwnd, path),
        WindowKind::FileDialog => dialog_navigate(hwnd, path),
        WindowKind::External(i) => {
            let Some(integ) = INTEGRATIONS.read().unwrap().get(i).cloned() else { return false };
            let exe = process_image(hwnd).unwrap_or_default();
            run_command_line(&lr_settings::model::expand_navigate(&integ.navigate, path, &exe))
        }
        WindowKind::App(app) => fileapps::navigate(hwnd, app, path),
        _ => false,
    }
}

/// Pick a file in a dialog (common file dialog or a dialog-like file app).
pub fn choose_file(hwnd: HWND, path: &str) -> bool {
    match classify(hwnd) {
        WindowKind::FileDialog => dialog_choose_file(hwnd, path),
        WindowKind::App(app) => fileapps::choose_file(hwnd, app, path),
        _ => false,
    }
}

/// Full executable path of the process owning `hwnd`.
pub fn process_image(hwnd: HWND) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    // SAFETY: plain queries; the process handle is closed below.
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Start `"program" args...` with the arguments passed through verbatim.
fn run_command_line(cmd: &str) -> bool {
    use std::os::windows::process::CommandExt;
    let cmd = cmd.trim();
    let (program, rest) = match cmd.strip_prefix('"') {
        Some(r) => match r.split_once('"') {
            Some((p, rest)) => (p.to_string(), rest.trim_start().to_string()),
            None => return false,
        },
        None => match cmd.split_once(' ') {
            Some((p, rest)) => (p.to_string(), rest.to_string()),
            None => (cmd.to_string(), String::new()),
        },
    };
    std::process::Command::new(program).raw_arg(rest).spawn().is_ok()
}

/// Folder that "current folder" commands (mkdir, touch, ..) act on.
pub fn current_folder(hwnd: HWND) -> Option<String> {
    match classify(hwnd) {
        WindowKind::Explorer => explorer_folder_of(hwnd),
        WindowKind::FileDialog => dialog_folder(hwnd),
        WindowKind::App(app) => fileapps::current_folder(hwnd, app),
        WindowKind::Desktop => dirs_desktop(),
        _ => None,
    }
}

/// Folder shown by a common file dialog: its address bar (a toolbar whose
/// text is "Address: C:\\…", localised) — nothing for places that are not
/// folders (This PC, libraries).
pub fn dialog_folder(dlg: HWND) -> Option<String> {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> windows::Win32::Foundation::BOOL {
        // SAFETY: lp is the &mut Option below.
        let out = unsafe { &mut *(lp.0 as *mut Option<String>) };
        if class_name(hwnd) == "ToolbarWindow32" {
            let mut buf = vec![0u16; 1024];
            // SAFETY: buffer sized as passed.
            let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
            let text = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
            if let Some(path) = address_path(&text) {
                *out = Some(path);
                return false.into();
            }
        }
        true.into()
    }
    let mut out: Option<String> = None;
    // SAFETY: callback used only during the call.
    unsafe {
        let _ = EnumChildWindows(dlg, Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out.filter(|p| std::path::Path::new(p).is_dir())
}

/// The path in an address-bar caption ("地址: D:\\x" → "D:\\x").
fn address_path(text: &str) -> Option<String> {
    let (_, rest) = text.split_once(": ")?;
    let rest = rest.trim();
    let b = rest.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    (drive || rest.starts_with("\\\\")).then(|| rest.to_string())
}

fn dirs_desktop() -> Option<String> {
    std::env::var("USERPROFILE").ok().map(|p| format!(r"{p}\Desktop"))
}
