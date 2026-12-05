//! The application: launcher window, tray, hotkeys, search worker and the
//! wiring between them. All UI work happens on one thread; searches run on
//! a worker thread and come back as `WM_APP_RESULTS`.

use crate::hotkey::{self, WM_APP_QUICK_SWITCH, WM_APP_SHOW, WM_APP_TYPE_TO_SEARCH};
use crate::icons::Icons;
use crate::indexer::IndexService;
use crate::items::{self, ActionId, Item, Kind};
use crate::render::{self, DARK, Fonts, Frame, LIGHT, Layout, Palette};
use crate::shellwin;
use crate::util::{WStr, from_wide, log, post, wide};
use crate::{actions, options, quickswitch, tray};
use lr_settings::model::Theme;
use lr_settings::{History, Settings, Store};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, RwLock};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_SETCUEBANNER, EM_SETSEL};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

pub const WM_APP_RESULTS: u32 = WM_APP + 10;
pub const WM_APP_KEY: u32 = WM_APP + 11;
pub const WM_APP_TRAY: u32 = WM_APP + 12;
pub const WM_APP_DIALOG: u32 = WM_APP + 13;
pub const WM_APP_SETTINGS_CHANGED: u32 = WM_APP + 14;
const WM_APP_SHELLMENU: u32 = WM_APP + 16;
const WM_APP_ICONS: u32 = WM_APP + 17;
const WM_APP_WARM: u32 = WM_APP + 18;
const HOTKEY_LAUNCHER: i32 = 1;
const HOTKEY_FILE_SEARCH: i32 = 2;
const TIMER_STATUS: usize = 1;
const TIMER_WARM_SHELL: usize = 2;
const TIMER_WARM_IDLE: usize = 4;
const EDIT_ID: usize = 100;
const CLASS: PCWSTR = w!("ListaryReimplLauncher");

// ---------------------------------------------------------------- worker

struct Request {
    generation: u64,
    query: String,
    current_folder: Option<String>,
}

pub struct Shared {
    pub index: Arc<IndexService>,
    pub settings: RwLock<Settings>,
    pub history: Mutex<History>,
    pub store: Store,
    results: Mutex<Option<(u64, items::Results)>>,
    latest: AtomicU64,
    cancel: AtomicBool,
}

impl Shared {
    pub fn new(index: Arc<IndexService>, settings: Settings, history: History, store: Store) -> Shared {
        Shared {
            index,
            settings: RwLock::new(settings),
            history: Mutex::new(history),
            store,
            results: Mutex::new(None),
            latest: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
        }
    }
}

fn worker(shared: Arc<Shared>, rx: Receiver<Request>, hwnd: isize) {
    let mut cache = items::FileCache::default();
    while let Ok(mut req) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            req = newer; // only the latest query matters
        }
        shared.cancel.store(false, Ordering::SeqCst);
        let results = {
            let files = shared.index.files.read().unwrap();
            let apps = shared.index.apps.read().unwrap();
            let settings = shared.settings.read().unwrap();
            let history = shared.history.lock().unwrap().clone();
            let ctx = items::Context {
                files: &files,
                apps: &apps,
                settings: &settings,
                history: &history,
                current_folder: req.current_folder.as_deref(),
                threads: settings.search.search_threads.max(1) as usize,
                now: crate::portable::now(),
                index_generation: shared.index.generation.load(Ordering::SeqCst),
            };
            let t = std::time::Instant::now();
            let r = items::run(&req.query, &ctx, &shared.cancel, &mut cache);
            crate::util::trace("search", t);
            r
        };
        if req.generation == shared.latest.load(Ordering::SeqCst) {
            *shared.results.lock().unwrap() = Some((req.generation, results));
            post(HWND(hwnd as *mut _), WM_APP_RESULTS, req.generation as usize, 0);
        }
    }
}

// ---------------------------------------------------------------- state

pub struct App {
    pub hwnd: HWND,
    edit: HWND,
    pub shared: Arc<Shared>,
    tx: Sender<Request>,
    generation: u64,
    items: Vec<Item>,
    total_files: usize,
    selected: usize,
    scroll: usize,
    hover: Option<usize>,
    /// Wheel movement not yet worth a row (touchpads send small steps).
    wheel_rest: i32,
    lay: Layout,
    fonts: Fonts,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    icons: Icons,
    edit_font: HFONT,
    edit_brush: HBRUSH,
    palette: Palette,
    visible: bool,
    /// Window the launcher was summoned over (Explorer / file dialog).
    context: HWND,
    context_folder: Option<String>,
    last_query: String,
    in_modal: bool,
    pub qs: quickswitch::QuickSwitch,
    /// Generation of the results on screen.
    shown: u64,
    /// Test window (`--screenshot-launcher`): invisible, never activated.
    hidden: bool,
    /// Windows 11 rounds (and frames) the window for us.
    rounded: bool,
    /// Action mode (→ on a file or folder), the reference's "Action" search mode.
    actions: Option<ActionMode>,
    /// Duration of the last frame (µs), for the checks.
    last_paint_us: u64,
    /// Shell context-menu handlers were loaded ahead of the first →.
    shell_warmed: bool,
    /// One-line search bar mode (typing in a folder, the dialog bar): the
    /// window's bottom-right corner stays at this point; results open above.
    compact: Option<POINT>,
}

/// The launcher while it lists actions for one item.
struct ActionMode {
    target: Item,
    /// Context-menu request sent to `shellmenu`.
    seq: u64,
    /// `None` until the context menu has been read.
    shell: Option<Vec<(String, u32)>>,
    /// The result list to return to.
    saved_query: String,
    saved_items: Vec<Item>,
    saved_total: usize,
    saved_selected: usize,
    saved_scroll: usize,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static MAIN: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// The launcher window (owner of menus, target of app messages).
pub fn main_window() -> HWND {
    HWND(MAIN.with(|m| m.get()) as *mut _)
}

/// `hwnd` belongs to this process (launcher, search window, menus, bar).
pub fn owns_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: plain queries.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid == windows::Win32::System::Threading::GetCurrentProcessId()
    }
}

/// The dialog search bar's search field: the one-line search over it,
/// bound to `dialog` (folder results move the dialog, files go into it).
pub fn show_for_dialog(dialog: HWND, field: RECT) {
    with_app(|a| a.show_compact(dialog, "", Some(field)));
}

/// The one-line search over a folder window (double-click menu → Search).
pub fn show_compact_over(target: HWND) {
    with_app(|a| a.show_compact(target, "", None));
}

/// Run `f` with the app state unless it is already borrowed (re-entrant
/// message during a modal loop), in which case `None` is returned.
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn system_dark_mode() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v: u32 = 1;
    let mut size = 4u32;
    // SAFETY: reading a DWORD into a local.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    ok.is_ok() && v == 0
}

pub fn palette_for(theme: Theme) -> Palette {
    match theme {
        Theme::Dark => DARK,
        Theme::Light => LIGHT,
        Theme::System => {
            if system_dark_mode() {
                DARK
            } else {
                LIGHT
            }
        }
    }
}

pub fn colorref(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF))
}

impl App {
    fn scale(&self) -> f32 {
        // SAFETY: plain query.
        (unsafe { GetDpiForWindow(self.hwnd) }.max(96)) as f32 / 96.0
    }

    fn visible_rows(&self) -> usize {
        let mut max = self.shared.settings.read().unwrap().appearance.max_visible_results.max(3) as usize;
        if self.compact.is_some() {
            max = max.min(7);
        }
        self.items.len().min(max)
    }

    fn apply_theme(&mut self) {
        let theme = self.shared.settings.read().unwrap().appearance.theme;
        self.palette = palette_for(theme);
        // SAFETY: replacing our own GDI brush.
        unsafe {
            if !self.edit_brush.is_invalid() {
                let _ = DeleteObject(self.edit_brush);
            }
            self.edit_brush = CreateSolidBrush(colorref(self.palette.bg));
        }
    }

    fn relayout(&mut self) {
        let scale = self.scale();
        if (scale - self.lay.scale).abs() > 0.01 {
            let base = if self.compact.is_some() { Layout::compact(scale) } else { Layout::new(scale) };
            self.lay = base.with_compact_rows(self.actions.is_some());
            if let Ok(f) = Fonts::new(scale) {
                self.fonts = f;
            }
            self.make_edit_font();
        }
        let h = self.lay.height(self.visible_rows()) as i32;
        let w = self.lay.width as i32;
        let t = std::time::Instant::now();
        // SAFETY: resizing our own windows.
        unsafe {
            // WM_SIZE arrives while the app state is borrowed (with_app
            // fails there), so the render target is resized right here.
            match self.compact {
                // Grow upwards from the anchored bottom-right corner.
                Some(a) => {
                    let _ = SetWindowPos(self.hwnd, None, a.x - w, a.y - h, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                None => {
                    let _ = SetWindowPos(self.hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            crate::util::trace("relayout: window resized", t);
            // The edit control sits after the search glyph, centred in the query area.
            let fh = (self.lay.input_font_px() * 1.4) as i32;
            let chip = self.actions.as_ref().map_or(0.0, |m| render::chip_width(&self.fonts, &m.target.title, self.lay.scale) + 10.0 * self.lay.scale);
            let x = (self.lay.input_text_left() + chip) as i32;
            let y = (self.lay.input_top(self.visible_rows()) + (self.lay.input_h - fh as f32) / 2.0) as i32;
            let _ = MoveWindow(self.edit, x, y, w - x - (16.0 * self.lay.scale) as i32, fh, true);
            crate::util::trace("relayout: edit moved", t);
        }
        self.resize_target();
        crate::util::trace("relayout: target resized", t);
    }

    fn make_edit_font(&mut self) {
        // SAFETY: GDI font for our edit control; the old one is deleted.
        unsafe {
            let font = CreateFontW(
                -(self.lay.input_font_px() as i32),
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
                w!("Segoe UI"),
            );
            SendMessageW(self.edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            if !self.edit_font.is_invalid() {
                let _ = DeleteObject(self.edit_font);
            }
            self.edit_font = font;
        }
    }

    fn query_text(&self) -> String {
        let mut buf = vec![0u16; 1024];
        // SAFETY: buffer sized as passed.
        let n = unsafe { GetWindowTextW(self.edit, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    fn set_query(&self, text: &str) {
        let t = WStr::new(text);
        // SAFETY: plain edit control updates.
        unsafe {
            let _ = SetWindowTextW(self.edit, t.pcwstr());
            let len = text.encode_utf16().count();
            SendMessageW(self.edit, EM_SETSEL, WPARAM(len), LPARAM(len as isize));
        }
    }

    fn request(&mut self) {
        if self.actions.is_some() {
            self.filter_actions();
            return;
        }
        let q = self.query_text();
        self.generation += 1;
        self.shared.latest.store(self.generation, Ordering::SeqCst);
        self.shared.cancel.store(true, Ordering::SeqCst);
        self.last_query = q.clone();
        let _ = self.tx.send(Request { generation: self.generation, query: q, current_folder: self.context_folder.clone() });
    }

    fn take_results(&mut self, generation: u64) {
        let Some((g, r)) = self.shared.results.lock().unwrap().take() else { return };
        if g != generation || g != self.generation {
            return;
        }
        let t = std::time::Instant::now();
        self.items = r.items;
        self.total_files = r.total_files;
        self.shown = g;
        if self.compact.is_some() && self.last_query.trim().is_empty() {
            self.items.clear(); // just the query line until something is typed
        }
        let rows = self.visible_rows();
        self.icons.prefetch(&self.items[..rows.min(self.items.len())]);
        self.selected = 0;
        self.scroll = 0;
        self.relayout();
        self.invalidate();
        crate::util::trace("results applied", t);
    }

    fn invalidate(&self) {
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    /// (left, right) footer text: status or match count, key hints.
    fn footer(&self) -> (String, String) {
        if let Some(m) = &self.actions {
            let loading = if m.shell.is_none() { "   ·   reading the context menu…" } else { "" };
            return (format!("Actions{loading}"), "\u{2191}\u{2193} Select     Enter Run     \u{2190} Back".into());
        }
        let left = if self.last_query.trim().is_empty() {
            self.shared.index.status()
        } else {
            format!("{} file matches", crate::portable::group_digits(self.total_files))
        };
        (left, "\u{2191}\u{2193} Select     Enter Open     Ctrl+Enter Folder     \u{2192} Actions".into())
    }

    fn paint(&mut self) {
        let t0 = std::time::Instant::now();
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: paired with EndPaint below.
        unsafe { BeginPaint(self.hwnd, &mut ps) };
        if let Err(e) = self.render() {
            if e.code() == D2DERR_RECREATE_TARGET {
                self.target = None; // device lost: recreate next time
            }
        }
        self.last_paint_us = t0.elapsed().as_micros() as u64;
        crate::util::trace("paint", t0);
        // SAFETY: paired with BeginPaint.
        unsafe {
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    /// Draw one frame (creating the render target on first use).
    fn render(&mut self) -> windows::core::Result<()> {
        if self.target.is_none() {
            let mut rc = RECT::default();
            // SAFETY: plain query and resource creation for our window.
            unsafe {
                let _ = GetClientRect(self.hwnd, &mut rc);
                // Software rendering: a small window draws in a few ms on the
                // CPU, and no Direct3D device (tens of MB) is created.
                let software = std::env::var_os("LR_D2D_HARDWARE").is_none();
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: if software { D2D1_RENDER_TARGET_TYPE_SOFTWARE } else { D2D1_RENDER_TARGET_TYPE_DEFAULT },
                    pixelFormat: D2D1_PIXEL_FORMAT { format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                };
                let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd: self.hwnd,
                    pixelSize: D2D_SIZE_U { width: (rc.right - rc.left).max(1) as u32, height: (rc.bottom - rc.top).max(1) as u32 },
                    presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                };
                self.target = Some(self.factory.CreateHwndRenderTarget(&props, &hprops)?);
            }
        }
        self.resize_target();
        let Some(rt) = self.target.clone() else { return Ok(()) };
        let footer = self.footer();
        let frame = Frame {
            items: &self.items,
            selected: self.selected,
            scroll: self.scroll,
            visible_rows: self.visible_rows(),
            hover: self.hover,
            footer: (&footer.0, &footer.1),
            query: None,
            palette: self.palette,
            border: !self.rounded,
            chip: self.actions.as_ref().map(|m| m.target.title.as_str()),
        };
        let base: ID2D1RenderTarget = rt.cast()?;
        // SAFETY: Begin/EndDraw pair on our render target.
        unsafe {
            base.BeginDraw();
            let _ = render::draw(&base, &self.fonts, &self.lay, &frame, &mut self.icons);
            base.EndDraw(None, None)
        }
    }

    /// Pay first-use costs before the user waits for them: the Direct2D
    /// device, fonts and symbol font (one frame into the hidden window) and
    /// the icons of common folders / files.
    fn warm_shell(&mut self) {
        // SAFETY: one-shot timer on our own window.
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_WARM_SHELL);
        }
        if std::mem::replace(&mut self.shell_warmed, true) {
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            let file = exe.to_string_lossy().into_owned();
            let folder = exe.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            crate::shellmenu::warm(&[file, folder]);
        }
    }

    /// A few seconds after start, in the background: UI Automation (the
    /// double-click hit test), the menus' folder icons and folder list.
    fn warm_idle(&mut self) {
        // SAFETY: one-shot timer on our own window.
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_WARM_IDLE);
        }
        let qs = self.shared.settings.read().unwrap().quick_switch.clone();
        if !qs.enabled {
            return;
        }
        if qs.double_click_menu || qs.dialog_bar {
            crate::uia::warm();
        }
        // The favorites' icons (their own, e.g. Downloads' arrow).
        let favs = self.shared.settings.read().unwrap().favorites.clone();
        let folders: Vec<String> = favs.iter().map(|f| crate::favorites::resolve(&f.path).0.unwrap_or_else(|| f.path.clone())).collect();
        crate::popupmenu::set_own_icons(folders.iter().filter(|p| !lr_settings::model::is_shell_path(p)).cloned().collect());
        crate::popupmenu::warm_icons(folders);
        shellwin::refresh_open_folders();
    }

    fn warm_up(&mut self) {
        let t0 = std::time::Instant::now();
        // SAFETY: timer on our own window.
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_WARM_IDLE, 3000, None);
        }
        let _ = self.render();
        let sample = [Item::path_item(Kind::Folder, "x", r"C:\Windows"), Item::path_item(Kind::File, "x.txt", r"C:\x.txt")];
        self.icons.prefetch(&sample);
        log(&format!("warm-up {:.0?}", t0.elapsed()));
    }

    /// Match the render target to the client area (no-op when it already does).
    fn resize_target(&mut self) {
        let Some(rt) = &self.target else { return };
        let mut rc = RECT::default();
        // SAFETY: plain query + resize.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
            let want = D2D_SIZE_U { width: (rc.right - rc.left).max(1) as u32, height: (rc.bottom - rc.top).max(1) as u32 };
            let have = rt.GetPixelSize();
            if (have.width, have.height) != (want.width, want.height) && rt.Resize(&want).is_err() {
                self.target = None;
            }
        }
    }

    /// The wheel scrolls the list one row per notch (as the reference's
    /// list scrolls its view; the selection stays, the row under the
    /// mouse is highlighted and takes a click).
    fn wheel(&mut self, delta: i32) {
        self.wheel_rest += delta;
        let rows = self.wheel_rest / WHEEL_DELTA as i32;
        if rows == 0 {
            return;
        }
        self.wheel_rest -= rows * WHEEL_DELTA as i32;
        let max = self.items.len().saturating_sub(self.visible_rows());
        let scroll = (self.scroll as isize - rows as isize).clamp(0, max as isize) as usize;
        if scroll == self.scroll {
            return;
        }
        self.scroll = scroll;
        // The row under the mouse changed with the list.
        let mut pt = POINT::default();
        // SAFETY: plain queries on our own window.
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        self.hover = self.lay.row_at(pt.y as f32).map(|r| r + self.scroll).filter(|&i| i < self.items.len() && i < self.scroll + self.visible_rows());
        self.invalidate();
    }

    fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let n = self.items.len() as isize;
        let mut i = (self.selected as isize + delta).clamp(0, n - 1);
        // Step over group titles, in the direction of travel (or back).
        let step = if delta < 0 { -1 } else { 1 };
        while !self.items[i as usize].selectable() {
            let next = i + step;
            if next < 0 || next >= n {
                break;
            }
            i = next;
        }
        if !self.items[i as usize].selectable() {
            return;
        }
        self.selected = i as usize;
        let rows = self.visible_rows();
        if self.selected < self.scroll {
            self.scroll = self.selected;
            // Keep a group title above the first row of its group visible.
            if self.scroll > 0 && !self.items[self.scroll - 1].selectable() {
                self.scroll -= 1;
            }
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
        self.invalidate();
    }

    // ------------------------------------------------------------ action mode

    /// → on a file or folder: list what can be done with it, in place.
    fn enter_actions(&mut self) {
        let Some(target) = self.selected_item().filter(Item::is_path) else { return };
        self.shell_warmed = true; // a real request loads the handlers now
        let seq = crate::shellmenu::next_seq();
        crate::shellmenu::load(seq, &target.target, self.hwnd, WM_APP_SHELLMENU);
        let saved_query = self.query_text();
        self.actions = Some(ActionMode {
            target,
            seq,
            shell: None,
            saved_query,
            saved_items: std::mem::take(&mut self.items),
            saved_total: self.total_files,
            saved_selected: self.selected,
            saved_scroll: self.scroll,
        });
        self.lay = self.lay.with_compact_rows(true);
        self.set_cue("Search actions…");
        self.set_query(""); // EN_CHANGE re-enters while borrowed: filter explicitly
        self.filter_actions();
    }

    fn exit_actions(&mut self) {
        let Some(m) = self.actions.take() else { return };
        self.lay = self.lay.with_compact_rows(false);
        self.items = m.saved_items;
        self.total_files = m.saved_total;
        self.selected = m.saved_selected;
        self.scroll = m.saved_scroll;
        self.set_cue("Search apps, files, folders, web…");
        self.set_query(&m.saved_query);
        self.last_query = m.saved_query;
        self.relayout();
        self.invalidate();
    }

    fn filter_actions(&mut self) {
        let q = self.query_text();
        let Some(m) = &self.actions else { return };
        let items = {
            let settings = self.shared.settings.read().unwrap();
            items::action_items(&m.target, &settings, m.shell.as_deref(), &q)
        };
        let keep = self.items.get(self.selected).map(|i| i.title.clone());
        self.items = items;
        self.selected = keep
            .and_then(|t| self.items.iter().position(|i| i.selectable() && i.title == t))
            .or_else(|| self.items.iter().position(Item::selectable))
            .unwrap_or(0);
        self.scroll = 0;
        let rows = self.visible_rows();
        if self.selected >= rows {
            self.scroll = self.selected + 1 - rows;
        }
        self.relayout();
        self.invalidate();
    }

    /// The context menu arrived from `shellmenu`.
    fn take_shell_menu(&mut self, seq: u64) {
        let Some(m) = self.actions.as_mut().filter(|m| m.seq == seq) else { return };
        if let Some(entries) = crate::shellmenu::take(seq) {
            m.shell = Some(entries);
            self.filter_actions();
        }
    }

    fn set_cue(&self, text: &str) {
        let cue = wide(text);
        // SAFETY: plain edit control update.
        unsafe {
            SendMessageW(self.edit, EM_SETCUEBANNER, WPARAM(1), LPARAM(cue.as_ptr() as isize));
        }
    }

    fn position_and_show(&mut self, over: HWND) {
        self.relayout();
        if self.compact.is_some() {
            // relayout placed it already.
            // SAFETY: showing / activating our own window.
            unsafe {
                if self.hidden {
                    let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_SHOWWINDOW | SWP_NOACTIVATE);
                } else {
                    let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_SHOWWINDOW);
                    force_foreground(self.hwnd);
                    let _ = SetFocus(self.edit);
                }
            }
            self.visible = true;
            if !self.hidden {
                hotkey::suspend(true);
            }
            return;
        }
        let w = self.lay.width as i32;
        // SAFETY: plain queries and window placement.
        unsafe {
            let anchor = if over.0.is_null() { GetForegroundWindow() } else { over };
            let mon = MonitorFromWindow(anchor, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let wa = mi.rcWork;
            let (mut x, mut y) = ((wa.left + wa.right - w) / 2, wa.top + (wa.bottom - wa.top) / 5);
            if let Some((px, py)) = self.shared.settings.read().unwrap().appearance.launcher_position {
                (x, y) = (px, py);
            }
            if !over.0.is_null() {
                // Type-to-search: sit over the lower part of the target window.
                let mut r = RECT::default();
                if GetWindowRect(over, &mut r).is_ok() {
                    x = (r.left + r.right - w) / 2;
                    y = (r.top + (r.bottom - r.top) / 3).min(wa.bottom - 300);
                }
            }
            if self.hidden {
                let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE);
                self.visible = true;
                return;
            }
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW);
            force_foreground(self.hwnd);
            let _ = SetFocus(self.edit);
            let _ = SetTimer(self.hwnd, TIMER_STATUS, 1000, None);
        }
        self.visible = true;
        hotkey::suspend(true);
    }

    pub fn show(&mut self, over: HWND, initial: Option<&str>) {
        let t = std::time::Instant::now();
        self.context = over;
        let fg = if over.0.is_null() { shellwin::foreground() } else { over };
        self.context_folder = shellwin::current_folder(fg);
        crate::util::trace("show: current folder", t);
        if self.context.0.is_null() && shellwin::classify(fg).is_navigable() {
            self.context = fg;
        }
        self.apply_theme();
        crate::util::trace("show: theme", t);
        match initial {
            Some(t) => self.set_query(t),
            None => {
                // SAFETY: select all so typing replaces the previous query.
                unsafe {
                    SendMessageW(self.edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
                }
            }
        }
        self.request();
        crate::util::trace("show: request", t);
        self.position_and_show(over);
        crate::util::trace("show: positioned", t);
        if !self.shell_warmed {
            // Load the shell's context-menu handlers once the launcher is in
            // use (not at start-up: unused, they would only cost memory), a
            // little after it opened so they do not compete with the first
            // search.
            // SAFETY: timer on our own window.
            unsafe {
                let _ = SetTimer(self.hwnd, TIMER_WARM_SHELL, 2000, None);
            }
        }
    }

    /// The one-line search bar over `target` (Explorer, a file dialog):
    /// bottom-right inside the window, or covering `anchor` (the dialog
    /// bar's search field). Results open above it; folder results go to
    /// `target`, files picked over a dialog go into it.
    pub fn show_compact(&mut self, target: HWND, initial: &str, anchor: Option<RECT>) {
        if self.visible {
            self.hide();
        }
        let scale = self.scale();
        let corner = match anchor {
            Some(r) => POINT { x: r.right, y: r.bottom },
            None => {
                let r = crate::dialogbar::frame(target).unwrap_or_default();
                let m = (12.0 * scale) as i32;
                POINT { x: r.right - m, y: r.bottom - m }
            }
        };
        self.compact = Some(corner);
        self.lay = Layout::compact(scale);
        self.make_edit_font();
        self.set_cue("Search…");
        self.context = target;
        self.context_folder = shellwin::current_folder(target);
        self.apply_theme();
        self.set_query(initial);
        self.request();
        self.position_and_show(target);
    }

    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
        if self.compact.take().is_some() {
            self.lay = Layout::new(self.scale());
            self.make_edit_font();
            self.set_cue("Search apps, files, folders, web…");
        }
        self.exit_actions();
        // SAFETY: hiding our own window.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = KillTimer(self.hwnd, TIMER_STATUS);
        }
        self.visible = false;
        self.context = HWND::default();
        hotkey::suspend(false);
    }

    fn toggle(&mut self) {
        if self.visible {
            self.hide();
        } else {
            self.show(HWND::default(), None);
        }
    }

    fn selected_item(&self) -> Option<Item> {
        self.items.get(self.selected).cloned()
    }

    fn remember(&self, item: &Item) {
        if item.is_path() {
            let now = crate::portable::now();
            let mut h = self.shared.history.lock().unwrap();
            h.record_open(&item.target, matches!(item.kind, Kind::Folder | Kind::Favorite | Kind::Recent), now);
            h.record_pick(&self.last_query, &item.target, now);
            if let Some(parent) = std::path::Path::new(&item.target).parent() {
                if item.kind == Kind::File {
                    h.record_open(&parent.to_string_lossy(), true, now);
                }
            }
            let snapshot = h.clone();
            let store = self.shared.store.clone();
            actions::in_background(move || {
                let _ = store.save_history(&snapshot);
            });
        }
    }
}

/// Bring our window to the foreground even though a hook (not a click)
/// triggered it: attach to the foreground thread's input queue briefly.
pub fn force_foreground(hwnd: HWND) {
    // SAFETY: standard AttachThreadInput dance, detached right after.
    unsafe {
        let fg = GetForegroundWindow();
        let fg_tid = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_tid != 0 && fg_tid != me && AttachThreadInput(me, fg_tid, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        let _ = BringWindowToTop(hwnd);
        if attached {
            let _ = AttachThreadInput(me, fg_tid, false);
        }
    }
}

// ---------------------------------------------------------------- actions

enum Exec {
    Open,
    Reveal,
    Admin,
    CopyPath,
}

/// Execute `item` (outside of any app borrow: may run modal UI). Programs
/// start on the launch thread, so the UI never waits for the shell.
fn execute(hwnd: HWND, item: &Item, how: Exec, context: HWND) {
    let h = hwnd.0 as isize;
    match how {
        Exec::CopyPath => {
            actions::copy_to_clipboard(hwnd, &item.target);
            return;
        }
        Exec::Reveal => {
            if item.is_path() {
                let p = item.target.clone();
                actions::in_background(move || {
                    actions::reveal(&p);
                });
            }
            return;
        }
        _ => {}
    }
    let admin = matches!(how, Exec::Admin) || item.run_as_admin;
    if let Some(b) = &item.builtin {
        builtin(hwnd, b, &item.args, context);
        return;
    }
    // Folders open *in* the window we were summoned over; files picked
    // over a file dialog go into it (an upload dialog uploads them).
    let dialog = !context.0.is_null() && shellwin::classify(context).is_dialog();
    if !context.0.is_null() && item.is_folder() && shellwin::navigate(context, &item.target) {
        if dialog {
            if let Some(shared) = with_app(|a| a.shared.clone()) {
                crate::dialogbar::record(&shared, context, &item.target, true);
            }
        }
        return;
    }
    if dialog && item.kind == Kind::File && shellwin::choose_file(context, &item.target) {
        if let Some(shared) = with_app(|a| a.shared.clone()) {
            crate::dialogbar::record(&shared, context, &item.target, false);
        }
        return;
    }
    let (target, args) = (item.target.clone(), item.args.clone());
    actions::in_background(move || {
        actions::open(HWND(h as *mut _), &target, &args, admin);
    });
}

/// Run an action-mode entry on `target`.
pub(crate) fn run_action(hwnd: HWND, target: &Item, id: ActionId, seq: u64, shared: &Arc<Shared>) {
    let path = target.target.clone();
    let h = hwnd.0 as isize;
    match id {
        ActionId::OpenFolder => actions::in_background(move || {
            actions::reveal(&path);
        }),
        ActionId::Copy | ActionId::Cut => {
            actions::copy_files(hwnd, &[&path], id == ActionId::Cut);
        }
        ActionId::CopyPath => {
            actions::copy_to_clipboard(hwnd, &path);
        }
        ActionId::CopyName => {
            let name = path.trim_end_matches('\\').rsplit('\\').next().unwrap_or(&path).to_string();
            actions::copy_to_clipboard(hwnd, &name);
        }
        ActionId::RunAsAdmin => actions::in_background(move || {
            actions::open(HWND(h as *mut _), &path, "", true);
        }),
        ActionId::Custom(i) => {
            let Some(a) = shared.settings.read().unwrap().actions.get(i).cloned() else { return };
            actions::in_background(move || {
                actions::run_action(HWND(h as *mut _), &a, &path);
            });
        }
        ActionId::Shell(cmd) => crate::shellmenu::invoke(seq, cmd, hwnd),
    }
}

fn builtin(hwnd: HWND, action: &str, arg: &str, context: HWND) {
    match action {
        "options" => post(hwnd, WM_COMMAND, tray::CMD_OPTIONS as usize, 0),
        "rebuild" => post(hwnd, WM_COMMAND, tray::CMD_REBUILD as usize, 0),
        "search_window" => {
            if let Some(shared) = with_app(|a| a.shared.clone()) {
                crate::searchwin::show(&shared, Some(arg));
            }
        }
        "mkdir" | "touch" | "parent" => {
            let folder = shellwin::current_folder(context);
            let Some(folder) = folder else { return };
            match action {
                "parent" => {
                    if let Some(p) = std::path::Path::new(&folder).parent() {
                        shellwin::navigate(context, &p.to_string_lossy());
                    }
                }
                _ => {
                    if let Err(e) = actions::create_in(&folder, arg, action == "mkdir") {
                        log(&format!("{action}: {e}"));
                    }
                }
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- window procs

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            // SAFETY: plain query of our own control.
            let empty = unsafe { GetWindowTextLengthW(hwnd) } == 0;
            let nav = [VK_UP, VK_DOWN, VK_PRIOR, VK_NEXT, VK_RETURN, VK_ESCAPE, VK_TAB, VK_RIGHT].iter().any(|k| k.0 == vk)
                || (empty && (vk == VK_LEFT.0 || vk == VK_BACK.0)); // leave action mode
            if nav || (vk == b'C' as u16 && key_down(VK_CONTROL) && key_down(VK_SHIFT)) {
                // SAFETY: plain query of our own parent.
                let parent = unsafe { GetParent(hwnd).unwrap_or_default() };
                if vk == VK_RIGHT.0 {
                    // Only at the end of the text: otherwise it moves the caret.
                    let len = unsafe { GetWindowTextLengthW(hwnd) } as usize;
                    let sel = unsafe { SendMessageW(hwnd, EM_GETSEL, WPARAM(0), LPARAM(0)).0 } as usize;
                    if (sel >> 16) & 0xFFFF != len {
                        return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
                    }
                }
                post(parent, WM_APP_KEY, vk as usize, 0);
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            // Swallow Enter / Esc / Tab chars (no beep).
            if matches!(wparam.0 as u32, 0x0D | 0x1B | 0x09) {
                return LRESULT(0);
            }
            // Ctrl+Backspace deletes the previous word.
            if wparam.0 == 0x7F {
                let len = unsafe { GetWindowTextLengthW(hwnd) } as usize;
                let mut buf = vec![0u16; len + 1];
                unsafe { GetWindowTextW(hwnd, &mut buf) };
                let s = from_wide(&buf);
                let cut = s.trim_end().rfind([' ', '\\', '/']).map(|i| i + 1).unwrap_or(0);
                let t = WStr::new(&s[..cut]);
                unsafe {
                    let _ = SetWindowTextW(hwnd, t.pcwstr());
                    SendMessageW(hwnd, EM_SETSEL, WPARAM(cut), LPARAM(cut as isize));
                }
                return LRESULT(0);
            }
        }
        _ => {}
    }
    // SAFETY: default handling for everything else.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: plain query.
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

fn lparam_point(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match handle(hwnd, msg, wparam, lparam) {
        Some(r) => r,
        // SAFETY: default handling.
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_PAINT => {
            with_app(|a| a.paint())?;
            Some(LRESULT(0))
        }
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_SIZE => {
            with_app(|a| a.resize_target());
            None
        }
        WM_DPICHANGED => {
            with_app(|a| {
                a.target = None;
                a.relayout();
                a.invalidate();
            });
            Some(LRESULT(0))
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = (wparam.0 >> 16) as u32;
            if id == EDIT_ID && code == EN_CHANGE {
                with_app(|a| a.request());
                return Some(LRESULT(0));
            }
            tray::on_command(hwnd, id as u32);
            Some(LRESULT(0))
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            let b = with_app(|a| {
                // SAFETY: setting colours on the DC handed to us.
                unsafe {
                    SetTextColor(hdc, colorref(a.palette.text));
                    SetBkColor(hdc, colorref(a.palette.bg));
                }
                a.edit_brush
            })?;
            Some(LRESULT(b.0 as isize))
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                with_app(|a| {
                    if !a.in_modal && a.shared.settings.read().unwrap().appearance.hide_when_losing_focus {
                        a.hide();
                    }
                });
            }
            None
        }
        WM_TIMER => {
            if wparam.0 == quickswitch::TIMER_RECHECK {
                quickswitch::recheck();
            } else if wparam.0 == TIMER_WARM_IDLE {
                with_app(|a| a.warm_idle());
            } else if wparam.0 == TIMER_WARM_SHELL {
                with_app(|a| a.warm_shell());
            } else {
                with_app(|a| a.invalidate());
            }
            Some(LRESULT(0))
        }
        WM_MOUSEMOVE => {
            let (_, y) = lparam_point(lparam);
            with_app(|a| {
                let h = a.lay.row_at(y as f32).map(|r| r + a.scroll).filter(|&i| i < a.items.len());
                if h != a.hover {
                    a.hover = h;
                    a.invalidate();
                }
            });
            Some(LRESULT(0))
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            with_app(|a| a.wheel(delta));
            Some(LRESULT(0))
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            let (_, y) = lparam_point(lparam);
            let todo = with_app(|a| -> Option<Todo> {
                let i = a.lay.row_at(y as f32).map(|r| r + a.scroll).filter(|&i| i < a.items.len() && a.items[i].selectable())?;
                a.selected = i;
                a.invalidate();
                if a.actions.is_some() {
                    return if msg == WM_LBUTTONUP { a.take_action() } else { None };
                }
                if msg == WM_RBUTTONUP {
                    // Right click: the action list for that row (not the raw shell menu).
                    a.enter_actions();
                    return None;
                }
                let item = a.items[i].clone();
                a.remember(&item);
                let ctx = a.context;
                a.hide();
                Some(Todo::Exec(item, Exec::Open, ctx))
            })
            .flatten();
            finish(hwnd, todo);
            Some(LRESULT(0))
        }
        crate::mouse::WM_APP_ITEMCLICK => {
            crate::mouse::on_click(wparam, lparam);
            Some(LRESULT(0))
        }
        crate::mouse::WM_APP_HIT => {
            crate::mouse::on_hit(wparam, lparam);
            Some(LRESULT(0))
        }
        WM_APP_ICONS => {
            with_app(|a| {
                if a.icons.take_loaded() {
                    a.invalidate();
                }
            });
            Some(LRESULT(0))
        }
        WM_APP_WARM => {
            with_app(|a| a.warm_up());
            Some(LRESULT(0))
        }
        WM_APP_SHELLMENU => {
            with_app(|a| a.take_shell_menu(wparam.0 as u64));
            Some(LRESULT(0))
        }
        WM_APP_KEY => {
            on_key(hwnd, wparam.0 as u16);
            Some(LRESULT(0))
        }
        WM_APP_RESULTS => {
            with_app(|a| a.take_results(wparam.0 as u64));
            Some(LRESULT(0))
        }
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_FILE_SEARCH => {
            if let Some(shared) = with_app(|a| {
                a.hide();
                a.shared.clone()
            }) {
                crate::searchwin::show(&shared, None);
            }
            Some(LRESULT(0))
        }
        WM_APP_SHOW | WM_HOTKEY => {
            // Pressing the launcher hotkey again with a query moves it to the search window.
            let moved = with_app(|a| {
                let again = a.shared.settings.read().unwrap().hotkeys.again_opens_search_window;
                let q = a.query_text();
                if a.visible && again && !q.trim().is_empty() {
                    a.hide();
                    Some((a.shared.clone(), q))
                } else {
                    a.toggle();
                    None
                }
            })
            .flatten();
            if let Some((shared, q)) = moved {
                crate::searchwin::show(&shared, Some(&q));
            }
            Some(LRESULT(0))
        }
        WM_APP_TYPE_TO_SEARCH => {
            let ch = char::from_u32(wparam.0 as u32).map(|c| c.to_string()).unwrap_or_default();
            let over = HWND(lparam.0 as *mut _);
            with_app(|a| a.show_compact(over, &ch, None));
            Some(LRESULT(0))
        }
        WM_APP_QUICK_SWITCH => {
            let dlg = HWND(lparam.0 as *mut _);
            let shared = with_app(|a| a.shared.clone())?;
            run_modal(hwnd, || quickswitch::show_menu(&shared, dlg));
            Some(LRESULT(0))
        }
        WM_APP_DIALOG => {
            let dlg = HWND(lparam.0 as *mut _);
            let auto = with_app(|a| {
                let s = a.shared.settings.read().unwrap();
                s.quick_switch.enabled && s.quick_switch.auto_switch && a.qs.first_sight(dlg)
            })?;
            if auto {
                quickswitch::auto_switch(dlg);
            }
            Some(LRESULT(0))
        }
        WM_APP_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                with_app(|a| a.show(HWND::default(), None));
            } else if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                run_modal(hwnd, || tray::show_menu(hwnd));
            }
            Some(LRESULT(0))
        }
        WM_APP_SETTINGS_CHANGED => {
            with_app(|a| a.apply_settings());
            Some(LRESULT(0))
        }
        WM_DESTROY => {
            crate::searchwin::shutdown();
            with_app(|a| {
                a.shared.index.shutdown();
                tray::remove(a.hwnd);
            });
            // SAFETY: ends the message loop.
            unsafe { PostQuitMessage(0) };
            Some(LRESULT(0))
        }
        _ => None,
    }
}

/// Run modal UI (menus) without holding the app borrow, and keep the
/// launcher from hiding itself while the menu has focus.
fn run_modal(hwnd: HWND, f: impl FnOnce()) {
    with_app(|a| a.in_modal = true);
    // SAFETY: menus require the owner window in the foreground.
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
    f();
    with_app(|a| a.in_modal = false);
}

/// What a key or click asks for, carried out after the app borrow ends.
enum Todo {
    Exec(Item, Exec, HWND),
    Action(Item, ActionId, u64, Arc<Shared>),
}

fn finish(hwnd: HWND, todo: Option<Todo>) {
    match todo {
        Some(Todo::Exec(item, how, ctx)) => execute(hwnd, &item, how, ctx),
        Some(Todo::Action(target, id, seq, shared)) => run_action(hwnd, &target, id, seq, &shared),
        None => {}
    }
}

impl App {
    /// Run the selected entry of the action list (and close the launcher).
    fn take_action(&mut self) -> Option<Todo> {
        let m = self.actions.as_ref()?;
        let id = ActionId::decode(self.items.get(self.selected)?.builtin.as_deref()?)?;
        let (target, seq) = (m.target.clone(), m.seq);
        if matches!(id, ActionId::OpenFolder | ActionId::RunAsAdmin) {
            self.remember(&target);
        }
        self.hide();
        Some(Todo::Action(target, id, seq, self.shared.clone()))
    }
}

fn on_key(hwnd: HWND, vk: u16) {
    let shift = key_down(VK_SHIFT);
    let ctrl = key_down(VK_CONTROL);
    let todo = with_app(|a| -> Option<Todo> {
        let in_actions = a.actions.is_some();
        match VIRTUAL_KEY(vk) {
            VK_UP => a.move_selection(-1),
            VK_DOWN => a.move_selection(1),
            VK_PRIOR => a.move_selection(-(a.visible_rows() as isize)),
            VK_NEXT => a.move_selection(a.visible_rows() as isize),
            VK_ESCAPE => {
                if !a.query_text().is_empty() {
                    a.set_query("");
                    a.request();
                } else if in_actions {
                    a.exit_actions();
                } else {
                    a.hide();
                }
            }
            // ← / Backspace on an empty query: back from the action list.
            VK_LEFT | VK_BACK if in_actions => a.exit_actions(),
            VK_TAB if !in_actions => {
                // Complete into the selected folder: `C:\path\` then keep typing.
                let it = a.selected_item()?;
                if it.is_folder() {
                    a.set_query(&format!("{}\\", it.target.trim_end_matches('\\')));
                }
            }
            VK_RIGHT if !in_actions => a.enter_actions(),
            VK_RETURN if in_actions => return a.take_action(),
            VK_RETURN => {
                let it = a.selected_item()?;
                a.remember(&it);
                let how = if ctrl {
                    Exec::Reveal
                } else if shift {
                    Exec::Admin
                } else {
                    Exec::Open
                };
                let ctx = a.context;
                a.hide();
                return Some(Todo::Exec(it, how, ctx));
            }
            _ if vk == b'C' as u16 => {
                let it = a.actions.as_ref().map(|m| m.target.clone()).or_else(|| a.selected_item())?;
                return Some(Todo::Exec(it, Exec::CopyPath, a.context));
            }
            _ => {}
        }
        None
    })
    .flatten();
    finish(hwnd, todo);
}

impl App {
    pub fn apply_settings(&mut self) {
        let s = self.shared.settings.read().unwrap().clone();
        shellwin::set_integrations(s.integrations.clone());
        crate::fileapps::configure(&s.file_apps);
        if !(s.quick_switch.enabled && s.quick_switch.dialog_bar) {
            crate::dialogbar::detach();
        }
        crate::mouse::set_enabled(s.quick_switch.enabled && s.quick_switch.double_click_menu);
        hotkey::reconfigure(&hotkey_config(&s));
        register_hotkeys(self.hwnd, &s);
        self.apply_theme();
        self.invalidate();
    }
}

fn hotkey_config(s: &Settings) -> hotkey::Config {
    let qs = if s.quick_switch.enabled { hotkey::parse_chord(&s.hotkeys.quick_switch).map(|(_, vk)| vk).unwrap_or(0) } else { 0 };
    hotkey::Config { double_ctrl: s.hotkeys.show_launcher.eq_ignore_ascii_case("DoubleCtrl"), quick_switch_vk: qs, type_to_search: s.quick_switch.type_to_search }
}

fn register_hotkeys(hwnd: HWND, s: &Settings) {
    // SAFETY: (re)registering hotkeys on our window.
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_LAUNCHER);
        let _ = UnregisterHotKey(hwnd, HOTKEY_FILE_SEARCH);
    }
    if !s.hotkeys.show_launcher.eq_ignore_ascii_case("DoubleCtrl") && !hotkey::register_chord(hwnd, HOTKEY_LAUNCHER, &s.hotkeys.show_launcher) {
        log(&format!("cannot register hotkey {}", s.hotkeys.show_launcher));
    }
    if !s.hotkeys.show_file_search.is_empty() {
        hotkey::register_chord(hwnd, HOTKEY_FILE_SEARCH, &s.hotkeys.show_file_search);
    }
}

// ---------------------------------------------------------------- startup

pub fn run() -> windows::core::Result<()> {
    // SAFETY: process-wide initialisation on the main thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        // Drag and drop out of the search window needs OLE on this thread.
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshot-dialogs") {
        return screenshot_dialogs(&args, i);
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshot-menu") {
        return screenshot_menu(&args, i);
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshot-launcher") {
        return screenshot_launcher(&args, i);
    }
    if args.iter().any(|a| a == "--perf-memory") {
        return perf_memory();
    }
    if args.iter().any(|a| a == "--perf-events") {
        crate::quickswitch::perf_events();
        return Ok(());
    }
    if args.iter().any(|a| a == "--perf-search") {
        return crate::searchwin::perf_scroll(&args);
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshot-search") {
        return crate::searchwin::screenshot(&args, i);
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshot") {
        return crate::screenshot::run(&args, i);
    }
    if let Some(i) = args.iter().position(|a| a == "--dialog-fixture") {
        let folder = args.get(i + 1).cloned().unwrap_or_default();
        std::process::exit(crate::selftest_dialog::fixture(&folder));
    }
    if args.iter().any(|a| a == "--selftest-browser") {
        let ok = crate::selftest_browser::run();
        std::process::exit(if ok { 0 } else { 1 });
    }
    if args.iter().any(|a| a == "--selftest-dialog") {
        let ok = crate::selftest_dialog::run();
        std::process::exit(if ok { 0 } else { 1 });
    }
    if let Some(i) = args.iter().position(|a| a == "--selftest-fileapps") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| ".".into());
        let only = args.get(i + 2).filter(|a| !a.starts_with("--")).cloned();
        let ok = crate::selftest_fileapps::run(&dir, only.as_deref());
        std::process::exit(if ok { 0 } else { 1 });
    }
    if let Some(i) = args.iter().position(|a| a == "--selftest-quickswitch") {
        let target = args.get(i + 1).cloned().unwrap_or_else(|| std::env::temp_dir().to_string_lossy().into_owned());
        let ok = crate::selftest::run(&target)?;
        std::process::exit(if ok { 0 } else { 1 });
    }

    // Single instance: wake the running one instead.
    // SAFETY: named mutex lives for the process lifetime.
    let _mutex = unsafe { CreateMutexW(None, true, w!("Local\\listary-reimpl-single-instance"))? };
    // SAFETY: plain query.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: plain lookup.
        if let Ok(other) = unsafe { FindWindowW(CLASS, None) } {
            post(other, WM_APP_SHOW, 0, 0);
        }
        return Ok(());
    }

    let store = Store::default_location();
    let _ = std::fs::create_dir_all(store.dir());
    let mut settings = store.load_settings().unwrap_or_else(|e| {
        log(&format!("settings: {e}; using defaults"));
        Settings::default()
    });
    // Default favorites for settings written before they existed, named
    // as the shell names them (此电脑, Quick Access…).
    let seeded = settings.seed_favorites();
    if crate::favorites::fill_names(&mut settings) | seeded {
        let _ = store.save_settings(&settings);
    }
    let history = store.load_history().unwrap_or_default();
    if let Some(table) = settings_pinyin_table() {
        lr_matcher::pinyin::PinyinTable::install(table);
    }
    lr_matcher::warm_up();
    shellwin::set_integrations(settings.integrations.clone());
    crate::fileapps::configure(&settings.file_apps);
    let index = IndexService::start(store.clone(), settings.clone());
    let shared = Arc::new(Shared::new(index, settings.clone(), history, store));

    let hwnd = create_launcher(shared.clone(), false)?;
    post(hwnd, WM_APP_WARM, 0, 0);
    crate::dialogbar::install(shared.clone())?;

    tray::add(hwnd);
    let _hook = hotkey::install(hwnd, &hotkey_config(&settings))?;
    register_hotkeys(hwnd, &settings);
    let _qs_hook = quickswitch::install(hwnd);
    let _mouse_hook = crate::mouse::install(hwnd);
    crate::mouse::set_enabled(settings.quick_switch.enabled && settings.quick_switch.double_click_menu);
    if args.iter().any(|a| a == "--show") {
        post(hwnd, WM_APP_SHOW, 0, 0);
    }

    let mut msg = MSG::default();
    // SAFETY: standard message loop.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

/// Create the launcher window, its edit box, the search worker and the app state.
fn create_launcher(shared: Arc<Shared>, hidden: bool) -> windows::core::Result<HWND> {
    // SAFETY: window class registration and creation for this module's procs.
    let (hwnd, edit, rounded) = unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let ex = if hidden { WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE } else { WS_EX_TOOLWINDOW | WS_EX_TOPMOST };
        let hwnd = CreateWindowExW(
            ex,
            CLASS,
            w!("listary-reimpl"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            680,
            100,
            None,
            None,
            instance,
            None,
        )?;
        if hidden {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
        }
        let pref = DWMWCP_ROUND;
        // Fails before Windows 11: then we draw our own frame.
        let rounded = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, 4).is_ok();
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            None,
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            100,
            30,
            hwnd,
            HMENU(EDIT_ID as *mut _),
            instance,
            None,
        )?;
        let cue = wide("Search apps, files, folders, web…");
        SendMessageW(edit, EM_SETCUEBANNER, WPARAM(1), LPARAM(cue.as_ptr() as isize));
        let _ = SetWindowSubclass(edit, Some(edit_proc), 1, 0);
        (hwnd, edit, rounded)
    };

    let (tx, rx) = channel();
    {
        let s = shared.clone();
        let h = hwnd.0 as isize;
        std::thread::Builder::new().name("search".into()).spawn(move || worker(s, rx, h)).expect("spawn search worker");
    }
    let factory = render::factory()?;
    let lay = Layout::new(1.0);
    let mut app = App {
        hwnd,
        edit,
        shared: shared.clone(),
        tx,
        generation: 0,
        items: Vec::new(),
        total_files: 0,
        selected: 0,
        scroll: 0,
        hover: None,
        wheel_rest: 0,
        fonts: Fonts::new(1.0)?,
        lay,
        factory,
        target: None,
        icons: Icons::background(hwnd, WM_APP_ICONS),
        edit_font: HFONT::default(),
        edit_brush: HBRUSH::default(),
        palette: LIGHT,
        visible: false,
        context: HWND::default(),
        context_folder: None,
        last_query: String::new(),
        in_modal: false,
        qs: quickswitch::QuickSwitch::default(),
        shown: 0,
        hidden,
        rounded,
        actions: None,
        last_paint_us: 0,
        shell_warmed: false,
        compact: None,
    };
    app.lay = Layout::new(app.scale());
    app.fonts = Fonts::new(app.lay.scale)?;
    app.make_edit_font();
    app.apply_theme();
    app.relayout();
    APP.with(|a| *a.borrow_mut() = Some(app));
    MAIN.with(|m| m.set(hwnd.0 as isize));
    Ok(hwnd)
}

/// `--screenshot-menu <out-prefix> [--dark]`: the double-click menu (and its
/// History submenu) drawn invisibly and captured to `<prefix>.png` /
/// `<prefix>-sub.png`.
/// `--screenshot-dialogs <prefix> [--dark]`: Options, the favorites manager
/// and the favorite name box, transparent and click-through, captured to
/// `<prefix>-options.png`, `-favorites.png`, `-name.png`. Nothing is saved.
fn screenshot_dialogs(args: &[String], at: usize) -> windows::core::Result<()> {
    use crate::util::pump_for;
    let prefix = args.get(at + 1).cloned().unwrap_or_else(|| "dialogs".into());
    let dark = args.iter().any(|a| a == "--dark");
    let store = Store::default_location();
    let mut settings = store.load_settings().unwrap_or_default();
    settings.seed_favorites();
    crate::favorites::fill_names(&mut settings);
    settings.appearance.theme = if dark { Theme::Dark } else { Theme::Light };
    let index = IndexService::from_table(store.clone(), lr_index::FileTable::new(), String::new());
    let scratch = Store::new(std::env::temp_dir().join("listary-reimpl-screenshot"));
    let shared = Arc::new(Shared::new(index, settings, History::default(), scratch));
    crate::darkui::set_offscreen(true);
    crate::darkui::force_palette(Some(palette_for(if dark { Theme::Dark } else { Theme::Light })));
    let capture = |class: PCWSTR, out: &str| {
        pump_for(std::time::Duration::from_millis(600));
        // SAFETY: plain lookup; closing our own window after the capture.
        unsafe {
            if let Ok(h) = FindWindowW(class, None) {
                let _ = crate::screenshot::capture_window(h, out);
                let _ = DestroyWindow(h);
            }
        }
    };
    crate::options::show(HWND::default(), shared.clone());
    capture(w!("ListaryReimplOptions"), &format!("{prefix}-options.png"));
    crate::favorites::manage(HWND::default(), shared.clone());
    capture(w!("ListaryReimplFavorites"), &format!("{prefix}-favorites.png"));
    static OUT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    *OUT.lock().unwrap() = format!("{prefix}-name.png");
    unsafe extern "system" fn shoot(_h: HWND, _m: u32, id: usize, _t: u32) {
        if let Some(d) = crate::favorites::dialog_window() {
            let out = OUT.lock().unwrap().clone();
            let _ = crate::screenshot::capture_window(d, &out);
            // SAFETY: cancelling our own dialog; stop this timer.
            unsafe {
                let _ = PostMessageW(d, WM_COMMAND, WPARAM(IDCANCEL.0 as usize), LPARAM(0));
                let _ = KillTimer(None, id);
            }
        }
    }
    // SAFETY: thread timer serviced by the dialog loop.
    unsafe {
        SetTimer(None, 0, 600, Some(shoot));
    }
    let _ = crate::favorites::dialog("Downloads", r"C:\Users\Public\Downloads", true);
    Ok(())
}

fn screenshot_menu(args: &[String], at: usize) -> windows::core::Result<()> {
    let out = args.get(at + 1).cloned().unwrap_or_else(|| "menu".into());
    let store = Store::default_location();
    let mut settings = store.load_settings().unwrap_or_default();
    settings.appearance.theme = if args.iter().any(|a| a == "--dark") { Theme::Dark } else { Theme::Light };
    // As the app shows them (not saved).
    settings.seed_favorites();
    crate::favorites::fill_names(&mut settings);
    let history = store.load_history().unwrap_or_default();
    let index = IndexService::from_table(store.clone(), lr_index::FileTable::new(), String::new());
    let shared = Arc::new(Shared::new(index, settings, history, store));
    crate::popupmenu::set_invisible(true);
    let folder = std::env::var("USERPROFILE").ok();
    let entries = crate::mouse::menu_entries(&shared, HWND::default(), folder.as_deref());
    let palette = palette_for(shared.settings.read().unwrap().appearance.theme);
    // Capture once drawn, open History, capture it, close.
    static OUT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    *OUT.lock().unwrap() = out;
    unsafe extern "system" fn shoot(_h: HWND, _m: u32, id: usize, _t: u32) {
        static STEP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let out = OUT.lock().unwrap().clone();
        let wins = crate::popupmenu::open_windows();
        let Some(&root) = wins.first() else { return };
        match STEP.fetch_add(1, Ordering::SeqCst) {
            0 => {
                let _ = crate::screenshot::capture_window(root, &format!("{out}.png"));
                crate::popupmenu::test_open("History");
            }
            1 => {
                if let Some(&sub) = wins.get(1) {
                    let _ = crate::screenshot::capture_window(sub, &format!("{out}-sub.png"));
                }
                post(root, WM_CANCELMODE, 0, 0);
                // SAFETY: stop this timer.
                unsafe {
                    let _ = KillTimer(None, id);
                }
            }
            _ => {}
        }
    }
    // SAFETY: thread timer serviced by the menu's message loop.
    unsafe {
        SetTimer(None, 0, 700, Some(shoot));
    }
    let _ = crate::popupmenu::track(entries, POINT { x: 300, y: 200 }, palette);
    Ok(())
}

/// `--screenshot-launcher <out.png> [--query q] [--index snapshot] [--dark]`:
/// the real launcher window (invisible, never activated) over a saved
/// index, through the same layout / resize / HWND render path the user
/// sees, captured once the results are on screen.
fn screenshot_launcher(args: &[String], at: usize) -> windows::core::Result<()> {
    let arg = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let out = args.get(at + 1).cloned().unwrap_or_else(|| "launcher.png".into());
    let store = Store::default_location();
    let mut settings = store.load_settings().unwrap_or_default();
    settings.appearance.theme = if args.iter().any(|a| a == "--dark") { Theme::Dark } else { Theme::Light };
    settings.appearance.launcher_position = None;
    let index_path = arg("--index").map(std::path::PathBuf::from).unwrap_or_else(|| store.index_path());
    let table = lr_index::FileTable::load(&index_path).unwrap_or_default();
    let n = table.len();
    let index = IndexService::from_table(store.clone(), table, format!("{} items indexed", crate::portable::group_digits(n)));
    *index.apps.write().unwrap() = crate::indexer::apps_table();
    let history = store.load_history().unwrap_or_default();
    let scratch = Store::new(std::env::temp_dir().join("listary-reimpl-screenshot"));
    let shared = Arc::new(Shared::new(index, settings, history, scratch));
    let hwnd = create_launcher(shared, true)?;
    let query = arg("--query").unwrap_or_default();
    let compact = args.iter().any(|a| a == "--compact");
    let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
    if args.iter().any(|a| a == "--no-shell-warm") {
        with_app(|a| a.shell_warmed = true);
    }
    // Like a real start: warm up, sit idle for a moment, then the hotkey.
    post(hwnd, WM_APP_WARM, 0, 0);
    crate::util::pump_for(std::time::Duration::from_millis(1500));
    let t0 = std::time::Instant::now();
    if compact {
        // As if typed in a folder window: bottom-right corner at a fixed point.
        let field = RECT { left: 200, top: 860, right: 900, bottom: 900 };
        with_app(|a| a.show_compact(HWND::default(), &query, Some(field)));
    } else {
        with_app(|a| a.show(HWND::default(), Some(&query)));
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while with_app(|a| a.shown != a.generation).unwrap_or(false) && std::time::Instant::now() < end {
        crate::util::pump_for(std::time::Duration::from_millis(5));
    }
    println!("show → results: {:.1} ms", ms(t0));
    while with_app(|a| a.icons.loading() > 0).unwrap_or(false) && t0.elapsed().as_secs() < 10 {
        crate::util::pump_for(std::time::Duration::from_millis(5));
    }
    println!("show → every icon: {:.1} ms", ms(t0));
    crate::util::pump_for(std::time::Duration::from_millis(300));
    if args.iter().any(|a| a == "--actions") {
        let t1 = std::time::Instant::now();
        with_app(|a| a.enter_actions());
        println!("enter action mode (UI thread): {:.1} ms", ms(t1));
        while with_app(|a| a.actions.as_ref().is_some_and(|m| m.shell.is_none())).unwrap_or(false) && t1.elapsed().as_secs() < 15 {
            crate::util::pump_for(std::time::Duration::from_millis(5));
        }
        let entries = with_app(|a| a.actions.as_ref().and_then(|m| m.shell.clone())).flatten().unwrap_or_default();
        println!("context menu read in the background: {:.0} ms, {} entries", ms(t1), entries.len());
        if args.iter().any(|a| a == "--list") {
            for (title, cmd) in &entries {
                println!("  {cmd:>5}  {title}");
            }
        }
        if args.iter().any(|a| a == "--twice") {
            // Second request in the same process (shell extensions already loaded).
            let t2 = std::time::Instant::now();
            with_app(|a| {
                a.exit_actions();
                a.move_selection(1);
                a.enter_actions();
            });
            while with_app(|a| a.actions.as_ref().is_some_and(|m| m.shell.is_none())).unwrap_or(false) && t2.elapsed().as_secs() < 15 {
                crate::util::pump_for(std::time::Duration::from_millis(5));
            }
            println!("second context menu: {:.0} ms", ms(t2));
        }
        if let Some(q) = arg("--action-query") {
            with_app(|a| {
                a.set_query(&q);
                a.filter_actions();
            });
        }
        crate::util::pump_for(std::time::Duration::from_millis(400));
    }
    if let Some(us) = with_app(|a| {
        a.invalidate();
        a.last_paint_us
    }) {
        crate::util::pump_for(std::time::Duration::from_millis(100));
        let last = with_app(|a| a.last_paint_us).unwrap_or(us);
        println!("frame: {:.2} ms", last as f64 / 1e3);
    }
    let r = crate::screenshot::capture_window(hwnd, &out);
    if let Some((rows, size)) = with_app(|a| {
        let mut rc = RECT::default();
        // SAFETY: plain query.
        unsafe {
            let _ = GetClientRect(a.hwnd, &mut rc);
        }
        (a.items.len(), (rc.right, rc.bottom, a.scale()))
    }) {
        println!("{rows} items, client {}x{} at scale {:.2}", size.0, size.1, size.2);
    }
    r
}

// ---------------------------------------------------------------- self-test hooks

/// Type `query` into the launcher (self-tests drive it like a user).
pub(crate) fn test_type(query: &str) {
    with_app(|a| {
        a.set_query(query);
        a.request();
    });
}

/// The results on screen, once the last query's are in.
pub(crate) fn test_results() -> Option<Vec<Item>> {
    with_app(|a| (a.shown == a.generation).then(|| a.items.clone())).flatten()
}

/// Fill the list with `n` rows, then turn the wheel by each of `deltas`:
/// (first visible row, selected row) after each (self-checks).
pub(crate) fn test_wheel(n: usize, deltas: &[i32]) -> Vec<(usize, usize)> {
    with_app(|a| {
        a.items = (0..n).map(|i| Item::new(Kind::Folder, format!("row {i}"), String::new(), format!("C:\\row{i}"))).collect();
        a.selected = 0;
        a.scroll = 0;
        a.wheel_rest = 0;
        deltas
            .iter()
            .map(|&d| {
                a.wheel(d);
                (a.scroll, a.selected)
            })
            .collect()
    })
    .unwrap_or_default()
}

/// The launcher's palette (the dialogs follow it).
pub fn current_palette() -> Palette {
    with_app(|a| a.palette).unwrap_or_else(|| palette_for(Theme::System))
}

/// The warm-ups a running app has done by the time the user acts.
pub(crate) fn test_warm() {
    with_app(|a| {
        a.warm_up();
        a.warm_idle();
    });
}

/// Select row `index` and press Enter.
pub(crate) fn test_enter(index: usize) {
    with_app(|a| a.selected = index);
    on_key(main_window(), VK_RETURN.0);
}

/// Start the app parts a self-test needs over `shared`: the (invisible)
/// launcher, the dialog bar and the foreground hook.
pub(crate) fn test_start(shared: Arc<Shared>) -> windows::core::Result<HWND> {
    let hwnd = create_launcher(shared.clone(), true)?;
    crate::dialogbar::install(shared)?;
    let _ = quickswitch::install(hwnd); // hook lives for the process
    Ok(hwnd)
}

/// Optional: read the installed Listary's pinyin table in place
/// (`LR_PINYIN_TABLE` = path to `cnmatch.bin`).
fn settings_pinyin_table() -> Option<lr_matcher::pinyin::PinyinTable> {
    let p = std::env::var("LR_PINYIN_TABLE").ok()?;
    lr_matcher::pinyin::PinyinTable::from_listary_table(&std::fs::read(p).ok()?).ok()
}

pub fn open_options(hwnd: HWND) {
    let shared = with_app(|a| a.shared.clone());
    if let Some(shared) = shared {
        options::show(hwnd, shared);
    }
}

/// (private MB, threads) of this process.
fn process_usage() -> (f64, usize) {
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};
    // SAFETY: plain queries of our own process; the snapshot handle is closed.
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, pmc.cb);
        let mut n = 0;
        if let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) {
            let me = GetCurrentProcessId();
            let mut te = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut ok = Thread32First(snap, &mut te).is_ok();
            while ok {
                if te.th32OwnerProcessID == me {
                    n += 1;
                }
                ok = Thread32Next(snap, &mut te).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        (pmc.PrivateUsage as f64 / 1048576.0, n)
    }
}

/// `--perf-memory`: what each part of the app costs in private memory and
/// threads, step by step as the running app goes through them (hidden
/// windows; no global hooks besides the WinEvent ones; the user's own
/// instance is left alone).
fn perf_memory() -> windows::core::Result<()> {
    use crate::util::pump_for;
    let mut last = process_usage();
    let mut step = |what: &str| {
        pump_for(std::time::Duration::from_millis(1500));
        let now = process_usage();
        println!("{:<44} private {:7.1} MB ({:+6.1})   threads {:3} ({:+3})", what, now.0, now.0 - last.0, now.1, now.1 as i64 - last.1 as i64);
        last = now;
    };
    step("start (COM, OLE)");
    let store = Store::default_location();
    let mut settings = store.load_settings().unwrap_or_default();
    settings.quick_switch.auto_switch = false;
    let history = store.load_history().unwrap_or_default();
    step("settings + history");
    let table = lr_index::FileTable::load(&store.index_path()).unwrap_or_default();
    let n = table.len();
    let mut table = table;
    step(&format!("index snapshot ({n} entries)"));
    // What the first file created after start (a USN record) costs.
    if n > 0 {
        let parent: lr_index::EntryId = 0;
        table.push(parent, "perf-memory-probe.txt", lr_core::FileAttributes(0), 0);
        step("  + one new entry (columns grow)");
    }
    let index = IndexService::from_table(store.clone(), table, String::new());
    let apps = crate::indexer::apps_table();
    step(&format!("Start Menu apps ({} entries)", apps.len()));
    drop(apps);
    // A scratch store: nothing is written to the user's files.
    let scratch = Store::new(std::env::temp_dir().join("listary-reimpl-perf"));
    let shared = Arc::new(Shared::new(index, settings, history, scratch));
    test_start(shared.clone())?;
    step("launcher window + dialog bar");
    with_app(|a| a.warm_up());
    step("launcher warm-up (render, icon threads)");
    crate::uia::warm();
    step("UI Automation");
    shellwin::refresh_open_folders();
    step("open folders (IShellWindows)");
    crate::popupmenu::warm_icons(vec!["C:\\Windows".into()]);
    step("menu icons");
    if let Ok(exe) = std::env::current_exe() {
        crate::shellmenu::warm(&[exe.to_string_lossy().into_owned(), exe.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()]);
    }
    pump_for(std::time::Duration::from_secs(6));
    step("context menu handlers (shell extensions)");
    test_type("a");
    pump_for(std::time::Duration::from_secs(2));
    step("launcher search \"a\" + icons");
    crate::popupmenu::set_invisible(true);
    unsafe extern "system" fn close_menu(_h: HWND, _m: u32, id: usize, _t: u32) {
        if crate::popupmenu::painted() {
            crate::popupmenu::mouse_down_at(POINT { x: -30000, y: -30000 });
            // SAFETY: stop this timer.
            unsafe {
                let _ = KillTimer(None, id);
            }
        }
    }
    // SAFETY: thread timer serviced by the menu loop.
    unsafe {
        SetTimer(None, 0, 300, Some(close_menu));
    }
    let entries = crate::mouse::menu_entries(&shared, HWND::default(), std::env::var("USERPROFILE").ok().as_deref());
    let _ = crate::popupmenu::track(entries.clone(), POINT { x: 100, y: 100 }, palette_for(Theme::Light));
    step("double-click menu (Direct2D, icons)");
    // Repeats: anything that keeps growing is a leak.
    for round in 1..=5 {
        // SAFETY: as above.
        unsafe {
            SetTimer(None, 0, 300, Some(close_menu));
        }
        let _ = crate::popupmenu::track(entries.clone(), POINT { x: 100, y: 100 }, palette_for(Theme::Light));
        step(&format!("  menu again #{round}"));
    }
    for (round, q) in ["b", "c", "d", "e", "f"].iter().enumerate() {
        test_type(q);
        pump_for(std::time::Duration::from_secs(1));
        step(&format!("  launcher search \"{q}\" #{}", round + 1));
    }
    crate::searchwin::perf_query(&shared, "a");
    pump_for(std::time::Duration::from_secs(3));
    step("search window \"a\" (all matches)");
    for (round, q) in ["b", "c", "sora", "e", "f"].iter().enumerate() {
        crate::searchwin::perf_query(&shared, q);
        pump_for(std::time::Duration::from_secs(2));
        step(&format!("  search window \"{q}\" #{}", round + 1));
    }
    pump_for(std::time::Duration::from_secs(60));
    step("idle 60 s");
    Ok(())
}
