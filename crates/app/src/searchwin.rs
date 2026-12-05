//! Standalone file search window (the reference's "FileSearchWindow").
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────┐
//! │ [ query ............................................. ]      │
//! │ TYPE      │ Name        Folder        Modified     Size │ preview │
//! │ ▸ All     │ ...virtual list view, every match...      │ thumb   │
//! │ MODIFIED  │                                            │ details │
//! │ OPTIONS   │                                            │         │
//! │ 12,345 results · 8 ms · 1,050,963 items indexed                │
//! └──────────────────────────────────────────────────────────────┘
//! ```
//!
//! Every match is listed (owner-data list view: rows are rendered on demand
//! straight from the index). Searching and sorting run on a worker thread;
//! sizes, per-file icons and thumbnails load on a second background thread
//! so the UI thread never touches the disk.
//!
//! The list view calls back into us synchronously (`LVN_GETDISPINFO`,
//! `LVN_ITEMCHANGED`), so the state is an `Rc` with per-field cells and no
//! borrow is ever held across a `SendMessage`.

use crate::app::{Shared, colorref, palette_for};
use crate::filesearch::{self, SortKey, WindowQuery, WindowResults, format_size};
use crate::render::Palette;
use crate::util::{WStr, from_wide, log, post, pump_for, wide};
use crate::actions;
use lr_index::EntryId;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{
    DefSubclassProc, IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_FLAGS, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_TYPENAME,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SIIGBF_RESIZETOFIT, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

pub const WM_SW_RESULTS: u32 = WM_APP + 30;
const WM_SW_META: u32 = WM_APP + 31;
const WM_SW_PREVIEW: u32 = WM_APP + 32;
const WM_SW_KEY: u32 = WM_APP + 33;
const WM_SW_SHELLMENU: u32 = WM_APP + 34;

const CLASS: PCWSTR = w!("ListaryReimplSearchWindow");
const PREVIEW_CLASS: PCWSTR = w!("ListaryReimplPreview");
const ID_EDIT: usize = 300;
const ID_LIST: usize = 301;
const ID_SIDEBAR: usize = 302;
const SEL_FOCUS: LIST_VIEW_ITEM_STATE_FLAGS = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
const TIMER_PREVIEW: usize = 1;
const TIMER_LIVE: usize = 2;
const TIMER_REPAINT: usize = 3;
const TIMER_MENU: usize = 4;
const TIMER_META: usize = 5;

/// Columns: (settings id, title, right aligned).
const COLUMNS: [(&str, &str, bool); 4] = [("FileName", "Name", false), ("Path", "Folder", false), ("DateModified", "Date modified", false), ("Size", "Size", true)];

/// Extensions whose icon is stored in the file itself.
const OWN_ICON: [&str; 9] = ["exe", "lnk", "ico", "url", "appref-ms", "msc", "cpl", "scr", "cur"];

// ---------------------------------------------------------------- perf

/// Counters for `--perf-search` (off otherwise: one relaxed load per call).
mod perf {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    pub static ON: AtomicBool = AtomicBool::new(false);
    pub static DISPINFO: AtomicU64 = AtomicU64::new(0);
    pub static DISPINFO_NS: AtomicU64 = AtomicU64::new(0);
    pub static ROW_MISS: AtomicU64 = AtomicU64::new(0);
    pub static ROW_NS: AtomicU64 = AtomicU64::new(0);
    pub static PAINTS: AtomicU64 = AtomicU64::new(0);
    pub static PAINT_NS: AtomicU64 = AtomicU64::new(0);
    pub static PAINT_MAX_NS: AtomicU64 = AtomicU64::new(0);
    pub static META: AtomicU64 = AtomicU64::new(0);
    pub static HINTS: AtomicU64 = AtomicU64::new(0);
    pub fn on() -> bool {
        ON.load(Relaxed)
    }
    pub fn add(c: &AtomicU64, v: u64) {
        c.fetch_add(v, Relaxed);
    }
    pub fn reset() {
        for c in [&DISPINFO, &DISPINFO_NS, &ROW_MISS, &ROW_NS, &PAINTS, &PAINT_NS, &PAINT_MAX_NS, &META, &HINTS] {
            c.store(0, Relaxed);
        }
    }
}

// ---------------------------------------------------------------- workers

struct Request {
    generation: u64,
    query: WindowQuery,
}

struct Reply {
    generation: u64,
    results: WindowResults,
    ms: f64,
    index_generation: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct Meta {
    size: Option<u64>,
    icon: Option<i32>,
    /// A folder's size is a lower bound (the walk was cut short).
    partial: bool,
}

/// A folder's total size: walked on its own low-priority thread, for the
/// rows in view, and kept for a few minutes across searches.
struct FolderJob {
    generation: u64,
    id: EntryId,
    path: String,
}

const FOLDER_WALK_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);
const FOLDER_WALK_MAX_ENTRIES: u64 = 200_000;
const FOLDER_SIZE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// Bytes under `path` (files only, links and junctions not followed);
/// `None` if it cannot be read; `(size, true)` when cut short (budget,
/// or `stop` says the rows changed).
fn folder_size(path: &str, stop: &dyn Fn() -> bool) -> Option<(u64, bool)> {
    use windows::Win32::Storage::FileSystem::{FIND_FIRST_EX_LARGE_FETCH, FILE_ATTRIBUTE_REPARSE_POINT, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW};
    let t0 = Instant::now();
    let mut stack = vec![path.trim_end_matches('\\').to_string()];
    let (mut total, mut seen, mut first) = (0u64, 0u64, true);
    while let Some(dir) = stack.pop() {
        if t0.elapsed() > FOLDER_WALK_BUDGET || seen > FOLDER_WALK_MAX_ENTRIES || stop() {
            return Some((total, true));
        }
        let pattern = WStr::new(&format!("{dir}\\*"));
        let mut fd = WIN32_FIND_DATAW::default();
        // SAFETY: plain directory enumeration; the handle is closed below.
        let h = unsafe { FindFirstFileExW(pattern.pcwstr(), FindExInfoBasic, &mut fd as *mut _ as *mut _, FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH) };
        let Ok(h) = h else {
            if first {
                return None;
            }
            continue;
        };
        first = false;
        loop {
            seen += 1;
            let name = from_wide(&fd.cFileName);
            if name != "." && name != ".." {
                if fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                    if fd.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
                        stack.push(format!("{dir}\\{name}"));
                    }
                } else {
                    total += (fd.nFileSizeHigh as u64) << 32 | fd.nFileSizeLow as u64;
                }
            }
            // SAFETY: valid find handle.
            if unsafe { FindNextFileW(h, &mut fd) }.is_err() {
                break;
            }
        }
        // SAFETY: closing our own handle.
        unsafe {
            let _ = FindClose(h);
        }
    }
    Some((total, false))
}

fn folder_worker(b: Arc<Backend>, rx: Receiver<FolderJob>, hwnd: isize) {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
    // SAFETY: lowers this thread's CPU and I/O priority.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
    let hwnd = HWND(hwnd as *mut _);
    let mut cache: HashMap<String, (u64, bool, Instant)> = HashMap::new();
    while let Ok(job) = rx.recv() {
        let mut jobs = vec![job];
        while let Ok(j) = rx.try_recv() {
            jobs.push(j);
        }
        for j in jobs {
            let current = || b.meta_generation.load(Ordering::SeqCst) != j.generation || !b.in_view.lock().unwrap().contains(&j.id);
            if current() {
                b.skipped.lock().unwrap().push(j.id);
                continue;
            }
            let key = j.path.to_lowercase();
            let got = match cache.get(&key).filter(|c| c.2.elapsed() < FOLDER_SIZE_TTL) {
                Some(&(size, partial, _)) => Some((size, partial)),
                None => {
                    let r = folder_size(&j.path, &current);
                    // Cut short because the rows changed: not a real answer.
                    if current() {
                        b.skipped.lock().unwrap().push(j.id);
                        continue;
                    }
                    if let Some((size, partial)) = r {
                        cache.insert(key, (size, partial, Instant::now()));
                    }
                    r
                }
            };
            if let Some((size, partial)) = got {
                b.meta.lock().unwrap().push((j.id, Meta { size: Some(size), icon: None, partial }));
                post(hwnd, WM_SW_META, j.generation as usize, 0);
            }
        }
        if cache.len() > 20_000 {
            cache.retain(|_, c| c.2.elapsed() < FOLDER_SIZE_TTL);
        }
    }
}

enum MetaJob {
    Rows { generation: u64, rows: Vec<(EntryId, String, bool, bool)> },
    Preview { seq: u64, path: String, px: i32 },
}

/// What the preview pane shows for the selected file.
struct PreviewData {
    seq: u64,
    path: String,
    bitmap: HBITMAP,
    alpha: bool,
    size: Option<u64>,
    created: Option<u64>,
    modified: Option<u64>,
    type_name: String,
    is_dir: bool,
    loaded: bool,
}

impl Drop for PreviewData {
    fn drop(&mut self) {
        if !self.bitmap.is_invalid() {
            // SAFETY: we own the bitmap returned by the image factory.
            unsafe {
                let _ = DeleteObject(self.bitmap);
            }
        }
    }
}

// The bitmap handle moves from the loader thread to the UI thread.
unsafe impl Send for PreviewData {}

struct Backend {
    app: Arc<Shared>,
    latest: AtomicU64,
    cancel: AtomicBool,
    reply: Mutex<Option<Reply>>,
    meta: Mutex<Vec<(EntryId, Meta)>>,
    meta_generation: AtomicU64,
    preview: Mutex<Option<PreviewData>>,
    preview_seq: AtomicU64,
    /// Rows in view (the folder walker only works for these).
    in_view: Mutex<HashSet<EntryId>>,
    /// Folders dropped because they left the view: ask again when back.
    skipped: Mutex<Vec<EntryId>>,
}

fn search_worker(b: Arc<Backend>, rx: Receiver<Request>, hwnd: isize) {
    while let Ok(mut req) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            req = newer;
        }
        b.cancel.store(false, Ordering::SeqCst);
        let t0 = Instant::now();
        let (results, index_generation) = {
            let files = b.app.index.files.read().unwrap();
            let settings = b.app.settings.read().unwrap().clone();
            let history = b.app.history.lock().unwrap().clone();
            let g = b.app.index.generation.load(Ordering::SeqCst);
            let threads = settings.search.search_threads.max(1) as usize;
            (filesearch::run(&files, &settings, &history, &req.query, crate::portable::now(), threads, &b.cancel), g)
        };
        if results.cancelled || req.generation != b.latest.load(Ordering::SeqCst) {
            continue;
        }
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        *b.reply.lock().unwrap() = Some(Reply { generation: req.generation, results, ms, index_generation });
        post(HWND(hwnd as *mut _), WM_SW_RESULTS, req.generation as usize, 0);
    }
}

fn meta_worker(b: Arc<Backend>, rx: Receiver<MetaJob>, hwnd: isize) {
    // SAFETY: per-thread COM initialisation for the shell's icon / thumbnail APIs.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    let hwnd = HWND(hwnd as *mut _);
    while let Ok(job) = rx.recv() {
        let mut jobs = vec![job];
        while let Ok(j) = rx.try_recv() {
            jobs.push(j);
        }
        let mut preview = None;
        let mut rows = Vec::new();
        for j in jobs {
            match j {
                MetaJob::Rows { generation, rows: r } if generation == b.meta_generation.load(Ordering::SeqCst) => rows.extend(r),
                MetaJob::Rows { .. } => {}
                p @ MetaJob::Preview { .. } => preview = Some(p),
            }
        }
        // The preview first: it is what the user is looking at.
        if let Some(MetaJob::Preview { seq, path, px }) = preview {
            if seq == b.preview_seq.load(Ordering::SeqCst) {
                let data = load_preview(seq, &path, px);
                *b.preview.lock().unwrap() = Some(data);
                post(hwnd, WM_SW_PREVIEW, seq as usize, 0);
            }
        }
        if rows.is_empty() {
            continue;
        }
        let generation = b.meta_generation.load(Ordering::SeqCst);
        let mut out = Vec::with_capacity(rows.len());
        for (id, path, is_dir, own_icon) in rows {
            if b.meta_generation.load(Ordering::SeqCst) != generation {
                out.clear();
                break;
            }
            let mut m = Meta::default();
            if !is_dir {
                m.size = file_info(&path).map(|i| i.size);
            }
            if own_icon {
                m.icon = icon_index(&path, FILE_FLAGS_AND_ATTRIBUTES(0), SHGFI_SYSICONINDEX | SHGFI_SMALLICON);
            }
            out.push((id, m));
        }
        if !out.is_empty() {
            b.meta.lock().unwrap().extend(out);
            post(hwnd, WM_SW_META, generation as usize, 0);
        }
    }
}

struct FileInfo {
    size: u64,
    created: u64,
    modified: u64,
}

fn file_info(path: &str) -> Option<FileInfo> {
    let p = WStr::new(path);
    let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
    // SAFETY: the out struct matches GetFileExInfoStandard.
    unsafe { GetFileAttributesExW(p.pcwstr(), GetFileExInfoStandard, &mut d as *mut _ as *mut _).ok()? };
    let ft = |f: FILETIME| lr_core::time::filetime_to_unix((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as u64;
    Some(FileInfo { size: (d.nFileSizeHigh as u64) << 32 | d.nFileSizeLow as u64, created: ft(d.ftCreationTime), modified: ft(d.ftLastWriteTime) })
}

fn icon_index(path: &str, attrs: FILE_FLAGS_AND_ATTRIBUTES, flags: SHGFI_FLAGS) -> Option<i32> {
    let p = WStr::new(path);
    let mut sfi = SHFILEINFOW::default();
    // SAFETY: plain shell query into a local struct.
    let r = unsafe { SHGetFileInfoW(p.pcwstr(), attrs, Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, flags) };
    (r != 0).then_some(sfi.iIcon)
}

fn load_preview(seq: u64, path: &str, px: i32) -> PreviewData {
    let info = file_info(path);
    let p = WStr::new(path);
    let mut sfi = SHFILEINFOW::default();
    // SAFETY: plain shell query into a local struct.
    unsafe { SHGetFileInfoW(p.pcwstr(), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_TYPENAME) };
    let is_dir = std::path::Path::new(path).is_dir();
    // SAFETY: COM calls on an item created here; the bitmap is owned by PreviewData.
    let bitmap = unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(p.pcwstr(), None)
            .and_then(|f| f.GetImage(SIZE { cx: px, cy: px }, SIIGBF_RESIZETOFIT))
            .unwrap_or_default()
    };
    PreviewData {
        seq,
        path: path.to_string(),
        alpha: has_alpha(bitmap),
        bitmap,
        size: info.as_ref().filter(|_| !is_dir).map(|i| i.size),
        created: info.as_ref().map(|i| i.created),
        modified: info.as_ref().map(|i| i.modified),
        type_name: from_wide(&sfi.szTypeName),
        is_dir,
        loaded: true,
    }
}

/// Thumbnails come as 32-bit DIBs; some (JPEG) leave the alpha channel at 0.
fn has_alpha(bm: HBITMAP) -> bool {
    if bm.is_invalid() {
        return false;
    }
    let mut ds = DIBSECTION::default();
    // SAFETY: GetObject fills the DIBSECTION for DIB sections; bits stay valid while we own the bitmap.
    unsafe {
        if GetObjectW(bm, std::mem::size_of::<DIBSECTION>() as i32, Some(&mut ds as *mut _ as *mut _)) == 0 || ds.dsBm.bmBits.is_null() || ds.dsBm.bmBitsPixel != 32 {
            return false;
        }
        let n = (ds.dsBm.bmWidthBytes * ds.dsBm.bmHeight) as usize;
        let bytes = std::slice::from_raw_parts(ds.dsBm.bmBits as *const u8, n);
        bytes.chunks_exact(4).any(|px| px[3] != 0)
    }
}

// ---------------------------------------------------------------- state

/// One rendered list row.
/// A cell text cut to `avail` px (with "…" when it did not fit).
#[derive(Clone)]
struct Fit {
    avail: i32,
    text: Vec<u16>,
    width: i32,
}

/// Fill `rc` with 0xRRGGBB.
///
/// # Safety
/// `hdc` must be a valid DC.
unsafe fn fill(hdc: HDC, rc: &RECT, rgb: u32) {
    // SAFETY: stock DC brush, restored after.
    unsafe {
        let old = SelectObject(hdc, GetStockObject(DC_BRUSH));
        SetDCBrushColor(hdc, colorref(rgb));
        let _ = PatBlt(hdc, rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top, PATCOPY);
        SelectObject(hdc, old);
    }
}

/// "57.0 KB"; "> 12.3 GB" for a folder walked only in part.
fn size_label(size: u64, partial: bool) -> String {
    if partial { format!("> {}", format_size(size)) } else { format_size(size) }
}

/// Cut `text` to `avail` px in the DC's font, ending in "…" when cut.
fn fit_text(hdc: HDC, text: &[u16], avail: i32) -> Fit {
    // SAFETY: plain GDI measuring into locals.
    unsafe {
        let mut fit = 0i32;
        let mut size = SIZE::default();
        let _ = GetTextExtentExPointW(hdc, PCWSTR(text.as_ptr()), text.len() as i32, avail, Some(&mut fit), None, &mut size);
        if size.cx <= avail {
            return Fit { avail, text: text.to_vec(), width: size.cx };
        }
        let ell = [0x2026u16];
        let mut ew = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &ell, &mut ew);
        let mut n = 0i32;
        let mut cut = SIZE::default();
        let _ = GetTextExtentExPointW(hdc, PCWSTR(text.as_ptr()), text.len() as i32, (avail - ew.cx).max(0), Some(&mut n), None, &mut cut);
        let mut out: Vec<u16> = text[..(n.max(0) as usize).min(text.len())].to_vec();
        // Not half a surrogate pair.
        if out.last().is_some_and(|&c| (0xD800..0xDC00).contains(&c)) {
            out.pop();
        }
        out.push(0x2026);
        let mut w = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &out, &mut w);
        Fit { avail, text: out, width: w.cx }
    }
}

/// Cut a folder path in the middle so its last folders stay readable:
/// `D:\\…\\Picture\\kasuga no sora`; plain end cut when even that does not fit.
fn fit_path(hdc: HDC, text: &[u16], avail: i32) -> Fit {
    let full = fit_text(hdc, text, avail);
    if full.text.last() != Some(&0x2026) {
        return full;
    }
    let sep = b'\\' as u16;
    // The root ("D:\\" or "\\\\server\\").
    let head_end = text.iter().position(|&c| c == sep).map_or(0, |i| i + 1);
    let mut candidates: Vec<usize> = text.iter().enumerate().skip(head_end).filter(|(_, c)| **c == sep).map(|(i, _)| i).collect();
    candidates.sort_unstable();
    for start in candidates {
        let mut t: Vec<u16> = text[..head_end].to_vec();
        t.push(0x2026);
        t.extend_from_slice(&text[start..]);
        let mut size = SIZE::default();
        // SAFETY: plain GDI measuring.
        unsafe {
            let _ = GetTextExtentPoint32W(hdc, &t, &mut size);
        }
        if size.cx <= avail {
            return Fit { avail, text: t, width: size.cx };
        }
    }
    full
}

/// `a` mixed with `b` (`t` of `a`), 0xRRGGBB.
fn blend(a: u32, b: u32, t: f32) -> u32 {
    let ch = |c: u32, s: u32| ((((c >> s) & 0xFF) as f32 * t + (((b >> s) & 0xFF) as f32) * (1.0 - t)).round() as u32) << s;
    ch(a, 16) | ch(a, 8) | ch(a, 0)
}

#[derive(Clone)]
struct Row {
    id: EntryId,
    name: Vec<u16>,
    folder: Vec<u16>,
    modified: Vec<u16>,
    path: String,
    is_dir: bool,
    icon: i32,
    own_icon: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Side {
    Header(&'static str),
    Type(Option<String>, String),
    Age(Option<u32>, &'static str),
    LowPriority,
    Preview,
}

struct Gdi {
    ui: HFONT,
    query: HFONT,
    bold: HFONT,
    title: HFONT,
    bg: HBRUSH,
    input: HBRUSH,
    side: HBRUSH,
}

impl Gdi {
    fn new(scale: f32, p: &Palette) -> Gdi {
        let font = |px: f32, weight: i32| {
            // SAFETY: plain GDI font creation; deleted in Drop.
            unsafe {
                CreateFontW(
                    -(px * scale) as i32,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET.0 as u32,
                    OUT_DEFAULT_PRECIS.0 as u32,
                    CLIP_DEFAULT_PRECIS.0 as u32,
                    CLEARTYPE_QUALITY.0 as u32,
                    (FF_SWISS.0 | VARIABLE_PITCH.0) as u32,
                    w!("Segoe UI"),
                )
            }
        };
        // SAFETY: plain brush creation; deleted in Drop.
        unsafe {
            Gdi {
                ui: font(12.5, FW_NORMAL.0 as i32),
                query: font(16.0, FW_NORMAL.0 as i32),
                bold: font(11.5, FW_SEMIBOLD.0 as i32),
                title: font(14.5, FW_SEMIBOLD.0 as i32),
                bg: CreateSolidBrush(colorref(p.bg)),
                input: CreateSolidBrush(colorref(p.input_bg)),
                side: CreateSolidBrush(colorref(p.bg)),
            }
        }
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        // SAFETY: deleting GDI objects we created.
        unsafe {
            for f in [self.ui, self.query, self.bold, self.title] {
                let _ = DeleteObject(f);
            }
            for b in [self.bg, self.input, self.side] {
                let _ = DeleteObject(b);
            }
        }
    }
}

pub struct SearchWindow {
    hwnd: HWND,
    edit: HWND,
    list: HWND,
    sidebar: HWND,
    preview: HWND,
    backend: Arc<Backend>,
    tx: Sender<Request>,
    meta_tx: Sender<MetaJob>,
    folder_tx: Sender<FolderJob>,
    generation: Cell<u64>,
    shown_generation: Cell<u64>,
    /// The search in flight only refreshes the current results (re-sort,
    /// F5, index changed): keep scroll, selection, sizes and icons.
    refreshing: Cell<bool>,
    title: RefCell<String>,
    query: RefCell<WindowQuery>,
    ids: RefCell<Vec<EntryId>>,
    index_generation: Cell<u64>,
    elapsed: Cell<f64>,
    rows: RefCell<HashMap<i32, Row>>,
    /// Cell texts cut to their column's width: (row, column) → fit.
    fitted: RefCell<HashMap<(i32, i32), Fit>>,
    /// The system's small icon list (drawn by our row painter).
    himl: Cell<isize>,
    meta: RefCell<HashMap<EntryId, Meta>>,
    requested: RefCell<HashSet<EntryId>>,
    meta_paint_pending: Cell<bool>,
    meta_paint_generation: Cell<u64>,
    ext_icons: RefCell<HashMap<String, i32>>,
    side: RefCell<Vec<Side>>,
    preview_data: RefCell<Option<PreviewData>>,
    show_preview: Cell<bool>,
    /// 96-DPI widths.
    preview_w: Cell<i32>,
    sidebar_w: Cell<i32>,
    dragging: Cell<bool>,
    scale: Cell<f32>,
    palette: Cell<Palette>,
    gdi: RefCell<Gdi>,
    selected_path: RefCell<Option<String>>,
    /// Context menu read ahead for the selected row (`shellmenu`).
    menu_seq: Cell<u64>,
    menu_path: RefCell<String>,
    menu_entries: RefCell<Option<crate::shellmenu::Entries>>,
    /// A right click waiting for its menu: where to open it.
    menu_wait: Cell<Option<POINT>>,
}

thread_local! {
    static SW: RefCell<Option<Rc<SearchWindow>>> = const { RefCell::new(None) };
}

fn sw() -> Option<Rc<SearchWindow>> {
    SW.with(|s| s.borrow().clone())
}

/// True for the search window and its children (keyboard hooks leave them alone).
#[allow(dead_code)]
pub fn owns(hwnd: HWND) -> bool {
    sw().is_some_and(|s| s.hwnd == hwnd)
}

/// Remember the window layout when the app exits with the window open.
pub fn shutdown() {
    if let Some(s) = sw() {
        // SAFETY: plain query.
        if unsafe { IsWindowVisible(s.hwnd).as_bool() } {
            s.save_settings();
        }
    }
}

/// Show the window (created on first use), optionally with a query.
pub fn show(shared: &Arc<Shared>, query: Option<&str>) {
    let s = match sw() {
        Some(s) => s,
        None => match SearchWindow::create(shared.clone(), false) {
            Ok(s) => s,
            Err(e) => {
                log(&format!("search window: {e}"));
                return;
            }
        },
    };
    s.apply_theme();
    if let Some(q) = query {
        s.set_query(q);
    }
    // SAFETY: showing / activating our own window.
    unsafe {
        let placement_hidden = !IsWindowVisible(s.hwnd).as_bool();
        let _ = ShowWindow(s.hwnd, if IsIconic(s.hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
        if placement_hidden {
            s.request(false);
        }
        crate::app::force_foreground(s.hwnd);
        let _ = SetFocus(s.edit);
        let _ = SetTimer(s.hwnd, TIMER_LIVE, 3000, None);
    }
}

impl SearchWindow {
    fn create(shared: Arc<Shared>, offscreen: bool) -> windows::core::Result<Rc<SearchWindow>> {
        let cfg = shared.settings.read().unwrap().search_window.clone();
        // SAFETY: class registration and window creation for this module's procs.
        let (hwnd, edit, list, sidebar, preview) = unsafe {
            let instance = GetModuleHandleW(None)?;
            let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES };
            let _ = InitCommonControlsEx(&icc);
            // MAKEINTRESOURCE(1): an integer resource id, not a real pointer.
            #[allow(clippy::manual_dangling_ptr)]
            let icon = LoadIconW(instance, PCWSTR(1 as *const u16)).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hIcon: icon,
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let pc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(preview_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: PREVIEW_CLASS,
                ..Default::default()
            };
            RegisterClassExW(&pc);
            // The offscreen check keeps the window on a monitor (so it paints
            // normally) but fully transparent, click-through and inactive.
            let hidden = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
            let hwnd = CreateWindowExW(
                if offscreen { hidden } else { WINDOW_EX_STYLE(0) },
                CLASS,
                w!("Search - listary-reimpl"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                cfg.width.max(600) as i32,
                cfg.height.max(360) as i32,
                None,
                None,
                instance,
                None,
            )?;
            if offscreen {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
            }
            let child = |ex: WINDOW_EX_STYLE, class: PCWSTR, style: u32, id: usize| {
                CreateWindowExW(ex, class, None, WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style), 0, 0, 10, 10, hwnd, HMENU(id as *mut _), instance, None)
            };
            let edit = child(WINDOW_EX_STYLE(0), w!("EDIT"), (WS_TABSTOP.0) | ES_AUTOHSCROLL as u32, ID_EDIT)?;
            let list = child(
                WINDOW_EX_STYLE(0),
                WC_LISTVIEWW,
                WS_TABSTOP.0 | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS,
                ID_LIST,
            )?;
            let sidebar = child(
                WINDOW_EX_STYLE(0),
                w!("LISTBOX"),
                WS_VSCROLL.0 | (LBS_OWNERDRAWFIXED | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
                ID_SIDEBAR,
            )?;
            let preview = child(WINDOW_EX_STYLE(0), PREVIEW_CLASS, 0, 0)?;
            (hwnd, edit, list, sidebar, preview)
        };
        let (tx, rx) = channel();
        let (meta_tx, meta_rx) = channel();
        let (folder_tx, folder_rx) = channel();
        let backend = Arc::new(Backend {
            app: shared,
            latest: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            reply: Mutex::new(None),
            meta: Mutex::new(Vec::new()),
            meta_generation: AtomicU64::new(0),
            preview: Mutex::new(None),
            preview_seq: AtomicU64::new(0),
            in_view: Mutex::new(HashSet::new()),
            skipped: Mutex::new(Vec::new()),
        });
        {
            let b = backend.clone();
            let h = hwnd.0 as isize;
            std::thread::Builder::new().name("search-window".into()).spawn(move || search_worker(b, rx, h)).expect("spawn search window worker");
            let b = backend.clone();
            std::thread::Builder::new().name("search-window-meta".into()).spawn(move || meta_worker(b, meta_rx, h)).expect("spawn metadata worker");
            let b = backend.clone();
            std::thread::Builder::new().name("search-window-folders".into()).spawn(move || folder_worker(b, folder_rx, h)).expect("spawn folder size worker");
        }
        // SAFETY: plain query.
        let scale = (unsafe { GetDpiForWindow(hwnd) }.max(96)) as f32 / 96.0;
        let palette = palette_for(backend.app.settings.read().unwrap().appearance.theme);
        let s = Rc::new(SearchWindow {
            hwnd,
            edit,
            list,
            sidebar,
            preview,
            backend,
            tx,
            meta_tx,
            folder_tx,
            generation: Cell::new(0),
            shown_generation: Cell::new(0),
            refreshing: Cell::new(false),
            title: RefCell::new(String::new()),
            query: RefCell::new(WindowQuery { descending: true, ..Default::default() }),
            ids: RefCell::new(Vec::new()),
            index_generation: Cell::new(0),
            elapsed: Cell::new(0.0),
            rows: RefCell::new(HashMap::new()),
            fitted: RefCell::new(HashMap::new()),
            himl: Cell::new(0),
            meta: RefCell::new(HashMap::new()),
            requested: RefCell::new(HashSet::new()),
            meta_paint_pending: Cell::new(false),
            meta_paint_generation: Cell::new(0),
            ext_icons: RefCell::new(HashMap::new()),
            side: RefCell::new(Vec::new()),
            preview_data: RefCell::new(None),
            show_preview: Cell::new(cfg.show_preview),
            preview_w: Cell::new(cfg.preview_width.clamp(160, 900) as i32),
            sidebar_w: Cell::new(cfg.sidebar_width.clamp(120, 400) as i32),
            dragging: Cell::new(false),
            scale: Cell::new(scale),
            palette: Cell::new(palette),
            gdi: RefCell::new(Gdi::new(scale, &palette)),
            selected_path: RefCell::new(None),
            menu_seq: Cell::new(0),
            menu_path: RefCell::new(String::new()),
            menu_entries: RefCell::new(None),
            menu_wait: Cell::new(None),
        });
        SW.with(|w| *w.borrow_mut() = Some(s.clone()));
        s.init_controls(&cfg);
        // Size for the monitor DPI (the creation size is in 96-DPI pixels).
        // SAFETY: resizing / centering our own window.
        unsafe {
            let (w, h) = ((cfg.width.max(600) as f32 * scale) as i32, (cfg.height.max(360) as f32 * scale) as i32);
            let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let wa = mi.rcWork;
            let (w, h) = (w.min(wa.right - wa.left), h.min(wa.bottom - wa.top));
            let (x, y) = ((wa.left + wa.right - w) / 2, (wa.top + wa.bottom - h) / 2);
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        s.layout();
        s.fit_columns(&cfg);
        Ok(s)
    }

    /// Give name / folder columns stored as 0 ("auto") the free width of the list.
    fn fit_columns(&self, cfg: &lr_settings::model::SearchWindowSettings) {
        let mut rc = RECT::default();
        // SAFETY: plain query.
        unsafe {
            let _ = GetClientRect(self.list, &mut rc);
        }
        let scroll = self.px(20.0);
        let fixed: i32 = [2usize, 3].iter().map(|&i| self.px(cfg.column_width(COLUMNS[i].0).max(40) as f32)).sum();
        let free = (rc.right - rc.left - fixed - scroll).max(self.px(200.0));
        for (i, share) in [(0usize, 0.42f32), (1, 0.58)] {
            if cfg.column_width(COLUMNS[i].0) == 0 {
                // SAFETY: plain list view update.
                unsafe {
                    SendMessageW(self.list, LVM_SETCOLUMNWIDTH, WPARAM(i), LPARAM((free as f32 * share) as isize));
                }
            }
        }
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.scale.get()).round() as i32
    }

    fn init_controls(&self, cfg: &lr_settings::model::SearchWindowSettings) {
        // SAFETY: configuring our own child controls.
        unsafe {
            let cue = wide("Search files and folders");
            SendMessageW(self.edit, EM_SETCUEBANNER, WPARAM(1), LPARAM(cue.as_ptr() as isize));
            let _ = SetWindowSubclass(self.edit, Some(edit_proc), 2, 0);
            let _ = SetWindowSubclass(self.list, Some(list_proc), 3, 0);
            let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_HEADERDRAGDROP;
            SendMessageW(self.list, LVM_SETEXTENDEDLISTVIEWSTYLE, WPARAM(ex as usize), LPARAM(ex as isize));
            // The system's small icon list (shared; LVS_SHAREIMAGELISTS keeps it alive).
            let mut sfi = SHFILEINFOW::default();
            let himl = SHGetFileInfoW(w!("C:\\"), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_SMALLICON);
            SendMessageW(self.list, LVM_SETIMAGELIST, WPARAM(LVSIL_SMALL as usize), LPARAM(himl as isize));
            self.himl.set(himl as isize);
            for (i, (id, title, right)) in COLUMNS.iter().enumerate() {
                let mut t = wide(title);
                let col = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT | LVCF_SUBITEM,
                    fmt: if *right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                    cx: self.px(cfg.column_width(id).max(40) as f32),
                    pszText: PWSTR(t.as_mut_ptr()),
                    iSubItem: i as i32,
                    ..Default::default()
                };
                SendMessageW(self.list, LVM_INSERTCOLUMNW, WPARAM(i), LPARAM(&col as *const _ as isize));
            }
        }
        self.fill_sidebar();
        self.apply_fonts();
    }

    fn apply_fonts(&self) {
        let g = self.gdi.borrow();
        let (ui, query) = (g.ui, g.query);
        drop(g);
        // SAFETY: WM_SETFONT on our own controls; fonts outlive them (kept in `gdi`).
        unsafe {
            SendMessageW(self.edit, WM_SETFONT, WPARAM(query.0 as usize), LPARAM(1));
            SendMessageW(self.list, WM_SETFONT, WPARAM(ui.0 as usize), LPARAM(1));
            SendMessageW(self.sidebar, WM_SETFONT, WPARAM(ui.0 as usize), LPARAM(1));
            SendMessageW(self.sidebar, LB_SETITEMHEIGHT, WPARAM(0), LPARAM(self.px(26.0) as isize));
        }
    }

    fn fill_sidebar(&self) {
        let settings = self.backend.app.settings.read().unwrap();
        let mut side = vec![Side::Header("TYPE"), Side::Type(None, "All".into())];
        for f in &settings.search_filters {
            side.push(Side::Type(Some(f.id.clone()), f.name.clone()));
        }
        side.push(Side::Header("DATE MODIFIED"));
        side.push(Side::Age(None, "Any time"));
        side.push(Side::Age(Some(1), "Last 24 hours"));
        side.push(Side::Age(Some(7), "Last 7 days"));
        side.push(Side::Age(Some(30), "Last 30 days"));
        side.push(Side::Age(Some(365), "Last year"));
        side.push(Side::Header("OPTIONS"));
        side.push(Side::LowPriority);
        side.push(Side::Preview);
        drop(settings);
        let n = side.len();
        *self.side.borrow_mut() = side;
        // SAFETY: owner-drawn list box items carry no strings.
        unsafe {
            SendMessageW(self.sidebar, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
            for _ in 0..n {
                let e = wide("");
                SendMessageW(self.sidebar, LB_ADDSTRING, WPARAM(0), LPARAM(e.as_ptr() as isize));
            }
        }
    }

    fn apply_theme(&self) {
        let p = palette_for(self.backend.app.settings.read().unwrap().appearance.theme);
        let dark = p.bg != crate::render::LIGHT.bg;
        self.palette.set(p);
        *self.gdi.borrow_mut() = Gdi::new(self.scale.get(), &p);
        self.apply_fonts();
        // SAFETY: theming our own windows.
        unsafe {
            let flag: BOOL = dark.into();
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &flag as *const _ as *const _, 4);
            let theme = if dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
            let _ = SetWindowTheme(self.list, theme, None);
            let _ = SetWindowTheme(self.sidebar, theme, None);
            let header = HWND(SendMessageW(self.list, LVM_GETHEADER, WPARAM(0), LPARAM(0)).0 as *mut _);
            let _ = SetWindowTheme(header, if dark { w!("DarkMode_ItemsView") } else { w!("ItemsView") }, None);
            SendMessageW(self.list, LVM_SETBKCOLOR, WPARAM(0), LPARAM(colorref(p.bg).0 as isize));
            SendMessageW(self.list, LVM_SETTEXTBKCOLOR, WPARAM(0), LPARAM(colorref(p.bg).0 as isize));
            SendMessageW(self.list, LVM_SETTEXTCOLOR, WPARAM(0), LPARAM(colorref(p.text).0 as isize));
            let _ = InvalidateRect(self.hwnd, None, true);
            let _ = InvalidateRect(self.list, None, true);
            let _ = InvalidateRect(self.sidebar, None, true);
            let _ = InvalidateRect(self.preview, None, true);
        }
    }

    // ------------------------------------------------------------ layout

    fn client(&self) -> RECT {
        let mut rc = RECT::default();
        // SAFETY: plain query.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        rc
    }

    fn input_rect(&self) -> RECT {
        let rc = self.client();
        let m = self.px(10.0);
        RECT { left: m, top: m, right: rc.right - m, bottom: m + self.px(38.0) }
    }

    fn body(&self) -> (i32, i32) {
        let rc = self.client();
        (self.input_rect().bottom + self.px(8.0), rc.bottom - self.px(26.0))
    }

    fn status_rect(&self) -> RECT {
        let rc = self.client();
        let m = self.px(12.0);
        RECT { left: m, top: rc.bottom - self.px(26.0), right: rc.right - m, bottom: rc.bottom }
    }

    /// x range of the splitter between the list and the preview pane.
    fn splitter(&self) -> Option<(i32, i32)> {
        if !self.show_preview.get() {
            return None;
        }
        let rc = self.client();
        let m = self.px(10.0);
        let right = rc.right - m - self.px(self.preview_w.get() as f32);
        Some((right - self.px(6.0), right))
    }

    fn layout(&self) {
        let rc = self.client();
        let m = self.px(10.0);
        let ir = self.input_rect();
        let (top, bottom) = self.body();
        let side_w = self.px(self.sidebar_w.get() as f32);
        let list_left = m + side_w + self.px(8.0);
        let list_right = self.splitter().map_or(rc.right - m, |(l, _)| l);
        let edit_h = self.px(24.0);
        // SAFETY: moving our own child windows.
        unsafe {
            let _ = MoveWindow(self.edit, ir.left + self.px(12.0), (ir.top + ir.bottom - edit_h) / 2, ir.right - ir.left - self.px(24.0), edit_h, true);
            let _ = MoveWindow(self.sidebar, m, top, side_w, bottom - top, true);
            let _ = MoveWindow(self.list, list_left, top, (list_right - list_left).max(10), bottom - top, true);
            if let Some((_, l)) = self.splitter() {
                let _ = MoveWindow(self.preview, l, top, rc.right - m - l, bottom - top, true);
                let _ = ShowWindow(self.preview, SW_SHOWNA);
            } else {
                let _ = ShowWindow(self.preview, SW_HIDE);
            }
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    // ------------------------------------------------------------ query

    fn query_text(&self) -> String {
        // SAFETY: buffer sized as passed.
        unsafe {
            let len = GetWindowTextLengthW(self.edit).max(0) as usize;
            let mut buf = vec![0u16; len + 1];
            let n = GetWindowTextW(self.edit, &mut buf);
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        }
    }

    fn set_query(&self, text: &str) {
        let t = WStr::new(text);
        // SAFETY: plain edit control updates (EN_CHANGE triggers the search).
        unsafe {
            let _ = SetWindowTextW(self.edit, t.pcwstr());
            let len = text.encode_utf16().count();
            SendMessageW(self.edit, EM_SETSEL, WPARAM(len), LPARAM(len as isize));
        }
    }

    /// Start a search for the current state. `keep_view` keeps the scroll
    /// position and the selected entry (re-sorts and live refreshes).
    fn request(&self, keep_view: bool) {
        self.query.borrow_mut().text = self.query_text();
        let g = self.generation.get() + 1;
        self.generation.set(g);
        self.backend.latest.store(g, Ordering::SeqCst);
        self.backend.cancel.store(true, Ordering::SeqCst);
        if !keep_view {
            *self.selected_path.borrow_mut() = None;
        }
        self.refreshing.set(keep_view && self.shown_generation.get() != 0);
        let q = self.query.borrow().clone();
        let _ = self.tx.send(Request { generation: g, query: q });
        self.invalidate_status();
    }

    fn take_results(&self, generation: u64) {
        let Some(reply) = self.backend.reply.lock().unwrap().take() else { return };
        if reply.generation != generation || generation != self.generation.get() {
            return;
        }
        let refresh = self.refreshing.replace(false);
        self.shown_generation.set(generation);
        self.elapsed.set(reply.ms);
        self.index_generation.set(reply.index_generation);
        if refresh && *self.ids.borrow() == reply.results.ids {
            // Nothing visible changed: leave the list alone (no repaint).
            self.invalidate_status();
            return;
        }
        let old_sel = self.selected_index();
        let keep_id = self.selected_id();
        let n = reply.results.ids.len();
        let new_sel = keep_id.and_then(|id| reply.results.ids.iter().position(|&x| x == id));
        let same_count = self.ids.borrow().len() == n;
        *self.ids.borrow_mut() = reply.results.ids;
        self.clear_rows();
        if refresh {
            // Sizes and icons are per entry: still valid for the entries that stayed.
            if self.meta.borrow().len() > 50_000 {
                self.meta.borrow_mut().clear();
                self.requested.borrow_mut().clear();
            }
        } else {
            self.meta.borrow_mut().clear();
            self.requested.borrow_mut().clear();
            self.backend.meta_generation.fetch_add(1, Ordering::SeqCst);
            self.backend.meta.lock().unwrap().clear();
        }
        // SAFETY: list view updates (may call back into us; no borrows held).
        unsafe {
            if !(refresh && same_count) {
                let flags = if refresh { LVSICF_NOSCROLL } else { 0 };
                SendMessageW(self.list, LVM_SETITEMCOUNT, WPARAM(n), LPARAM(flags as isize));
            }
            if refresh {
                // Selection follows its entry; untouched when it did not move.
                let sel = new_sel.map(|i| i as i32);
                if sel != old_sel {
                    self.select(sel, false);
                }
            } else {
                self.select((n > 0).then_some(0), true);
            }
            let _ = InvalidateRect(self.list, None, false);
        }
        self.update_title();
        self.invalidate_status();
    }

    fn update_title(&self) {
        let q = self.query.borrow().text.trim().to_string();
        let t = if q.is_empty() { "Search - listary-reimpl".to_string() } else { format!("{q} - Search - listary-reimpl") };
        if *self.title.borrow() == t {
            return;
        }
        let w = WStr::new(&t);
        *self.title.borrow_mut() = t;
        // SAFETY: our own window.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, w.pcwstr());
        }
    }

    fn invalidate_status(&self) {
        let r = self.status_rect();
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(self.hwnd, Some(&r), false);
        }
    }

    fn status_text(&self) -> String {
        let n = self.ids.borrow().len();
        let index = self.backend.app.index.status();
        let q = self.query.borrow();
        let sort = match q.sort {
            SortKey::Score => "",
            SortKey::Name => " · sorted by name",
            SortKey::Path => " · sorted by folder",
            SortKey::Modified => " · sorted by date",
        };
        if self.generation.get() != self.shown_generation.get() && !self.refreshing.get() {
            return format!("Searching…   ·   {index}");
        }
        if q.is_blank() {
            return format!("{index}   ·   F3 preview   ·   Enter open   ·   Ctrl+Enter show in folder");
        }
        // Fast searches refresh on their own (live_tick); slow ones wait for F5.
        let auto = self.backend.app.settings.read().unwrap().search_window.live_update && self.elapsed.get() < 150.0;
        let stale = if self.index_changed() && !auto { "   ·   index changed: F5 to refresh" } else { "" };
        format!("{} results{sort}   ·   {:.0} ms   ·   {index}{stale}", crate::portable::group_digits(n), self.elapsed.get())
    }

    // ------------------------------------------------------------ rows

    fn selected_index(&self) -> Option<i32> {
        // SAFETY: plain list view query.
        let i = unsafe { SendMessageW(self.list, LVM_GETNEXTITEM, WPARAM(usize::MAX), LPARAM(LVNI_SELECTED as isize)).0 } as i32;
        (i >= 0).then_some(i)
    }

    fn selected_id(&self) -> Option<EntryId> {
        let i = self.selected_index()?;
        self.ids.borrow().get(i as usize).copied()
    }

    /// Select row `i` (or nothing) and optionally scroll it into view.
    fn select(&self, i: Option<i32>, ensure_visible: bool) {
        // SAFETY: list view state updates.
        unsafe {
            let clear = LVITEMW { stateMask: SEL_FOCUS, state: LIST_VIEW_ITEM_STATE_FLAGS(0), ..Default::default() };
            SendMessageW(self.list, LVM_SETITEMSTATE, WPARAM(usize::MAX), LPARAM(&clear as *const _ as isize));
            if let Some(i) = i {
                let st = LVITEMW { stateMask: SEL_FOCUS, state: SEL_FOCUS, ..Default::default() };
                SendMessageW(self.list, LVM_SETITEMSTATE, WPARAM(i as usize), LPARAM(&st as *const _ as isize));
                if ensure_visible {
                    SendMessageW(self.list, LVM_ENSUREVISIBLE, WPARAM(i as usize), LPARAM(0));
                }
            }
        }
        self.schedule_preview();
    }

    fn generic_icon(&self, name: &str, is_dir: bool) -> i32 {
        let key = if is_dir {
            "<dir>".to_string()
        } else {
            match name.rsplit_once('.') {
                Some((_, ext)) => ext.to_ascii_lowercase(),
                None => String::new(),
            }
        };
        if let Some(&i) = self.ext_icons.borrow().get(&key) {
            return i;
        }
        let (q, attrs) = if is_dir { ("folder".to_string(), FILE_ATTRIBUTE_DIRECTORY) } else { (format!("x.{key}"), FILE_ATTRIBUTE_NORMAL) };
        let i = icon_index(&q, attrs, SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES).unwrap_or(0);
        self.ext_icons.borrow_mut().insert(key, i);
        i
    }

    /// Row `i`, rendered from the index (cached per result set).
    fn row(&self, i: i32) -> Option<Row> {
        if let Some(r) = self.rows.borrow().get(&i) {
            return Some(r.clone());
        }
        let id = *self.ids.borrow().get(i as usize)?;
        let t_row = perf::on().then(Instant::now);
        let row = {
            // A writer (index update) may hold the lock briefly: try again on the next paint.
            let Ok(t) = self.backend.app.index.files.try_read() else {
                // SAFETY: one-shot timer on our window.
                unsafe {
                    let _ = SetTimer(self.hwnd, TIMER_REPAINT, 50, None);
                }
                return None;
            };
            if !t.is_live(id) {
                return Some(Row { id, name: wide("(deleted)"), folder: Vec::new(), modified: Vec::new(), path: String::new(), is_dir: false, icon: 0, own_icon: false });
            }
            let name = t.name(id).to_string();
            let is_dir = t.is_dir(id);
            let folder = t.parent_path(id);
            let mtime = t.mtime(id);
            let path = t.path(id);
            drop(t);
            let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
            Row {
                id,
                icon: self.generic_icon(&name, is_dir),
                own_icon: !is_dir && OWN_ICON.contains(&ext.as_str()),
                name: name.encode_utf16().collect(),
                folder: folder.encode_utf16().collect(),
                modified: format_time(mtime as u64).encode_utf16().collect(),
                path,
                is_dir,
            }
        };
        if let Some(t) = t_row {
            perf::add(&perf::ROW_MISS, 1);
            perf::add(&perf::ROW_NS, t.elapsed().as_nanos() as u64);
        }
        if self.rows.borrow().len() > 4096 {
            self.clear_rows();
        }
        self.rows.borrow_mut().insert(i, row.clone());
        Some(row)
    }

    fn clear_rows(&self) {
        self.rows.borrow_mut().clear();
        self.fitted.borrow_mut().clear();
    }

    /// A column title in the theme's colours (the themed header stays light
    /// under a dark theme): hover tint, title, sort arrow, divider.
    fn draw_header_item(&self, header: HWND, cd: &NMCUSTOMDRAW) {
        let p = self.palette.get();
        let i = cd.dwItemSpec;
        let rc = cd.rc;
        // SAFETY: header queries and GDI drawing on the header's DC.
        unsafe {
            let hot = cd.uItemState.0 & (CDIS_HOT.0 | CDIS_SELECTED.0) != 0;
            fill(cd.hdc, &rc, if hot { blend(p.selected, p.bg, 0.45) } else { p.bg });
            fill(cd.hdc, &RECT { left: rc.right - 1, top: rc.top + self.px(6.0), right: rc.right, bottom: rc.bottom - self.px(6.0) }, p.border);
            let mut item = HDITEMW { mask: HDI_FORMAT, ..Default::default() };
            SendMessageW(header, HDM_GETITEMW, WPARAM(i), LPARAM(&mut item as *mut _ as isize));
            let Some((_, title, right)) = COLUMNS.get(i) else { return };
            SetBkMode(cd.hdc, TRANSPARENT);
            SetTextColor(cd.hdc, colorref(p.text));
            let pad = self.px(8.0);
            let mut t: Vec<u16> = title.encode_utf16().collect();
            let mut r = RECT { left: rc.left + pad, top: rc.top, right: rc.right - pad, bottom: rc.bottom };
            DrawTextW(cd.hdc, &mut t, &mut r, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX | if *right { DT_RIGHT } else { DT_LEFT });
            // Sort arrow, centred at the top like Explorer's.
            let arrow = if item.fmt.0 & HDF_SORTUP.0 != 0 {
                Some(0x02C4u16)
            } else if item.fmt.0 & HDF_SORTDOWN.0 != 0 {
                Some(0x02C5u16)
            } else {
                None
            };
            if let Some(a) = arrow {
                SetTextColor(cd.hdc, colorref(p.subtext));
                let mut t = [a];
                let mut r = RECT { left: rc.left, top: rc.top - self.px(5.0), right: rc.right, bottom: rc.top + self.px(9.0) };
                DrawTextW(cd.hdc, &mut t, &mut r, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX | DT_NOCLIP);
            }
        }
    }

    /// Draw row `i` ourselves (`NM_CUSTOMDRAW`): the list view's own
    /// drawing costs ~1.5 ms a row in GDI (themed backgrounds, measuring
    /// and ellipsis per cell on every paint), which made dragging the
    /// scroll bar stick. One fill, one icon and one `ExtTextOutW` per cell,
    /// with texts cut to the column width once and kept.
    fn draw_row(&self, hdc: HDC, i: i32) -> bool {
        let Some(row) = self.row(i) else { return false };
        let p = self.palette.get();
        // SAFETY: plain list view queries; GDI drawing on the DC the list
        // view hands us for this item.
        unsafe {
            let mut bounds = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
            if SendMessageW(self.list, LVM_GETITEMRECT, WPARAM(i as usize), LPARAM(&mut bounds as *mut _ as isize)).0 == 0 {
                return false;
            }
            let state = SendMessageW(self.list, LVM_GETITEMSTATE, WPARAM(i as usize), LPARAM(LVIS_SELECTED.0 as isize)).0 as u32;
            let selected = state & LVIS_SELECTED.0 != 0;
            let hot = SendMessageW(self.list, LVM_GETHOTITEM, WPARAM(0), LPARAM(0)).0 as i32 == i;
            let focused = GetFocus() == self.list;
            let fill = if selected {
                if focused { p.selected } else { blend(p.selected, p.bg, 0.55) }
            } else if hot {
                blend(p.selected, p.bg, 0.45)
            } else {
                p.bg
            };
            let old_brush = SelectObject(hdc, GetStockObject(DC_BRUSH));
            SetDCBrushColor(hdc, colorref(fill));
            let _ = PatBlt(hdc, bounds.left, bounds.top, bounds.right - bounds.left, bounds.bottom - bounds.top, PATCOPY);
            SelectObject(hdc, old_brush);
            // Icon.
            let mut ir = RECT { top: 0, left: LVIR_ICON as i32, ..Default::default() };
            SendMessageW(self.list, LVM_GETSUBITEMRECT, WPARAM(i as usize), LPARAM(&mut ir as *mut _ as isize));
            let icon = if row.own_icon { self.meta.borrow().get(&row.id).and_then(|m| m.icon).unwrap_or(row.icon) } else { row.icon };
            let himl = HIMAGELIST(self.himl.get());
            let (mut iw, mut ih) = (0, 0);
            let _ = ImageList_GetIconSize(himl, Some(&mut iw), Some(&mut ih));
            let _ = ImageList_Draw(himl, icon, hdc, ir.left + (ir.right - ir.left - iw) / 2, ir.top + (ir.bottom - ir.top - ih) / 2, ILD_TRANSPARENT);
            // Texts.
            SetBkMode(hdc, TRANSPARENT);
            let mut tm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(hdc, &mut tm);
            let pad = self.px(6.0);
            for col in 0..COLUMNS.len() as i32 {
                let size_text: Vec<u16>;
                let mut r = RECT { top: col, left: LVIR_LABEL as i32, ..Default::default() };
                SendMessageW(self.list, LVM_GETSUBITEMRECT, WPARAM(i as usize), LPARAM(&mut r as *mut _ as isize));
                let avail = r.right - r.left - 2 * pad;
                if avail <= 0 || r.right < bounds.left || r.left > bounds.right {
                    continue;
                }
                let text: &[u16] = match col {
                    0 => &row.name,
                    1 => &row.folder,
                    2 => &row.modified,
                    _ => {
                        size_text = match self.meta.borrow().get(&row.id).and_then(|m| m.size) {
                            Some(sz) => size_label(sz, self.meta.borrow().get(&row.id).is_some_and(|m| m.partial)).encode_utf16().collect(),
                            _ => Vec::new(),
                        };
                        &size_text
                    }
                };
                if text.is_empty() {
                    continue;
                }
                // The size changes when it arrives: measured each time (short).
                let fit = if col == 3 {
                    fit_text(hdc, text, avail)
                } else {
                    let cached = self.fitted.borrow().get(&(i, col)).filter(|f| f.avail == avail).cloned();
                    match cached {
                        Some(f) => f,
                        None => {
                            let f = if col == 1 { fit_path(hdc, text, avail) } else { fit_text(hdc, text, avail) };
                            self.fitted.borrow_mut().insert((i, col), f.clone());
                            f
                        }
                    }
                };
                SetTextColor(hdc, colorref(if col == 0 || row.path.is_empty() { p.text } else { p.subtext }));
                let x = if COLUMNS[col as usize].2 { r.right - pad - fit.width } else { r.left + pad };
                let y = r.top + (r.bottom - r.top - tm.tmHeight) / 2;
                let clip = RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
                let _ = ExtTextOutW(hdc, x, y, ETO_CLIPPED, Some(&clip), PCWSTR(fit.text.as_ptr()), fit.text.len() as u32, None);
            }
        }
        true
    }

    /// Queue sizes / own icons for rows `from..=to`.
    fn request_meta(&self, from: i32, to: i32) {
        {
            let mut req = self.requested.borrow_mut();
            for id in self.backend.skipped.lock().unwrap().drain(..) {
                req.remove(&id);
            }
        }
        {
            let ids = self.ids.borrow();
            let lo = from.max(0) as usize;
            let hi = ((to.min(from + 400)).max(-1) + 1).max(0) as usize;
            *self.backend.in_view.lock().unwrap() = ids.get(lo..hi.min(ids.len())).map(|v| v.iter().copied().collect()).unwrap_or_default();
        }
        let mut jobs = Vec::new();
        for i in from.max(0)..=to.min(from + 400) {
            let Some(r) = self.row(i) else { continue };
            if r.path.is_empty() || self.meta.borrow().contains_key(&r.id) || !self.requested.borrow_mut().insert(r.id) {
                continue;
            }
            if r.is_dir {
                let _ = self.folder_tx.send(FolderJob { generation: self.backend.meta_generation.load(Ordering::SeqCst), id: r.id, path: r.path.clone() });
                if !r.own_icon {
                    continue;
                }
            }
            jobs.push((r.id, r.path, r.is_dir, r.own_icon));
        }
        if !jobs.is_empty() {
            let _ = self.meta_tx.send(MetaJob::Rows { generation: self.backend.meta_generation.load(Ordering::SeqCst), rows: jobs });
        }
    }

    fn take_meta(&self, generation: u64) {
        if generation != self.backend.meta_generation.load(Ordering::SeqCst) {
            return;
        }
        if perf::on() {
            perf::add(&perf::META, 1);
        }
        let got: Vec<(EntryId, Meta)> = std::mem::take(&mut *self.backend.meta.lock().unwrap());
        {
            let mut m = self.meta.borrow_mut();
            for (id, meta) in got {
                let e = m.entry(id).or_default();
                if meta.size.is_some() {
                    e.size = meta.size;
                    e.partial = meta.partial;
                }
                if meta.icon.is_some() {
                    e.icon = meta.icon;
                }
            }
        }
        // SAFETY: our own control.
        unsafe {
            let _ = InvalidateRect(self.list, None, false);
        }
    }

    fn fill_dispinfo(&self, info: &mut NMLVDISPINFOW) {
        let t = perf::on().then(Instant::now);
        self.fill_dispinfo_(info);
        if let Some(t) = t {
            perf::add(&perf::DISPINFO, 1);
            perf::add(&perf::DISPINFO_NS, t.elapsed().as_nanos() as u64);
        }
    }

    fn fill_dispinfo_(&self, info: &mut NMLVDISPINFOW) {
        let item = &mut info.item;
        let Some(row) = self.row(item.iItem) else { return };
        if (item.mask & LVIF_TEXT).0 != 0 && !item.pszText.is_null() && item.cchTextMax > 0 {
            let size_text;
            let text: &[u16] = match item.iSubItem {
                0 => &row.name,
                1 => &row.folder,
                2 => &row.modified,
                _ => {
                    size_text = match self.meta.borrow().get(&row.id).and_then(|m| m.size) {
                        Some(s) => size_label(s, self.meta.borrow().get(&row.id).is_some_and(|m| m.partial)).encode_utf16().collect(),
                        _ => Vec::new(),
                    };
                    &size_text
                }
            };
            let n = text.len().min(item.cchTextMax as usize - 1);
            // SAFETY: the list view provides cchTextMax u16 of space.
            unsafe {
                std::ptr::copy_nonoverlapping(text.as_ptr(), item.pszText.0, n);
                *item.pszText.0.add(n) = 0;
            }
        }
        if (item.mask & LVIF_IMAGE).0 != 0 && item.iSubItem == 0 {
            item.iImage = if row.own_icon { self.meta.borrow().get(&row.id).and_then(|m| m.icon).unwrap_or(row.icon) } else { row.icon };
        }
    }

    // ------------------------------------------------------------ preview

    fn schedule_preview(&self) {
        // SAFETY: timers on our own window.
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_PREVIEW, 90, None);
            // Read the row's context menu once the selection rests.
            let _ = SetTimer(self.hwnd, TIMER_MENU, 400, None);
        }
    }

    fn load_preview(&self) {
        // SAFETY: timer on our own window.
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_PREVIEW);
        }
        let row = self.selected_index().and_then(|i| self.row(i));
        *self.selected_path.borrow_mut() = row.as_ref().map(|r| r.path.clone());
        if !self.show_preview.get() {
            return;
        }
        let Some(row) = row.filter(|r| !r.path.is_empty()) else {
            *self.preview_data.borrow_mut() = None;
            self.invalidate_preview();
            return;
        };
        if self.preview_data.borrow().as_ref().is_some_and(|p| p.path == row.path) {
            return;
        }
        let seq = self.backend.preview_seq.fetch_add(1, Ordering::SeqCst) + 1;
        // Text right away; thumbnail and details once loaded.
        *self.preview_data.borrow_mut() = Some(PreviewData {
            seq,
            path: row.path.clone(),
            bitmap: HBITMAP::default(),
            alpha: false,
            size: None,
            created: None,
            modified: None,
            type_name: String::new(),
            is_dir: row.is_dir,
            loaded: false,
        });
        self.invalidate_preview();
        let px = self.px(self.preview_w.get() as f32 - 32.0).clamp(48, 512);
        let _ = self.meta_tx.send(MetaJob::Preview { seq, path: row.path, px });
    }

    fn take_preview(&self, seq: u64) {
        let Some(data) = self.backend.preview.lock().unwrap().take() else { return };
        if data.seq != seq || seq != self.backend.preview_seq.load(Ordering::SeqCst) {
            return;
        }
        *self.preview_data.borrow_mut() = Some(data);
        self.invalidate_preview();
    }

    fn invalidate_preview(&self) {
        // SAFETY: our own control.
        unsafe {
            let _ = InvalidateRect(self.preview, None, false);
        }
    }

    fn toggle_preview(&self) {
        self.show_preview.set(!self.show_preview.get());
        if !self.show_preview.get() {
            *self.preview_data.borrow_mut() = None;
        }
        self.layout();
        self.load_preview();
        // SAFETY: our own control.
        unsafe {
            let _ = InvalidateRect(self.sidebar, None, false);
        }
    }

    fn paint_preview(&self, hdc: HDC, rc: RECT) {
        let p = self.palette.get();
        let g = self.gdi.borrow();
        // SAFETY: drawing into the paint DC handed to us.
        unsafe {
            FillRect(hdc, &rc, g.input);
            SetBkMode(hdc, TRANSPARENT);
            let data = self.preview_data.borrow();
            let Some(d) = data.as_ref() else {
                SelectObject(hdc, g.ui);
                SetTextColor(hdc, colorref(p.subtext));
                let mut r = rc;
                let mut t = wide("No selection");
                t.pop();
                DrawTextW(hdc, &mut t, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                return;
            };
            let m = self.px(14.0);
            let inner_w = rc.right - rc.left - 2 * m;
            let thumb_h = inner_w.min(self.px(220.0));
            let mut y = rc.top + m;
            if !d.bitmap.is_invalid() {
                let mut bm = BITMAP::default();
                GetObjectW(d.bitmap, std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
                let (bw, bh) = (bm.bmWidth.max(1), bm.bmHeight.abs().max(1));
                let k = (inner_w as f32 / bw as f32).min(thumb_h as f32 / bh as f32).min(1.0);
                let (w, h) = ((bw as f32 * k) as i32, (bh as f32 * k) as i32);
                let x = rc.left + m + (inner_w - w) / 2;
                let ty = y + (thumb_h - h) / 2;
                let mem = CreateCompatibleDC(hdc);
                let old = SelectObject(mem, d.bitmap);
                SetStretchBltMode(hdc, HALFTONE);
                if d.alpha {
                    let bf = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
                    let _ = AlphaBlend(hdc, x, ty, w, h, mem, 0, 0, bw, bh, bf);
                } else {
                    let _ = StretchBlt(hdc, x, ty, w, h, mem, 0, 0, bw, bh, SRCCOPY);
                }
                SelectObject(mem, old);
                let _ = DeleteDC(mem);
            }
            y += thumb_h + m;
            let name = std::path::Path::new(&d.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| d.path.clone());
            let draw = |text: &str, font: HFONT, color: u32, y: &mut i32, flags: DRAW_TEXT_FORMAT| {
                SelectObject(hdc, font);
                SetTextColor(hdc, colorref(color));
                let mut t: Vec<u16> = text.encode_utf16().collect();
                let mut r = RECT { left: rc.left + m, top: *y, right: rc.right - m, bottom: rc.bottom - m };
                let h = DrawTextW(hdc, &mut t, &mut r, flags | DT_NOPREFIX);
                *y += h;
            };
            draw(&name, g.title, p.text, &mut y, DT_WORDBREAK | DT_EDITCONTROL);
            y += self.px(10.0);
            let field = |label: &str, value: &str, y: &mut i32| {
                if value.is_empty() {
                    return;
                }
                draw(label, g.bold, p.subtext, y, DT_SINGLELINE);
                *y += self.px(2.0);
                draw(value, g.ui, p.text, y, DT_WORDBREAK | DT_EDITCONTROL);
                *y += self.px(8.0);
            };
            let folder = std::path::Path::new(&d.path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            field("Folder", &folder, &mut y);
            if d.loaded {
                field("Type", if d.is_dir && d.type_name.is_empty() { "File folder" } else { &d.type_name }, &mut y);
                if let Some(s) = d.size {
                    let exact = format!("{} ({} bytes)", format_size(s), crate::portable::group_digits(s as usize));
                    field("Size", &exact, &mut y);
                }
                if let Some(t) = d.modified {
                    field("Modified", &format_time(t), &mut y);
                }
                if let Some(t) = d.created {
                    field("Created", &format_time(t), &mut y);
                }
            }
        }
    }

    // ------------------------------------------------------------ actions

    fn open_selected(&self, how: How) {
        let Some(i) = self.selected_index().or_else(|| (!self.ids.borrow().is_empty()).then_some(0)) else { return };
        self.open_row(i, how);
    }

    fn open_row(&self, i: i32, how: How) {
        let Some(row) = self.row(i).filter(|r| !r.path.is_empty()) else { return };
        let now = crate::portable::now();
        {
            let app = &self.backend.app;
            let mut h = app.history.lock().unwrap();
            h.record_open(&row.path, row.is_dir, now);
            h.record_pick(self.query.borrow().text.trim(), &row.path, now);
            let _ = app.store.save_history(&h);
        }
        match how {
            How::Open => {
                actions::open(self.hwnd, &row.path, "", false);
            }
            How::Admin => {
                actions::open(self.hwnd, &row.path, "", true);
            }
            How::Reveal => {
                actions::reveal(&row.path);
            }
            How::Copy => {
                actions::copy_to_clipboard(self.hwnd, &row.path);
            }
        }
    }

    /// Ask `shellmenu` for the context menu of `path` (unless already there).
    fn request_menu(&self, path: &str) {
        if *self.menu_path.borrow() == path {
            return;
        }
        let seq = crate::shellmenu::next_seq();
        self.menu_seq.set(seq);
        *self.menu_path.borrow_mut() = path.to_string();
        *self.menu_entries.borrow_mut() = None;
        crate::shellmenu::load(seq, path, self.hwnd, WM_SW_SHELLMENU);
    }

    fn prefetch_menu(&self) {
        // SAFETY: one-shot timer on our own window.
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_MENU);
        }
        if let Some(row) = self.selected_index().and_then(|i| self.row(i)).filter(|r| !r.path.is_empty()) {
            self.request_menu(&row.path);
        }
    }

    fn take_menu(&self, seq: u64) {
        if seq != self.menu_seq.get() {
            return;
        }
        if let Some(entries) = crate::shellmenu::take(seq) {
            *self.menu_entries.borrow_mut() = Some(entries);
            if let Some(pt) = self.menu_wait.take() {
                // SAFETY: restore the normal cursor.
                unsafe {
                    let _ = SetCursor(LoadCursorW(None, IDC_ARROW).unwrap_or_default());
                }
                self.show_menu(pt);
            }
        }
    }

    /// Right click / Apps key: our actions first, then the Explorer menu
    /// (the reference's search-window menu). The Explorer part is read on
    /// the shell-menu thread; when it is not ready yet the menu opens as
    /// soon as it is.
    fn context_menu(&self, screen: Option<POINT>) {
        let Some(i) = self.selected_index() else { return };
        let Some(row) = self.row(i).filter(|r| !r.path.is_empty()) else { return };
        let pt = screen.unwrap_or_else(|| {
            let mut r = RECT { left: LVIR_LABEL as i32, ..Default::default() };
            // SAFETY: plain list view query + coordinate conversion.
            unsafe {
                SendMessageW(self.list, LVM_GETITEMRECT, WPARAM(i as usize), LPARAM(&mut r as *mut _ as isize));
                let mut pt = POINT { x: r.left + self.px(24.0), y: r.bottom };
                let _ = ClientToScreen(self.list, &mut pt);
                pt
            }
        });
        self.request_menu(&row.path);
        if self.menu_entries.borrow().is_some() {
            self.show_menu(pt);
        } else {
            self.menu_wait.set(Some(pt));
            // SAFETY: busy-but-responsive cursor while the menu is read.
            unsafe {
                let _ = SetCursor(LoadCursorW(None, IDC_APPSTARTING).unwrap_or_default());
            }
        }
    }

    fn show_menu(&self, pt: POINT) {
        let path = self.menu_path.borrow().clone();
        let entries = self.menu_entries.borrow().clone().unwrap_or_default();
        let is_dir = std::path::Path::new(&path).is_dir();
        let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
        let target = crate::items::Item::path_item(if is_dir { crate::items::Kind::Folder } else { crate::items::Kind::File }, &name, &path);
        let ours: Vec<crate::items::Item> = {
            let settings = self.backend.app.settings.read().unwrap();
            crate::items::action_items(&target, &settings, Some(&[]), "")
        };
        const SHELL_ID: usize = 1000;
        // SAFETY: menus created, tracked and destroyed here.
        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            for (k, a) in ours.iter().enumerate() {
                let w = WStr::new(&a.title);
                let _ = AppendMenuW(menu, MF_STRING, k + 1, w.pcwstr());
            }
            if !entries.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            }
            // Rebuild submenus from "Parent › Child" titles.
            let mut subs: Vec<(String, HMENU)> = Vec::new();
            for (k, (title, _)) in entries.iter().enumerate() {
                let parts: Vec<&str> = title.split(" \u{203A} ").collect();
                let mut parent = menu;
                let mut prefix = String::new();
                for part in &parts[..parts.len() - 1] {
                    prefix.push_str(part);
                    prefix.push('\u{1F}');
                    parent = match subs.iter().find(|(p, _)| *p == prefix) {
                        Some((_, h)) => *h,
                        None => {
                            let Ok(sub) = CreatePopupMenu() else { break };
                            let w = WStr::new(part);
                            let _ = AppendMenuW(parent, MF_POPUP, sub.0 as usize, w.pcwstr());
                            subs.push((prefix.clone(), sub));
                            sub
                        }
                    };
                }
                let w = WStr::new(parts[parts.len() - 1]);
                let _ = AppendMenuW(parent, MF_STRING, SHELL_ID + k, w.pcwstr());
            }
            let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, self.hwnd, None).0 as usize;
            let _ = DestroyMenu(menu); // also destroys the submenus
            cmd
        };
        if (1..=ours.len()).contains(&cmd) {
            if let Some(id) = ours[cmd - 1].builtin.as_deref().and_then(crate::items::ActionId::decode) {
                crate::app::run_action(self.hwnd, &target, id, 0, &self.backend.app);
            }
        } else if cmd >= SHELL_ID {
            if let Some((_, shell_cmd)) = entries.get(cmd - SHELL_ID) {
                crate::shellmenu::invoke(self.menu_seq.get(), *shell_cmd, self.hwnd);
            }
        }
    }

    fn sort_by_column(&self, col: i32) {
        let key = match col {
            0 => SortKey::Name,
            1 => SortKey::Path,
            2 => SortKey::Modified,
            _ => return, // sizes are not indexed: not sortable
        };
        {
            let mut q = self.query.borrow_mut();
            let default_desc = key == SortKey::Modified;
            // Cycle: default direction → reversed → back to relevance.
            if q.sort != key {
                q.sort = key;
                q.descending = default_desc;
            } else if q.descending == default_desc {
                q.descending = !default_desc;
            } else {
                q.sort = SortKey::Score;
                q.descending = true;
            }
        }
        self.update_sort_arrows();
        self.request(true);
    }

    fn update_sort_arrows(&self) {
        let q = self.query.borrow().clone();
        let active = match q.sort {
            SortKey::Name => Some(0),
            SortKey::Path => Some(1),
            SortKey::Modified => Some(2),
            SortKey::Score => None,
        };
        // SAFETY: header item format updates on our own list view.
        unsafe {
            let header = HWND(SendMessageW(self.list, LVM_GETHEADER, WPARAM(0), LPARAM(0)).0 as *mut _);
            for i in 0..COLUMNS.len() {
                let mut item = HDITEMW { mask: HDI_FORMAT, ..Default::default() };
                SendMessageW(header, HDM_GETITEMW, WPARAM(i), LPARAM(&mut item as *mut _ as isize));
                item.fmt = HEADER_CONTROL_FORMAT_FLAGS(item.fmt.0 & !(HDF_SORTUP.0 | HDF_SORTDOWN.0));
                if active == Some(i) {
                    item.fmt = HEADER_CONTROL_FORMAT_FLAGS(item.fmt.0 | if q.descending { HDF_SORTDOWN.0 } else { HDF_SORTUP.0 });
                }
                SendMessageW(header, HDM_SETITEMW, WPARAM(i), LPARAM(&item as *const _ as isize));
            }
        }
    }

    fn on_sidebar_click(&self) {
        // SAFETY: plain list box query / reset.
        let i = unsafe { SendMessageW(self.sidebar, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
        unsafe {
            SendMessageW(self.sidebar, LB_SETCURSEL, WPARAM(usize::MAX), LPARAM(0));
        }
        let Some(entry) = self.side.borrow().get(i as usize).cloned() else { return };
        match entry {
            Side::Header(_) => return,
            Side::Type(id, _) => self.query.borrow_mut().filter = id,
            Side::Age(days, _) => self.query.borrow_mut().modified_days = days,
            Side::LowPriority => {
                let mut q = self.query.borrow_mut();
                q.include_low_priority = !q.include_low_priority;
            }
            Side::Preview => {
                self.toggle_preview();
                return;
            }
        }
        // SAFETY: our own control.
        unsafe {
            let _ = InvalidateRect(self.sidebar, None, false);
        }
        self.request(false);
    }

    fn draw_sidebar_item(&self, dis: &DRAWITEMSTRUCT) {
        let p = self.palette.get();
        let g = self.gdi.borrow();
        let side = self.side.borrow();
        let Some(entry) = side.get(dis.itemID as usize) else { return };
        let q = self.query.borrow();
        let (text, active, header) = match entry {
            Side::Header(h) => (h.to_string(), false, true),
            Side::Type(id, name) => (name.clone(), q.filter == *id, false),
            Side::Age(days, name) => (name.to_string(), q.modified_days == *days, false),
            Side::LowPriority => ("Low-priority files".to_string(), false, false),
            Side::Preview => ("Preview pane (F3)".to_string(), false, false),
        };
        let check = match entry {
            Side::LowPriority => Some(q.include_low_priority),
            Side::Preview => Some(self.show_preview.get()),
            _ => None,
        };
        let rc = dis.rcItem;
        // SAFETY: drawing into the DC handed to us by WM_DRAWITEM.
        unsafe {
            FillRect(dis.hDC, &rc, g.side);
            if active {
                let sel = CreateSolidBrush(colorref(p.selected));
                let r = RECT { left: rc.left + self.px(2.0), top: rc.top + self.px(1.0), right: rc.right - self.px(4.0), bottom: rc.bottom - self.px(1.0) };
                let pen = CreatePen(PS_NULL, 0, COLORREF(0));
                let op = SelectObject(dis.hDC, pen);
                let ob = SelectObject(dis.hDC, sel);
                let _ = RoundRect(dis.hDC, r.left, r.top, r.right, r.bottom, self.px(8.0), self.px(8.0));
                SelectObject(dis.hDC, op);
                SelectObject(dis.hDC, ob);
                let _ = DeleteObject(pen);
                let _ = DeleteObject(sel);
            }
            SetBkMode(dis.hDC, TRANSPARENT);
            SelectObject(dis.hDC, if header || active { g.bold } else { g.ui });
            SetTextColor(dis.hDC, colorref(if header { p.subtext } else if active { p.accent } else { p.text }));
            let mut left = rc.left + self.px(if header { 6.0 } else { 12.0 });
            if let Some(on) = check {
                // A small rounded box, filled with the accent colour and ticked when on.
                let size = self.px(14.0);
                let top = (rc.top + rc.bottom - size) / 2;
                let pen = CreatePen(PS_SOLID, self.px(1.0).max(1), colorref(if on { p.accent } else { p.subtext }));
                let brush = CreateSolidBrush(colorref(if on { p.accent } else { p.bg }));
                let op = SelectObject(dis.hDC, pen);
                let ob = SelectObject(dis.hDC, brush);
                let _ = RoundRect(dis.hDC, left, top, left + size, top + size, self.px(4.0), self.px(4.0));
                SelectObject(dis.hDC, op);
                SelectObject(dis.hDC, ob);
                let _ = DeleteObject(pen);
                let _ = DeleteObject(brush);
                if on {
                    let tick = CreatePen(PS_SOLID, self.px(2.0).max(1), colorref(p.bg));
                    let op = SelectObject(dis.hDC, tick);
                    let pts = [
                        POINT { x: left + size * 3 / 14, y: top + size * 7 / 14 },
                        POINT { x: left + size * 6 / 14, y: top + size * 10 / 14 },
                        POINT { x: left + size * 11 / 14, y: top + size * 4 / 14 },
                    ];
                    let _ = Polyline(dis.hDC, &pts);
                    SelectObject(dis.hDC, op);
                    let _ = DeleteObject(tick);
                }
                left += size + self.px(8.0);
            }
            let mut r = RECT { left, top: rc.top + if header { self.px(4.0) } else { 0 }, right: rc.right - self.px(4.0), bottom: rc.bottom };
            let mut t: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(dis.hDC, &mut t, &mut r, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
        }
    }

    fn paint(&self) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: paired with EndPaint below; GDI drawing into a back buffer
        // (children are clipped out: WS_CLIPCHILDREN), then one blit.
        unsafe {
            let screen = BeginPaint(self.hwnd, &mut ps);
            let rc = self.client();
            let hdc = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, rc.right.max(1), rc.bottom.max(1));
            let old_bmp = SelectObject(hdc, bmp);
            let p = self.palette.get();
            let g = self.gdi.borrow();
            FillRect(hdc, &rc, g.bg);
            // Query box.
            let ir = self.input_rect();
            let pen = CreatePen(PS_SOLID, self.px(1.0).max(1), colorref(p.border));
            let op = SelectObject(hdc, pen);
            let ob = SelectObject(hdc, g.input);
            let _ = RoundRect(hdc, ir.left, ir.top, ir.right, ir.bottom, self.px(10.0), self.px(10.0));
            SelectObject(hdc, op);
            SelectObject(hdc, ob);
            let _ = DeleteObject(pen);
            // Status line.
            SetBkMode(hdc, TRANSPARENT);
            SelectObject(hdc, g.ui);
            SetTextColor(hdc, colorref(p.subtext));
            let mut sr = self.status_rect();
            let mut t: Vec<u16> = self.status_text().encode_utf16().collect();
            DrawTextW(hdc, &mut t, &mut sr, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
            let u = ps.rcPaint;
            let _ = BitBlt(screen, u.left, u.top, u.right - u.left, u.bottom - u.top, hdc, u.left, u.top, SRCCOPY);
            SelectObject(hdc, old_bmp);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(hdc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn save_settings(&self) {
        let scale = self.scale.get();
        let mut rc = RECT::default();
        // SAFETY: plain queries.
        let placement_ok = unsafe { !IsIconic(self.hwnd).as_bool() && !IsZoomed(self.hwnd).as_bool() && GetWindowRect(self.hwnd, &mut rc).is_ok() };
        let widths: Vec<i32> = (0..COLUMNS.len())
            // SAFETY: plain list view query.
            .map(|i| unsafe { SendMessageW(self.list, LVM_GETCOLUMNWIDTH, WPARAM(i), LPARAM(0)).0 as i32 })
            .collect();
        let app = &self.backend.app;
        let mut s = app.settings.write().unwrap();
        let w = &mut s.search_window;
        if placement_ok {
            w.width = ((rc.right - rc.left) as f32 / scale) as u32;
            w.height = ((rc.bottom - rc.top) as f32 / scale) as u32;
        }
        w.show_preview = self.show_preview.get();
        w.preview_width = self.preview_w.get() as u32;
        w.sidebar_width = self.sidebar_w.get() as u32;
        w.columns = COLUMNS
            .iter()
            .zip(widths)
            .map(|((id, ..), px)| lr_settings::model::ColumnSetting { id: id.to_string(), width: ((px as f32 / scale) as u32).max(30) })
            .collect();
        let snapshot = s.clone();
        drop(s);
        let _ = app.store.save_settings(&snapshot);
    }

    /// Hide (the window object stays; results are dropped to free memory).
    fn close(&self) {
        self.save_settings();
        self.backend.cancel.store(true, Ordering::SeqCst);
        // SAFETY: our own window / controls.
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_LIVE);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            SendMessageW(self.list, LVM_SETITEMCOUNT, WPARAM(0), LPARAM(0));
        }
        *self.ids.borrow_mut() = Vec::new();
        self.clear_rows();
        self.meta.borrow_mut().clear();
        *self.preview_data.borrow_mut() = None;
    }

    /// Keep the results current while the index changes, cheaply: only for
    /// the foreground window and only when the last search was fast;
    /// otherwise the status line offers F5.
    fn live_tick(&self) {
        let live = self.backend.app.settings.read().unwrap().search_window.live_update;
        // SAFETY: plain queries.
        let foreground = unsafe { GetForegroundWindow() == self.hwnd && !IsIconic(self.hwnd).as_bool() };
        let idle = self.generation.get() == self.shown_generation.get();
        if live && foreground && idle && self.index_changed() && !self.query.borrow().is_blank() && self.elapsed.get() < 150.0 {
            self.request(true);
        }
        self.invalidate_status();
    }

    fn index_changed(&self) -> bool {
        self.shown_generation.get() != 0 && self.backend.app.index.generation.load(Ordering::SeqCst) != self.index_generation.get()
    }

    fn on_key(&self, vk: u16) {
        let ctrl = key_down(VK_CONTROL);
        let shift = key_down(VK_SHIFT);
        match VIRTUAL_KEY(vk) {
            VK_RETURN => self.open_selected(if ctrl {
                How::Reveal
            } else if shift {
                How::Admin
            } else {
                How::Open
            }),
            VK_ESCAPE => {
                if !self.query_text().is_empty() && is_focus(self.edit) {
                    self.set_query("");
                } else {
                    self.close();
                }
            }
            VK_F3 => self.toggle_preview(),
            VK_F5 => self.request(true),
            VK_DOWN | VK_NEXT => {
                // From the query box into the list.
                // SAFETY: focus change within our window.
                unsafe {
                    let _ = SetFocus(self.list);
                }
                if self.selected_index().is_none() && !self.ids.borrow().is_empty() {
                    self.select(Some(0), true);
                }
            }
            _ if vk == b'C' as u16 && ctrl => self.open_selected(How::Copy),
            _ if (vk == b'F' as u16 || vk == b'L' as u16) && ctrl => {
                // SAFETY: focus change within our window.
                unsafe {
                    let _ = SetFocus(self.edit);
                    SendMessageW(self.edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
                }
            }
            _ => {}
        }
    }

    fn on_dpi_changed(&self, suggested: &RECT, dpi: u32) {
        self.scale.set(dpi.max(96) as f32 / 96.0);
        *self.gdi.borrow_mut() = Gdi::new(self.scale.get(), &self.palette.get());
        self.apply_fonts();
        // SAFETY: resizing our own window to the system's suggestion.
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, suggested.left, suggested.top, suggested.right - suggested.left, suggested.bottom - suggested.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.layout();
    }
}

#[derive(Clone, Copy)]
enum How {
    Open,
    Admin,
    Reveal,
    Copy,
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: plain query.
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

fn is_focus(hwnd: HWND) -> bool {
    // SAFETY: plain query.
    unsafe { GetFocus() == hwnd }
}

/// Unix seconds → the user's short date + time format, local time.
pub fn format_time(unix: u64) -> String {
    use windows::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if unix == 0 {
        return String::new();
    }
    let ft64 = lr_core::time::unix_to_filetime(unix.min(u32::MAX as u64) as u32);
    let ft = FILETIME { dwLowDateTime: ft64 as u32, dwHighDateTime: (ft64 >> 32) as u32 };
    // SAFETY: conversions into locals; output buffers sized as passed.
    unsafe {
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        let mut d = [0u16; 64];
        let mut t = [0u16; 64];
        let nd = GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&local), PCWSTR::null(), Some(&mut d), PCWSTR::null());
        let nt = GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&local), PCWSTR::null(), Some(&mut t));
        format!("{} {}", from_wide(&d[..nd.max(0) as usize]), from_wide(&t[..nt.max(0) as usize]))
    }
}

// ---------------------------------------------------------------- window procs

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        WM_KEYDOWN => {
            let vk = VIRTUAL_KEY(wparam.0 as u16);
            let ctrl = key_down(VK_CONTROL);
            let ours = [VK_RETURN, VK_ESCAPE, VK_DOWN, VK_NEXT, VK_F3, VK_F5].contains(&vk) || (ctrl && (vk.0 == b'F' as u16 || vk.0 == b'L' as u16));
            if ours {
                // SAFETY: plain query of our own parent.
                let parent = unsafe { GetParent(hwnd).unwrap_or_default() };
                post(parent, WM_SW_KEY, vk.0 as usize, 0);
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            if matches!(wparam.0 as u32, 0x0D | 0x1B) {
                return LRESULT(0);
            }
            if wparam.0 == 0x7F {
                // Ctrl+Backspace: delete the previous word.
                // SAFETY: plain edit control text round trip.
                unsafe {
                    let len = GetWindowTextLengthW(hwnd) as usize;
                    let mut buf = vec![0u16; len + 1];
                    GetWindowTextW(hwnd, &mut buf);
                    let s = from_wide(&buf);
                    let cut = s.trim_end().rfind([' ', '\\', '/']).map(|i| i + 1).unwrap_or(0);
                    let t = WStr::new(&s[..cut]);
                    let _ = SetWindowTextW(hwnd, t.pcwstr());
                    SendMessageW(hwnd, EM_SETSEL, WPARAM(cut), LPARAM(cut as isize));
                }
                return LRESULT(0);
            }
        }
        _ => {}
    }
    // SAFETY: default handling.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn list_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    // SAFETY: plain query of our own parent.
    let parent = unsafe { GetParent(hwnd).unwrap_or_default() };
    match msg {
        // The column titles: the header's text follows the theme (a themed
        // header keeps black text on the dark background otherwise).
        WM_NOTIFY => {
            // SAFETY: lparam points to an NMHDR-prefixed notification struct.
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            // SAFETY: plain query.
            let header = unsafe { HWND(SendMessageW(hwnd, LVM_GETHEADER, WPARAM(0), LPARAM(0)).0 as *mut _) };
            if hdr.code == NM_CUSTOMDRAW && hdr.hwndFrom == header {
                // SAFETY: a header's custom draw notification is an NMCUSTOMDRAW.
                let cd = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
                if let Some(s) = sw() {
                    match cd.dwDrawStage {
                        CDDS_PREPAINT => {
                            // The strip right of the last column.
                            let mut rc = RECT::default();
                            // SAFETY: plain query and fill on the header's DC.
                            unsafe {
                                let _ = GetClientRect(header, &mut rc);
                                fill(cd.hdc, &rc, s.palette.get().bg);
                            }
                            return LRESULT((CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as isize);
                        }
                        CDDS_POSTPAINT => {
                            // The header's own filler right of the last column.
                            // SAFETY: header queries and a fill on its DC.
                            unsafe {
                                let n = SendMessageW(header, HDM_GETITEMCOUNT, WPARAM(0), LPARAM(0)).0.max(0) as usize;
                                let mut last = RECT::default();
                                let mut right = 0;
                                for k in 0..n {
                                    if SendMessageW(header, HDM_GETITEMRECT, WPARAM(k), LPARAM(&mut last as *mut _ as isize)).0 != 0 {
                                        right = right.max(last.right);
                                    }
                                }
                                let mut rc = RECT::default();
                                let _ = GetClientRect(header, &mut rc);
                                rc.left = right;
                                fill(cd.hdc, &rc, s.palette.get().bg);
                            }
                            return LRESULT(CDRF_DODEFAULT as isize);
                        }
                        CDDS_ITEMPREPAINT => {
                            s.draw_header_item(header, cd);
                            return LRESULT(CDRF_SKIPDEFAULT as isize);
                        }
                        _ => {}
                    }
                }
            }
        }
        WM_PAINT if perf::on() => {
            let t = Instant::now();
            // SAFETY: default handling, timed.
            let r = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            let ns = t.elapsed().as_nanos() as u64;
            perf::add(&perf::PAINTS, 1);
            perf::add(&perf::PAINT_NS, ns);
            perf::PAINT_MAX_NS.fetch_max(ns, std::sync::atomic::Ordering::Relaxed);
            return r;
        }
        WM_KEYDOWN => {
            let vk = VIRTUAL_KEY(wparam.0 as u16);
            let ctrl = key_down(VK_CONTROL);
            if [VK_RETURN, VK_ESCAPE, VK_F3, VK_F5].contains(&vk) || (ctrl && [b'C', b'F', b'L'].iter().any(|&k| vk.0 == k as u16)) {
                post(parent, WM_SW_KEY, vk.0 as usize, 0);
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            // Typing in the list continues the query.
            let ch = wparam.0 as u32;
            if ch == 0x08 || (ch >= 0x20 && ch != 0x7F && !key_down(VK_CONTROL)) {
                if let Some(s) = sw() {
                    // SAFETY: forwarding the character to our own edit control.
                    unsafe {
                        let _ = SetFocus(s.edit);
                        let len = GetWindowTextLengthW(s.edit) as usize;
                        SendMessageW(s.edit, EM_SETSEL, WPARAM(len), LPARAM(len as isize));
                        SendMessageW(s.edit, WM_CHAR, wparam, lparam);
                    }
                }
                return LRESULT(0);
            }
            if ch == 0x0D || ch == 0x1B {
                return LRESULT(0);
            }
        }
        _ => {}
    }
    // SAFETY: default handling.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn preview_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: paired Begin/EndPaint; double-buffered drawing.
            unsafe {
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let mem = CreateCompatibleDC(hdc);
                let bmp = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
                let old = SelectObject(mem, bmp);
                if let Some(s) = sw() {
                    s.paint_preview(mem, rc);
                }
                let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old);
                let _ = DeleteObject(bmp);
                let _ = DeleteDC(mem);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(s) = sw().filter(|s| s.hwnd == hwnd) else {
        // SAFETY: default handling before the state exists.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match handle(&s, msg, wparam, lparam) {
        Some(r) => r,
        // SAFETY: default handling.
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn handle(s: &SearchWindow, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_PAINT => {
            s.paint();
            Some(LRESULT(0))
        }
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_SIZE => {
            s.layout();
            None
        }
        WM_GETMINMAXINFO => {
            // SAFETY: lparam points to the MINMAXINFO for this message.
            let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            mmi.ptMinTrackSize = POINT { x: s.px(640.0), y: s.px(380.0) };
            Some(LRESULT(0))
        }
        WM_DPICHANGED => {
            // SAFETY: lparam points to the suggested window rect.
            let r = unsafe { *(lparam.0 as *const RECT) };
            s.on_dpi_changed(&r, (wparam.0 & 0xFFFF) as u32);
            Some(LRESULT(0))
        }
        WM_CLOSE => {
            s.close();
            Some(LRESULT(0))
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = (wparam.0 >> 16) as u32;
            if id == ID_EDIT && code == EN_CHANGE {
                s.request(false);
            } else if id == ID_SIDEBAR && code == LBN_SELCHANGE {
                s.on_sidebar_click();
                // SAFETY: return the keyboard to the query box.
                unsafe {
                    let _ = SetFocus(s.edit);
                }
            }
            Some(LRESULT(0))
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            let p = s.palette.get();
            // SAFETY: colours on the DC handed to us.
            unsafe {
                SetTextColor(hdc, colorref(p.text));
                SetBkColor(hdc, colorref(p.input_bg));
            }
            Some(LRESULT(s.gdi.borrow().input.0 as isize))
        }
        WM_CTLCOLORLISTBOX => Some(LRESULT(s.gdi.borrow().side.0 as isize)),
        WM_DRAWITEM => {
            // SAFETY: lparam points to the DRAWITEMSTRUCT for this message.
            let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            if dis.CtlID as usize == ID_SIDEBAR {
                s.draw_sidebar_item(dis);
                return Some(LRESULT(1));
            }
            None
        }
        WM_NOTIFY => {
            // SAFETY: lparam points to an NMHDR-prefixed notification struct.
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            if hdr.hwndFrom != s.list {
                return None;
            }
            match hdr.code {
                NM_CUSTOMDRAW => {
                    // SAFETY: the notification is an NMLVCUSTOMDRAW.
                    let cd = unsafe { &*(lparam.0 as *const NMLVCUSTOMDRAW) };
                    return Some(LRESULT(match cd.nmcd.dwDrawStage {
                        CDDS_PREPAINT => {
                            // Below the last row (the list view's own
                            // background stays light under a dark theme).
                            // SAFETY: filling the DC the list view paints with.
                            unsafe {
                                fill(cd.nmcd.hdc, &cd.nmcd.rc, s.palette.get().bg);
                            }
                            CDRF_NOTIFYITEMDRAW as isize
                        }
                        CDDS_ITEMPREPAINT if s.draw_row(cd.nmcd.hdc, cd.nmcd.dwItemSpec as i32) => CDRF_SKIPDEFAULT as isize,
                        _ => CDRF_DODEFAULT as isize,
                    }));
                }
                LVN_GETDISPINFOW => {
                    // SAFETY: the notification is an NMLVDISPINFOW.
                    s.fill_dispinfo(unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) });
                }
                LVN_ODCACHEHINT => {
                    // SAFETY: the notification is an NMLVCACHEHINT.
                    let h = unsafe { &*(lparam.0 as *const NMLVCACHEHINT) };
                    if perf::on() {
                        perf::add(&perf::HINTS, 1);
                    }
                    s.request_meta(h.iFrom, h.iTo);
                }
                LVN_ITEMCHANGED => {
                    // SAFETY: the notification is an NMLISTVIEW.
                    let n = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    if (n.uChanged & LVIF_STATE).0 != 0 && (n.uNewState ^ n.uOldState) & LVIS_SELECTED.0 != 0 {
                        s.schedule_preview();
                    }
                }
                LVN_COLUMNCLICK => {
                    // SAFETY: the notification is an NMLISTVIEW.
                    let n = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    s.sort_by_column(n.iSubItem);
                }
                NM_DBLCLK => {
                    // SAFETY: the notification is an NMITEMACTIVATE.
                    let n = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
                    if n.iItem >= 0 {
                        s.open_row(n.iItem, How::Open);
                    }
                }
                LVN_BEGINDRAG => {
                    // SAFETY: the notification is an NMLISTVIEW.
                    let n = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    if let Some(row) = s.row(n.iItem).filter(|r| !r.path.is_empty()) {
                        actions::begin_drag(s.hwnd, &row.path);
                    }
                }
                LVN_GETEMPTYMARKUP => {
                    // SAFETY: the notification is an NMLVEMPTYMARKUP.
                    let m = unsafe { &mut *(lparam.0 as *mut NMLVEMPTYMARKUP) };
                    let text = if s.query.borrow().is_blank() {
                        "Type to search files and folders,\nor pick a type or a date range on the left."
                    } else if s.generation.get() != s.shown_generation.get() {
                        "Searching…"
                    } else {
                        "No results"
                    };
                    for (d, c) in m.szMarkup.iter_mut().zip(text.encode_utf16().chain([0])) {
                        *d = c;
                    }
                    m.dwFlags = EMF_CENTERED;
                    return Some(LRESULT(1));
                }
                _ => {}
            }
            Some(LRESULT(0))
        }
        WM_CONTEXTMENU => {
            if HWND(wparam.0 as *mut _) == s.list {
                let (x, y) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
                let pt = (lparam.0 != -1).then_some(POINT { x, y });
                s.context_menu(pt);
                return Some(LRESULT(0));
            }
            None
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            // SAFETY: plain cursor queries.
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(s.hwnd, &mut pt);
            }
            let (top, bottom) = s.body();
            if s.splitter().is_some_and(|(l, r)| pt.x >= l && pt.x < r && pt.y >= top && pt.y < bottom) {
                // SAFETY: stock cursor.
                unsafe {
                    let _ = SetCursor(LoadCursorW(None, IDC_SIZEWE).unwrap_or_default());
                }
                return Some(LRESULT(1));
            }
            None
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            if s.splitter().is_some_and(|(l, r)| x >= l && x < r) {
                s.dragging.set(true);
                // SAFETY: mouse capture for the splitter drag.
                unsafe {
                    SetCapture(s.hwnd);
                }
            }
            Some(LRESULT(0))
        }
        WM_MOUSEMOVE => {
            if s.dragging.get() {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let rc = s.client();
                let w = ((rc.right - s.px(10.0) - x) as f32 / s.scale.get()) as i32;
                s.preview_w.set(w.clamp(160, 900));
                s.layout();
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            if s.dragging.replace(false) {
                // SAFETY: ends the capture taken above.
                unsafe {
                    let _ = ReleaseCapture();
                }
                *s.preview_data.borrow_mut() = None;
                s.load_preview();
            }
            Some(LRESULT(0))
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_PREVIEW => s.load_preview(),
                TIMER_MENU => s.prefetch_menu(),
                TIMER_LIVE => s.live_tick(),
                TIMER_META => {
                    // SAFETY: one-shot timer.
                    unsafe {
                        let _ = KillTimer(s.hwnd, TIMER_META);
                    }
                    s.meta_paint_pending.set(false);
                    s.take_meta(s.meta_paint_generation.get());
                }
                TIMER_REPAINT => {
                    // SAFETY: one-shot timer; repaint the list.
                    unsafe {
                        let _ = KillTimer(s.hwnd, TIMER_REPAINT);
                        let _ = InvalidateRect(s.list, None, false);
                    }
                }
                _ => {}
            }
            Some(LRESULT(0))
        }
        WM_SW_RESULTS => {
            s.take_results(wparam.0 as u64);
            Some(LRESULT(0))
        }
        WM_SW_META => {
            // Sizes arrive one by one (folders): one repaint per 80 ms.
            if !s.meta_paint_pending.replace(true) {
                s.meta_paint_generation.set(wparam.0 as u64);
                // SAFETY: one-shot timer on our own window.
                unsafe {
                    let _ = SetTimer(s.hwnd, TIMER_META, 80, None);
                }
            }
            Some(LRESULT(0))
        }
        WM_SW_PREVIEW => {
            s.take_preview(wparam.0 as u64);
            Some(LRESULT(0))
        }
        WM_SW_SHELLMENU => {
            s.take_menu(wparam.0 as u64);
            Some(LRESULT(0))
        }
        WM_SW_KEY => {
            s.on_key(wparam.0 as u16);
            Some(LRESULT(0))
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE {
                s.live_tick();
            }
            None
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- offscreen check

/// `--screenshot-search <out.png> [--query q] [--index snapshot] [--dark] [--sort name|path|date] [--filter keyword] [--days n]`:
/// open the window invisibly over a saved index, wait for the results and
/// thumbnails, and write what it shows to a PNG.
pub fn screenshot(args: &[String], at: usize) -> windows::core::Result<()> {
    let out = args.get(at + 1).cloned().unwrap_or_else(|| "search.png".into());
    let s = open_for_check(args)?;
    pump_for(std::time::Duration::from_millis(500));
    s.load_preview();
    pump_for(std::time::Duration::from_millis(1500));
    let r = crate::screenshot::capture_window(s.hwnd, &out);
    log(&format!("search window check: {} results, {:.1} ms -> {out}", s.ids.borrow().len(), s.elapsed.get()));
    println!("{} results, {:.1} ms", s.ids.borrow().len(), s.elapsed.get());
    r
}

/// `--perf-search [--query q] [--filter kw] [--sort s]`: how scrolling the
/// result list costs, on the user's index snapshot (read only; the window
/// is transparent and click-through).
pub fn perf_scroll(args: &[String]) -> windows::core::Result<()> {
    let s = open_for_check(args)?;
    pump_for(std::time::Duration::from_millis(800));
    let n = s.ids.borrow().len();
    // SAFETY: plain list view queries / scroll requests on our own control.
    let (per_page, row_h) = unsafe {
        let per = SendMessageW(s.list, LVM_GETCOUNTPERPAGE, WPARAM(0), LPARAM(0)).0.max(1) as i32;
        let mut r = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
        SendMessageW(s.list, LVM_GETITEMRECT, WPARAM(0), LPARAM(&mut r as *mut _ as isize));
        (per, (r.bottom - r.top).max(1))
    };
    println!("{n} results ({:.1} ms), {per_page} rows per page, row {row_h}px", s.elapsed.get());
    let report = |what: &str, frames: &[f64], pumped: &[f64]| {
        let mut f = frames.to_vec();
        f.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pct = |p: f64| f.get(((f.len() as f64 - 1.0) * p) as usize).copied().unwrap_or(0.0);
        let ld = |c: &std::sync::atomic::AtomicU64| c.load(Ordering::Relaxed);
        let paints = ld(&perf::PAINTS).max(1);
        println!(
            "{what}: frame p50 {:.1} ms, p95 {:.1}, max {:.1} | between frames max {:.1} ms | list paints {} avg {:.1} ms max {:.1} | dispinfo {} ({:.1} us each) | rows built {} ({:.1} us each) | cache hints {} | meta batches {}",
            pct(0.5),
            pct(0.95),
            pct(1.0),
            pumped.iter().cloned().fold(0.0, f64::max),
            ld(&perf::PAINTS),
            ld(&perf::PAINT_NS) as f64 / paints as f64 / 1e6,
            ld(&perf::PAINT_MAX_NS) as f64 / 1e6,
            ld(&perf::DISPINFO),
            ld(&perf::DISPINFO_NS) as f64 / ld(&perf::DISPINFO).max(1) as f64 / 1e3,
            ld(&perf::ROW_MISS),
            ld(&perf::ROW_NS) as f64 / ld(&perf::ROW_MISS).max(1) as f64 / 1e3,
            ld(&perf::HINTS),
            ld(&perf::META),
        );
    };
    // Each step: scroll, draw at once (what a thumb drag asks for), then
    // ~16 ms of message handling (background rows arriving, timers).
    let run = |what: &str, dy: i32, steps: usize| {
        // SAFETY: our own control.
        unsafe {
            SendMessageW(s.list, LVM_ENSUREVISIBLE, WPARAM(0), LPARAM(0));
        }
        pump_for(std::time::Duration::from_millis(300));
        perf::reset();
        perf::ON.store(true, Ordering::SeqCst);
        let mut frames = Vec::new();
        let mut pumped = Vec::new();
        for _ in 0..steps {
            let t = Instant::now();
            // SAFETY: as above.
            unsafe {
                SendMessageW(s.list, LVM_SCROLL, WPARAM(0), LPARAM(dy as isize));
                let _ = UpdateWindow(s.list);
            }
            frames.push(t.elapsed().as_secs_f64() * 1e3);
            let end = Instant::now() + std::time::Duration::from_millis(16);
            let mut msg = MSG::default();
            while Instant::now() < end {
                // SAFETY: plain message pump.
                unsafe {
                    if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let t = Instant::now();
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                        pumped.push(t.elapsed().as_secs_f64() * 1e3);
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
            }
        }
        perf::ON.store(false, Ordering::SeqCst);
        report(what, &frames, &pumped);
    };
    // The list drawn into an ordinary memory bitmap (no layered window in
    // the way): the control's own paint cost.
    let print = |what: &str| {
        // SAFETY: GDI objects created and released here; our own control.
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(s.list, &mut rc);
            let screen = GetDC(s.list);
            let mem = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, rc.right.max(1), rc.bottom.max(1));
            let old = SelectObject(mem, bmp);
            let mut times = Vec::new();
            SendMessageW(s.list, LVM_ENSUREVISIBLE, WPARAM(0), LPARAM(0));
            for k in 0..30 {
                if k > 0 {
                    SendMessageW(s.list, LVM_SCROLL, WPARAM(0), LPARAM((row_h * per_page) as isize));
                    // rows built outside the timing
                    let top = SendMessageW(s.list, LVM_GETTOPINDEX, WPARAM(0), LPARAM(0)).0 as i32;
                    for i in top..top + per_page {
                        let _ = s.row(i);
                    }
                }
                let t = Instant::now();
                SendMessageW(s.list, WM_PRINTCLIENT, WPARAM(mem.0 as usize), LPARAM((PRF_CLIENT | PRF_ERASEBKGND) as isize));
                times.push(t.elapsed().as_secs_f64() * 1e3);
            }
            SelectObject(mem, old);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(mem);
            ReleaseDC(s.list, screen);
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!("{what}: WM_PRINTCLIENT full list p50 {:.1} ms, max {:.1} ms", times[times.len() / 2], times[times.len() - 1]);
        }
    };
    print("print");
    run("page steps (thumb drag)", row_h * per_page, (n as i32 / per_page).clamp(1, 80) as usize);
    run("3-row steps (wheel)", row_h * 3, 80);
    run("1-row steps", row_h, 80);
    Ok(())
}

/// `--perf-memory`: the search window (transparent, click-through) with
/// `query`, results in.
pub(crate) fn perf_query(shared: &Arc<Shared>, query: &str) {
    let s = match sw() {
        Some(s) => s,
        None => match SearchWindow::create(shared.clone(), true) {
            Ok(s) => s,
            Err(_) => return,
        },
    };
    // SAFETY: showing our transparent window without activation.
    unsafe {
        let _ = ShowWindow(s.hwnd, SW_SHOWNOACTIVATE);
    }
    s.set_query(query);
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while s.generation.get() != s.shown_generation.get() && Instant::now() < end {
        pump_for(std::time::Duration::from_millis(50));
    }
}

/// The search window over the user's index snapshot, transparent and
/// click-through, with `--query` / `--filter` / `--sort` / `--days` applied
/// and the results in.
fn open_for_check(args: &[String]) -> windows::core::Result<Rc<SearchWindow>> {
    let arg = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let store = lr_settings::Store::default_location();
    let mut settings = store.load_settings().unwrap_or_default();
    if args.iter().any(|a| a == "--dark") {
        settings.appearance.theme = lr_settings::model::Theme::Dark;
    } else {
        settings.appearance.theme = lr_settings::model::Theme::Light;
    }
    settings.search_window.show_preview = true;
    let index_path = arg("--index").map(std::path::PathBuf::from).unwrap_or_else(|| store.index_path());
    let table = lr_index::FileTable::load(&index_path).unwrap_or_default();
    let index = crate::indexer::IndexService::from_table(store.clone(), table, format!("snapshot {}", index_path.display()));
    let history = store.load_history().unwrap_or_default();
    // A scratch store: the check must not rewrite the user's settings.
    let scratch = lr_settings::Store::new(std::env::temp_dir().join("listary-reimpl-screenshot"));
    let shared = Arc::new(Shared::new(index, settings, history, scratch));
    let s = SearchWindow::create(shared, true)?;
    {
        let mut q = s.query.borrow_mut();
        q.sort = match arg("--sort").as_deref() {
            Some("name") => SortKey::Name,
            Some("path") => SortKey::Path,
            Some("date") => SortKey::Modified,
            _ => SortKey::Score,
        };
        q.descending = q.sort == SortKey::Score || q.sort == SortKey::Modified;
        if let Some(k) = arg("--filter") {
            q.filter = s.backend.app.settings.read().unwrap().filter(&k).map(|f| f.id.clone());
        }
        q.modified_days = arg("--days").and_then(|d| d.parse().ok());
    }
    s.update_sort_arrows();
    // SAFETY: showing our offscreen window without activation.
    unsafe {
        let _ = ShowWindow(s.hwnd, SW_SHOWNOACTIVATE);
    }
    s.set_query(&arg("--query").unwrap_or_default());
    if s.generation.get() == 0 {
        s.request(false); // empty query: no EN_CHANGE
    }
    // Results first (however long the start-up takes), then a moment for
    // the background sizes / icons / thumbnail.
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while s.generation.get() != s.shown_generation.get() && Instant::now() < end {
        pump_for(std::time::Duration::from_millis(50));
    }
    Ok(s)
}
