//! Favorites: the folders listed first in the Listary menus (the
//! double-click menu, the file-dialog bar's ★, Ctrl+G) and found by name in
//! the launcher.
//!
//! As in the reference, the menus' "Favorites" title carries a ☆ button
//! that adds the folder the menu was opened over, asking for a name
//! ("Add to favorites": name + path); a filled ★ means the folder is a
//! favorite already, and the same dialog renames or removes it. Options →
//! "Favorites…" manages the whole list (add, rename, remove, order).
//!
//! Paths are file-system folders or shell places (`::{CLSID}` as the
//! reference stores This PC / Quick Access / Documents, `shell:Downloads`).
//! A place backed by a folder (Documents, Desktop, Downloads) behaves as
//! that folder — it lists its subfolders on hover; the others (This PC,
//! Quick Access) just open. Unnamed favorites take the shell's localised
//! name.

use crate::app::{Shared, WM_APP_SETTINGS_CHANGED};
use crate::popupmenu::{self, Entry};
use crate::util::{WStr, from_wide, post};
use lr_settings::model::{Favorite, Settings, default_favorites, is_shell_path, shell_form};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{COLOR_BTNFACE, GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SHGetNameFromIDList, SHGetPathFromIDListW, SHParseDisplayName, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

/// Menu id of the Favorites title's ☆ / ★ button.
pub const ADD: u32 = 0x4641;

// ---------------------------------------------------------------- places

/// Shell place → (file-system folder, the shell's display name); cached.
type Place = (Option<String>, Option<String>);
static PLACES: Mutex<Option<HashMap<String, Place>>> = Mutex::new(None);

/// The folder behind `path` (itself for a plain path) and, for a shell
/// place, its localised name.
pub fn resolve(path: &str) -> Place {
    if !is_shell_path(path) {
        return (Some(path.to_string()), None);
    }
    let key = path.to_lowercase();
    if let Some(v) = PLACES.lock().unwrap().as_ref().and_then(|m| m.get(&key).cloned()) {
        return v;
    }
    let v = shell_resolve(path);
    PLACES.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, v.clone());
    v
}

fn shell_resolve(path: &str) -> Place {
    let Some(pidl) = parse(&shell_form(path)) else { return (None, None) };
    let mut buf = [0u16; 260];
    // SAFETY: valid absolute ID list; freed below.
    let fs = unsafe { SHGetPathFromIDListW(pidl, &mut buf).as_bool() }.then(|| from_wide(&buf)).filter(|s| !s.is_empty());
    // A place backed by a folder goes by the folder's name ("Documents",
    // not "My Documents").
    let name = match fs.as_deref().and_then(parse) {
        Some(folder) => {
            let n = display_name(folder);
            free(folder);
            n
        }
        None => display_name(pidl),
    };
    free(pidl);
    (fs, name)
}

fn parse(path: &str) -> Option<*mut ITEMIDLIST> {
    let p = WStr::new(path);
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: out-param receives a CoTaskMem allocation on success.
    unsafe { SHParseDisplayName(p.pcwstr(), None, &mut pidl, 0, None).ok()? };
    (!pidl.is_null()).then_some(pidl)
}

fn display_name(pidl: *mut ITEMIDLIST) -> Option<String> {
    // SAFETY: valid ID list; the name is freed after the copy.
    unsafe {
        SHGetNameFromIDList(pidl, SIGDN_NORMALDISPLAY).ok().map(|n| {
            let s = n.to_string().unwrap_or_default();
            CoTaskMemFree(Some(n.0 as *const _));
            s
        })
    }
    .filter(|n| !n.is_empty())
}

fn free(pidl: *mut ITEMIDLIST) {
    // SAFETY: allocated by SHParseDisplayName.
    unsafe { CoTaskMemFree(Some(pidl as *const _)) };
}

/// The name shown for `f`.
pub fn name(f: &Favorite) -> String {
    if f.name.is_empty() {
        if let (_, Some(n)) = resolve(&f.path) {
            return n;
        }
    }
    f.display_name()
}

/// Give unnamed favorites the shell's (localised) name, so the launcher
/// finds "此电脑" as well as the menus show it. True when something changed.
pub fn fill_names(s: &mut Settings) -> bool {
    let mut changed = false;
    for f in s.favorites.iter_mut().filter(|f| f.name.is_empty()) {
        let n = name(f);
        if !n.is_empty() {
            f.name = n;
            changed = true;
        }
    }
    changed
}

fn same_folder(a: &str, b: &str) -> bool {
    a.trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'))
}

/// Index of the favorite that is `folder` (directly or through its place).
pub fn find(favs: &[Favorite], folder: &str) -> Option<usize> {
    favs.iter().position(|f| same_folder(&f.path, folder) || (is_shell_path(&f.path) && resolve(&f.path).0.is_some_and(|p| same_folder(&p, folder))))
}

// ---------------------------------------------------------------- menus

/// The Favorites group of a menu: its title — with the ☆ button (★ when it
/// is one already) when the menu belongs to a folder, `here` — and the
/// favorites; over a file dialog (`for_dialog`) without the places it
/// cannot show (Quick Access / Home).
pub fn entries(shared: &Shared, here: Option<&str>, for_dialog: bool) -> Vec<Entry> {
    let favs = shared.settings.read().unwrap().favorites.clone();
    let mut title = Entry::header("Favorites");
    if let Some(h) = here.filter(|h| !h.is_empty()) {
        title = if find(&favs, h).is_some() { title.with_action(ADD, popupmenu::GLYPH_STAR_FILLED, "Edit favorite") } else { title.with_action(ADD, popupmenu::GLYPH_STAR, "Add this folder") };
    }
    let mut out = vec![title];
    let mut own = Vec::new();
    for f in favs.iter().filter(|f| !for_dialog || crate::shellwin::dialog_can_open(&f.path)) {
        let label = name(f);
        match resolve(&f.path) {
            (Some(folder), _) => {
                own.push(folder.clone());
                out.push(Entry::folder(label, folder));
            }
            (None, _) => out.push(Entry::place(label, shell_form(&f.path))),
        }
    }
    if favs.is_empty() {
        out.push(Entry::disabled(if here.is_some() { "None yet: ☆ adds this folder" } else { "None yet" }));
    }
    popupmenu::set_own_icons(own);
    out
}

/// The ☆ / ★ of a menu opened over `folder` was clicked: add it (asking
/// for a name), or rename / remove it when it is a favorite already.
pub fn add_or_edit(shared: &Arc<Shared>, folder: &str) {
    let favs = shared.settings.read().unwrap().favorites.clone();
    let existing = find(&favs, folder);
    let shown = existing.map(|i| name(&favs[i])).unwrap_or_else(|| Favorite { id: String::new(), name: String::new(), path: folder.to_string() }.display_name());
    let path = existing.map(|i| favs[i].path.clone()).unwrap_or_else(|| folder.to_string());
    match dialog(&shown, &path, existing.is_some()) {
        Outcome::Save(n) => apply(shared, |favs| match existing.and_then(|i| favs.get_mut(i)) {
            Some(f) => f.name = n,
            None => favs.push(Favorite { id: new_id(), name: n, path: folder.to_string() }),
        }),
        Outcome::Remove => apply(shared, |favs| {
            if let Some(i) = existing.filter(|&i| i < favs.len()) {
                favs.remove(i);
            }
        }),
        Outcome::Cancel => {}
    }
}

/// Change the favorites, save, and let the app pick the change up.
pub fn apply(shared: &Shared, f: impl FnOnce(&mut Vec<Favorite>)) {
    let mut s = shared.settings.read().unwrap().clone();
    f(&mut s.favorites);
    let _ = shared.store.save_settings(&s);
    *shared.settings.write().unwrap() = s;
    post(crate::app::main_window(), WM_APP_SETTINGS_CHANGED, 0, 0);
}

fn new_id() -> String {
    windows::core::GUID::new().map(|g| format!("{g:?}").to_lowercase()).unwrap_or_else(|_| format!("fav-{}", crate::portable::now()))
}

// ---------------------------------------------------------------- dialog

pub enum Outcome {
    Save(String),
    Remove,
    Cancel,
}

const DIALOG_CLASS: PCWSTR = w!("ListaryReimplFavorite");
const ID_REMOVE: usize = 3;

thread_local! {
    static DIALOG: RefCell<Option<(HWND, HWND)>> = const { RefCell::new(None) };
    static RESULT: RefCell<Option<Outcome>> = const { RefCell::new(None) };
    static DONE: Cell<bool> = const { Cell::new(false) };
}

/// The open "Add to favorites" window (self-checks).
pub fn dialog_window() -> Option<HWND> {
    DIALOG.with(|d| d.borrow().map(|(h, _)| h))
}

/// Type `text` into the open dialog's name box (self-checks).
pub fn test_set_name(text: &str) {
    if let Some((_, edit)) = DIALOG.with(|d| *d.borrow()) {
        let t = WStr::new(text);
        // SAFETY: our own control.
        unsafe {
            let _ = SetWindowTextW(edit, t.pcwstr());
        }
    }
}

fn scale_for(hwnd: HWND) -> f32 {
    // SAFETY: plain query.
    unsafe { (if hwnd.0.is_null() { windows::Win32::UI::HiDpi::GetDpiForSystem() } else { GetDpiForWindow(hwnd) }).max(96) as f32 / 96.0 }
}

/// "Add to favorites" / "Edit favorite": name (editable) and path; modal.
pub fn dialog(name: &str, path: &str, editing: bool) -> Outcome {
    if dialog_window().is_some() {
        return Outcome::Cancel;
    }
    // SAFETY: class registration, window creation and a modal loop for this module's proc.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return Outcome::Cancel };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dialog_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as isize as *mut _),
            lpszClassName: DIALOG_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let scale = scale_for(crate::app::main_window());
        let s = |v: i32| (v as f32 * scale) as i32;
        let (w, h) = (s(460), s(176));
        // Centred on the monitor under the mouse (where the menu was).
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi);
        let wa = mi.rcWork;
        let title = if editing { w!("Edit favorite") } else { w!("Add to favorites") };
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_DLGMODALFRAME | WS_EX_TOPMOST | crate::darkui::ex_style(),
            DIALOG_CLASS,
            title,
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            (wa.left + wa.right - w) / 2,
            (wa.top + wa.bottom - h) / 2,
            w,
            h,
            None,
            None,
            instance,
            None,
        ) else {
            return Outcome::Cancel;
        };
        let font = crate::options::message_font();
        let ctl = |class: PCWSTR, text: &str, style: u32, x: i32, y: i32, cw: i32, ch: i32, id: usize| -> HWND {
            let t = WStr::new(text);
            let c = CreateWindowExW(
                if class == w!("EDIT") { WS_EX_CLIENTEDGE } else { WINDOW_EX_STYLE(0) },
                class,
                t.pcwstr(),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                s(x),
                s(y),
                s(cw),
                s(ch),
                hwnd,
                HMENU(id as *mut _),
                instance,
                None,
            )
            .unwrap_or_default();
            SendMessageW(c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            c
        };
        ctl(w!("STATIC"), "Name:", 0, 14, 18, 60, 20, 0);
        let edit = ctl(w!("EDIT"), name, WS_TABSTOP.0 | ES_AUTOHSCROLL as u32, 80, 14, 362, 24, 0);
        ctl(w!("STATIC"), "Folder:", 0, 14, 52, 60, 20, 0);
        ctl(w!("EDIT"), path, WS_TABSTOP.0 | (ES_AUTOHSCROLL | ES_READONLY) as u32, 80, 48, 362, 24, 0);
        if editing {
            ctl(w!("BUTTON"), "Remove", WS_TABSTOP.0, 14, 96, 90, 28, ID_REMOVE);
        }
        ctl(w!("BUTTON"), "OK", WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32, 256, 96, 90, 28, IDOK.0 as usize);
        ctl(w!("BUTTON"), "Cancel", WS_TABSTOP.0, 352, 96, 90, 28, IDCANCEL.0 as usize);
        DIALOG.with(|d| *d.borrow_mut() = Some((hwnd, edit)));
        RESULT.with(|r| *r.borrow_mut() = None);
        DONE.with(|d| d.set(false));
        crate::darkui::style(hwnd, crate::darkui::palette());
        if crate::darkui::offscreen() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            crate::app::force_foreground(hwnd);
        }
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(edit);
        SendMessageW(edit, windows::Win32::UI::Controls::EM_SETSEL, WPARAM(0), LPARAM(-1));

        let mut msg = MSG::default();
        while !DONE.with(|d| d.get()) {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                // WM_QUIT: hand it back to the outer loop.
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            // Tab between fields, Enter = OK, Esc = Cancel.
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        DIALOG.with(|d| *d.borrow_mut() = None);
        let _ = DestroyWindow(hwnd);
    }
    RESULT.with(|r| r.borrow_mut().take()).unwrap_or(Outcome::Cancel)
}

fn end_dialog(outcome: Outcome) {
    RESULT.with(|r| *r.borrow_mut() = Some(outcome));
    DONE.with(|d| d.set(true));
    // SAFETY: wake the modal loop (the command may come from a sent message).
    unsafe {
        let _ = PostThreadMessageW(windows::Win32::System::Threading::GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if let Some(r) = crate::darkui::handle(hwnd, msg, wparam, lparam) {
        return r;
    }
    match msg {
        WM_COMMAND => {
            match (wparam.0 & 0xFFFF) as i32 {
                id if id == IDOK.0 => {
                    let text = DIALOG.with(|d| d.borrow().map(|(_, e)| text_of(e))).unwrap_or_default();
                    let text = text.trim().to_string();
                    if !text.is_empty() {
                        end_dialog(Outcome::Save(text));
                    }
                }
                id if id == IDCANCEL.0 => end_dialog(Outcome::Cancel),
                id if id == ID_REMOVE as i32 => end_dialog(Outcome::Remove),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            end_dialog(Outcome::Cancel);
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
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

// ---------------------------------------------------------------- manager

const MANAGER_CLASS: PCWSTR = w!("ListaryReimplFavorites");
const ID_LIST: usize = 10;
const ID_ADD: usize = 11;
const ID_RENAME: usize = 12;
const ID_DELETE: usize = 13;
const ID_UP: usize = 14;
const ID_DOWN: usize = 15;
const ID_DEFAULTS: usize = 16;
const ID_CLOSE: usize = 17;

struct Manager {
    shared: Arc<Shared>,
    list: HWND,
}

thread_local! {
    static MANAGER: RefCell<Option<Manager>> = const { RefCell::new(None) };
    static MANAGER_HWND: Cell<isize> = const { Cell::new(0) };
}

/// The favorites manager (Options → "Favorites…"): changes apply at once.
pub fn manage(owner: HWND, shared: Arc<Shared>) {
    let existing = HWND(MANAGER_HWND.with(|h| h.get()) as *mut _);
    // SAFETY: bring the open window forward.
    unsafe {
        if !existing.0.is_null() && IsWindow(existing).as_bool() {
            let _ = SetForegroundWindow(existing);
            return;
        }
    }
    // SAFETY: class registration / window creation for this module's proc.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(manager_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as isize as *mut _),
            lpszClassName: MANAGER_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let scale = scale_for(owner);
        let s = |v: i32| (v as f32 * scale) as i32;
        let Ok(hwnd) = CreateWindowExW(
            crate::darkui::ex_style(),
            MANAGER_CLASS,
            w!("Favorites"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            s(620),
            s(400),
            None,
            None,
            instance,
            None,
        ) else {
            return;
        };
        MANAGER_HWND.with(|h| h.set(hwnd.0 as isize));
        let font = crate::options::message_font();
        let ctl = |class: PCWSTR, text: &str, style: u32, x: i32, y: i32, cw: i32, ch: i32, id: usize| -> HWND {
            let t = WStr::new(text);
            let c = CreateWindowExW(
                if class == w!("LISTBOX") { WS_EX_CLIENTEDGE } else { WINDOW_EX_STYLE(0) },
                class,
                t.pcwstr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style),
                s(x),
                s(y),
                s(cw),
                s(ch),
                hwnd,
                HMENU(id as *mut _),
                instance,
                None,
            )
            .unwrap_or_default();
            SendMessageW(c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            c
        };
        ctl(w!("STATIC"), "Shown first in the Listary menus; ☆ on a menu's Favorites title adds the folder it was opened over.", 0, 14, 10, 580, 20, 0);
        let list = ctl(w!("LISTBOX"), "", (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32 | WS_VSCROLL.0, 14, 36, 440, 310, ID_LIST);
        let buttons = [("Add folder…", ID_ADD), ("Rename…", ID_RENAME), ("Remove", ID_DELETE), ("Move up", ID_UP), ("Move down", ID_DOWN), ("Restore defaults", ID_DEFAULTS)];
        for (i, (label, id)) in buttons.iter().enumerate() {
            ctl(w!("BUTTON"), label, 0, 466, 36 + i as i32 * 36, 130, 28, *id);
        }
        ctl(w!("BUTTON"), "Close", BS_DEFPUSHBUTTON as u32, 466, 318, 130, 28, ID_CLOSE);
        MANAGER.with(|m| *m.borrow_mut() = Some(Manager { shared, list }));
        refill(0);
        crate::darkui::style(hwnd, crate::darkui::palette());
        if crate::darkui::offscreen() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Re-list the favorites, selecting row `sel`.
fn refill(sel: usize) {
    MANAGER.with(|m| {
        let m = m.borrow();
        let Some(m) = m.as_ref() else { return };
        let favs = m.shared.settings.read().unwrap().favorites.clone();
        // SAFETY: plain list box updates.
        unsafe {
            SendMessageW(m.list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
            for f in &favs {
                let shown = if is_shell_path(&f.path) { resolve(&f.path).0.unwrap_or_default() } else { f.path.clone() };
                let line = if shown.is_empty() { name(f) } else { format!("{}   —   {}", name(f), shown) };
                let t = WStr::new(&line);
                SendMessageW(m.list, LB_ADDSTRING, WPARAM(0), LPARAM(t.pcwstr().0 as isize));
            }
            if !favs.is_empty() {
                SendMessageW(m.list, LB_SETCURSEL, WPARAM(sel.min(favs.len() - 1)), LPARAM(0));
            }
        }
    });
}

fn selected() -> Option<usize> {
    MANAGER.with(|m| {
        let m = m.borrow();
        let m = m.as_ref()?;
        // SAFETY: plain query.
        let i = unsafe { SendMessageW(m.list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
        (i >= 0).then_some(i as usize)
    })
}

fn manager_shared() -> Option<Arc<Shared>> {
    MANAGER.with(|m| m.borrow().as_ref().map(|m| m.shared.clone()))
}

fn on_manager_command(hwnd: HWND, id: usize, code: u32) {
    let Some(shared) = manager_shared() else { return };
    let sel = selected();
    let len = shared.settings.read().unwrap().favorites.len();
    match id {
        ID_LIST if code == LBN_DBLCLK => on_manager_command(hwnd, ID_RENAME, 0),
        ID_ADD => {
            if let Some(path) = pick_folder(hwnd) {
                let favs = shared.settings.read().unwrap().favorites.clone();
                match find(&favs, &path) {
                    Some(i) => refill(i),
                    None => {
                        let n = name(&Favorite { id: String::new(), name: String::new(), path: path.clone() });
                        if let Outcome::Save(n) = dialog(&n, &path, false) {
                            apply(&shared, |favs| favs.push(Favorite { id: new_id(), name: n, path }));
                            refill(len);
                        }
                    }
                }
            }
        }
        ID_RENAME => {
            let Some(i) = sel else { return };
            let Some(f) = shared.settings.read().unwrap().favorites.get(i).cloned() else { return };
            match dialog(&name(&f), &f.path, true) {
                Outcome::Save(n) => apply(&shared, |favs| favs[i].name = n),
                Outcome::Remove => apply(&shared, |favs| {
                    favs.remove(i);
                }),
                Outcome::Cancel => {}
            }
            refill(i);
        }
        ID_DELETE => {
            let Some(i) = sel.filter(|&i| i < len) else { return };
            apply(&shared, |favs| {
                favs.remove(i);
            });
            refill(i);
        }
        ID_UP | ID_DOWN => {
            let Some(i) = sel else { return };
            let j = if id == ID_UP { i.checked_sub(1) } else { (i + 1 < len).then_some(i + 1) };
            if let Some(j) = j {
                apply(&shared, |favs| favs.swap(i, j));
                refill(j);
            }
        }
        ID_DEFAULTS => {
            apply(&shared, |favs| {
                let missing: Vec<Favorite> = default_favorites().into_iter().filter(|d| !favs.iter().any(|f| f.id.eq_ignore_ascii_case(&d.id) || f.path.eq_ignore_ascii_case(&d.path))).collect();
                let mut all = missing;
                all.append(favs);
                *favs = all;
            });
            let mut s = shared.settings.read().unwrap().clone();
            if fill_names(&mut s) {
                let _ = shared.store.save_settings(&s);
                *shared.settings.write().unwrap() = s;
            }
            refill(0);
        }
        ID_CLOSE => {
            // SAFETY: closing our own window.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn manager_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if let Some(r) = crate::darkui::handle(hwnd, msg, wparam, lparam) {
        return r;
    }
    match msg {
        WM_COMMAND => {
            on_manager_command(hwnd, wparam.0 & 0xFFFF, ((wparam.0 >> 16) & 0xFFFF) as u32);
            LRESULT(0)
        }
        WM_DESTROY => {
            MANAGER.with(|m| *m.borrow_mut() = None);
            MANAGER_HWND.with(|h| h.set(0));
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The system folder picker; a place that is not a folder (This PC) comes
/// back as its shell path.
fn pick_folder(owner: HWND) -> Option<String> {
    // SAFETY: COM object used on this (STA) thread only.
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dlg.GetOptions().ok()?;
        dlg.SetOptions((opts | FOS_PICKFOLDERS) & !FOS_FORCEFILESYSTEM).ok()?;
        let _ = dlg.SetTitle(w!("Add a favorite folder"));
        dlg.Show(owner).ok()?;
        let item = dlg.GetResult().ok()?;
        let take = |sigdn| {
            item.GetDisplayName(sigdn).ok().map(|n| {
                let s = n.to_string().unwrap_or_default();
                CoTaskMemFree(Some(n.0 as *const _));
                s
            })
        };
        take(SIGDN_FILESYSPATH).or_else(|| take(SIGDN_DESKTOPABSOLUTEPARSING)).filter(|p| !p.is_empty())
    }
}
