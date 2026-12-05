//! Quick Switch: file dialogs follow the folders you are working in.
//!
//! * **Auto switch** — when a file dialog (or a dialog-like file app such as
//!   WinRAR's extract dialog) comes to the foreground for the first time,
//!   jump it to the folder of the most recently active Explorer / file-app
//!   window.
//! * **Ctrl+G** in a file dialog — menu of open folders (Explorer, Files,
//!   OneCommander), favorites and recent folders; picking one navigates the
//!   dialog.
//!
//! Detection is out of process (`SetWinEventHook`, no DLL injection);
//! navigation goes through `shellwin::navigate` (the dialog's own file-name
//! box, or the file app's adapter).

use crate::app::{Shared, WM_APP_DIALOG};
use crate::shellwin::{self, WindowKind};
use crate::util::post;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::*;

static TARGET: AtomicIsize = AtomicIsize::new(0);

#[derive(Default)]
pub struct QuickSwitch {
    seen: Vec<isize>,
}

impl QuickSwitch {
    /// True the first time a given dialog window is seen.
    pub fn first_sight(&mut self, dlg: HWND) -> bool {
        let key = dlg.0 as isize;
        if self.seen.contains(&key) {
            return false;
        }
        self.seen.push(key);
        if self.seen.len() > 64 {
            self.seen.remove(0);
        }
        true
    }
}

/// A `#32770` that came to the foreground before its contents existed.
static PENDING: AtomicIsize = AtomicIsize::new(0);
static ATTEMPTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// `WM_TIMER` id on the target window for [`recheck`].
pub const TIMER_RECHECK: usize = 3;

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, id_object: i32, _id_child: i32, _thread: u32, _time: u32) {
    if id_object != OBJID_WINDOW.0 || hwnd.0.is_null() {
        return;
    }
    PENDING.store(0, Ordering::SeqCst);
    // Another window came to the front (Alt+Tab, a click in a taskbar…):
    // an open Listary menu goes away, as menus do.
    if crate::popupmenu::is_open() {
        crate::popupmenu::cancel();
    }
    let kind = shellwin::classify(hwnd);
    if kind == WindowKind::Explorer || kind == WindowKind::FileDialog {
        // Ready for a double-click in it, and for the menus' folder list.
        crate::uia::preconnect(hwnd);
    }
    if kind == WindowKind::Explorer {
        shellwin::refresh_open_folders();
    }
    if kind.is_dialog() {
        found_dialog(hwnd);
        return;
    }
    // The dialog search bar follows every foreground change (show / hide).
    crate::dialogbar::on_foreground(hwnd);
    // A file dialog takes the foreground while it is still being built
    // (browsers' upload dialogs especially): its file list and file-name
    // box appear a moment later. Look again for a while.
    if shellwin::class_name(hwnd) == "#32770" {
        PENDING.store(hwnd.0 as isize, Ordering::SeqCst);
        ATTEMPTS.store(0, Ordering::SeqCst);
        // SAFETY: timer on our own (UI-thread) window.
        unsafe {
            let _ = SetTimer(HWND(TARGET.load(Ordering::SeqCst) as *mut _), TIMER_RECHECK, 100, None);
        }
    }
}

fn found_dialog(hwnd: HWND) {
    post(HWND(TARGET.load(Ordering::SeqCst) as *mut _), WM_APP_DIALOG, 0, hwnd.0 as isize);
    crate::dialogbar::on_foreground(hwnd);
}

/// `TIMER_RECHECK`: is the pending window a file dialog by now? (Up to 3 s,
/// while it keeps the foreground.)
pub fn recheck() {
    let target = HWND(TARGET.load(Ordering::SeqCst) as *mut _);
    let pending = HWND(PENDING.load(Ordering::SeqCst) as *mut _);
    // SAFETY: plain query.
    let still_front = !pending.0.is_null() && unsafe { GetForegroundWindow() } == pending;
    let n = ATTEMPTS.fetch_add(1, Ordering::SeqCst);
    let stop = |found: bool| {
        PENDING.store(0, Ordering::SeqCst);
        // SAFETY: our own timer.
        unsafe {
            let _ = KillTimer(target, TIMER_RECHECK);
        }
        if found {
            found_dialog(pending);
        }
    };
    if !still_front {
        stop(false);
    } else if shellwin::classify(pending).is_dialog() {
        stop(true);
    } else if n >= 30 {
        stop(false);
    }
}

/// An Explorer window changed its title: it shows another folder now.
unsafe extern "system" fn on_name(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, id_object: i32, _id_child: i32, _thread: u32, _time: u32) {
    if id_object == OBJID_WINDOW.0 && !hwnd.0.is_null() && shellwin::class_name(hwnd) == "CabinetWClass" {
        shellwin::refresh_open_folders();
    }
}

pub fn install(target: HWND) -> HWINEVENTHOOK {
    TARGET.store(target.0 as isize, Ordering::SeqCst);
    // Dialogs recognised later (UIA check) report through the same message.
    crate::fileapps::set_notify(target, WM_APP_DIALOG);
    // SAFETY: out-of-context hooks delivered on this (message-pumping) thread.
    unsafe {
        SetWinEventHook(EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE, None, Some(on_name), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)
    }
}

pub fn auto_switch(dlg: HWND) {
    if let Some(f) = shellwin::open_folders().into_iter().find(|f| f.hwnd != dlg) {
        shellwin::navigate(dlg, &f.path);
    }
}

/// Ctrl+G in a file dialog: open folders, favorites, history.
pub fn show_menu(shared: &Shared, dlg: HWND) {
    use crate::popupmenu::{self, Entry, Picked};
    let mut entries = vec![Entry::header("Open folders")];
    let open = crate::mouse::open_folder_entries(dlg);
    if open.is_empty() {
        entries.push(Entry::disabled("No folders open in Explorer"));
    }
    entries.extend(open);
    entries.push(Entry::separator());
    let here = shellwin::current_folder(dlg);
    entries.extend(crate::favorites::entries(shared, here.as_deref(), true));
    entries.push(Entry::separator());
    entries.push(Entry::submenu("History", popupmenu::GLYPH_HISTORY, crate::mouse::history_entries(shared, 15)));
    let mut r = RECT::default();
    // SAFETY: plain query.
    unsafe {
        let _ = GetWindowRect(dlg, &mut r);
    }
    let at = windows::Win32::Foundation::POINT { x: (r.left + r.right) / 2 - 160, y: r.top + (r.bottom - r.top) / 4 };
    let palette = crate::app::palette_for(shared.settings.read().unwrap().appearance.theme);
    let picked = popupmenu::track(entries, at, palette);
    // SAFETY: back to the dialog either way.
    unsafe {
        let _ = SetForegroundWindow(dlg);
    }
    match picked {
        Some(Picked::Path(path)) => {
            if shellwin::navigate(dlg, &path) {
                crate::dialogbar::record(shared, dlg, &path, true);
            }
        }
        Some(Picked::Id(crate::favorites::ADD)) => {
            if let (Some(here), Some(shared)) = (here, crate::app::with_app(|a| a.shared.clone())) {
                crate::favorites::add_or_edit(&shared, &here);
                // SAFETY: back to the dialog.
                unsafe {
                    let _ = SetForegroundWindow(dlg);
                }
            }
        }
        _ => {}
    }
}
