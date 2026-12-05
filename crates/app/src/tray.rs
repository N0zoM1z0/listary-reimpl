//! Notification-area icon and its menu.

use crate::app::{WM_APP_SETTINGS_CHANGED, WM_APP_TRAY, open_options, with_app};
use crate::util::{WStr, log, post};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

pub const CMD_SHOW: u32 = 1001;
pub const CMD_OPTIONS: u32 = 1002;
pub const CMD_REBUILD: u32 = 1003;
pub const CMD_IMPORT: u32 = 1004;
pub const CMD_SETTINGS_FILE: u32 = 1005;
pub const CMD_EXIT: u32 = 1006;
pub const CMD_SEARCH_WINDOW: u32 = 1007;

fn icon() -> HICON {
    // SAFETY: resource 1 is the app icon when the resource script was
    // linked; fall back to the stock application icon.
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        // MAKEINTRESOURCE(1): an integer resource id, not a real pointer.
        #[allow(clippy::manual_dangling_ptr)]
        let id = PCWSTR(1 as *const u16);
        LoadIconW(inst, id).or_else(|_| LoadIconW(None, IDI_APPLICATION)).unwrap_or_default()
    }
}

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: icon(),
        ..Default::default()
    };
    for (d, s) in nid.szTip.iter_mut().zip("listary-reimpl".encode_utf16()) {
        *d = s;
    }
    nid
}

pub fn add(hwnd: HWND) {
    // SAFETY: plain shell call with a filled structure.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &data(hwnd));
    }
}

pub fn remove(hwnd: HWND) {
    // SAFETY: as above.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
    }
}

pub fn show_menu(hwnd: HWND) {
    // SAFETY: menu created and destroyed here.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let item = |id: u32, text: &str| {
            let t = WStr::new(text);
            let _ = AppendMenuW(menu, MF_STRING, id as usize, t.pcwstr());
        };
        item(CMD_SHOW, "Show launcher");
        item(CMD_SEARCH_WINDOW, "Search window");
        item(CMD_OPTIONS, "Options…");
        item(CMD_SETTINGS_FILE, "Open settings file");
        item(CMD_IMPORT, "Import Listary settings");
        item(CMD_REBUILD, "Rebuild index");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        item(CMD_EXIT, "Exit");
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, None);
        let _ = DestroyMenu(menu);
    }
}

pub fn on_command(hwnd: HWND, id: u32) {
    match id {
        CMD_SHOW => {
            with_app(|a| a.show(HWND::default(), None));
        }
        CMD_SEARCH_WINDOW => {
            if let Some(shared) = with_app(|a| a.shared.clone()) {
                crate::searchwin::show(&shared, None);
            }
        }
        CMD_OPTIONS => open_options(hwnd),
        CMD_REBUILD => {
            with_app(|a| {
                let s = a.shared.settings.read().unwrap().clone();
                a.shared.index.rebuild(s);
            });
        }
        CMD_SETTINGS_FILE => {
            let path = with_app(|a| {
                let s = a.shared.settings.read().unwrap().clone();
                let _ = a.shared.store.save_settings(&s);
                a.shared.store.settings_path()
            });
            if let Some(p) = path {
                crate::actions::open(hwnd, &p.to_string_lossy(), "", false);
            }
        }
        CMD_IMPORT => import_listary(hwnd),
        CMD_EXIT => {
            // SAFETY: destroying our own window ends the app.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        _ => {}
    }
}

/// Merge the installed Listary profile into our settings (read-only import).
pub fn import_listary(hwnd: HWND) {
    let Some(appdata) = std::env::var_os("APPDATA") else { return };
    let dir = std::path::Path::new(&appdata).join(r"Listary\UserProfile\Settings");
    let report = with_app(|a| {
        let mut s = a.shared.settings.read().unwrap().clone();
        let mut h = a.shared.history.lock().unwrap().clone();
        let r = lr_settings::import::import_listary(&dir, &mut s, &mut h);
        if r.is_ok() {
            crate::favorites::fill_names(&mut s);
            let _ = a.shared.store.save_settings(&s);
            let _ = a.shared.store.save_history(&h);
            *a.shared.settings.write().unwrap() = s;
            *a.shared.history.lock().unwrap() = h;
        }
        r
    });
    let text = match report {
        Some(Ok(r)) => format!(
            "Imported from {}:\n\nsettings {}\nsearch filters {}\nweb searches {}\ncommands {}\nfavorites {}\nfolder priorities {}\nhistory entries {}",
            dir.display(),
            r.settings,
            r.search_filters,
            r.web_searches,
            r.commands,
            r.favorites,
            r.folder_priorities,
            r.history_paths
        ),
        Some(Err(e)) => format!("Import failed: {e}"),
        None => return,
    };
    log(&text);
    post(hwnd, WM_APP_SETTINGS_CHANGED, 0, 0);
    let t = WStr::new(&text);
    // SAFETY: modal message box owned by our window.
    unsafe {
        MessageBoxW(hwnd, t.pcwstr(), w!("listary-reimpl"), MB_OK | MB_ICONINFORMATION);
    }
}
