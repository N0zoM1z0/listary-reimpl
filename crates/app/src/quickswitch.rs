//! Quick Switch: file dialogs follow the folders you are working in.
//!
//! * **Auto switch** — when a common file dialog comes to the foreground for
//!   the first time, jump it to the folder of the most recently active
//!   Explorer window.
//! * **Ctrl+G** in a file dialog — menu of open Explorer folders, favorites
//!   and recent folders; picking one navigates the dialog.
//!
//! Detection is out of process (`SetWinEventHook`, no DLL injection);
//! navigation goes through the dialog's own file-name box
//! (`shellwin::dialog_navigate`).

use crate::app::{Shared, WM_APP_DIALOG};
use crate::shellwin::{self, WindowKind};
use crate::util::{WStr, post};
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

    /// `(label, folder)` entries for the Ctrl+G menu; empty label = separator.
    pub fn menu_entries(&self, shared: &Shared) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let push = |label: String, path: String, out: &mut Vec<(String, String)>| {
            if !out.iter().any(|(_, p)| p.eq_ignore_ascii_case(&path)) {
                out.push((label, path));
            }
        };
        for f in shellwin::explorer_folders() {
            push(f.path.clone(), f.path, &mut out);
        }
        let settings = shared.settings.read().unwrap();
        if !settings.favorites.is_empty() {
            out.push((String::new(), String::new()));
            for f in &settings.favorites {
                push(format!("★ {}", f.name), f.path.clone(), &mut out);
            }
        }
        let history = shared.history.lock().unwrap();
        let recent = history.recent_folders(8);
        if !recent.is_empty() {
            out.push((String::new(), String::new()));
            for p in recent {
                push(p.path.clone(), p.path.clone(), &mut out);
            }
        }
        out
    }
}

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, id_object: i32, _id_child: i32, _thread: u32, _time: u32) {
    if id_object != OBJID_WINDOW.0 || hwnd.0.is_null() {
        return;
    }
    if shellwin::classify(hwnd) == WindowKind::FileDialog {
        post(HWND(TARGET.load(Ordering::SeqCst) as *mut _), WM_APP_DIALOG, 0, hwnd.0 as isize);
    }
}

pub fn install(target: HWND) -> HWINEVENTHOOK {
    TARGET.store(target.0 as isize, Ordering::SeqCst);
    // SAFETY: out-of-context hook delivered on this (message-pumping) thread.
    unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) }
}

pub fn auto_switch(dlg: HWND) {
    if let Some(f) = shellwin::explorer_folders().into_iter().next() {
        shellwin::dialog_navigate(dlg, &f.path);
    }
}

pub fn show_menu(owner: HWND, dlg: HWND, entries: &[(String, String)]) {
    if entries.iter().all(|(l, _)| l.is_empty()) {
        return;
    }
    // SAFETY: menu created, tracked and destroyed here.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, (label, _)) in entries.iter().enumerate() {
            if label.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            } else {
                let t = WStr::new(label);
                let _ = AppendMenuW(menu, MF_STRING, i + 1, t.pcwstr());
            }
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(dlg, &mut r);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_CENTERALIGN, (r.left + r.right) / 2, r.top + (r.bottom - r.top) / 3, 0, owner, None);
        let _ = DestroyMenu(menu);
        if cmd.0 > 0 {
            if let Some((_, path)) = entries.get(cmd.0 as usize - 1) {
                let _ = SetForegroundWindow(dlg);
                shellwin::dialog_navigate(dlg, path);
            }
        }
    }
}
