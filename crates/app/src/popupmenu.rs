//! Listary-style popup menus (the double-click menu, the dialog bar's ★ 🕒
//! 📂 menus, Ctrl+G): drawn with Direct2D like the launcher instead of the
//! system menu.
//!
//! * rounded, shadowed panel; an icon column (shell icons for folders,
//!   symbols for commands), the label, a muted hint on the right;
//! * group titles (optionally with a button on the right, like the ☆ "add
//!   this folder" of the Favorites title) and separators; submenus and
//!   *folders* open on hover
//!   (a folder item itself is clickable and lists its subfolders, so one
//!   can walk down a tree);
//! * keyboard: ↑ ↓, → opens, ← / Esc goes back, Enter runs, a letter jumps;
//! * clicking elsewhere closes the menu.
//!
//! [`track`] runs a nested message loop and returns what was picked, like
//! `TrackPopupMenu(TPM_RETURNCMD)`.

use crate::render::Palette;
use crate::util::WStr;
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PAINTSTRUCT};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetImageList, SHIL_LARGE};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

const CLASS: PCWSTR = w!("ListaryReimplPopupMenu");
const TIMER_HOVER: usize = 1;
/// Subfolders listed under a folder item.
const MAX_SUBFOLDERS: usize = 60;

/// Self-checks: menus are created fully transparent and never activated.
static INVISIBLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_invisible(on: bool) {
    INVISIBLE.store(on, std::sync::atomic::Ordering::SeqCst);
}

fn invisible() -> bool {
    INVISIBLE.load(std::sync::atomic::Ordering::SeqCst)
}

pub const GLYPH_SEARCH: &str = "\u{E721}";
pub const GLYPH_HISTORY: &str = "\u{E81C}";
pub const GLYPH_TERMINAL: &str = "\u{E756}";
pub const GLYPH_COPY: &str = "\u{E8C8}";
pub const GLYPH_SETTINGS: &str = "\u{E713}";
/// Star outline / filled (Segoe Fluent Icons / MDL2 Assets).
pub const GLYPH_STAR: &str = "\u{E734}";
pub const GLYPH_STAR_FILLED: &str = "\u{E735}";

#[derive(Clone, Debug)]
pub enum Icon {
    None,
    Glyph(&'static str),
    /// The shell icon of a folder (special folders have their own).
    Shell(String),
    /// The icon of a file type (by extension, no disk access).
    FileType(String),
}

#[derive(Clone, Debug)]
pub enum Kind {
    /// A command: `track` returns `Picked::Id`.
    Item(u32),
    /// A folder: clicking returns `Picked::Path`; hovering lists subfolders.
    Folder(String),
    /// A file: clicking returns `Picked::Path`.
    File(String),
    Submenu(Vec<Entry>),
    Header,
    Separator,
    Disabled,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub label: String,
    /// Muted text on the right (a path, a shortcut).
    pub hint: String,
    pub icon: Icon,
    pub kind: Kind,
    /// A group title's button: (id returned as `Picked::Id`, glyph, the
    /// text shown next to it on hover).
    pub action: Option<(u32, &'static str, String)>,
}

impl Entry {
    pub fn item(label: impl Into<String>, glyph: &'static str, id: u32) -> Entry {
        Entry { label: label.into(), hint: String::new(), icon: Icon::Glyph(glyph), kind: Kind::Item(id), action: None }
    }
    pub fn folder(label: impl Into<String>, path: impl Into<String>) -> Entry {
        let path = path.into();
        Entry { label: label.into(), hint: String::new(), icon: Icon::Shell(path.clone()), kind: Kind::Folder(path), action: None }
    }
    pub fn file(label: impl Into<String>, path: impl Into<String>) -> Entry {
        let path = path.into();
        let ext = path.rsplit_once('.').map(|(_, e)| e.to_string()).unwrap_or_default();
        Entry { label: label.into(), hint: String::new(), icon: Icon::FileType(ext), kind: Kind::File(path), action: None }
    }
    pub fn submenu(label: impl Into<String>, glyph: &'static str, children: Vec<Entry>) -> Entry {
        Entry { label: label.into(), hint: String::new(), icon: Icon::Glyph(glyph), kind: Kind::Submenu(children), action: None }
    }
    pub fn header(label: impl Into<String>) -> Entry {
        Entry { label: label.into(), hint: String::new(), icon: Icon::None, kind: Kind::Header, action: None }
    }
    pub fn separator() -> Entry {
        Entry { label: String::new(), hint: String::new(), icon: Icon::None, kind: Kind::Separator, action: None }
    }
    pub fn disabled(label: impl Into<String>) -> Entry {
        Entry { label: label.into(), hint: String::new(), icon: Icon::None, kind: Kind::Disabled, action: None }
    }
    /// A place that is not a plain folder (This PC, Quick Access): opens
    /// like a folder (`Picked::Path`) but lists nothing on hover.
    pub fn place(label: impl Into<String>, path: impl Into<String>) -> Entry {
        let path = path.into();
        Entry { label: label.into(), hint: String::new(), icon: Icon::Shell(path.clone()), kind: Kind::File(path), action: None }
    }
    pub fn with_hint(mut self, hint: impl Into<String>) -> Entry {
        self.hint = hint.into();
        self
    }
    /// A button on the right of a group title.
    pub fn with_action(mut self, id: u32, glyph: &'static str, tip: impl Into<String>) -> Entry {
        self.action = Some((id, glyph, tip.into()));
        self
    }
    fn selectable(&self) -> bool {
        matches!(self.kind, Kind::Item(_) | Kind::Folder(_) | Kind::File(_) | Kind::Submenu(_))
    }
    fn opens(&self) -> bool {
        matches!(self.kind, Kind::Folder(_) | Kind::Submenu(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    Id(u32),
    Path(String),
}

/// Subfolders of `path` as folder entries (name order).
fn subfolders(path: &str) -> Vec<Entry> {
    let mut dirs: Vec<(String, String)> = match std::fs::read_dir(path) {
        Ok(rd) => rd
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().to_string_lossy().into_owned()))
            .filter(|(n, _)| !n.starts_with('$'))
            .collect(),
        Err(_) => Vec::new(),
    };
    dirs.sort_by_key(|(n, _)| n.to_lowercase());
    let more = dirs.len() > MAX_SUBFOLDERS;
    let mut out: Vec<Entry> = dirs.into_iter().take(MAX_SUBFOLDERS).map(|(n, p)| Entry::folder(n, p)).collect();
    if out.is_empty() {
        out.push(Entry::disabled("No subfolders"));
    } else if more {
        out.push(Entry::disabled("…"));
    }
    out
}

/// Logs a level's paint time on drop (LR_TRACE).
struct Trace(std::time::Instant, usize);
impl Drop for Trace {
    fn drop(&mut self) {
        crate::util::trace(&format!("menu: paint level {}", self.1), self.0);
    }
}

// ---------------------------------------------------------------- state

struct Level {
    hwnd: HWND,
    entries: Vec<Entry>,
    /// Item tops (device px) and the total height.
    tops: Vec<f32>,
    height: f32,
    width: f32,
    selected: Option<usize>,
    /// The entry of the parent level this one hangs from.
    parent_index: Option<usize>,
    target: Option<ID2D1HwndRenderTarget>,
    scroll: f32,
}

struct Menu {
    levels: Vec<Level>,
    palette: Palette,
    scale: f32,
    done: bool,
    picked: Option<Picked>,
    factory: ID2D1Factory,
    dw: IDWriteFactory,
    text: IDWriteTextFormat,
    hint: IDWriteTextFormat,
    header: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
    arrow: IDWriteTextFormat,
    /// Shell icon bitmaps per (level, icon key) — each level has its own target.
    icons: HashMap<(usize, String), Option<ID2D1Bitmap>>,
    wic: Option<IWICImagingFactory>,
    image_list: Option<IImageList>,
    /// Hover timer: (level, index) waiting to open its submenu.
    pending_open: Option<(usize, usize)>,
    /// The root has been drawn once (self-checks).
    painted: bool,
    /// A group title's button under the mouse: (level, index).
    hot_action: Option<(usize, usize)>,
}

thread_local! {
    static MENU: RefCell<Option<Menu>> = const { RefCell::new(None) };
}

fn with_menu<R>(f: impl FnOnce(&mut Menu) -> R) -> Option<R> {
    MENU.with(|m| m.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn fmt(dw: &IDWriteFactory, family: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT) -> windows::core::Result<IDWriteTextFormat> {
    // SAFETY: plain DirectWrite object creation.
    unsafe {
        let f = dw.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""))?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let sign = dw.CreateEllipsisTrimmingSign(&f)?;
        let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
        f.SetTrimming(&trim, &sign)?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        f.SetTextAlignment(align)?;
        Ok(f)
    }
}

fn text_width(dw: &IDWriteFactory, f: &IDWriteTextFormat, t: &str) -> f32 {
    let w: Vec<u16> = t.encode_utf16().collect();
    // SAFETY: plain layout + metrics query.
    unsafe {
        dw.CreateTextLayout(&w, f, 100_000.0, 100.0)
            .and_then(|l| {
                let mut m = DWRITE_TEXT_METRICS::default();
                l.GetMetrics(&mut m).map(|_| m.widthIncludingTrailingWhitespace)
            })
            .unwrap_or(0.0)
    }
}

/// Icon pixels shared by every menu (WIC bitmaps are free-threaded).
struct Pixels(IWICBitmap);
unsafe impl Send for Pixels {}
static ICON_CACHE: std::sync::Mutex<Option<HashMap<String, Option<Pixels>>>> = std::sync::Mutex::new(None);

fn icon_key(path: &str, file_type: bool) -> String {
    if file_type { format!("*.{}", path.to_lowercase()) } else { path.to_lowercase() }
}

/// A folder's (or a file type's) shell icon as a WIC bitmap. Special
/// folders (drives, the user's own folders) have their own icons; plain
/// folders share one.
fn load_pixels(wic: &IWICImagingFactory, list: &IImageList, path: &str, file_type: bool) -> Option<IWICBitmap> {
    let mut sfi = SHFILEINFOW::default();
    let special = !file_type
        && (path.len() <= 3
            || std::env::var("USERPROFILE").is_ok_and(|h| path.starts_with(&h) && path[h.len()..].matches('\\').count() <= 1)
            || OWN_ICONS.lock().unwrap().iter().any(|p| p.eq_ignore_ascii_case(path)));
    let shell = !file_type && lr_settings::model::is_shell_path(path);
    if shell {
        // This PC, Quick Access…: through the item's ID list.
        let p = WStr::new(&lr_settings::model::shell_form(path));
        let mut pidl: *mut windows::Win32::UI::Shell::Common::ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: the ID list is freed right after the query.
        unsafe {
            windows::Win32::UI::Shell::SHParseDisplayName(p.pcwstr(), None, &mut pidl, 0, None).ok()?;
            let r = SHGetFileInfoW(PCWSTR(pidl as *const u16), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | windows::Win32::UI::Shell::SHGFI_PIDL);
            windows::Win32::System::Com::CoTaskMemFree(Some(pidl as *const _));
            if r == 0 {
                return None;
            }
        }
        return hicon_pixels(wic, list, sfi.iIcon);
    }
    let (q, attrs, flags) = if file_type {
        (WStr::new(&format!("x.{path}")), windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)
    } else if special {
        (WStr::new(path), FILE_FLAGS_AND_ATTRIBUTES(0), SHGFI_SYSICONINDEX)
    } else {
        (WStr::new("folder"), FILE_ATTRIBUTE_DIRECTORY, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)
    };
    // SAFETY: plain shell queries; the icon handle is destroyed after the copy.
    unsafe {
        if SHGetFileInfoW(q.pcwstr(), attrs, Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, flags) == 0 {
            return None;
        }
    }
    hicon_pixels(wic, list, sfi.iIcon)
}

/// Paths drawn with their own shell icon even when they are plain folders
/// (favorites).
static OWN_ICONS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn set_own_icons(paths: Vec<String>) {
    let mut own = OWN_ICONS.lock().unwrap();
    if *own == paths {
        return;
    }
    // Forget icons read before a folder became a favorite.
    if let Some(cache) = ICON_CACHE.lock().unwrap().as_mut() {
        for p in paths.iter().filter(|p| !own.contains(p)) {
            cache.remove(&icon_key(p, false));
        }
    }
    *own = paths;
}

/// Image-list icon `index` as a premultiplied WIC bitmap.
fn hicon_pixels(wic: &IWICImagingFactory, list: &IImageList, index: i32) -> Option<IWICBitmap> {
    // SAFETY: the icon handle is destroyed after the copy.
    unsafe {
        let hicon = list.GetIcon(index, ILD_TRANSPARENT.0).ok()?;
        let r = (|| -> windows::core::Result<IWICBitmap> {
            let src = wic.CreateBitmapFromHICON(hicon)?;
            let conv = wic.CreateFormatConverter()?;
            conv.Initialize(&src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
            wic.CreateBitmapFromSource(&conv, WICBitmapCacheOnLoad)
        })();
        let _ = DestroyIcon(hicon);
        r.ok()
    }
}

/// Read the icons of `folders` (and the plain folder icon) on a background
/// thread, so the first menu opens without touching the disk.
pub fn warm_icons(folders: Vec<String>) {
    let _ = std::thread::Builder::new().name("menu-icons".into()).spawn(move || {
        // SAFETY: per-thread COM initialisation for the shell / WIC calls.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        // SAFETY: plain object creation.
        let (Ok(wic), Ok(list)) = (unsafe { CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }, unsafe { SHGetImageList::<IImageList>(SHIL_LARGE as i32) }) else { return };
        for path in folders.iter().map(String::as_str).chain(["C:\\Windows"]) {
            let key = icon_key(path, false);
            if ICON_CACHE.lock().unwrap().as_ref().is_some_and(|c| c.contains_key(&key)) {
                continue;
            }
            let p = load_pixels(&wic, &list, path, false).map(Pixels);
            ICON_CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, p);
        }
    });
}

/// Widest muted hint (dip).
const HINT_MAX: f32 = 220.0;

/// Shorten a path in the middle (`C:\…\a\b`) to fit `max` pixels.
fn fit_path(dw: &IDWriteFactory, f: &IDWriteTextFormat, path: &str, max: f32) -> String {
    if text_width(dw, f, path) <= max {
        return path.to_string();
    }
    let parts: Vec<&str> = path.split('\\').collect();
    if parts.len() < 3 {
        return path.to_string();
    }
    for k in 1..parts.len() {
        let candidate = format!("{}\\…\\{}", parts[0], parts[k..].join("\\"));
        if text_width(dw, f, &candidate) <= max {
            return candidate;
        }
    }
    format!("{}\\…\\{}", parts[0], parts[parts.len() - 1])
}

fn color(rgb: u32) -> D2D1_COLOR_F {
    crate::render::color(rgb)
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

impl Menu {
    fn px(&self, v: f32) -> f32 {
        v * self.scale
    }

    fn item_h(&self, e: &Entry) -> f32 {
        self.px(match e.kind {
            Kind::Separator => 9.0,
            Kind::Header => 26.0,
            _ => 32.0,
        })
    }

    /// Measure entries: (tops, height, width) in device pixels.
    fn measure(&self, entries: &[Entry]) -> (Vec<f32>, f32, f32) {
        let mut tops = Vec::with_capacity(entries.len());
        let mut y = self.px(5.0);
        let mut widest = 0f32;
        for e in entries {
            tops.push(y);
            y += self.item_h(e);
            let label = text_width(&self.dw, if matches!(e.kind, Kind::Header) { &self.header } else { &self.text }, &e.label);
            let hint = if e.hint.is_empty() { 0.0 } else { self.px(24.0) + text_width(&self.dw, &self.hint, &e.hint).min(self.px(HINT_MAX)) };
            // A title's button, and its text shown on hover.
            let action = e.action.as_ref().map_or(0.0, |(_, _, tip)| self.px(24.0 + 18.0) + text_width(&self.dw, &self.hint, tip));
            widest = widest.max(label + hint.max(action));
        }
        let width = (self.px(12.0 + 28.0 + 8.0 + 30.0 + 6.0) + widest).clamp(self.px(220.0), self.px(480.0));
        (tops, y + self.px(5.0), width)
    }

    fn icon(&mut self, level: usize, rt: &ID2D1RenderTarget, path: &str, file_type: bool) -> Option<ID2D1Bitmap> {
        let key = icon_key(path, file_type);
        if let Some(b) = self.icons.get(&(level, key.clone())) {
            return b.clone();
        }
        // Pixels from the process-wide cache (warmed in the background), or
        // read now and kept for the next menu.
        let cached = ICON_CACHE.lock().unwrap().as_ref().and_then(|c| c.get(&key).map(|p| p.as_ref().map(|p| p.0.clone())));
        let pixels = match cached {
            Some(p) => p,
            None => {
                let p = match (self.wic.as_ref(), self.image_list.as_ref()) {
                    (Some(wic), Some(list)) => load_pixels(wic, list, path, file_type),
                    _ => None,
                };
                ICON_CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key.clone(), p.clone().map(Pixels));
                p
            }
        };
        // SAFETY: plain resource creation on this level's render target.
        let b = pixels.and_then(|p| unsafe { rt.CreateBitmapFromWicBitmap(&p, None).ok() });
        self.icons.insert((level, key), b.clone());
        b
    }

    fn paint(&mut self, li: usize) {
        let t = std::time::Instant::now();
        let _trace = Trace(t, li);
        let Some(lv) = self.levels.get(li) else { return };
        let (hwnd, has_target, lw, lh) = (lv.hwnd, lv.target.is_some(), lv.width, lv.height);
        if !has_target {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U { width: lw.ceil() as u32, height: lh.ceil() as u32 },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            // SAFETY: render target for our own window.
            let t = unsafe { self.factory.CreateHwndRenderTarget(&props, &hprops).ok() };
            self.levels[li].target = t;
        }
        let Some(rt) = self.levels[li].target.clone() else { return };
        let Ok(base) = rt.cast::<ID2D1RenderTarget>() else { return };
        let p = self.palette;
        let entries = self.levels[li].entries.clone();
        let (tops, width, selected, scroll) = (self.levels[li].tops.clone(), self.levels[li].width, self.levels[li].selected, self.levels[li].scroll);
        let open_child = self.levels.get(li + 1).and_then(|c| c.parent_index);
        // SAFETY: drawing between BeginDraw / EndDraw on our target.
        unsafe {
            base.BeginDraw();
            base.Clear(Some(&color(p.bg)));
            let brush = |rgb: u32| base.CreateSolidColorBrush(&color(rgb), None).ok();
            let (Some(text), Some(sub), Some(accent), Some(sel), Some(line)) = (brush(p.text), brush(p.subtext), brush(p.accent), brush(p.selected), brush(p.border)) else {
                let _ = base.EndDraw(None, None);
                return;
            };
            let draw = |t: &str, f: &IDWriteTextFormat, r: D2D_RECT_F, b: &ID2D1SolidColorBrush| {
                let w: Vec<u16> = t.encode_utf16().collect();
                base.DrawText(&w, f, &r, b, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            };
            for (i, e) in entries.iter().enumerate() {
                let top = tops[i] - scroll;
                let h = self.item_h(e);
                let x0 = self.px(6.0);
                let x1 = width - self.px(6.0);
                match e.kind {
                    Kind::Separator => {
                        let y = (top + h / 2.0).round();
                        base.FillRectangle(&rect(self.px(14.0), y, width - self.px(14.0), y + self.scale.max(1.0)), &line);
                        continue;
                    }
                    Kind::Header => {
                        draw(&e.label, &self.header, rect(self.px(16.0), top + self.px(4.0), x1, top + h), &sub);
                        if let Some((_, glyph, tip)) = &e.action {
                            let b = self.action_rect(width, top);
                            let hot = self.hot_action == Some((li, i));
                            if hot {
                                let r = D2D1_ROUNDED_RECT { rect: b, radiusX: self.px(5.0), radiusY: self.px(5.0) };
                                base.FillRoundedRectangle(&r, &sel);
                                let tw = text_width(&self.dw, &self.hint, tip) + self.px(2.0);
                                draw(tip, &self.hint, rect(b.left - tw - self.px(6.0), top + self.px(4.0), b.left - self.px(6.0), top + h), &sub);
                            }
                            draw(glyph, &self.glyph, rect(b.left, b.top + self.px(1.0), b.right, b.bottom + self.px(1.0)), if hot { &accent } else { &sub });
                        }
                        continue;
                    }
                    _ => {}
                }
                let active = selected == Some(i) || open_child == Some(i);
                if active && e.selectable() {
                    let r = D2D1_ROUNDED_RECT { rect: rect(x0, top + self.px(1.0), x1, top + h - self.px(1.0)), radiusX: self.px(6.0), radiusY: self.px(6.0) };
                    base.FillRoundedRectangle(&r, &sel);
                }
                // Icon column.
                let isz = self.px(18.0);
                let ix = self.px(16.0);
                let iy = top + (h - isz) / 2.0;
                match &e.icon {
                    Icon::Glyph(g) => draw(g, &self.glyph, rect(ix - self.px(2.0), top, ix + isz + self.px(2.0), top + h), &accent),
                    Icon::Shell(_) | Icon::FileType(_) => {
                        let (path, file_type) = match &e.icon {
                            Icon::FileType(ext) => (ext.clone(), true),
                            Icon::Shell(p) => (p.clone(), false),
                            _ => unreachable!(),
                        };
                        if let Some(bmp) = self.icon(li, &base, &path, file_type) {
                            base.DrawBitmap(&bmp, Some(&rect(ix, iy, ix + isz, iy + isz)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                        }
                    }
                    Icon::None => {}
                }
                let tx = ix + isz + self.px(12.0);
                let right = x1 - self.px(if e.opens() { 26.0 } else { 10.0 });
                let ink = if matches!(e.kind, Kind::Disabled) { &sub } else { &text };
                if e.hint.is_empty() {
                    draw(&e.label, &self.text, rect(tx, top, right, top + h), ink);
                } else {
                    let hint = fit_path(&self.dw, &self.hint, &e.hint, self.px(HINT_MAX));
                    let hw = text_width(&self.dw, &self.hint, &hint) + self.px(2.0);
                    draw(&e.label, &self.text, rect(tx, top, right - hw - self.px(16.0), top + h), ink);
                    draw(&hint, &self.hint, rect(right - hw, top, right, top + h), &sub);
                }
                if e.opens() {
                    draw("\u{E76C}", &self.arrow, rect(x1 - self.px(26.0), top, x1 - self.px(6.0), top + h), &sub);
                }
            }
            let _ = base.EndDraw(None, None);
        }
        if li == 0 {
            self.painted = true;
        }
    }

    /// The button of a group title whose row starts at `top` (client px).
    fn action_rect(&self, width: f32, top: f32) -> D2D_RECT_F {
        let size = self.px(24.0);
        let right = width - self.px(10.0);
        let y = top + self.px(4.0) + (self.px(26.0) - self.px(4.0) - size) / 2.0;
        rect(right - size, y, right, y + size)
    }

    /// The group-title button under client (x, y) of level `li`.
    fn action_at(&self, li: usize, x: f32, y: f32) -> Option<(usize, u32)> {
        let i = self.hit(li, y)?;
        let lv = &self.levels[li];
        let (id, _, _) = lv.entries[i].action.as_ref()?;
        let b = self.action_rect(lv.width, lv.tops[i] - lv.scroll);
        (x >= b.left - self.px(4.0) && x <= b.right + self.px(4.0) && y >= b.top - self.px(2.0) && y <= b.bottom + self.px(2.0)).then_some((i, *id))
    }

    /// Index of the entry under client y of level `li`.
    fn hit(&self, li: usize, y: f32) -> Option<usize> {
        let lv = self.levels.get(li)?;
        let y = y + lv.scroll;
        lv.entries.iter().enumerate().find(|(i, e)| y >= lv.tops[*i] && y < lv.tops[*i] + self.item_h(e)).map(|(i, _)| i)
    }

    fn invalidate(&self, li: usize) {
        if let Some(lv) = self.levels.get(li) {
            // SAFETY: our own window.
            unsafe {
                let _ = InvalidateRect(lv.hwnd, None, false);
            }
        }
    }

    /// Close every level below `li`.
    fn close_below(&mut self, li: usize) {
        while self.levels.len() > li + 1 {
            let lv = self.levels.pop().unwrap();
            // SAFETY: destroying our own popup.
            unsafe {
                let _ = DestroyWindow(lv.hwnd);
            }
            self.icons.retain(|(l, _), _| *l <= li);
        }
        self.invalidate(li);
    }

    /// Open the submenu / folder listing of entry `i` of level `li`.
    fn open_child(&mut self, li: usize, i: usize) {
        if self.levels.get(li + 1).is_some_and(|c| c.parent_index == Some(i)) {
            return;
        }
        self.close_below(li);
        let children = match &self.levels[li].entries[i].kind {
            Kind::Submenu(c) => c.clone(),
            Kind::Folder(p) => subfolders(p),
            _ => return,
        };
        let parent = &self.levels[li];
        let mut pr = RECT::default();
        // SAFETY: plain query.
        unsafe {
            let _ = GetWindowRect(parent.hwnd, &mut pr);
        }
        let item_top = pr.top + (parent.tops[i] - parent.scroll) as i32;
        let anchor = POINT { x: pr.right - self.px(4.0) as i32, y: item_top - self.px(5.0) as i32 };
        let flip_from = pr.left + self.px(4.0) as i32;
        if let Some(lv) = self.create_level(children, anchor, Some(flip_from), Some(i)) {
            self.levels.push(lv);
        }
        self.invalidate(li);
    }

    fn create_level(&self, entries: Vec<Entry>, at: POINT, flip_x: Option<i32>, parent_index: Option<usize>) -> Option<Level> {
        let t = std::time::Instant::now();
        let (tops, height, width) = self.measure(&entries);
        crate::util::trace("menu: measured", t);
        // SAFETY: monitor query and creation of our own popup window.
        unsafe {
            let mon = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let wa = mi.rcWork;
            let (w, mut h) = (width.ceil() as i32, height.ceil() as i32);
            h = h.min(wa.bottom - wa.top);
            let mut x = at.x;
            if x + w > wa.right {
                x = match flip_x {
                    Some(fx) => fx - w, // a submenu opens to the left instead
                    None => wa.right - w,
                };
            }
            x = x.max(wa.left);
            let y = at.y.min(wa.bottom - h).max(wa.top);
            let mut ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
            if invisible() {
                ex |= WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
            }
            let hwnd = CreateWindowExW(ex, CLASS, w!("listary-reimpl menu"), WS_POPUP, x, y, w, h, None, None, GetModuleHandleW(None).ok()?, None).ok()?;
            if invisible() {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
            }
            crate::util::trace("menu: window created", t);
            let pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, 4);
            // Shown without activation (cheap); `track` makes the root the
            // foreground window right after.
            let _ = ShowWindow(hwnd, SW_SHOWNA);
            crate::util::trace("menu: window visible", t);
            Some(Level { hwnd, entries, tops, height: h as f32, width, selected: None, parent_index, target: None, scroll: 0.0 })
        }
    }

    fn level_of(&self, hwnd: HWND) -> Option<usize> {
        self.levels.iter().position(|l| l.hwnd == hwnd)
    }

    fn select(&mut self, li: usize, i: Option<usize>) {
        if let Some(lv) = self.levels.get_mut(li) {
            if lv.selected != i {
                lv.selected = i;
                // Keep it in view.
                if let Some(i) = i {
                    let top = lv.tops[i];
                    let bottom = top + 32.0 * self.scale;
                    if top < lv.scroll {
                        lv.scroll = top - 5.0 * self.scale;
                    } else if bottom > lv.scroll + lv.height {
                        lv.scroll = bottom - lv.height + 5.0 * self.scale;
                    }
                }
                self.invalidate(li);
            }
        }
    }

    /// Activate entry `i` of level `li` (click / Enter).
    fn activate(&mut self, li: usize, i: usize) {
        let Some(e) = self.levels.get(li).and_then(|l| l.entries.get(i)).cloned() else { return };
        match e.kind {
            Kind::Item(id) => self.finish(Some(Picked::Id(id))),
            Kind::Folder(p) | Kind::File(p) => self.finish(Some(Picked::Path(p))),
            Kind::Submenu(_) => {
                self.open_child(li, i);
                self.step(li + 1, 1);
            }
            _ => {}
        }
    }

    fn finish(&mut self, picked: Option<Picked>) {
        self.picked = picked;
        self.done = true;
        // Gone at once, whatever message we are in. The close may come from
        // a *sent* message (WM_ACTIVATE, WM_CANCELMODE, a hook), which does
        // not end GetMessageW: post one to wake the menu loop.
        // SAFETY: hiding our own popups; posting to this thread.
        unsafe {
            for lv in &self.levels {
                let _ = ShowWindow(lv.hwnd, SW_HIDE);
            }
            let _ = PostThreadMessageW(windows::Win32::System::Threading::GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }

    /// Move the selection of level `li` by `dir` (wrapping), skipping titles.
    fn step(&mut self, li: usize, dir: i32) {
        let Some(lv) = self.levels.get(li) else { return };
        let n = lv.entries.len() as i32;
        if n == 0 {
            return;
        }
        let mut i = lv.selected.map_or(if dir > 0 { -1 } else { n }, |s| s as i32);
        for _ in 0..n {
            i = (i + dir).rem_euclid(n);
            if lv.entries[i as usize].selectable() {
                self.select(li, Some(i as usize));
                return;
            }
        }
    }

    fn key(&mut self, vk: VIRTUAL_KEY) {
        let li = self.levels.len().saturating_sub(1);
        let sel = self.levels.get(li).and_then(|l| l.selected);
        match vk {
            VK_DOWN => self.step(li, 1),
            VK_UP => self.step(li, -1),
            VK_RIGHT => {
                if let Some(i) = sel.filter(|&i| self.levels[li].entries[i].opens()) {
                    self.open_child(li, i);
                    self.step(li + 1, 1);
                }
            }
            VK_LEFT | VK_ESCAPE => {
                if li == 0 {
                    if vk == VK_ESCAPE {
                        self.finish(None);
                    }
                } else {
                    self.close_below(li - 1);
                }
            }
            VK_RETURN | VK_SPACE => {
                if let Some(i) = sel {
                    self.activate(li, i);
                }
            }
            _ => {}
        }
    }

    /// A typed letter: the next entry starting with it.
    fn letter(&mut self, ch: char) {
        let li = self.levels.len().saturating_sub(1);
        let Some(lv) = self.levels.get(li) else { return };
        let n = lv.entries.len();
        let start = lv.selected.map_or(0, |s| s + 1);
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        let found = (0..n).map(|k| (start + k) % n).find(|&i| {
            let e = &lv.entries[i];
            e.selectable() && e.label.chars().find(|c| c.is_alphanumeric()).and_then(|c| c.to_lowercase().next()) == Some(lower)
        });
        if found.is_some() {
            self.select(li, found);
        }
    }
}

// ---------------------------------------------------------------- window proc

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let y_of = |l: LPARAM| ((l.0 >> 16) & 0xFFFF) as i16 as f32;
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: paired Begin/EndPaint.
            unsafe {
                windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps);
            }
            with_menu(|m| {
                if let Some(li) = m.level_of(hwnd) {
                    m.paint(li);
                }
            });
            // SAFETY: paired with BeginPaint.
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let y = y_of(lparam);
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            with_menu(|m| {
                let Some(li) = m.level_of(hwnd) else { return };
                let hot = m.action_at(li, x, y).map(|(i, _)| (li, i));
                if hot != m.hot_action {
                    let old = m.hot_action.map(|(l, _)| l);
                    m.hot_action = hot;
                    m.invalidate(li);
                    if let Some(l) = old.filter(|&l| l != li) {
                        m.invalidate(l);
                    }
                }
                let i = m.hit(li, y).filter(|&i| m.levels[li].entries[i].selectable());
                m.select(li, i);
                // Hovering another entry closes a submenu hanging from this level…
                if m.levels.get(li + 1).is_some_and(|c| c.parent_index != i) && i.is_some() {
                    m.close_below(li);
                }
                // …and an entry that opens something opens it after a moment.
                m.pending_open = i.filter(|&i| m.levels[li].entries[i].opens()).map(|i| (li, i));
                // SAFETY: timer on our own window.
                unsafe {
                    let _ = SetTimer(hwnd, TIMER_HOVER, 250, None);
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_HOVER => {
            // SAFETY: one-shot timer on our own window.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_HOVER);
            }
            with_menu(|m| {
                if let Some((li, i)) = m.pending_open.take() {
                    if m.levels.get(li).is_some_and(|l| l.selected == Some(i)) {
                        m.open_child(li, i);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let y = y_of(lparam);
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            with_menu(|m| {
                if let Some(li) = m.level_of(hwnd) {
                    if let Some((_, id)) = m.action_at(li, x, y) {
                        m.finish(Some(Picked::Id(id)));
                    } else if let Some(i) = m.hit(li, y) {
                        m.activate(li, i);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
            with_menu(|m| {
                if let Some(li) = m.level_of(hwnd) {
                    let lv = &mut m.levels[li];
                    let full = lv.tops.last().copied().unwrap_or(0.0) + 40.0 * m.scale;
                    lv.scroll = (lv.scroll - delta / 120.0 * 3.0 * 32.0 * m.scale).clamp(0.0, (full - lv.height).max(0.0));
                    m.invalidate(li);
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            with_menu(|m| m.key(VIRTUAL_KEY(wparam.0 as u16)));
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(c) = char::from_u32(wparam.0 as u32).filter(|c| c.is_alphanumeric()) {
                with_menu(|m| m.letter(c));
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // The root lost the activation to a window that is not ours: close.
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let other = HWND(lparam.0 as *mut _);
                with_menu(|m| {
                    if m.level_of(other).is_none() && m.level_of(hwnd) == Some(0) {
                        m.finish(None);
                    }
                });
            }
            LRESULT(0)
        }
        WM_CANCELMODE => {
            with_menu(|m| m.finish(None));
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn register() {
    // SAFETY: class registration for this module's proc (ignored if it exists).
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

/// Show `entries` at screen point `at` and wait for a pick (nested message
/// loop). `None` when the menu was dismissed.
pub fn track(entries: Vec<Entry>, at: POINT, palette: Palette) -> Option<Picked> {
    if MENU.with(|m| m.borrow().is_some()) {
        return None; // one menu at a time
    }
    let t = std::time::Instant::now();
    register();
    let factory = crate::render::factory().ok()?;
    // SAFETY: plain factory creation; COM is initialised on this thread.
    let (dw, wic, image_list) = unsafe {
        (
            DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok()?,
            CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok(),
            SHGetImageList::<IImageList>(SHIL_LARGE as i32).ok(),
        )
    };
    // The scale of the monitor under the point: a probe window tells.
    // SAFETY: a hidden probe window, destroyed right away.
    let scale = unsafe {
        let probe = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, w!(""), WS_POPUP, at.x, at.y, 1, 1, None, None, GetModuleHandleW(None).ok()?, None).ok()?;
        let dpi = GetDpiForWindow(probe).max(96);
        let _ = DestroyWindow(probe);
        dpi as f32 / 96.0
    };
    let ui = w!("Segoe UI");
    let lead = DWRITE_TEXT_ALIGNMENT_LEADING;
    let menu = Menu {
        levels: Vec::new(),
        palette,
        scale,
        done: false,
        picked: None,
        text: fmt(&dw, ui, 13.5 * scale, DWRITE_FONT_WEIGHT_NORMAL, lead).ok()?,
        hint: fmt(&dw, ui, 12.0 * scale, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING).ok()?,
        header: fmt(&dw, ui, 11.5 * scale, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead).ok()?,
        glyph: fmt(&dw, w!("Segoe MDL2 Assets"), 15.0 * scale, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER).ok()?,
        arrow: fmt(&dw, w!("Segoe MDL2 Assets"), 10.0 * scale, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER).ok()?,
        dw,
        factory,
        icons: HashMap::new(),
        wic,
        image_list,
        pending_open: None,
        painted: false,
        hot_action: None,
    };
    crate::util::trace("menu: factories", t);
    let root = menu.create_level(entries, at, None, None)?;
    crate::util::trace("menu: window shown", t);
    let root_hwnd = root.hwnd;
    let mut menu = menu;
    menu.levels.push(root);
    MENU.with(|m| *m.borrow_mut() = Some(menu));
    // Like the system's menus it never takes the foreground (that costs a
    // couple of hundred ms from a background process): keys come through
    // the keyboard hook, outside clicks through the mouse hook, and a
    // foreground change closes it.
    // Draw now rather than whenever WM_PAINT comes round.
    // SAFETY: our own window.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(root_hwnd);
    }
    crate::util::trace("menu: drawn", t);
    let mut msg = MSG::default();
    loop {
        if with_menu(|m| m.done).unwrap_or(true) {
            break;
        }
        // SAFETY: nested message loop on this thread.
        unsafe {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                PostQuitMessage(msg.wParam.0 as i32); // keep WM_QUIT for the main loop
                break;
            }
            // Keys go to the menu whatever window has the focus.
            if msg.message == WM_KEYDOWN || msg.message == WM_CHAR {
                msg.hwnd = root_hwnd;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let menu = MENU.with(|m| m.borrow_mut().take())?;
    for lv in menu.levels.iter().rev() {
        // SAFETY: destroying our own popups.
        unsafe {
            let _ = DestroyWindow(lv.hwnd);
        }
    }
    menu.picked
}

/// The menu windows currently open, root first (self-checks).
pub fn open_windows() -> Vec<HWND> {
    with_menu(|m| m.levels.iter().map(|l| l.hwnd).collect()).unwrap_or_default()
}

/// Select and open the root entry labelled `label` (self-checks).
pub fn test_open(label: &str) {
    with_menu(|m| {
        if let Some(i) = m.levels.first().and_then(|l| l.entries.iter().position(|e| e.label == label)) {
            m.select(0, Some(i));
            m.open_child(0, i);
        }
    });
}

/// Client point (of the root window) of its first group-title button
/// (self-checks).
pub fn test_action_point() -> Option<POINT> {
    with_menu(|m| {
        let lv = m.levels.first()?;
        let i = lv.entries.iter().position(|e| e.action.is_some())?;
        let b = m.action_rect(lv.width, lv.tops[i] - lv.scroll);
        Some(POINT { x: ((b.left + b.right) / 2.0) as i32, y: ((b.top + b.bottom) / 2.0) as i32 })
    })
    .flatten()
}

/// A menu is open on this thread.
pub fn is_open() -> bool {
    MENU.with(|m| m.try_borrow().map(|g| g.as_ref().is_some_and(|m| !m.done)).unwrap_or(true))
}

/// Low-level mouse hook, while a menu is open: a press outside every menu
/// window closes it (also when the menu never got the foreground, so no
/// deactivation would tell).
pub fn mouse_down_at(pt: POINT) {
    with_menu(|m| {
        if m.done {
            return;
        }
        let inside = m.levels.iter().any(|l| {
            let mut r = RECT::default();
            // SAFETY: plain query.
            unsafe { GetWindowRect(l.hwnd, &mut r).is_ok() && pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom }
        });
        if !inside {
            m.finish(None);
        }
    });
}

/// Low-level keyboard hook: keys for a menu that is not the foreground
/// window (it could not take it). Returns true when the key was used.
pub fn key_from_hook(vk: u32) -> bool {
    with_menu(|m| {
        if m.done {
            return false;
        }
        let root = m.levels.first().map(|l| l.hwnd);
        // SAFETY: plain query.
        if root.is_some_and(|r| unsafe { GetForegroundWindow() } == r) {
            return false; // it gets its keys itself
        }
        let v = VIRTUAL_KEY(vk as u16);
        if [VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN, VK_ESCAPE, VK_SPACE].contains(&v) {
            m.key(v);
            return true;
        }
        // A letter or digit jumps (no Ctrl / Alt: those stay shortcuts).
        // SAFETY: plain queries.
        let modifier = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 || GetKeyState(VK_MENU.0 as i32) < 0 };
        if !modifier && ((0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk)) {
            m.letter((vk as u8 as char).to_ascii_lowercase());
            return true;
        }
        false
    })
    .unwrap_or(false)
}

/// The open menu's root has been drawn (self-checks).
pub fn painted() -> bool {
    with_menu(|m| m.painted).unwrap_or(false)
}

/// Close an open menu (the foreground moved elsewhere).
pub fn cancel() {
    with_menu(|m| {
        if !m.done {
            m.finish(None);
        }
    });
}
