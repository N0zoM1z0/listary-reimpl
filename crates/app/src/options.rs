//! Options window: native controls over the most used settings; everything
//! else lives in `settings.json` ("Open settings file").

use crate::app::{Shared, WM_APP_SETTINGS_CHANGED};
use crate::util::{WStr, from_wide, post};
use lr_settings::model::{CustomFolder, Theme};
use std::cell::RefCell;
use std::sync::Arc;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{COLOR_BTNFACE, CreateFontIndirectW, HFONT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("ListaryReimplOptions");
const ID_SAVE: usize = 1;
const ID_CANCEL: usize = 2;
const ID_IMPORT: usize = 3;
const ID_FILE: usize = 4;
const ID_FAVORITES: usize = 5;
const ID_CHECK0: usize = 100;
/// The check boxes' labels (clicking one toggles its box).
const ID_LABEL0: usize = 200;

const CHECKS: [&str; 12] = [
    "Fuzzy matching for file names (acronyms, subsequences)",
    "Rank results by usage history",
    "Hide the launcher when it loses focus",
    "Quick Switch in file dialogs (Ctrl+G)",
    "Jump new file dialogs to the current Explorer folder",
    "Type in Explorer and file dialogs to search",
    "Index NTFS volumes from the MFT (needs lr-service when not elevated)",
    "Launcher hotkey again: continue the query in the search window",
    "Work with Files and OneCommander (UI Automation)",
    "Work with WPS file dialogs and WinRAR / Explzh extract dialogs",
    "Search bar under file dialogs (favorites, history, search)",
    "Double-click empty space in a folder: the Listary menu",
];

struct State {
    shared: Arc<Shared>,
    owner: HWND,
    checks: Vec<HWND>,
    /// Check states when the window opened (grouped checks apply only when changed).
    initial: Vec<bool>,
    theme: HWND,
    hotkey: HWND,
    search_hotkey: HWND,
    max_results: HWND,
    folders: HWND,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static WINDOW: RefCell<HWND> = const { RefCell::new(HWND(std::ptr::null_mut())) };
}

fn text_of(h: HWND) -> String {
    // SAFETY: buffer sized from the control's own length.
    unsafe {
        let n = GetWindowTextLengthW(h) as usize;
        let mut buf = vec![0u16; n + 1];
        GetWindowTextW(h, &mut buf);
        from_wide(&buf)
    }
}

fn checked(h: HWND) -> bool {
    // SAFETY: plain query.
    unsafe { SendMessageW(h, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1 }
}

fn set_checked(h: HWND, on: bool) {
    // SAFETY: plain update.
    unsafe {
        SendMessageW(h, BM_SETCHECK, WPARAM(on as usize), LPARAM(0));
    }
}

pub fn show(owner: HWND, shared: Arc<Shared>) {
    let existing = WINDOW.with(|w| *w.borrow());
    if !existing.0.is_null() {
        // SAFETY: bring the open window forward.
        unsafe {
            if IsWindow(existing).as_bool() {
                let _ = SetForegroundWindow(existing);
                return;
            }
        }
    }
    // SAFETY: class registration / window creation for this module's proc.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH((COLOR_BTNFACE.0 + 1) as isize as *mut _),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let scale = (if owner.0.is_null() { windows::Win32::UI::HiDpi::GetDpiForSystem() } else { GetDpiForWindow(owner) }).max(96) as f32 / 96.0;
        let s = |v: i32| (v as f32 * scale) as i32;
        let Ok(hwnd) = CreateWindowExW(
            crate::darkui::ex_style(),
            CLASS,
            w!("listary-reimpl Options"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            s(560),
            s(718),
            None,
            None,
            instance,
            None,
        ) else {
            return;
        };
        WINDOW.with(|w| *w.borrow_mut() = hwnd);

        let font = message_font();
        let ctl = |class: PCWSTR, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: usize| -> HWND {
            let t = WStr::new(text);
            let c = CreateWindowExW(
                if class == w!("EDIT") { WS_EX_CLIENTEDGE } else { WINDOW_EX_STYLE(0) },
                class,
                t.pcwstr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style),
                s(x),
                s(y),
                s(w),
                s(h),
                hwnd,
                HMENU(id as *mut _),
                instance,
                None,
            )
            .unwrap_or_default();
            SendMessageW(c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            c
        };
        let settings = shared.settings.read().unwrap().clone();
        let mut checks = Vec::new();
        for (i, label) in CHECKS.iter().enumerate() {
            // A text-less box and a clickable label: a themed check box keeps
            // its text black under a dark theme.
            checks.push(ctl(w!("BUTTON"), "", BS_AUTOCHECKBOX as u32, 16, 12 + i as i32 * 26, 20, 22, ID_CHECK0 + i));
            ctl(w!("STATIC"), label, 0x0100 /* SS_NOTIFY */, 40, 14 + i as i32 * 26, 496, 20, ID_LABEL0 + i);
        }
        let values = [
            settings.search.fuzzy,
            settings.search.use_combined_score,
            settings.appearance.hide_when_losing_focus,
            settings.quick_switch.enabled,
            settings.quick_switch.auto_switch,
            settings.quick_switch.type_to_search,
            settings.index.ntfs,
            settings.hotkeys.again_opens_search_window,
            settings.file_apps.files && settings.file_apps.one_commander,
            settings.file_apps.wps_file_dialog && settings.file_apps.winrar_extract_dialog && settings.file_apps.explzh,
            settings.quick_switch.dialog_bar,
            settings.quick_switch.double_click_menu,
        ];
        let initial = values.to_vec();
        for (c, v) in checks.iter().zip(values) {
            set_checked(*c, v);
        }
        let y0 = 12 + CHECKS.len() as i32 * 26 + 10;
        ctl(w!("STATIC"), "Theme:", 0, 16, y0 + 4, 120, 20, 0);
        let theme = ctl(w!("COMBOBOX"), "", (CBS_DROPDOWNLIST as u32) | WS_VSCROLL.0, 150, y0, 160, 200, 0);
        for t in ["Light", "Dark", "Follow Windows"] {
            let w_ = WStr::new(t);
            SendMessageW(theme, CB_ADDSTRING, WPARAM(0), LPARAM(w_.pcwstr().0 as isize));
        }
        let sel = match settings.appearance.theme {
            Theme::Light => 0,
            Theme::Dark => 1,
            Theme::System => 2,
        };
        SendMessageW(theme, CB_SETCURSEL, WPARAM(sel), LPARAM(0));
        ctl(w!("STATIC"), "Launcher hotkey:", 0, 16, y0 + 38, 130, 20, 0);
        let hotkey = ctl(w!("EDIT"), &settings.hotkeys.show_launcher, ES_AUTOHSCROLL as u32, 150, y0 + 34, 200, 24, 0);
        ctl(w!("STATIC"), "(DoubleCtrl or e.g. Alt+Space)", 0, 360, y0 + 38, 180, 20, 0);
        ctl(w!("STATIC"), "Search hotkey:", 0, 16, y0 + 72, 130, 20, 0);
        let search_hotkey = ctl(w!("EDIT"), &settings.hotkeys.show_file_search, ES_AUTOHSCROLL as u32, 150, y0 + 68, 200, 24, 0);
        ctl(w!("STATIC"), "(e.g. Ctrl+Alt+F)", 0, 360, y0 + 72, 180, 20, 0);
        ctl(w!("STATIC"), "Max file results:", 0, 16, y0 + 106, 130, 20, 0);
        let max_results = ctl(w!("EDIT"), &settings.search.max_results.to_string(), (ES_NUMBER | ES_AUTOHSCROLL) as u32, 150, y0 + 102, 80, 24, 0);
        ctl(w!("STATIC"), "Favorites:", 0, 16, y0 + 140, 130, 20, 0);
        ctl(w!("BUTTON"), "Edit favorites…", 0, 150, y0 + 134, 140, 28, ID_FAVORITES);
        ctl(w!("STATIC"), &format!("({} in the Listary menus)", settings.favorites.len()), 0, 300, y0 + 140, 230, 20, 0);
        ctl(w!("STATIC"), "Extra folders to index (one per line):", 0, 16, y0 + 172, 400, 20, 0);
        let folders_text = settings.index.custom_folders.iter().map(|c| c.path.clone()).collect::<Vec<_>>().join("\r\n");
        let folders = ctl(w!("EDIT"), &folders_text, (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32 | WS_VSCROLL.0, 16, y0 + 194, 515, 90, 0);
        let yb = y0 + 300;
        ctl(w!("BUTTON"), "Import Listary settings", 0, 16, yb, 170, 28, ID_IMPORT);
        ctl(w!("BUTTON"), "Open settings file", 0, 196, yb, 140, 28, ID_FILE);
        ctl(w!("BUTTON"), "Save", BS_DEFPUSHBUTTON as u32, 350, yb, 85, 28, ID_SAVE);
        ctl(w!("BUTTON"), "Cancel", 0, 446, yb, 85, 28, ID_CANCEL);
        STATE.with(|st| *st.borrow_mut() = Some(State { shared, owner, checks, initial, theme, hotkey, search_hotkey, max_results, folders }));
        crate::darkui::style(hwnd, crate::darkui::palette());
        if crate::darkui::offscreen() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub(crate) fn message_font() -> HFONT {
    // SAFETY: plain system query + font creation.
    unsafe {
        let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let _ = SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, ncm.cbSize, Some(&mut ncm as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        CreateFontIndirectW(&ncm.lfMessageFont)
    }
}

fn save() {
    STATE.with(|st| {
        let st = st.borrow();
        let Some(st) = st.as_ref() else { return };
        let mut s = st.shared.settings.read().unwrap().clone();
        let before = s.index.clone();
        let c: Vec<bool> = st.checks.iter().map(|&h| checked(h)).collect();
        s.search.fuzzy = c[0];
        s.search.use_combined_score = c[1];
        s.appearance.hide_when_losing_focus = c[2];
        s.quick_switch.enabled = c[3];
        s.quick_switch.auto_switch = c[4];
        s.quick_switch.type_to_search = c[5];
        s.index.ntfs = c[6];
        s.hotkeys.again_opens_search_window = c[7];
        // Grouped switches only overwrite the per-app values when toggled here.
        if c[8] != st.initial[8] {
            s.file_apps.files = c[8];
            s.file_apps.one_commander = c[8];
        }
        if c[9] != st.initial[9] {
            s.file_apps.wps_file_dialog = c[9];
            s.file_apps.winrar_extract_dialog = c[9];
            s.file_apps.explzh = c[9];
        }
        s.quick_switch.dialog_bar = c[10];
        s.quick_switch.double_click_menu = c[11];
        s.hotkeys.show_file_search = text_of(st.search_hotkey).trim().to_string();
        // SAFETY: plain query.
        let sel = unsafe { SendMessageW(st.theme, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
        s.appearance.theme = match sel {
            0 => Theme::Light,
            1 => Theme::Dark,
            _ => Theme::System,
        };
        let hk = text_of(st.hotkey).trim().to_string();
        if !hk.is_empty() {
            s.hotkeys.show_launcher = hk;
        }
        if let Ok(n) = text_of(st.max_results).trim().parse::<u32>() {
            s.search.max_results = n.clamp(5, 500);
        }
        s.index.custom_folders = text_of(st.folders)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|p| s.index.custom_folders.iter().find(|c| c.path.eq_ignore_ascii_case(p)).cloned().unwrap_or(CustomFolder { path: p.to_string(), watch: true, rescan_minutes: 0 }))
            .collect();
        let reindex = before != s.index;
        let _ = st.shared.store.save_settings(&s);
        *st.shared.settings.write().unwrap() = s.clone();
        post(st.owner, WM_APP_SETTINGS_CHANGED, 0, 0);
        if reindex {
            st.shared.index.rebuild(s);
        }
    });
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if let Some(r) = crate::darkui::handle(hwnd, msg, wparam, lparam) {
        return r;
    }
    match msg {
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            match id {
                _ if (ID_LABEL0..ID_LABEL0 + CHECKS.len()).contains(&id) => {
                    // A click on a check box's label toggles the box.
                    STATE.with(|st| {
                        if let Some(c) = st.borrow().as_ref().and_then(|s| s.checks.get(id - ID_LABEL0).copied()) {
                            set_checked(c, !checked(c));
                        }
                    });
                }
                ID_SAVE => {
                    save();
                    // SAFETY: closing our own window.
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                ID_CANCEL => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                ID_IMPORT => {
                    let owner = STATE.with(|st| st.borrow().as_ref().map(|s| s.owner));
                    if let Some(owner) = owner {
                        crate::tray::import_listary(owner);
                        // SAFETY: refresh the form with the imported values.
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                        crate::app::open_options(owner);
                    }
                }
                ID_FAVORITES => {
                    let st = STATE.with(|st| st.borrow().as_ref().map(|s| (s.owner, s.shared.clone())));
                    if let Some((owner, shared)) = st {
                        crate::favorites::manage(owner, shared);
                    }
                }
                ID_FILE => {
                    let owner = STATE.with(|st| st.borrow().as_ref().map(|s| s.owner));
                    if let Some(owner) = owner {
                        crate::tray::on_command(owner, crate::tray::CMD_SETTINGS_FILE);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            STATE.with(|st| *st.borrow_mut() = None);
            WINDOW.with(|w| *w.borrow_mut() = HWND::default());
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
