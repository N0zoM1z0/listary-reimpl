//! Double-click on empty space in a folder (Explorer, file dialogs): the
//! Listary menu (the reference's popup menu, `EnableMouseDoubleClick`):
//!
//! ```text
//!   Search…                     → the one-line search over the window
//!   ─────
//!   favorites, Desktop, Downloads, Documents, Pictures   (folders open ▸)
//!   History ▸                   recent folders
//!   Open folders                folders open in Explorer / file apps
//!   ─────
//!   Open PowerShell here        (Explorer)
//!   Copy folder path            (Explorer)
//!   ─────
//!   Options…
//! ```
//!
//! Drawn by `popupmenu` (Listary style, folders expand into subfolders).
//!
//! A low-level mouse hook reports left-button presses on a shell item view
//! (nothing is swallowed). Whether the first click of a pair hit empty space
//! or an item is asked through UI Automation right away — before a
//! double-click on a folder has navigated — so double-clicking items keeps
//! working as always.

use crate::popupmenu::{self, Entry, Picked};
use crate::shellwin;
use crate::util::{log, post};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_APP_ITEMCLICK: u32 = WM_APP + 19;
pub const WM_APP_HIT: u32 = WM_APP + 20;

static TARGET: AtomicIsize = AtomicIsize::new(0);
static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::SeqCst);
}

/// The shell's item view (Explorer and the common file dialog).
pub fn is_item_view(hwnd: HWND) -> bool {
    let class = shellwin::class_name(hwnd);
    if class != "DirectUIHWND" && class != "SysListView32" {
        return false;
    }
    // SAFETY: plain query.
    let parent = unsafe { GetParent(hwnd).unwrap_or_default() };
    shellwin::class_name(parent) == "SHELLDLL_DefView"
}

unsafe extern "system" fn proc_ll(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let msg = wparam.0 as u32;
    if code >= 0 && matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) && crate::popupmenu::is_open() {
        // (This hook runs on the UI thread, inside the menu's loop.)
        // SAFETY: lparam points to the MSLLHOOKSTRUCT of this event.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        crate::popupmenu::mouse_down_at(m.pt);
    }
    if code >= 0 && msg == WM_LBUTTONDOWN && ENABLED.load(Ordering::Relaxed) {
        // SAFETY: lparam points to the MSLLHOOKSTRUCT of this event.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        // SAFETY: plain query.
        let w = unsafe { WindowFromPoint(m.pt) };
        if !w.0.is_null() && is_item_view(w) {
            let packed = ((m.pt.y as u16 as usize) << 16) | (m.pt.x as u16 as usize);
            post(HWND(TARGET.load(Ordering::SeqCst) as *mut _), WM_APP_ITEMCLICK, packed, m.time as isize);
        }
    }
    // SAFETY: pass the event on, untouched.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub fn install(target: HWND) -> windows::core::Result<HHOOK> {
    TARGET.store(target.0 as isize, Ordering::SeqCst);
    // SAFETY: low-level hook on this (message-pumping) thread.
    unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(proc_ll), None, 0) }
}

#[derive(Clone, Copy)]
struct Click {
    x: i32,
    y: i32,
    time: u32,
    seq: u64,
    /// UI Automation's answer for this click (`None` until it arrives).
    blank: Option<bool>,
    /// A second click came while the answer was pending.
    want_menu: bool,
    window: isize,
}

thread_local! {
    static LAST: Cell<Option<Click>> = const { Cell::new(None) };
    static SEQ: Cell<u64> = const { Cell::new(0) };
}

/// `WM_APP_ITEMCLICK`: a left press on an item view.
pub fn on_click(wparam: WPARAM, lparam: LPARAM) {
    let (x, y) = ((wparam.0 & 0xFFFF) as u16 as i16 as i32, ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32);
    let time = lparam.0 as u32;
    // SAFETY: plain system queries.
    let (dbl, cx, cy) = unsafe { (windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime(), GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
    if let Some(mut last) = LAST.with(|l| l.get()) {
        if time.wrapping_sub(last.time) <= dbl && (x - last.x).abs() <= cx / 2 + 1 && (y - last.y).abs() <= cy / 2 + 1 {
            LAST.with(|l| l.set(None)); // a third click starts over
            match last.blank {
                Some(true) => show_menu(HWND(last.window as *mut _), POINT { x, y }),
                Some(false) => {}
                None => {
                    last.want_menu = true;
                    LAST.with(|l| l.set(Some(last)));
                }
            }
            return;
        }
    }
    let seq = SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    // SAFETY: plain queries.
    let window = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
    LAST.with(|l| l.set(Some(Click { x, y, time, seq, blank: None, want_menu: false, window: window.0 as isize })));
    let target = TARGET.load(Ordering::SeqCst);
    let t = std::time::Instant::now();
    crate::uia::spawn(move |a| {
        let blank = crate::uia::is_blank_at(a, x, y).unwrap_or(false);
        crate::util::trace("double-click: UI Automation hit test", t);
        if !blank {
            crate::util::trace(&format!("double-click: not empty space: {:?}", crate::uia::control_type_at(a, x, y)), t);
        }
        post(HWND(target as *mut _), WM_APP_HIT, seq as usize, blank as isize);
    });
}

/// `WM_APP_HIT`: UI Automation says whether click `seq` hit empty space.
pub fn on_hit(wparam: WPARAM, lparam: LPARAM) {
    let seq = wparam.0 as u64;
    let blank = lparam.0 != 0;
    let Some(mut last) = LAST.with(|l| l.get()).filter(|l| l.seq == seq) else { return };
    last.blank = Some(blank);
    if last.want_menu {
        LAST.with(|l| l.set(None));
        if blank {
            // SAFETY: plain query.
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            show_menu(HWND(last.window as *mut _), pt);
        }
    } else {
        LAST.with(|l| l.set(Some(last)));
    }
}

/// `C:\a\b` → (`b`, `C:\a`).
fn split(path: &str) -> (String, String) {
    let t = path.trim_end_matches('\\');
    match t.rsplit_once('\\') {
        Some((parent, name)) if !name.is_empty() => (name.to_string(), if parent.ends_with(':') { format!("{parent}\\") } else { parent.to_string() }),
        _ => (path.to_string(), String::new()),
    }
}

fn folder_entry(path: &str) -> Entry {
    let (name, parent) = split(path);
    Entry::folder(name, path).with_hint(parent)
}

fn known_folders() -> Vec<Entry> {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    ["Desktop", "Downloads", "Documents", "Pictures"]
        .iter()
        .map(|n| (n.to_string(), format!(r"{home}\{n}")))
        .filter(|(_, p)| std::path::Path::new(p).is_dir())
        .map(|(n, p)| Entry::folder(n, p))
        .collect()
}

/// Favorites (and the common folders) as menu entries.
pub fn favorite_entries(shared: &crate::app::Shared) -> Vec<Entry> {
    let mut out: Vec<Entry> = shared.settings.read().unwrap().favorites.iter().map(|f| Entry::folder(f.name.clone(), f.path.clone()).with_hint("\u{2605}")).collect();
    out.extend(known_folders());
    out
}

/// Recently used folders.
pub fn history_entries(shared: &crate::app::Shared, n: usize) -> Vec<Entry> {
    let recent: Vec<String> = shared.history.lock().unwrap().recent_folders(n).iter().map(|p| p.path.clone()).collect();
    if recent.is_empty() {
        return vec![Entry::disabled("No folders used yet")];
    }
    recent.iter().map(|p| folder_entry(p)).collect()
}

/// Folders open in Explorer and adapted file apps (except `skip`).
pub fn open_folder_entries(skip: HWND) -> Vec<Entry> {
    let mut seen: Vec<String> = Vec::new();
    shellwin::open_folders_cached()
        .into_iter()
        .filter(|f| f.hwnd != skip)
        .filter(|f| {
            let key = f.path.trim_end_matches('\\').to_lowercase();
            !seen.contains(&key) && {
                seen.push(key);
                true
            }
        })
        .take(12)
        .map(|f| folder_entry(&f.path))
        .collect()
}

const SEARCH: u32 = 1;
const POWERSHELL: u32 = 2;
const COPY_PATH: u32 = 3;
const OPTIONS: u32 = 4;

/// The double-click menu's entries for `target` (whose folder is `folder`).
pub fn menu_entries(shared: &crate::app::Shared, target: HWND, folder: Option<&str>) -> Vec<Entry> {
    let mut entries = vec![Entry::item("Search…", popupmenu::GLYPH_SEARCH, SEARCH), Entry::separator()];
    entries.extend(favorite_entries(shared));
    entries.push(Entry::separator());
    entries.push(Entry::submenu("History", popupmenu::GLYPH_HISTORY, history_entries(shared, 15)));
    let open = open_folder_entries(target);
    if !open.is_empty() {
        entries.push(Entry::header("Open folders"));
        entries.extend(open);
    }
    entries.push(Entry::separator());
    if folder.is_some() {
        entries.push(Entry::item("Open PowerShell here", popupmenu::GLYPH_TERMINAL, POWERSHELL));
        entries.push(Entry::item("Copy folder path", popupmenu::GLYPH_COPY, COPY_PATH));
        entries.push(Entry::separator());
    }
    entries.push(Entry::item("Options…", popupmenu::GLYPH_SETTINGS, OPTIONS));
    entries
}

fn show_menu(target: HWND, pt: POINT) {
    let t = std::time::Instant::now();
    let Some(shared) = crate::app::with_app(|a| a.shared.clone()) else { return };
    let folder = shellwin::current_folder(target);
    crate::util::trace("double-click menu: current folder", t);
    let entries = menu_entries(&shared, target, folder.as_deref());
    crate::util::trace("double-click menu: entries", t);
    let palette = crate::app::palette_for(shared.settings.read().unwrap().appearance.theme);
    let picked = popupmenu::track(entries, pt, palette);
    let owner = crate::app::main_window();
    let here = folder.unwrap_or_default();
    match picked {
        Some(Picked::Id(SEARCH)) => crate::app::show_compact_over(target),
        Some(Picked::Id(POWERSHELL)) => crate::actions::in_background(move || {
            if let Err(e) = std::process::Command::new("powershell.exe").current_dir(&here).spawn() {
                log(&format!("PowerShell in {here}: {e}"));
            }
        }),
        Some(Picked::Id(COPY_PATH)) => {
            crate::actions::copy_to_clipboard(owner, &here);
        }
        Some(Picked::Id(OPTIONS)) => post(owner, WM_COMMAND, crate::tray::CMD_OPTIONS as usize, 0),
        Some(Picked::Path(path)) => {
            // SAFETY: hand the foreground back before navigating.
            unsafe {
                let _ = SetForegroundWindow(target);
            }
            if shellwin::navigate(target, &path) && shellwin::classify(target).is_dialog() {
                crate::dialogbar::record(&shared, target, &path, true);
            }
        }
        _ => {
            // SAFETY: dismissed: back to the folder window.
            unsafe {
                let _ = SetForegroundWindow(target);
            }
        }
    }
}
