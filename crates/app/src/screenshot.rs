//! `--screenshot <out.png> [--query <text>] [--dark] [--index <snapshot>]`
//!
//! Renders the launcher offscreen (WIC bitmap render target) for a query
//! against the saved index and the Start Menu, then writes a PNG. Used to
//! check rendering and the result pipeline without touching the desktop.

use crate::icons::Icons;
use crate::items;
use crate::render::{self, DARK, Fonts, Frame, LIGHT, Layout};
use lr_index::FileTable;
use lr_settings::{History, Settings, Store};
use std::sync::atomic::AtomicBool;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream};
use windows::core::{Error, HSTRING, Interface, Result};

fn arg<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(String::as_str)
}

pub fn run(args: &[String], at: usize) -> Result<()> {
    let out = args.get(at + 1).ok_or_else(|| Error::new(windows::Win32::Foundation::E_INVALIDARG, "--screenshot needs a path"))?;
    let query = arg(args, "--query").unwrap_or("");
    let dark = args.iter().any(|a| a == "--dark");
    let store = Store::default_location();
    let settings = store.load_settings().unwrap_or_else(|_| Settings::default());
    let history = store.load_history().unwrap_or_else(|_| History::default());
    let index_path = arg(args, "--index").map(std::path::PathBuf::from).unwrap_or_else(|| store.index_path());
    let files = FileTable::load(&index_path).unwrap_or_default();
    let apps = crate::indexer::apps_table();
    let ctx = items::Context {
        files: &files,
        apps: &apps,
        settings: &settings,
        history: &history,
        current_folder: None,
        threads: 4,
        now: crate::portable::now(),
        index_generation: 0,
    };
    let t0 = std::time::Instant::now();
    let results = items::run(query, &ctx, &AtomicBool::new(false), &mut items::FileCache::default());
    let ms = t0.elapsed().as_secs_f64() * 1e3;

    let lay = Layout::new(1.25);
    let rows = results.items.len().min(settings.appearance.max_visible_results as usize);
    let (w, h) = (lay.width as u32, lay.height(rows) as u32);
    let fonts = Fonts::new(lay.scale)?;
    let factory = render::factory()?;
    let mut icons = Icons::new();
    // SAFETY: COM objects created and used locally on this thread.
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let rt = factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
        let footer = format!(
            "{} file matches   ·   {} items indexed   ·   query {ms:.1} ms",
            crate::portable::group_digits(results.total_files),
            crate::portable::group_digits(files.len())
        );
        let frame = Frame {
            items: &results.items,
            selected: 0,
            scroll: 0,
            visible_rows: rows,
            hover: None,
            footer: (&footer, "\u{2191}\u{2193} Select     Enter Open"),
            query: Some(query),
            palette: if dark { DARK } else { LIGHT },
            border: false,
            chip: None,
        };
        rt.BeginDraw();
        render::draw(&rt, &fonts, &lay, &frame, &mut icons)?;
        rt.EndDraw(None, None)?;

        save_png(&wic, &bitmap.cast()?, w, h, out)?;
    }
    Ok(())
}


/// Encode a WIC bitmap source as PNG.
fn save_png(wic: &IWICImagingFactory, source: &IWICBitmapSource, w: u32, h: u32, out: &str) -> Result<()> {
    // SAFETY: COM objects created and used locally on this thread.
    unsafe {
        let stream: IWICStream = wic.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(out), 0x4000_0000 /* GENERIC_WRITE */)?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&windows::core::Interface::cast::<IStream>(&stream)?, WICBitmapEncoderNoCache)?;
        let mut frame_enc: Option<IWICBitmapFrameEncode> = None;
        encoder.CreateNewFrame(&mut frame_enc, std::ptr::null_mut())?;
        let frame_enc = frame_enc.ok_or_else(|| Error::new(windows::Win32::Foundation::E_FAIL, "no PNG frame"))?;
        frame_enc.Initialize(None)?;
        frame_enc.SetSize(w, h)?;
        let mut fmt = GUID_WICPixelFormat32bppPBGRA;
        frame_enc.SetPixelFormat(&mut fmt)?;
        frame_enc.WriteSource(source, std::ptr::null())?;
        frame_enc.Commit()?;
        encoder.Commit()
    }
}

/// Write the client area of `hwnd` (even when it is offscreen) to a PNG.
pub fn capture_window(hwnd: windows::Win32::Foundation::HWND, out: &str) -> Result<()> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    // SAFETY: GDI objects created, used and released here; COM as above.
    unsafe {
        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc)?;
        let (w, h) = ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1));
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp);
        // PW_CLIENTONLY | PW_RENDERFULLCONTENT
        let _ = PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(1 | 2));
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = wic.CreateBitmapFromHBITMAP(bmp, None, WICBitmapIgnoreAlpha);
        let _ = DeleteObject(bmp);
        save_png(&wic, &bitmap?.cast()?, w as u32, h as u32, out)
    }
}

