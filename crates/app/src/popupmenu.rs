//! Listary-style popup menus (the double-click menu, the dialog bar's ★ 🕒
//! 📂 menus, Ctrl+G): drawn with Direct2D like the launcher instead of the
//! system menu.
//!
//! * rounded, shadowed panel; an icon column (shell icons for folders,
//!   symbols for commands), the label, a muted hint on the right;
//! * group titles and separators; submenus and *folders* open on hover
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
}

impl Entry {
    pub fn item(label: impl Into<String>, glyph: &'static str, id: u32) -> Entry {
        Entry { label: label.into(), hint: String::new(), icon: Icon::Glyph(glyph), kind: Kind::Item(id) }
    }
    pub fn folder(label: impl Into<String>, path: impl Into<String>) -> Entry {
        let path = path.into();
        Entry { label: label.into(), hint: String::new(), icon: Icon::Shell(path.clone()), kind: Kind::Folder(path) }
    }
    pub fn file(label: impl Into<String>, path: impl Into<String>) -> Entry {
        let path = path.into();
        let ext = path.rsplit_once('.').map(|(_, e)| e.to_string()).unwrap_or_default();
        Entry { label: label.into(), hint: String::new(), icon: Icon::FileType(ext), kind: Kind::File(path) }
    }
    pub fn submenu(label: impl Into<String>, glyph: &'static str, children: Vec<Entry>) -> Entry {
        Entry { label: label.into(), hint: String::new(), icon: Icon::Glyph(glyph), kind: Kind::Submenu(children) }
    }
    pub fn header(label: impl Into<String>) -> Entry {
        Entry { label: label.into(), hint: String::new(), icon: Icon::None, kind: Kind::Header }
    }
    pub fn separator() -> Entry {
        Entry { label: String::new(), hint: String::new(), icon: Icon::None, kind: Kind::Separator }
    }
    pub fn disabled(label: impl Into<String>) -> Entry {
        Entry { label: label.into(), hint: String::new(), icon: Icon::None, kind: Kind::Disabled }
    }
    pub fn with_hint(mut self, hint: impl Into<String>) -> Entry {
        self.hint = hint.into();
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
    /// Shell icon bitmaps per path, per render target (level index).
    icons: HashMap<(usize, String), Option<ID2D1Bitmap>>,
    wic: Option<IWICImagingFactory>,
    image_list: Option<IImageList>,
    /// Hover timer: (level, index) waiting to open its submenu.
    pending_open: Option<(usize, usize)>,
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
            widest = widest.max(label + hint);
        }
        let width = (self.px(12.0 + 28.0 + 8.0 + 30.0 + 6.0) + widest).clamp(self.px(220.0), self.px(480.0));
        (tops, y + self.px(5.0), width)
    }

    fn icon(&mut self, level: usize, rt: &ID2D1RenderTarget, path: &str, file_type: bool) -> Option<ID2D1Bitmap> {
        let key = (level, if file_type { format!("*.{path}") } else { path.to_string() });
        if let Some(b) = self.icons.get(&key) {
            return b.clone();
        }
        let b = (|| -> Option<ID2D1Bitmap> {
            let (wic, list) = (self.wic.as_ref()?, self.image_list.as_ref()?);
            let p = WStr::new(path);
            let mut sfi = SHFILEINFOW::default();
            // A drive or a known folder has its own icon; plain folders share one.
            let special = !file_type && (path.len() <= 3 || std::env::var("USERPROFILE").is_ok_and(|h| path.starts_with(&h) && path[h.len()..].matches('\\').count() <= 1));
            let (q, attrs, flags) = if file_type {
                (WStr::new(&format!("x.{path}")), windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)
            } else if special {
                (p, FILE_FLAGS_AND_ATTRIBUTES(0), SHGFI_SYSICONINDEX)
            } else {
                (WStr::new("folder"), FILE_ATTRIBUTE_DIRECTORY, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)
            };
            // SAFETY: plain shell queries; the icon handle is destroyed after the copy.
            unsafe {
                if SHGetFileInfoW(q.pcwstr(), attrs, Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, flags) == 0 {
                    return None;
                }
                let hicon = list.GetIcon(sfi.iIcon, ILD_TRANSPARENT.0).ok()?;
                let r = (|| -> windows::core::Result<ID2D1Bitmap> {
                    let src = wic.CreateBitmapFromHICON(hicon)?;
                    let conv = wic.CreateFormatConverter()?;
                    conv.Initialize(&src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
                    rt.CreateBitmapFromWicBitmap(&conv, None)
                })();
                let _ = DestroyIcon(hicon);
                r.ok()
            }
        })();
        self.icons.insert(key, b.clone());
        b
    }

    fn paint(&mut self, li: usize) {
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
        let (tops, height, width) = self.measure(&entries);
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
            let mut ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | if parent_index.is_some() { WS_EX_NOACTIVATE } else { WINDOW_EX_STYLE(0) };
            if invisible() {
                ex |= WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
            }
            let hwnd = CreateWindowExW(ex, CLASS, w!("listary-reimpl menu"), WS_POPUP, x, y, w, h, None, None, GetModuleHandleW(None).ok()?, None).ok()?;
            if invisible() {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
            }
            let pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, 4);
            let _ = ShowWindow(hwnd, if parent_index.is_some() || invisible() { SW_SHOWNOACTIVATE } else { SW_SHOW });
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
            with_menu(|m| {
                let Some(li) = m.level_of(hwnd) else { return };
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
            with_menu(|m| {
                if let Some(li) = m.level_of(hwnd) {
                    if let Some(i) = m.hit(li, y) {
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
    };
    let root = menu.create_level(entries, at, None, None)?;
    let root_hwnd = root.hwnd;
    let mut menu = menu;
    menu.levels.push(root);
    MENU.with(|m| *m.borrow_mut() = Some(menu));
    if !invisible() {
        crate::app::force_foreground(root_hwnd);
        // SAFETY: keyboard focus on our root popup.
        unsafe {
            let _ = SetFocus(root_hwnd);
        }
    }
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
