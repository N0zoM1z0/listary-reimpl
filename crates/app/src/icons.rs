//! Shell icons as Direct2D bitmaps, cached by system image-list index (so
//! every `.txt` shares one bitmap) and recreated with the render target.

use crate::items::{Item, Kind};
use crate::render::IconSource;
use crate::util::WStr;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, ID2D1RenderTarget};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetImageList, SHIL_EXTRALARGE};
use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

pub struct Icons {
    wic: Option<IWICImagingFactory>,
    list: Option<IImageList>,
    by_index: HashMap<i32, Option<ID2D1Bitmap>>,
    by_key: HashMap<String, i32>,
    /// Identity of the render target the bitmaps belong to.
    target: usize,
}

impl Icons {
    pub fn new() -> Icons {
        // SAFETY: COM initialised on this thread at startup.
        let wic = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };
        // SAFETY: plain query of the shared system image list.
        let list = unsafe { SHGetImageList::<IImageList>(SHIL_EXTRALARGE as i32).ok() };
        Icons { wic, list, by_index: HashMap::new(), by_key: HashMap::new(), target: 0 }
    }

    /// System image-list index for an item. Plain documents are looked up
    /// by extension only (no disk access); executables, shortcuts and icons
    /// carry their own icon and are looked up by path.
    fn index_for(&mut self, item: &Item) -> Option<i32> {
        let path = &item.target;
        let lower = path.to_ascii_lowercase();
        let own_icon = [".exe", ".lnk", ".ico", ".url", ".appref-ms", ".msc", ".cpl"].iter().any(|e| lower.ends_with(e));
        let is_dir = matches!(item.kind, Kind::Folder | Kind::Favorite | Kind::Recent);
        let key = if own_icon || item.kind == Kind::App {
            lower.clone()
        } else if is_dir {
            "<folder>".into()
        } else {
            match lower.rsplit_once('.') {
                Some((_, ext)) if !ext.contains(['\\', '/']) => format!("*.{ext}"),
                _ => "<file>".into(),
            }
        };
        if let Some(&i) = self.by_key.get(&key) {
            return Some(i);
        }
        let (query, attrs, flags) = if own_icon || item.kind == Kind::App {
            (path.clone(), FILE_FLAGS_AND_ATTRIBUTES(0), SHGFI_SYSICONINDEX)
        } else if is_dir {
            ("folder".to_string(), FILE_ATTRIBUTE_DIRECTORY, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)
        } else {
            (key.trim_start_matches('*').to_string(), FILE_ATTRIBUTE_NORMAL, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)
        };
        let q = WStr::new(&query);
        let mut sfi = SHFILEINFOW::default();
        // SAFETY: sfi is sized as declared.
        let ok = unsafe { SHGetFileInfoW(q.pcwstr(), attrs, Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, flags) };
        if ok == 0 {
            return None;
        }
        self.by_key.insert(key, sfi.iIcon);
        Some(sfi.iIcon)
    }

    fn bitmap(&self, rt: &ID2D1RenderTarget, index: i32) -> Option<ID2D1Bitmap> {
        let (wic, list) = (self.wic.as_ref()?, self.list.as_ref()?);
        // SAFETY: icon handle destroyed after conversion; COM objects are local.
        unsafe {
            let hicon = list.GetIcon(index, ILD_TRANSPARENT.0).ok()?;
            let result = (|| -> windows::core::Result<ID2D1Bitmap> {
                let bmp = wic.CreateBitmapFromHICON(hicon)?;
                let conv = wic.CreateFormatConverter()?;
                conv.Initialize(&bmp, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
                rt.CreateBitmapFromWicBitmap(&conv, None)
            })();
            let _ = DestroyIcon(hicon);
            result.ok()
        }
    }
}

impl IconSource for Icons {
    fn icon(&mut self, rt: &ID2D1RenderTarget, item: &Item) -> Option<ID2D1Bitmap> {
        if !item.is_path() {
            return None;
        }
        let id = windows::core::Interface::as_raw(rt) as usize;
        if id != self.target {
            self.by_index.clear();
            self.target = id;
        }
        let index = self.index_for(item)?;
        if let Some(b) = self.by_index.get(&index) {
            return b.clone();
        }
        let b = self.bitmap(rt, index);
        self.by_index.insert(index, b.clone());
        b
    }
}
