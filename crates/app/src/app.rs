//! The application: launcher window, tray, hotkeys, search worker and the
//! wiring between them. All UI work happens on one thread; searches run on
//! a worker thread and come back as `WM_APP_RESULTS`.

use crate::hotkey::{self, WM_APP_QUICK_SWITCH, WM_APP_SHOW, WM_APP_TYPE_TO_SEARCH};
use crate::icons::Icons;
use crate::indexer::IndexService;
use crate::items::{self, Item, Kind};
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
const HOTKEY_LAUNCHER: i32 = 1;
const HOTKEY_FILE_SEARCH: i32 = 2;
const TIMER_STATUS: usize = 1;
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
            items::run(&req.query, &ctx, &shared.cancel, &mut cache)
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
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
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
        let max = self.shared.settings.read().unwrap().appearance.max_visible_results.max(3) as usize;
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
            self.lay = Layout::new(scale);
            if let Ok(f) = Fonts::new(scale) {
                self.fonts = f;
            }
            self.make_edit_font();
        }
        let h = self.lay.height(self.visible_rows()) as i32;
        let w = self.lay.width as i32;
        // SAFETY: resizing our own windows.
        unsafe {
            // WM_SIZE arrives while the app state is borrowed (with_app
            // fails there), so the render target is resized right here.
            let _ = SetWindowPos(self.hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            // The edit control sits after the search glyph, centred in the query area.
            let fh = (self.lay.input_font_px() * 1.4) as i32;
            let x = self.lay.input_text_left() as i32;
            let y = ((self.lay.input_h - fh as f32) / 2.0) as i32;
            let _ = MoveWindow(self.edit, x, y, w - x - (16.0 * self.lay.scale) as i32, fh, true);
        }
        self.resize_target();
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
        self.items = r.items;
        self.total_files = r.total_files;
        self.shown = g;
        self.selected = 0;
        self.scroll = 0;
        self.relayout();
        self.invalidate();
    }

    fn invalidate(&self) {
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    /// (left, right) footer text: status or match count, key hints.
    fn footer(&self) -> (String, String) {
        let left = if self.last_query.trim().is_empty() {
            self.shared.index.status()
        } else {
            format!("{} file matches", crate::portable::group_digits(self.total_files))
        };
        (left, "\u{2191}\u{2193} Select     Enter Open     Ctrl+Enter Folder     \u{2192} Actions".into())
    }

    fn paint(&mut self) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: paired with EndPaint below.
        unsafe { BeginPaint(self.hwnd, &mut ps) };
        if self.target.is_none() {
            let mut rc = RECT::default();
            // SAFETY: plain query and resource creation for our window.
            unsafe {
                let _ = GetClientRect(self.hwnd, &mut rc);
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                };
                let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd: self.hwnd,
                    pixelSize: D2D_SIZE_U { width: (rc.right - rc.left) as u32, height: (rc.bottom - rc.top) as u32 },
                    presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                };
                self.target = self.factory.CreateHwndRenderTarget(&props, &hprops).ok();
            }
        }
        self.resize_target();
        if let Some(rt) = self.target.clone() {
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
            };
            let base: ID2D1RenderTarget = rt.cast().expect("hwnd render target is a render target");
            // SAFETY: Begin/EndDraw pair on our render target.
            let r = unsafe {
                base.BeginDraw();
                let _ = render::draw(&base, &self.fonts, &self.lay, &frame, &mut self.icons);
                base.EndDraw(None, None)
            };
            if r.is_err() {
                self.target = None; // device lost: recreate next time
            }
        }
        // SAFETY: paired with BeginPaint.
        unsafe {
            let _ = EndPaint(self.hwnd, &ps);
        }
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

    fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let n = self.items.len() as isize;
        self.selected = (self.selected as isize + delta).clamp(0, n - 1) as usize;
        let rows = self.visible_rows();
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
        self.invalidate();
    }

    fn position_and_show(&mut self, over: HWND) {
        self.relayout();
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
        self.context = over;
        let fg = if over.0.is_null() { shellwin::foreground() } else { over };
        self.context_folder = shellwin::current_folder(fg);
        if self.context.0.is_null() && shellwin::classify(fg).is_navigable() {
            self.context = fg;
        }
        self.apply_theme();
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
        self.position_and_show(over);
    }

    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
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
            let _ = self.shared.store.save_history(&h);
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
    Menu(POINT),
    CopyPath,
}

/// Execute `item` (outside of any app borrow: may run modal UI).
fn execute(hwnd: HWND, item: &Item, how: Exec, context: HWND) {
    match how {
        Exec::Menu(pt) => {
            if item.is_path() {
                actions::context_menu(hwnd, &item.target, pt);
            }
            return;
        }
        Exec::CopyPath => {
            actions::copy_to_clipboard(hwnd, &item.target);
            return;
        }
        Exec::Reveal => {
            if item.is_path() {
                actions::reveal(&item.target);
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
    // Folders open *in* the window we were summoned over.
    let is_folder = matches!(item.kind, Kind::Folder | Kind::Favorite | Kind::Recent);
    if !context.0.is_null() && is_folder && shellwin::navigate(context, &item.target) {
        return;
    }
    if !context.0.is_null() && item.kind == Kind::File && shellwin::classify(context).is_dialog() && shellwin::choose_file(context, &item.target) {
        return;
    }
    actions::open(hwnd, &item.target, &item.args, admin);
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
            let nav = [VK_UP, VK_DOWN, VK_PRIOR, VK_NEXT, VK_RETURN, VK_ESCAPE, VK_TAB, VK_RIGHT].iter().any(|k| k.0 == vk);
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
            with_app(|a| a.invalidate());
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
            let delta = (wparam.0 >> 16) as i16;
            with_app(|a| a.move_selection(if delta > 0 { -3 } else { 3 }));
            Some(LRESULT(0))
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            let (x, y) = lparam_point(lparam);
            let picked = with_app(|a| {
                let i = a.lay.row_at(y as f32).map(|r| r + a.scroll).filter(|&i| i < a.items.len())?;
                a.selected = i;
                a.invalidate();
                let item = a.items[i].clone();
                a.remember(&item);
                Some((item, a.context))
            })
            .flatten();
            if let Some((item, ctx)) = picked {
                if msg == WM_RBUTTONUP {
                    let mut pt = POINT { x, y };
                    // SAFETY: converting our own client coordinates.
                    unsafe {
                        let _ = ClientToScreen(hwnd, &mut pt);
                    }
                    run_modal(hwnd, || execute(hwnd, &item, Exec::Menu(pt), ctx));
                } else {
                    with_app(|a| a.hide());
                    execute(hwnd, &item, Exec::Open, ctx);
                }
            }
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
            let ch = char::from_u32(wparam.0 as u32).map(|c| c.to_string());
            let over = HWND(lparam.0 as *mut _);
            with_app(|a| a.show(over, ch.as_deref()));
            Some(LRESULT(0))
        }
        WM_APP_QUICK_SWITCH => {
            let dlg = HWND(lparam.0 as *mut _);
            let menu_items = with_app(|a| a.qs.menu_entries(&a.shared))?;
            run_modal(hwnd, || quickswitch::show_menu(hwnd, dlg, &menu_items));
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

fn on_key(hwnd: HWND, vk: u16) {
    let shift = key_down(VK_SHIFT);
    let ctrl = key_down(VK_CONTROL);
    let action = with_app(|a| -> Option<(Item, Exec, HWND)> {
        match VIRTUAL_KEY(vk) {
            VK_UP => a.move_selection(-1),
            VK_DOWN => a.move_selection(1),
            VK_PRIOR => a.move_selection(-(a.visible_rows() as isize)),
            VK_NEXT => a.move_selection(a.visible_rows() as isize),
            VK_ESCAPE => {
                if a.query_text().is_empty() {
                    a.hide();
                } else {
                    a.set_query("");
                }
            }
            VK_TAB => {
                // Complete into the selected folder: `C:\path\` then keep typing.
                let it = a.selected_item()?;
                if matches!(it.kind, Kind::Folder | Kind::Favorite | Kind::Recent) {
                    a.set_query(&format!("{}\\", it.target.trim_end_matches('\\')));
                }
            }
            VK_RIGHT => {
                let it = a.selected_item()?;
                let top = a.lay.list_top() + (a.selected - a.scroll) as f32 * a.lay.row_h;
                let mut pt = POINT { x: (a.lay.width * 0.6) as i32, y: (top + a.lay.row_h) as i32 };
                // SAFETY: converting our own client coordinates.
                unsafe {
                    let _ = ClientToScreen(a.hwnd, &mut pt);
                }
                return Some((it, Exec::Menu(pt), a.context));
            }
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
                return Some((it, how, ctx));
            }
            _ if vk == b'C' as u16 => {
                let it = a.selected_item()?;
                return Some((it, Exec::CopyPath, a.context));
            }
            _ => {}
        }
        None
    })
    .flatten();
    if let Some((item, how, ctx)) = action {
        match how {
            Exec::Menu(_) => run_modal(hwnd, || execute(hwnd, &item, how, ctx)),
            _ => execute(hwnd, &item, how, ctx),
        }
    }
}

impl App {
    pub fn apply_settings(&mut self) {
        let s = self.shared.settings.read().unwrap().clone();
        shellwin::set_integrations(s.integrations.clone());
        crate::fileapps::configure(&s.file_apps);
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
    if let Some(i) = args.iter().position(|a| a == "--screenshot-launcher") {
        return screenshot_launcher(&args, i);
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshot-search") {
        return crate::searchwin::screenshot(&args, i);
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshot") {
        return crate::screenshot::run(&args, i);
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
    let settings = store.load_settings().unwrap_or_else(|e| {
        log(&format!("settings: {e}; using defaults"));
        Settings::default()
    });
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

    tray::add(hwnd);
    let _hook = hotkey::install(hwnd, &hotkey_config(&settings))?;
    register_hotkeys(hwnd, &settings);
    let _qs_hook = quickswitch::install(hwnd);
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
        fonts: Fonts::new(1.0)?,
        lay,
        factory,
        target: None,
        icons: Icons::new(),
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
    };
    app.lay = Layout::new(app.scale());
    app.fonts = Fonts::new(app.lay.scale)?;
    app.make_edit_font();
    app.apply_theme();
    app.relayout();
    APP.with(|a| *a.borrow_mut() = Some(app));
    Ok(hwnd)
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
    with_app(|a| a.show(HWND::default(), Some(&query)));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while with_app(|a| a.shown != a.generation).unwrap_or(false) && std::time::Instant::now() < end {
        crate::util::pump_for(std::time::Duration::from_millis(50));
    }
    crate::util::pump_for(std::time::Duration::from_millis(600));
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
