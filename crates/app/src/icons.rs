//! Shell icons as Direct2D bitmaps.
//!
//! Reading an icon can touch the disk (an `.exe` or a shortcut's target)
//! and load icon handlers, so in the launcher it happens on a background
//! thread: the UI asks, draws nothing for that icon yet, and repaints when
//! the bitmap arrives (`WM_APP_ICONS`). Plain documents share one icon per
//! extension; executables, shortcuts and icons are looked up per path.
//! The offscreen renderer (`--screenshot`) loads synchronously.

use crate::items::{Item, Kind};
use crate::render::IconSource;
use crate::util::{WStr, post};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, ID2D1RenderTarget};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_FLAGS, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetImageList, SHIL_EXTRALARGE};
use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

/// A WIC bitmap handed from the loader thread to the UI thread (WIC
/// bitmaps are free-threaded; each is used by one thread at a time).
struct Pixels(IWICBitmap);
unsafe impl Send for Pixels {}

/// What to ask the shell for one cache key.
struct Lookup {
    key: String,
    query: String,
    attrs: FILE_FLAGS_AND_ATTRIBUTES,
    flags: SHGFI_FLAGS,
}

const OWN_ICON: [&str; 7] = [".exe", ".lnk", ".ico", ".url", ".appref-ms", ".msc", ".cpl"];

fn lookup_for(item: &Item) -> Lookup {
    let path = &item.target;
    let lower = path.to_ascii_lowercase();
    let own = item.kind == Kind::App || OWN_ICON.iter().any(|e| lower.ends_with(e));
    if own {
        Lookup { key: lower, query: path.clone(), attrs: FILE_FLAGS_AND_ATTRIBUTES(0), flags: SHGFI_SYSICONINDEX }
    } else if item.is_folder() {
        Lookup { key: "<folder>".into(), query: "folder".into(), attrs: FILE_ATTRIBUTE_DIRECTORY, flags: SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES }
    } else {
        let ext = match lower.rsplit_once('.') {
            Some((_, e)) if !e.contains(['\\', '/']) => e.to_string(),
            _ => String::new(),
        };
        Lookup { key: format!("*.{ext}"), query: format!("x.{ext}"), attrs: FILE_ATTRIBUTE_NORMAL, flags: SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES }
    }
}

/// Shell lookups + icon → WIC conversion (either thread).
struct Shell {
    wic: Option<IWICImagingFactory>,
    list: Option<IImageList>,
    by_index: HashMap<i32, Option<IWICBitmap>>,
}

/// Threads must not initialise the system image list at the same time
/// (the loser gets no list).
static INIT: Mutex<()> = Mutex::new(());

fn image_list() -> Option<IImageList> {
    let _guard = INIT.lock().unwrap();
    // SAFETY: plain query of the shared system image list.
    unsafe { SHGetImageList::<IImageList>(SHIL_EXTRALARGE as i32).ok() }
}

impl Shell {
    fn new() -> Shell {
        // SAFETY: COM is initialised on the calling thread.
        let wic = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };
        Shell { wic, list: image_list(), by_index: HashMap::new() }
    }

    fn load(&mut self, l: &Lookup) -> Option<IWICBitmap> {
        if self.list.is_none() {
            self.list = image_list();
        }
        let q = WStr::new(&l.query);
        let mut sfi = SHFILEINFOW::default();
        // SAFETY: sfi is sized as declared.
        if unsafe { SHGetFileInfoW(q.pcwstr(), l.attrs, Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, l.flags) } == 0 {
            return None;
        }
        if let Some(b) = self.by_index.get(&sfi.iIcon) {
            return b.clone();
        }
        let b = self.bitmap(sfi.iIcon);
        if b.is_some() {
            self.by_index.insert(sfi.iIcon, b.clone()); // failures are retried next time
        }
        b
    }

    fn bitmap(&self, index: i32) -> Option<IWICBitmap> {
        let (wic, list) = (self.wic.as_ref()?, self.list.as_ref()?);
        // SAFETY: the icon handle is destroyed after the copy.
        unsafe {
            let hicon = list.GetIcon(index, ILD_TRANSPARENT.0).ok()?;
            let result = (|| -> windows::core::Result<IWICBitmap> {
                let src = wic.CreateBitmapFromHICON(hicon)?;
                let conv = wic.CreateFormatConverter()?;
                conv.Initialize(&src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
                // Materialise the pixels so the bitmap stands alone.
                wic.CreateBitmapFromSource(&conv, WICBitmapCacheOnLoad)
            })();
            let _ = DestroyIcon(hicon);
            result.ok()
        }
    }
}

/// Icons read by the loader thread, waiting for the UI thread.
type Arrived = Arc<Mutex<Vec<(String, Option<Pixels>)>>>;

struct Loader {
    /// Per-extension / folder icons (fast) and per-path icons of programs
    /// and shortcuts (may touch the disk): separate threads, so a slow
    /// shortcut never holds up a `.txt` icon.
    generic: Sender<Lookup>,
    own: Sender<Lookup>,
    done: Arrived,
    pending: HashSet<String>,
}

pub struct Icons {
    /// Synchronous lookups (offscreen rendering) when there is no loader.
    shell: Option<Shell>,
    loader: Option<Loader>,
    pixels: HashMap<String, Option<IWICBitmap>>,
    /// D2D bitmaps of `target`, by cache key.
    bitmaps: HashMap<String, Option<ID2D1Bitmap>>,
    target: usize,
}

fn spawn_loader(name: &str, done: Arrived, notify: isize, msg: u32) -> Sender<Lookup> {
    let (tx, rx) = channel::<Lookup>();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            // SAFETY: per-thread COM initialisation for the shell icon APIs.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            }
            let mut shell = Shell::new();
            while let Ok(l) = rx.recv() {
                let b = shell.load(&l).map(Pixels);
                done.lock().unwrap().push((l.key, b));
                post(HWND(notify as *mut _), msg, 0, 0);
            }
        })
        .expect("spawn icon loader");
    tx
}

impl Icons {
    /// Icons looked up on the calling thread (offscreen rendering).
    pub fn new() -> Icons {
        Icons { shell: Some(Shell::new()), loader: None, pixels: HashMap::new(), bitmaps: HashMap::new(), target: 0 }
    }

    /// Icons looked up on background threads; `notify` gets `msg` when
    /// some arrive (then call [`Icons::take_loaded`] and repaint).
    pub fn background(notify: HWND, msg: u32) -> Icons {
        let done: Arrived = Arc::default();
        let n = notify.0 as isize;
        let loader = Loader {
            generic: spawn_loader("icons", done.clone(), n, msg),
            own: spawn_loader("icons-own", done.clone(), n, msg),
            done,
            pending: HashSet::new(),
        };
        Icons { shell: None, loader: Some(loader), pixels: HashMap::new(), bitmaps: HashMap::new(), target: 0 }
    }

    /// Icons still being read.
    pub fn loading(&self) -> usize {
        self.loader.as_ref().map_or(0, |l| l.pending.len())
    }

    /// Merge icons that arrived from the loader; true if any did.
    pub fn take_loaded(&mut self) -> bool {
        let Some(l) = self.loader.as_mut() else { return false };
        let got: Vec<(String, Option<Pixels>)> = std::mem::take(&mut *l.done.lock().unwrap());
        let any = !got.is_empty();
        for (key, px) in got {
            l.pending.remove(&key);
            self.pixels.insert(key, px.map(|p| p.0));
        }
        any
    }

    /// Ask for `items`' icons ahead of drawing them.
    pub fn prefetch(&mut self, items: &[Item]) {
        for it in items.iter().filter(|i| i.is_path() && i.glyph.is_none()) {
            let _ = self.pixels_for(it);
        }
    }

    fn pixels_for(&mut self, item: &Item) -> Option<IWICBitmap> {
        let l = lookup_for(item);
        if let Some(p) = self.pixels.get(&l.key) {
            return p.clone();
        }
        if let Some(shell) = self.shell.as_mut() {
            let p = shell.load(&l);
            self.pixels.insert(l.key, p.clone());
            return p;
        }
        let loader = self.loader.as_mut()?;
        if loader.pending.insert(l.key.clone()) {
            let generic = l.flags.0 & SHGFI_USEFILEATTRIBUTES.0 != 0;
            let _ = if generic { loader.generic.send(l) } else { loader.own.send(l) };
        }
        None
    }
}

impl IconSource for Icons {
    fn icon(&mut self, rt: &ID2D1RenderTarget, item: &Item) -> Option<ID2D1Bitmap> {
        if !item.is_path() {
            return None;
        }
        let id = windows::core::Interface::as_raw(rt) as usize;
        if id != self.target {
            self.bitmaps.clear();
            self.target = id;
        }
        let key = lookup_for(item).key;
        if let Some(b) = self.bitmaps.get(&key) {
            return b.clone();
        }
        let px = self.pixels_for(item)?;
        // SAFETY: plain resource creation on the UI thread's render target.
        let b = unsafe { rt.CreateBitmapFromWicBitmap(&px, None).ok() };
        self.bitmaps.insert(key, b.clone());
        b
    }

    fn pending(&self, item: &Item) -> bool {
        self.loader.as_ref().is_some_and(|l| l.pending.contains(&lookup_for(item).key))
    }
}
