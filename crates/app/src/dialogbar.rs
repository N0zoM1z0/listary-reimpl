//! The search bar under file dialogs (the reference's "fixed search bar").
//!
//! Whenever a file dialog of any program (a browser's upload dialog, an
//! editor's Open / Save As, WinRAR's extract dialog, …) is in the
//! foreground, a slim bar sits centred under it:
//!
//! ```text
//!   ┌──────────────── file dialog ────────────────┐
//!   └─────────────────────────────────────────────┘
//!        ╭─ 🔍 Search with listary-reimpl ── ★ 🕒 📂 ─╮
//! ```
//!
//! * the search field opens the launcher bound to the dialog: a folder
//!   result moves the dialog there, a file result is put into the dialog
//!   and confirmed (for an upload dialog: that file is uploaded);
//! * ★ favorites and common folders, 🕒 recent folders plus the files last
//!   picked in this program's dialogs, 📂 folders open in Explorer.
//!
//! The bar never takes the focus (clicks do not activate it), follows the
//! dialog when it moves, and hides shortly after the dialog loses the
//! foreground. Detection and navigation are out of process, like Quick
//! Switch.

use crate::app::Shared;
use crate::render::Palette;
use crate::shellwin;
use crate::util::{WStr, log};
use std::cell::RefCell;
use std::sync::Arc;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmGetWindowAttribute, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("ListaryReimplDialogBar");
const TIMER_HIDE: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Search,
    Favorites,
    History,
    Folders,
}

struct Bar {
    shared: Arc<Shared>,
    hwnd: HWND,
    dialog: HWND,
    location_hook: HWINEVENTHOOK,
    hover: Option<Part>,
    tracking: bool,
}

thread_local! {
    static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
}

fn with_bar<R>(f: impl FnOnce(&mut Bar) -> R) -> Option<R> {
    BAR.with(|b| b.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Create the (hidden) bar window; call once on the UI thread.
pub fn install(shared: Arc<Shared>) -> windows::core::Result<()> {
    // SAFETY: class registration and window creation for this module's proc.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_HAND)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS,
            w!("listary-reimpl dialog bar"),
            WS_POPUP,
            0,
            0,
            400,
            40,
            None,
            None,
            instance,
            None,
        )?;
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, 4);
        hwnd
    };
    BAR.with(|b| *b.borrow_mut() = Some(Bar { shared, hwnd, dialog: HWND::default(), location_hook: HWINEVENTHOOK::default(), hover: None, tracking: false }));
    Ok(())
}

/// The bar window and the dialog it serves (tests).
pub fn state() -> Option<(HWND, HWND, bool)> {
    // SAFETY: plain query.
    with_bar(|b| (b.hwnd, b.dialog, unsafe { IsWindowVisible(b.hwnd).as_bool() }))
}

fn enabled(shared: &Shared) -> bool {
    let s = shared.settings.read().unwrap();
    s.quick_switch.enabled && s.quick_switch.dialog_bar
}

/// The foreground window changed (WinEvent hook, other processes only).
pub fn on_foreground(fg: HWND) {
    let Some(shared) = with_bar(|b| b.shared.clone()) else { return };
    if enabled(&shared) && shellwin::classify(fg).is_dialog() {
        attach(fg);
    } else {
        // Leave a moment for focus moving dialog → launcher → dialog.
        with_bar(|b| {
            if !b.dialog.0.is_null() {
                // SAFETY: timer on our own window.
                unsafe {
                    let _ = SetTimer(b.hwnd, TIMER_HIDE, 150, None);
                }
            }
        });
    }
}

/// Show the bar under `dialog` (and follow it).
pub fn attach(dialog: HWND) {
    with_bar(|b| {
        // SAFETY: timer / hook / window calls on our own objects.
        unsafe {
            let _ = KillTimer(b.hwnd, TIMER_HIDE);
            if b.dialog != dialog {
                if !b.location_hook.is_invalid() {
                    let _ = UnhookWinEvent(b.location_hook);
                }
                let mut pid = 0u32;
                let tid = GetWindowThreadProcessId(dialog, Some(&mut pid));
                b.location_hook = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_location), pid, tid, WINEVENT_OUTOFCONTEXT);
                b.dialog = dialog;
            }
        }
        b.place();
    });
}

/// Hide the bar (the dialog went away or lost the foreground).
pub fn detach() {
    with_bar(|b| {
        // SAFETY: our own objects.
        unsafe {
            let _ = KillTimer(b.hwnd, TIMER_HIDE);
            if !b.location_hook.is_invalid() {
                let _ = UnhookWinEvent(b.location_hook);
            }
            let _ = ShowWindow(b.hwnd, SW_HIDE);
        }
        b.location_hook = HWINEVENTHOOK::default();
        b.dialog = HWND::default();
    });
}

unsafe extern "system" fn on_location(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, id_object: i32, _child: i32, _thread: u32, _time: u32) {
    if id_object != OBJID_WINDOW.0 {
        return;
    }
    with_bar(|b| {
        if b.dialog == hwnd {
            b.place();
        }
    });
}

/// Visible bounds of a window (without the invisible resize borders).
pub fn frame(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: plain queries into a local RECT.
    unsafe {
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            GetWindowRect(hwnd, &mut r).ok()?;
        }
    }
    Some(r)
}

impl Bar {
    fn scale(&self) -> f32 {
        // SAFETY: plain query (works for windows of other processes).
        (unsafe { GetDpiForWindow(self.dialog) }.max(96)) as f32 / 96.0
    }

    /// Centre the bar under the dialog (above it, or inside its lower edge,
    /// when the screen ends there).
    fn place(&mut self) {
        // SAFETY: plain queries and placement of our own window.
        unsafe {
            if self.dialog.0.is_null() || !IsWindow(self.dialog).as_bool() || IsIconic(self.dialog).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                return;
            }
            let Some(d) = frame(self.dialog) else { return };
            let s = self.scale();
            let px = |v: f32| (v * s).round() as i32;
            let w = px(440.0).min(d.right - d.left - px(16.0)).max(px(240.0));
            let h = px(40.0);
            let mon = MonitorFromWindow(self.dialog, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let wa = mi.rcWork;
            let x = (d.left + (d.right - d.left - w) / 2).clamp(wa.left, (wa.right - w).max(wa.left));
            let below = d.bottom + px(6.0);
            let above = d.top - h - px(6.0);
            let y = if below + h <= wa.bottom {
                below
            } else if above >= wa.top {
                above
            } else {
                d.bottom - h - px(8.0)
            };
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn palette(&self) -> Palette {
        crate::app::palette_for(self.shared.settings.read().unwrap().appearance.theme)
    }

    /// Client-area rectangles of the parts.
    fn parts(&self) -> Vec<(Part, RECT)> {
        let mut rc = RECT::default();
        // SAFETY: plain query.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        let b = px(32.0);
        let m = px(4.0);
        let mut x = rc.right - m - b;
        let mut out = Vec::new();
        for part in [Part::Folders, Part::History, Part::Favorites] {
            out.push((part, RECT { left: x, top: m, right: x + b, bottom: rc.bottom - m }));
            x -= b + px(2.0);
        }
        out.push((Part::Search, RECT { left: m, top: m, right: x - px(4.0) + b, bottom: rc.bottom - m }));
        out
    }

    fn part_at(&self, x: i32, y: i32) -> Option<Part> {
        self.parts().into_iter().find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(p, _)| p)
    }

    fn paint(&self) {
        let p = self.palette();
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: paired Begin/EndPaint; GDI objects created and deleted here.
        unsafe {
            let screen = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let dc = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, rc.right.max(1), rc.bottom.max(1));
            let old_bmp = SelectObject(dc, bmp);
            let bg = CreateSolidBrush(crate::app::colorref(p.bg));
            FillRect(dc, &rc, bg);
            let _ = DeleteObject(bg);
            let font = |size: f32, face: PCWSTR| {
                CreateFontW(
                    -px(size),
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET.0 as u32,
                    OUT_DEFAULT_PRECIS.0 as u32,
                    CLIP_DEFAULT_PRECIS.0 as u32,
                    CLEARTYPE_QUALITY.0 as u32,
                    (FF_SWISS.0 | VARIABLE_PITCH.0) as u32,
                    face,
                )
            };
            let text_font = font(12.5, w!("Segoe UI"));
            let glyph_font = font(14.0, w!("Segoe MDL2 Assets"));
            SetBkMode(dc, TRANSPARENT);
            let null_pen = CreatePen(PS_NULL, 0, COLORREF(0));
            let old_pen = SelectObject(dc, null_pen);
            for (part, r) in self.parts() {
                let hovered = self.hover == Some(part);
                let fill = if part == Part::Search {
                    if hovered { p.selected } else { p.input_bg }
                } else if hovered {
                    p.selected
                } else {
                    p.bg
                };
                let br = CreateSolidBrush(crate::app::colorref(fill));
                let ob = SelectObject(dc, br);
                let _ = RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, px(8.0), px(8.0));
                SelectObject(dc, ob);
                let _ = DeleteObject(br);
                let draw = |text: &str, font: HFONT, color: u32, mut rr: RECT, flags: DRAW_TEXT_FORMAT| {
                    SelectObject(dc, font);
                    SetTextColor(dc, crate::app::colorref(color));
                    let mut t: Vec<u16> = text.encode_utf16().collect();
                    DrawTextW(dc, &mut t, &mut rr, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
                };
                match part {
                    Part::Search => {
                        let g = RECT { left: r.left + px(8.0), right: r.left + px(30.0), ..r };
                        draw("\u{E721}", glyph_font, p.subtext, g, DT_CENTER);
                        let t = RECT { left: r.left + px(36.0), right: r.right - px(6.0), ..r };
                        draw("Search with listary-reimpl", text_font, p.subtext, t, DT_LEFT | DT_END_ELLIPSIS);
                    }
                    Part::Favorites => draw("\u{E734}", glyph_font, p.accent, r, DT_CENTER),
                    Part::History => draw("\u{E81C}", glyph_font, p.accent, r, DT_CENTER),
                    Part::Folders => draw("\u{E8B7}", glyph_font, p.accent, r, DT_CENTER),
                }
            }
            SelectObject(dc, old_pen);
            let _ = DeleteObject(null_pen);
            let _ = DeleteObject(text_font);
            let _ = DeleteObject(glyph_font);
            let _ = BitBlt(screen, 0, 0, rc.right, rc.bottom, dc, 0, 0, SRCCOPY);
            SelectObject(dc, old_bmp);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    /// Screen rectangle of a part (to hang its menu under).
    fn screen_rect(&self, part: Part) -> RECT {
        let mut r = self.parts().into_iter().find(|(p, _)| *p == part).map(|(_, r)| r).unwrap_or_default();
        // SAFETY: converting our own client coordinates.
        unsafe {
            let mut a = POINT { x: r.left, y: r.top };
            let mut b = POINT { x: r.right, y: r.bottom };
            let _ = ClientToScreen(self.hwnd, &mut a);
            let _ = ClientToScreen(self.hwnd, &mut b);
            r = RECT { left: a.x, top: a.y, right: b.x, bottom: b.y };
        }
        r
    }
}

/// A menu entry: label (empty = separator, `None` path = disabled header).
type Entry = (String, Option<(String, bool)>);

fn known_folders() -> Vec<Entry> {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    ["Desktop", "Downloads", "Documents", "Pictures"]
        .iter()
        .map(|n| format!(r"{home}\{n}"))
        .filter(|p| std::path::Path::new(p).is_dir())
        .map(|p| (p.rsplit('\\').next().unwrap_or(&p).to_string(), Some((p, true))))
        .collect()
}

fn menu_entries(shared: &Shared, part: Part, dialog: HWND) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    match part {
        Part::Favorites => {
            for f in &shared.settings.read().unwrap().favorites {
                out.push((format!("\u{2605}  {}", f.name), Some((f.path.clone(), true))));
            }
            if !out.is_empty() {
                out.push((String::new(), None));
            }
            out.extend(known_folders());
        }
        Part::History => {
            let h = shared.history.lock().unwrap();
            let app = shellwin::process_image(dialog).map(|p| p.rsplit('\\').next().unwrap_or("").to_string()).unwrap_or_default();
            out.push(("Folders".into(), None));
            for p in h.recent_folders(10) {
                out.push((p.path.clone(), Some((p.path.clone(), true))));
            }
            let files = h.dialog_files_of(&app, 10);
            if !files.is_empty() {
                out.push((String::new(), None));
                out.push((format!("Files picked in {app}"), None));
                for f in files {
                    let name = f.path.rsplit('\\').next().unwrap_or(&f.path).to_string();
                    out.push((format!("{name}    {}", f.path), Some((f.path.clone(), false))));
                }
            }
        }
        Part::Folders => {
            for f in shellwin::open_folders().into_iter().filter(|f| f.hwnd != dialog) {
                let label = match f.app {
                    Some(app) => format!("{}   ({})", f.path, app.name()),
                    None => f.path.clone(),
                };
                out.push((label, Some((f.path, true))));
            }
            if out.is_empty() {
                out.push(("No folders open in Explorer".into(), None));
            }
        }
        Part::Search => {}
    }
    out
}

/// Move `dialog` to `folder`, or put `file` into it and confirm; remember
/// it for the History menu.
pub fn deliver(shared: &Shared, dialog: HWND, path: &str, is_folder: bool) -> bool {
    // SAFETY: hand the foreground back to the dialog first.
    unsafe {
        let _ = SetForegroundWindow(dialog);
    }
    let ok = if is_folder { shellwin::navigate(dialog, path) } else { shellwin::choose_file(dialog, path) };
    if ok {
        record(shared, dialog, path, is_folder);
    }
    ok
}

/// History for paths sent into another program's dialog.
pub fn record(shared: &Shared, dialog: HWND, path: &str, is_folder: bool) {
    let now = crate::portable::now();
    let mut h = shared.history.lock().unwrap();
    h.record_open(path, is_folder, now);
    if !is_folder {
        if let Some(app) = shellwin::process_image(dialog) {
            h.record_dialog_file(app.rsplit('\\').next().unwrap_or(&app), path, now);
        }
        if let Some(parent) = std::path::Path::new(path).parent() {
            h.record_open(&parent.to_string_lossy(), true, now);
        }
    }
    let snapshot = h.clone();
    let store = shared.store.clone();
    crate::actions::in_background(move || {
        let _ = store.save_history(&snapshot);
    });
}

fn show_menu(part: Part) {
    let Some((shared, dialog, anchor)) = with_bar(|b| (b.shared.clone(), b.dialog, b.screen_rect(part))) else { return };
    let entries = menu_entries(&shared, part, dialog);
    let owner = crate::app::main_window();
    // SAFETY: the menu is created, tracked and destroyed here; menus need
    // their owner in the foreground (the click gave us that right).
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, (label, target)) in entries.iter().enumerate() {
            if label.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            } else {
                let t = WStr::new(label);
                let flags = if target.is_some() { MF_STRING } else { MF_STRING | MF_GRAYED };
                let _ = AppendMenuW(menu, flags, i + 1, t.pcwstr());
            }
        }
        let _ = SetForegroundWindow(owner);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, anchor.left, anchor.bottom + 2, 0, owner, None).0;
        let _ = DestroyMenu(menu);
        cmd
    };
    if cmd > 0 {
        if let Some((_, Some((path, is_folder)))) = entries.get(cmd as usize - 1) {
            if !deliver(&shared, dialog, path, *is_folder) {
                log(&format!("dialog bar: could not send {path} to the dialog"));
            }
        }
    } else {
        // SAFETY: menu dismissed: give the foreground back to the dialog.
        unsafe {
            let _ = SetForegroundWindow(dialog);
        }
    }
}

/// The search field was clicked: the launcher, bound to the dialog.
pub fn open_search() {
    let Some((dialog, field)) = with_bar(|b| (b.dialog, b.screen_rect(Part::Search))) else { return };
    if !dialog.0.is_null() {
        // Cover the bar exactly: same right / bottom edge.
        let bar = with_bar(|b| frame(b.hwnd)).flatten().unwrap_or(field);
        crate::app::show_for_dialog(dialog, bar);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            if with_bar(|b| b.paint()).is_none() {
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: validate the region even when the state is busy.
                unsafe {
                    BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // Clicks must not take the focus from the dialog.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let (x, y) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
            with_bar(|b| {
                let h = b.part_at(x, y);
                if !b.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: b.hwnd, dwHoverTime: 0 };
                    // SAFETY: plain request for WM_MOUSELEAVE.
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    b.tracking = true;
                }
                if h != b.hover {
                    b.hover = h;
                    // SAFETY: our own window.
                    unsafe {
                        let _ = InvalidateRect(b.hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_bar(|b| {
                b.tracking = false;
                b.hover = None;
                // SAFETY: our own window.
                unsafe {
                    let _ = InvalidateRect(b.hwnd, None, false);
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
            match with_bar(|b| b.part_at(x, y)).flatten() {
                Some(Part::Search) => open_search(),
                Some(part) => show_menu(part),
                None => {}
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_HIDE => {
            // Hide unless the dialog came back to the foreground.
            let keep = with_bar(|b| {
                // SAFETY: plain query.
                let fg = unsafe { GetForegroundWindow() };
                fg == b.dialog || crate::app::owns_window(fg)
            })
            .unwrap_or(false);
            if keep {
                // SAFETY: one-shot timer on our own window.
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_HIDE);
                }
            } else {
                detach();
            }
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
