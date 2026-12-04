//! Direct2D / DirectWrite drawing of the launcher (everything except the
//! native edit control). Drawing goes through a plain `ID2D1RenderTarget`, so
//! the same code renders to the window and to an offscreen WIC bitmap
//! (`--screenshot`).

use crate::items::{Item, Kind};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{Interface, Result, w};

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg: u32,
    pub input_bg: u32,
    pub text: u32,
    pub subtext: u32,
    pub selected: u32,
    pub accent: u32,
    pub border: u32,
    pub badge: u32,
}

pub const LIGHT: Palette = Palette {
    bg: 0xFFFFFF,
    input_bg: 0xF3F4F6,
    text: 0x1F1F1F,
    subtext: 0x6B7280,
    selected: 0xE6EEFC,
    accent: 0x1A73E8,
    border: 0xD8DCE2,
    badge: 0x9CA3AF,
};

pub const DARK: Palette = Palette {
    bg: 0x202124,
    input_bg: 0x2B2C30,
    text: 0xE8EAED,
    subtext: 0x9AA0A6,
    selected: 0x2F3E55,
    accent: 0x8AB4F8,
    border: 0x3C4043,
    badge: 0x6B7280,
};

pub fn color(rgb: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: ((rgb >> 16) & 0xFF) as f32 / 255.0, g: ((rgb >> 8) & 0xFF) as f32 / 255.0, b: (rgb & 0xFF) as f32 / 255.0, a: 1.0 }
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

/// Geometry in device pixels, derived from the DPI scale.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub scale: f32,
    pub width: f32,
    pub pad: f32,
    pub input_h: f32,
    pub row_h: f32,
    pub footer_h: f32,
    pub icon: f32,
}

impl Layout {
    pub fn new(scale: f32) -> Layout {
        Layout { scale, width: 680.0 * scale, pad: 12.0 * scale, input_h: 44.0 * scale, row_h: 50.0 * scale, footer_h: 26.0 * scale, icon: 32.0 * scale }
    }
    pub fn list_top(&self) -> f32 {
        self.pad * 2.0 + self.input_h
    }
    pub fn height(&self, rows: usize) -> f32 {
        self.list_top() + rows as f32 * self.row_h + self.footer_h + self.pad * 0.5
    }
    /// Row index under a client-area y coordinate.
    pub fn row_at(&self, y: f32) -> Option<usize> {
        let top = self.list_top();
        (y >= top).then(|| ((y - top) / self.row_h) as usize)
    }
}

pub struct Fonts {
    pub dw: IDWriteFactory,
    title: IDWriteTextFormat,
    sub: IDWriteTextFormat,
    footer: IDWriteTextFormat,
    input: IDWriteTextFormat,
}

impl Fonts {
    pub fn new(scale: f32) -> Result<Fonts> {
        // SAFETY: plain factory creation.
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let make = |size: f32, weight: DWRITE_FONT_WEIGHT| -> Result<IDWriteTextFormat> {
            // SAFETY: valid font family/locale strings.
            unsafe {
                let f = dw.CreateTextFormat(w!("Segoe UI"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * scale, w!(""))?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let sign = dw.CreateEllipsisTrimmingSign(&f)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                f.SetTrimming(&trim, &sign)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                Ok(f)
            }
        };
        Ok(Fonts {
            title: make(15.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            sub: make(12.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            footer: make(11.5, DWRITE_FONT_WEIGHT_NORMAL)?,
            input: make(19.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            dw,
        })
    }
}

pub struct Frame<'a> {
    pub items: &'a [Item],
    pub selected: usize,
    pub scroll: usize,
    pub visible_rows: usize,
    pub hover: Option<usize>,
    pub footer: &'a str,
    /// Draw the query text too (offscreen rendering has no edit control).
    pub query: Option<&'a str>,
    pub palette: Palette,
}

pub trait IconSource {
    /// Bitmap for `item`, created for `rt` (None = draw a glyph instead).
    fn icon(&mut self, rt: &ID2D1RenderTarget, item: &Item) -> Option<ID2D1Bitmap>;
}

fn brush(rt: &ID2D1RenderTarget, rgb: u32) -> Result<ID2D1SolidColorBrush> {
    // SAFETY: plain resource creation.
    unsafe { rt.CreateSolidColorBrush(&color(rgb), None) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub fn draw(rt: &ID2D1RenderTarget, fonts: &Fonts, lay: &Layout, f: &Frame<'_>, icons: &mut dyn IconSource) -> Result<()> {
    let p = f.palette;
    let rows = f.visible_rows.min(f.items.len().saturating_sub(f.scroll));
    let h = lay.height(f.visible_rows.max(rows));
    let text = brush(rt, p.text)?;
    let sub = brush(rt, p.subtext)?;
    let accent = brush(rt, p.accent)?;
    let sel = brush(rt, p.selected)?;
    let input_bg = brush(rt, p.input_bg)?;
    let border = brush(rt, p.border)?;
    // SAFETY: drawing calls between BeginDraw/EndDraw issued by the caller.
    unsafe {
        rt.Clear(Some(&color(p.bg)));
        rt.DrawRectangle(&rect(0.5, 0.5, lay.width - 0.5, h - 0.5), &border, 1.0, None);
        let input = D2D1_ROUNDED_RECT { rect: rect(lay.pad, lay.pad, lay.width - lay.pad, lay.pad + lay.input_h), radiusX: 6.0 * lay.scale, radiusY: 6.0 * lay.scale };
        rt.FillRoundedRectangle(&input, &input_bg);
        if let Some(q) = f.query {
            let (s, b) = if q.is_empty() { ("Search apps, files, folders, web…", &sub) } else { (q, &text) };
            let w = wide(s);
            rt.DrawText(
                &w,
                &fonts.input,
                &rect(lay.pad * 2.0, lay.pad, lay.width - lay.pad * 2.0, lay.pad + lay.input_h),
                b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        for (i, item) in f.items.iter().enumerate().skip(f.scroll).take(rows) {
            let row = i - f.scroll;
            let top = lay.list_top() + row as f32 * lay.row_h;
            let r = rect(lay.pad * 0.5, top, lay.width - lay.pad * 0.5, top + lay.row_h);
            if i == f.selected {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 5.0 * lay.scale, radiusY: 5.0 * lay.scale }, &sel);
            } else if f.hover == Some(i) {
                let hover = brush(rt, blend(p.bg, p.selected))?;
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 5.0 * lay.scale, radiusY: 5.0 * lay.scale }, &hover);
            }
            // Icon.
            let ix = lay.pad * 1.5;
            let iy = top + (lay.row_h - lay.icon) / 2.0;
            match icons.icon(rt, item) {
                Some(bmp) => rt.DrawBitmap(&bmp, Some(&rect(ix, iy, ix + lay.icon, iy + lay.icon)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None),
                None => {
                    let glyph = match item.kind {
                        Kind::Web => "🌐",
                        Kind::Command => "⌘",
                        Kind::Folder | Kind::Favorite | Kind::Recent => "📁",
                        _ => "📄",
                    };
                    let g = wide(glyph);
                    rt.DrawText(&g, &fonts.title, &rect(ix, iy, ix + lay.icon, iy + lay.icon), &accent, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, DWRITE_MEASURING_MODE_NATURAL);
                }
            }
            // Title with highlighted ranges, subtitle below.
            let tx = ix + lay.icon + lay.pad;
            let tw = lay.width - tx - lay.pad * 5.0;
            let title = wide(&item.title);
            let layout = fonts.dw.CreateTextLayout(&title, &fonts.title, tw, lay.row_h * 0.55)?;
            for (start, len) in crate::portable::utf16_ranges(&item.title, &item.highlight) {
                let range = DWRITE_TEXT_RANGE { startPosition: start, length: len };
                layout.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, range)?;
                layout.SetDrawingEffect(&accent.cast::<windows::core::IUnknown>()?, range)?;
            }
            rt.DrawTextLayout(D2D_POINT_2F { x: tx, y: top + lay.row_h * 0.06 }, &layout, &text, D2D1_DRAW_TEXT_OPTIONS_NONE);
            let subtitle = wide(&item.subtitle);
            rt.DrawText(
                &subtitle,
                &fonts.sub,
                &rect(tx, top + lay.row_h * 0.52, tx + tw, top + lay.row_h * 0.95),
                &sub,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            // Kind badge on the right.
            let badge = match item.kind {
                Kind::App => "App",
                Kind::Folder => "Folder",
                Kind::File => "File",
                Kind::Command => "Command",
                Kind::Web => "Web",
                Kind::Favorite => "Favorite",
                Kind::Recent => "Recent",
            };
            let b = wide(badge);
            let bb = brush(rt, p.badge)?;
            rt.DrawText(
                &b,
                &fonts.footer,
                &rect(lay.width - lay.pad * 5.5, top, lay.width - lay.pad, top + lay.row_h),
                &bb,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        let fy = lay.list_top() + f.visible_rows.max(rows) as f32 * lay.row_h;
        let foot = wide(f.footer);
        rt.DrawText(&foot, &fonts.footer, &rect(lay.pad, fy, lay.width - lay.pad, fy + lay.footer_h), &sub, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
    }
    Ok(())
}

fn blend(a: u32, b: u32) -> u32 {
    let ch = |s: u32| (((a >> s) & 0xFF) + ((b >> s) & 0xFF)) / 2;
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

/// Shared D2D factory (single-threaded: all drawing happens on the UI thread).
pub fn factory() -> Result<ID2D1Factory> {
    // SAFETY: plain factory creation.
    unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
}
