//! Double-click on empty space in a folder (Explorer, file dialogs): the
//! Listary menu (the reference's popup menu, `EnableMouseDoubleClick`):
//!
//! ```text
//!   Search…                     → the one-line search over the window
//!   ─────
//!   ★ favorites, Desktop, Downloads, Documents
//!   History ▸                   recent folders
//!   folders open in Explorer / file apps
//!   ─────
//!   Open PowerShell here        (Explorer)
//!   Copy folder path            (Explorer)
//!   ─────
//!   Options…
//! ```
//!
//! A low-level mouse hook reports left-button presses on a shell item view
//! (nothing is swallowed). Whether the first click of a pair hit empty space
//! or an item is asked through UI Automation right away — before a
//! double-click on a folder has navigated — so double-clicking items keeps
//! working as always.

use crate::shellwin;
use crate::util::{WStr, log, post};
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
    if code >= 0 && wparam.0 as u32 == WM_LBUTTONDOWN && ENABLED.load(Ordering::Relaxed) {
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
    crate::uia::spawn(move |a| {
        let blank = crate::uia::is_blank_at(a, x, y).unwrap_or(false);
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

enum Act {
    Search,
    Go(String),
    PowerShell(String),
    CopyPath(String),
    Options,
}

fn known_folders() -> Vec<(String, String)> {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    ["Desktop", "Downloads", "Documents"]
        .iter()
        .map(|n| (n.to_string(), format!(r"{home}\{n}")))
        .filter(|(_, p)| std::path::Path::new(p).is_dir())
        .collect()
}

fn show_menu(target: HWND, pt: POINT) {
    let Some(shared) = crate::app::with_app(|a| a.shared.clone()) else { return };
    let folder = shellwin::current_folder(target);
    let mut acts: Vec<Act> = Vec::new();
    let owner = crate::app::main_window();
    // SAFETY: menus created, tracked and destroyed here.
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let mut add = |menu: HMENU, label: &str, act: Act, enabled: bool| {
            acts.push(act);
            let t = WStr::new(label);
            let flags = if enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
            let _ = AppendMenuW(menu, flags, acts.len(), t.pcwstr());
        };
        add(menu, "Search…", Act::Search, true);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        for f in &shared.settings.read().unwrap().favorites {
            add(menu, &format!("\u{2605}  {}", f.name), Act::Go(f.path.clone()), true);
        }
        for (name, path) in known_folders() {
            add(menu, &name, Act::Go(path), true);
        }
        if let Ok(history) = CreatePopupMenu() {
            let recent: Vec<String> = shared.history.lock().unwrap().recent_folders(12).iter().map(|p| p.path.clone()).collect();
            for p in &recent {
                add(history, p, Act::Go(p.clone()), true);
            }
            if recent.is_empty() {
                add(history, "(empty)", Act::Search, false);
            }
            let t = WStr::new("History");
            let _ = AppendMenuW(menu, MF_POPUP, history.0 as usize, t.pcwstr());
        }
        let open: Vec<shellwin::OpenFolder> = shellwin::open_folders().into_iter().filter(|f| f.hwnd != target).collect();
        if !open.is_empty() {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            for f in open.into_iter().take(10) {
                add(menu, &f.path, Act::Go(f.path.clone()), true);
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let here = folder.clone().unwrap_or_default();
        add(menu, "Open PowerShell here", Act::PowerShell(here.clone()), folder.is_some());
        add(menu, "Copy folder path", Act::CopyPath(here), folder.is_some());
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(menu, "Options…", Act::Options, true);
        crate::app::force_foreground(owner);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, pt.x, pt.y, 0, owner, None).0;
        let _ = DestroyMenu(menu);
        cmd
    };
    let Some(act) = (cmd > 0).then(|| acts.into_iter().nth(cmd as usize - 1)).flatten() else {
        // SAFETY: menu dismissed: back to the folder window.
        unsafe {
            let _ = SetForegroundWindow(target);
        }
        return;
    };
    match act {
        Act::Search => crate::app::show_compact_over(target),
        Act::Go(path) => {
            // SAFETY: hand the foreground back before navigating.
            unsafe {
                let _ = SetForegroundWindow(target);
            }
            if shellwin::navigate(target, &path) && shellwin::classify(target).is_dialog() {
                crate::dialogbar::record(&shared, target, &path, true);
            }
        }
        Act::PowerShell(dir) => crate::actions::in_background(move || {
            if let Err(e) = std::process::Command::new("powershell.exe").current_dir(&dir).spawn() {
                log(&format!("PowerShell in {dir}: {e}"));
            }
        }),
        Act::CopyPath(dir) => {
            crate::actions::copy_to_clipboard(owner, &dir);
        }
        Act::Options => post(owner, WM_COMMAND, crate::tray::CMD_OPTIONS as usize, 0),
    }
}
