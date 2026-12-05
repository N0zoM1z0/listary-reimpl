//! Built-in adapters for file apps that have no usable command line. The
//! reference ships these as .NET `FileAppPlugins` (FlaUI); here they are
//! native and follow the same control paths:
//!
//! | App | Detection | Current folder | Navigate | Role |
//! | --- | --- | --- | --- | --- |
//! | Files | `Files.exe`, title `Files` / `… - Files` | UIA `CurrentPathGet` | UIA `CurrentPathSet` | open folders |
//! | OneCommander | `OneCommander.exe`, title `OneCommander` | UIA `CurrentPathGet` | UIA `CurrentPathSet` | open folders |
//! | WPS file dialog | `wps/et/wpp/wpspdf.exe`, UIA class `KcfdFileDialog` | — | file-name edit + Enter | dialog |
//! | WinRAR extract dialog | `#32770` of `WinRAR.exe` with tab control 12320 | path edit (101 → 1001) | set + "Display" (102) | dialog |
//! | Explzh dialogs | `#32770` of `Explzh.exe`, tab 1292 or button 1230 | edit 1314 / 1001 | set (+ "Display" 1230) | dialog |
//!
//! "Open folders" apps feed Quick Switch like Explorer windows; "dialog" apps
//! are Quick Switch targets like the common file dialog. Detection is cheap
//! (process name, class, title, control ids) except for the WPS dialog,
//! whose UIA class name is checked once in the background and cached.

use crate::uia;
use crate::util::WStr;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, AtomicU8, AtomicU32, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileApp {
    Files,
    OneCommander,
    WpsDialog,
    WinRarExtract,
    Explzh,
}

impl FileApp {
    pub fn name(self) -> &'static str {
        match self {
            FileApp::Files => "Files",
            FileApp::OneCommander => "OneCommander",
            FileApp::WpsDialog => "WPS file dialog",
            FileApp::WinRarExtract => "WinRAR extract dialog",
            FileApp::Explzh => "Explzh",
        }
    }

    /// Its folders show up in Quick Switch next to Explorer's.
    pub fn provides_folders(self) -> bool {
        matches!(self, FileApp::Files | FileApp::OneCommander)
    }

    /// Behaves like a file dialog (Ctrl+G menu, auto switch).
    pub fn is_dialog(self) -> bool {
        !self.provides_folders()
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

static ENABLED: AtomicU8 = AtomicU8::new(0xFF);
/// Window told about dialogs found in the background (`WM_APP_DIALOG`).
static NOTIFY: AtomicIsize = AtomicIsize::new(0);
static NOTIFY_MSG: AtomicU32 = AtomicU32::new(0);

pub fn configure(s: &lr_settings::model::FileAppSettings) {
    let mut m = 0;
    for (on, app) in [
        (s.files, FileApp::Files),
        (s.one_commander, FileApp::OneCommander),
        (s.wps_file_dialog, FileApp::WpsDialog),
        (s.winrar_extract_dialog, FileApp::WinRarExtract),
        (s.explzh, FileApp::Explzh),
    ] {
        if on {
            m |= app.bit();
        }
    }
    ENABLED.store(m, Ordering::SeqCst);
    *CACHE.lock().unwrap() = None;
}

/// Where to post `msg(0, hwnd)` when a dialog is recognised asynchronously.
pub fn set_notify(hwnd: HWND, msg: u32) {
    NOTIFY.store(hwnd.0 as isize, Ordering::SeqCst);
    NOTIFY_MSG.store(msg, Ordering::SeqCst);
}

fn enabled(app: FileApp) -> bool {
    ENABLED.load(Ordering::Relaxed) & app.bit() != 0
}

#[derive(Clone, Copy)]
enum Cached {
    Known(Option<FileApp>),
    /// UIA check running.
    Pending,
}

static CACHE: Mutex<Option<HashMap<isize, (u32, Cached)>>> = Mutex::new(None);

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: plain query.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Which adapter (if any) handles `hwnd`. Cheap: safe in hooks.
pub fn detect(hwnd: HWND) -> Option<FileApp> {
    if hwnd.0.is_null() || ENABLED.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let key = hwnd.0 as isize;
    let pid = pid_of(hwnd);
    {
        let mut guard = CACHE.lock().unwrap();
        let map = guard.get_or_insert_with(HashMap::new);
        if let Some((p, c)) = map.get(&key) {
            if *p == pid {
                return match *c {
                    Cached::Known(k) => k,
                    Cached::Pending => None,
                };
            }
        }
        if map.len() > 512 {
            // SAFETY: plain query.
            map.retain(|h, _| unsafe { IsWindow(HWND(*h as *mut _)).as_bool() });
        }
    }
    let found = detect_now(hwnd);
    let mut guard = CACHE.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    match found {
        Detect::Unsettled => None,
        Detect::Known(k) => {
            map.insert(key, (pid, Cached::Known(k)));
            k
        }
        Detect::NeedsUia => {
            map.insert(key, (pid, Cached::Pending));
            drop(guard);
            uia::spawn(move |a| {
                let is_wps = uia::element(a, key).is_some_and(|e| uia::class_name(&e) == "KcfdFileDialog");
                let k = is_wps.then_some(FileApp::WpsDialog);
                if let Some(m) = CACHE.lock().unwrap().as_mut() {
                    m.insert(key, (pid, Cached::Known(k)));
                }
                let target = NOTIFY.load(Ordering::SeqCst);
                if is_wps && target != 0 {
                    crate::util::post(HWND(target as *mut _), NOTIFY_MSG.load(Ordering::SeqCst), 0, key);
                }
            });
            None
        }
    }
}

enum Detect {
    Known(Option<FileApp>),
    /// The right process but not (yet) the right window title: ask again later.
    Unsettled,
    NeedsUia,
}

fn detect_now(hwnd: HWND) -> Detect {
    let class = crate::shellwin::class_name(hwnd);
    // SAFETY: plain query.
    let top_level = unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd;
    if !top_level {
        return Detect::Known(None);
    }
    let Some(exe) = crate::shellwin::process_image(hwnd) else { return Detect::Known(None) };
    let file = exe.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    let k = match file.as_str() {
        "files.exe" if enabled(FileApp::Files) => {
            let t = window_text(hwnd);
            if !(t == "Files" || t.contains("- Files")) {
                return Detect::Unsettled;
            }
            Some(FileApp::Files)
        }
        "onecommander.exe" if enabled(FileApp::OneCommander) => {
            if window_text(hwnd) != "OneCommander" {
                return Detect::Unsettled;
            }
            Some(FileApp::OneCommander)
        }
        "winrar.exe" if enabled(FileApp::WinRarExtract) && class == "#32770" => {
            (dlg_item(hwnd, 12320).is_some_and(|t| crate::shellwin::class_name(t) == "SysTabControl32")).then_some(FileApp::WinRarExtract)
        }
        "explzh.exe" if enabled(FileApp::Explzh) && class == "#32770" => {
            let tab = dlg_item(hwnd, 1292).is_some_and(|t| crate::shellwin::class_name(t) == "SysTabControl32");
            (tab || dlg_item(hwnd, 1230).is_some()).then_some(FileApp::Explzh)
        }
        "wps.exe" | "et.exe" | "wpp.exe" | "wpspdf.exe" if enabled(FileApp::WpsDialog) => return Detect::NeedsUia,
        _ => None,
    };
    Detect::Known(k)
}

fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: buffer sized as passed.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn dlg_item(hwnd: HWND, id: i32) -> Option<HWND> {
    // SAFETY: plain query.
    unsafe { GetDlgItem(hwnd, id).ok() }.filter(|h| !h.0.is_null())
}

/// `WM_GETTEXT` across processes, giving up on a hung window.
fn get_text(hwnd: HWND) -> Option<String> {
    let mut buf = vec![0u16; 2048];
    let mut n = 0usize;
    // SAFETY: the system marshals WM_GETTEXT into our buffer.
    let ok = unsafe {
        SendMessageTimeoutW(hwnd, WM_GETTEXT, WPARAM(buf.len()), LPARAM(buf.as_mut_ptr() as isize), SMTO_ABORTIFHUNG, 1000, Some(&mut n)).0 != 0
    };
    ok.then(|| String::from_utf16_lossy(&buf[..n.min(buf.len())]))
}

fn set_text(hwnd: HWND, s: &str) -> bool {
    let w = WStr::new(s);
    let mut r = 0usize;
    // SAFETY: the system marshals WM_SETTEXT; the string outlives the call.
    unsafe { SendMessageTimeoutW(hwnd, WM_SETTEXT, WPARAM(0), LPARAM(w.pcwstr().0 as isize), SMTO_ABORTIFHUNG, 1000, Some(&mut r)).0 != 0 && r != 0 }
}

fn click(button: HWND) {
    crate::util::post(button, BM_CLICK, 0, 0);
}

/// WinRAR's extract dialog: (path edit, "Display" button) on its "General" page.
fn winrar_controls(dlg: HWND) -> Option<(HWND, Option<HWND>)> {
    // SAFETY: plain window lookup.
    let page = unsafe { FindWindowExW(dlg, None, windows::core::w!("#32770"), PCWSTR::null()).ok() }.filter(|h| !h.0.is_null())?;
    let combo = dlg_item(page, 101)?;
    Some((dlg_item(combo, 1001)?, dlg_item(page, 102)))
}

/// Explzh: the settings-style dialog (tab 1292, edit 1314) or the extract
/// dialog (edit 1001 + "Display" button 1230).
fn explzh_controls(dlg: HWND) -> Option<(HWND, Option<HWND>)> {
    if dlg_item(dlg, 1292).is_some_and(|t| crate::shellwin::class_name(t) == "SysTabControl32") {
        return Some((dlg_item(dlg, 1314)?, None));
    }
    Some((dlg_item(dlg, 1001)?, dlg_item(dlg, 1230)))
}

const UIA_TIMEOUT: Duration = Duration::from_millis(1500);
/// Typing into the WPS dialog: the first UIA connection to a process can
/// take most of a second.
const WPS_TIMEOUT: Duration = Duration::from_millis(3000);

/// The two path boxes of Files / OneCommander (`CurrentPathGet`, `CurrentPathSet`).
fn path_boxes(a: &windows::Win32::UI::Accessibility::IUIAutomation, hwnd: isize, app: FileApp, id: &str) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    let root = uia::element(a, hwnd)?;
    if app == FileApp::Files {
        // WinUI 3: the XAML island sits under DesktopChildSiteBridge
        // (older builds add an InputSiteWindowClass level).
        if let Some(bridge) = uia::child_by_class(a, &root, "Microsoft.UI.Content.DesktopChildSiteBridge") {
            if let Some(e) = uia::child_by_id(a, &bridge, id) {
                return Some(e);
            }
            if let Some(e) = uia::child_by_class(a, &bridge, "InputSiteWindowClass").and_then(|site| uia::child_by_id(a, &site, id)) {
                return Some(e);
            }
        }
    }
    uia::child_by_id(a, &root, id)
}

/// Folder shown by the app's window (open-folder apps and dialogs with a path box).
pub fn current_folder(hwnd: HWND, app: FileApp) -> Option<String> {
    let folder = match app {
        FileApp::Files | FileApp::OneCommander => {
            let key = hwnd.0 as isize;
            uia::call(UIA_TIMEOUT, move |a| path_boxes(a, key, app, "CurrentPathGet").and_then(|e| uia::text(&e)))
        }
        FileApp::WinRarExtract => get_text(winrar_controls(hwnd)?.0),
        FileApp::Explzh => get_text(explzh_controls(hwnd)?.0),
        FileApp::WpsDialog => None,
    }?;
    let folder = folder.trim().to_string();
    (!folder.is_empty()).then_some(folder)
}

/// Point the window at `path`.
pub fn navigate(hwnd: HWND, app: FileApp, path: &str) -> bool {
    match app {
        FileApp::Files | FileApp::OneCommander => {
            let key = hwnd.0 as isize;
            let p = path.to_string();
            uia::call(UIA_TIMEOUT, move |a| path_boxes(a, key, app, "CurrentPathSet").map(|e| uia::set_text(&e, &p))).unwrap_or(false)
        }
        FileApp::WpsDialog => wps_enter(hwnd, path),
        FileApp::WinRarExtract | FileApp::Explzh => {
            let ctl = if app == FileApp::WinRarExtract { winrar_controls(hwnd) } else { explzh_controls(hwnd) };
            let Some((edit, button)) = ctl else { return false };
            if !set_text(edit, path) {
                return false;
            }
            if let Some(b) = button {
                click(b);
            }
            true
        }
    }
}

/// Pick a file in a dialog app (WPS: file-name box + Enter).
pub fn choose_file(hwnd: HWND, app: FileApp, path: &str) -> bool {
    app == FileApp::WpsDialog && wps_enter(hwnd, path)
}

/// The WPS dialog's file-name box: the first combo box under the filter
/// widget that holds a line edit.
fn wps_edit(a: &windows::Win32::UI::Accessibility::IUIAutomation, key: isize) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    let root = uia::element(a, key)?;
    let filter = uia::descendant_by_class(a, &root, "KcfdFilterWidget")?;
    uia::children_by_class(a, &filter, "KcfdComboBox")
        .iter()
        .find_map(|combo| uia::child_by_class(a, combo, "QLineEdit").or_else(|| uia::child_by_class(a, combo, "kd::KDTextField")))
}

/// WPS dialog: type into the file-name box and press Enter, as the user
/// would. Enter is only sent while the dialog is the foreground window, so
/// a keystroke can never land in another application.
fn wps_enter(hwnd: HWND, text: &str) -> bool {
    let key = hwnd.0 as isize;
    let t = text.to_string();
    uia::call(WPS_TIMEOUT, move |a| {
        let edit = wps_edit(a, key)?;
        if !uia::set_text(&edit, &t) {
            return Some(false);
        }
        uia::focus(&edit);
        // SAFETY: plain queries.
        let fg = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
        if fg.0 as isize != key {
            return Some(false);
        }
        press_enter();
        std::thread::sleep(Duration::from_millis(100));
        Some(true)
    })
    .unwrap_or(false)
}

/// Text of the WPS dialog's file-name box (self-test).
pub fn wps_file_name(hwnd: HWND) -> Option<String> {
    let key = hwnd.0 as isize;
    uia::call(WPS_TIMEOUT, move |a| wps_edit(a, key).and_then(|e| uia::text(&e)))
}

fn press_enter() {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let key = |up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_RETURN, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    };
    // SAFETY: synthesised key press for the focused WPS edit box.
    unsafe {
        SendInput(&[key(false), key(true)], std::mem::size_of::<INPUT>() as i32);
    }
}
