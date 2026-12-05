//! Direct2D / DirectWrite drawing of the launcher (everything except the
//! native edit control). Drawing goes through a plain `ID2D1RenderTarget`, so
//! the same code renders to the window and to an offscreen WIC bitmap
//! (`--screenshot`).

use crate::items::{Item, Kind};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{Interface, PCWSTR, Result, w};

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
///
/// ```text
///  ┌──────────────────────────────────────────────┐
///  │  🔍  query                                    │  input_h
///  ├──────────────────────────────────────────────┤  divider
///  │ ╭──────────────────────────────────────────╮ │
///  │ │ [icon] Title                    Open ↵   │ │  row_h, inset by pad
///  │ │        subtitle                          │ │
///  │ ╰──────────────────────────────────────────╯ │
///  ├──────────────────────────────────────────────┤  divider
///  │ status                              key hints│  footer_h
///  └──────────────────────────────────────────────┘
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub scale: f32,
    pub width: f32,
    /// Horizontal inset of rows from the window edge.
    pub pad: f32,
    pub input_h: f32,
    pub row_h: f32,
    pub footer_h: f32,
    pub icon: f32,
    /// Compact search bar: the query line at the bottom, results above it
    /// (the reference's one-line bar in file managers), no footer.
    pub flip: bool,
    input_font: f32,
}

impl Layout {
    pub fn new(scale: f32) -> Layout {
        Layout {
            scale,
            width: 680.0 * scale,
            pad: 8.0 * scale,
            input_h: 58.0 * scale,
            row_h: 52.0 * scale,
            footer_h: 34.0 * scale,
            icon: 32.0 * scale,
            flip: false,
            input_font: 20.0 * scale,
        }
    }

    /// The one-line search bar opened by typing in a folder.
    pub fn compact(scale: f32) -> Layout {
        Layout {
            scale,
            width: 460.0 * scale,
            pad: 6.0 * scale,
            input_h: 42.0 * scale,
            row_h: 48.0 * scale,
            footer_h: 0.0,
            icon: 28.0 * scale,
            flip: true,
            input_font: 16.0 * scale,
        }
    }
    /// Gap between the divider and the first row (and after the last).
    fn gap(&self) -> f32 {
        6.0 * self.scale
    }
    pub fn list_top(&self) -> f32 {
        if self.flip { self.gap() } else { self.input_h + self.gap() }
    }
    pub fn height(&self, rows: usize) -> f32 {
        let list = if rows > 0 { rows as f32 * self.row_h + self.gap() * 2.0 } else { 0.0 };
        self.input_h + list + self.footer_h
    }
    /// Top of the query line for a window showing `rows` rows.
    pub fn input_top(&self, rows: usize) -> f32 {
        if self.flip { self.height(rows) - self.input_h } else { 0.0 }
    }
    /// Row index under a client-area y coordinate.
    pub fn row_at(&self, y: f32) -> Option<usize> {
        let top = self.list_top();
        (y >= top).then(|| ((y - top) / self.row_h) as usize)
    }
    /// Left edge of the query text (after the search glyph).
    pub fn input_text_left(&self) -> f32 {
        if self.flip { 40.0 * self.scale } else { 52.0 * self.scale }
    }
    /// Rows of the action list are single-line.
    pub fn with_compact_rows(mut self, compact: bool) -> Layout {
        let normal = if self.flip { 48.0 } else { 52.0 };
        self.row_h = if compact { 40.0 } else { normal } * self.scale;
        self
    }
    /// Height of the query font (the edit control's font, in pixels).
    pub fn input_font_px(&self) -> f32 {
        self.input_font
    }
}

pub struct Fonts {
    pub dw: IDWriteFactory,
    title: IDWriteTextFormat,
    sub: IDWriteTextFormat,
    label: IDWriteTextFormat,
    footer: IDWriteTextFormat,
    footer_right: IDWriteTextFormat,
    input: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
    chip: IDWriteTextFormat,
    header: IDWriteTextFormat,
}

impl Fonts {
    pub fn new(scale: f32) -> Result<Fonts> {
        // SAFETY: plain factory creation.
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let make = |family: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
            // SAFETY: valid font family/locale strings.
            unsafe {
                let f = dw.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * scale, w!(""))?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let sign = dw.CreateEllipsisTrimmingSign(&f)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                f.SetTrimming(&trim, &sign)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetTextAlignment(align)?;
                Ok(f)
            }
        };
        let ui = w!("Segoe UI");
        let lead = DWRITE_TEXT_ALIGNMENT_LEADING;
        let trail = DWRITE_TEXT_ALIGNMENT_TRAILING;
        Ok(Fonts {
            title: make(ui, 15.0, DWRITE_FONT_WEIGHT_NORMAL, lead)?,
            sub: make(ui, 12.0, DWRITE_FONT_WEIGHT_NORMAL, lead)?,
            label: make(ui, 11.5, DWRITE_FONT_WEIGHT_NORMAL, trail)?,
            footer: make(ui, 11.5, DWRITE_FONT_WEIGHT_NORMAL, lead)?,
            footer_right: make(ui, 11.5, DWRITE_FONT_WEIGHT_NORMAL, trail)?,
            input: make(ui, 20.0, DWRITE_FONT_WEIGHT_NORMAL, lead)?,
            // Symbol font present on Windows 10 and 11.
            glyph: make(w!("Segoe MDL2 Assets"), 16.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            chip: make(ui, 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead)?,
            header: make(ui, 11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead)?,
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
    /// Left: status / match count. Right: key hints.
    pub footer: (&'a str, &'a str),
    /// Draw the query text too (offscreen rendering has no edit control).
    pub query: Option<&'a str>,
    pub palette: Palette,
    /// Draw our own 1-px frame (Windows 10; Windows 11 draws one around
    /// its rounded corners).
    pub border: bool,
    /// Action mode: the item the actions apply to, shown before the query.
    pub chip: Option<&'a str>,
}

pub trait IconSource {
    /// Bitmap for `item`, created for `rt` (None = draw a glyph instead).
    fn icon(&mut self, rt: &ID2D1RenderTarget, item: &Item) -> Option<ID2D1Bitmap>;
    /// The icon is still loading (leave its place empty for now).
    fn pending(&self, _item: &Item) -> bool {
        false
    }
}

fn brush(rt: &ID2D1RenderTarget, rgb: u32) -> Result<ID2D1SolidColorBrush> {
    // SAFETY: plain resource creation.
    unsafe { rt.CreateSolidColorBrush(&color(rgb), None) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Segoe MDL2 Assets code points.
const GLYPH_SEARCH: &str = "\u{E721}";
const GLYPH_GLOBE: &str = "\u{E774}";
const GLYPH_COMMAND: &str = "\u{E756}";
const GLYPH_FOLDER: &str = "\u{E8B7}";
const GLYPH_PAGE: &str = "\u{E7C3}";

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::App => "App",
        Kind::Folder => "Folder",
        Kind::File => "File",
        Kind::Command => "Command",
        Kind::Web => "Web",
        Kind::Favorite => "Favorite",
        Kind::Recent => "Recent",
        Kind::Action | Kind::Header => "",
    }
}

/// Width of the action-mode chip (`name ›`) shown before the query.
pub fn chip_width(fonts: &Fonts, label: &str, scale: f32) -> f32 {
    text_width(fonts, &fonts.chip, &chip_text(label)) + 20.0 * scale
}

fn chip_text(label: &str) -> String {
    let short: String = if label.chars().count() > 28 { label.chars().take(27).chain(['…']).collect() } else { label.to_string() };
    format!("{short}  \u{203A}")
}

pub fn draw(rt: &ID2D1RenderTarget, fonts: &Fonts, lay: &Layout, f: &Frame<'_>, icons: &mut dyn IconSource) -> Result<()> {
    let p = f.palette;
    let s = lay.scale;
    let rows = f.visible_rows.min(f.items.len().saturating_sub(f.scroll));
    let h = lay.height(f.visible_rows.max(rows));
    let text = brush(rt, p.text)?;
    let sub = brush(rt, p.subtext)?;
    let accent = brush(rt, p.accent)?;
    let sel = brush(rt, p.selected)?;
    let hover = brush(rt, blend(p.bg, p.selected))?;
    let border = brush(rt, p.border)?;
    let badge = brush(rt, p.badge)?;
    let draw_text = |t: &str, fmt: &IDWriteTextFormat, r: D2D_RECT_F, b: &ID2D1SolidColorBrush| {
        let w = wide(t);
        // SAFETY: drawing between BeginDraw/EndDraw.
        unsafe { rt.DrawText(&w, fmt, &r, b, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL) };
    };
    // SAFETY: drawing calls between BeginDraw/EndDraw issued by the caller.
    unsafe {
        rt.Clear(Some(&color(p.bg)));
        if f.border {
            rt.DrawRectangle(&rect(0.5, 0.5, lay.width - 0.5, h - 0.5), &border, 1.0, None);
        }

        // Query area: search glyph, (offscreen) query text, divider.
        let it = lay.input_top(f.visible_rows.max(rows));
        let glyph_x = if lay.flip { 10.0 * s } else { 16.0 * s };
        draw_text(GLYPH_SEARCH, &fonts.glyph, rect(glyph_x, it, glyph_x + 24.0 * s, it + lay.input_h), &sub);
        let mut qx = lay.input_text_left();
        if let Some(label) = f.chip {
            let w = chip_width(fonts, label, s);
            let (ch, cy) = (30.0 * s, it + lay.input_h / 2.0);
            let r = rect(qx, cy - ch / 2.0, qx + w, cy + ch / 2.0);
            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 6.0 * s, radiusY: 6.0 * s }, &sel);
            draw_text(&chip_text(label), &fonts.chip, rect(r.left + 10.0 * s, r.top, r.right - 6.0 * s, r.bottom), &accent);
            qx += w + 10.0 * s;
        }
        if let Some(q) = f.query {
            let hint = if f.chip.is_some() { "Search actions…" } else { "Search apps, files, folders, web…" };
            let (t, b) = if q.is_empty() { (hint, &sub) } else { (q, &text) };
            draw_text(t, &fonts.input, rect(qx, it, lay.width - 16.0 * s, it + lay.input_h), b);
        }
        let line = |y: f32| rt.FillRectangle(&rect(0.0, y, lay.width, y + s.max(1.0)), &border);
        if lay.flip {
            if rows > 0 {
                line(it); // results above the query line
            }
        } else {
            line(lay.input_h - s.max(1.0));
        }

        // Rows.
        let radius = 8.0 * s;
        for (i, item) in f.items.iter().enumerate().skip(f.scroll).take(rows) {
            let row = i - f.scroll;
            let top = lay.list_top() + row as f32 * lay.row_h;
            if item.kind == Kind::Header {
                // Group title: small, muted, aligned with the row text.
                let x = lay.pad + 12.0 * s;
                draw_text(&item.title, &fonts.header, rect(x, top + lay.row_h * 0.25, lay.width - lay.pad, top + lay.row_h), &sub);
                continue;
            }
            let r = rect(lay.pad, top + 1.0 * s, lay.width - lay.pad, top + lay.row_h - 1.0 * s);
            let selected = i == f.selected;
            if selected {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &sel);
            } else if f.hover == Some(i) {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &hover);
            }
            // Icon (shell icon, or a symbol for web searches / commands).
            let compact = item.kind == Kind::Action;
            let icon_size = if compact { 26.0 * s } else { lay.icon };
            let ix = lay.pad + 12.0 * s + (lay.icon - icon_size) / 2.0;
            let iy = top + (lay.row_h - icon_size) / 2.0;
            let icon_rect = rect(ix, iy, ix + icon_size, iy + icon_size);
            let bitmap = if item.glyph.is_some() { None } else { icons.icon(rt, item) };
            match bitmap {
                Some(bmp) => rt.DrawBitmap(&bmp, Some(&icon_rect), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None),
                None if icons.pending(item) => {}
                None => {
                    let glyph = item.glyph.unwrap_or(match item.kind {
                        Kind::Web => GLYPH_GLOBE,
                        Kind::Command => GLYPH_COMMAND,
                        Kind::Folder | Kind::Favorite | Kind::Recent => GLYPH_FOLDER,
                        _ => GLYPH_PAGE,
                    });
                    let chip = D2D1_ROUNDED_RECT { rect: icon_rect, radiusX: 6.0 * s, radiusY: 6.0 * s };
                    rt.FillRoundedRectangle(&chip, if selected { &hover } else { &sel });
                    draw_text(glyph, &fonts.glyph, icon_rect, &accent);
                }
            }
            // Right: an "Enter" key cap on the selected row, the kind elsewhere.
            let label_w = 84.0 * s;
            let right = lay.width - lay.pad - 12.0 * s;
            let label_r = rect(right - label_w, top, right, top + lay.row_h);
            if selected {
                key_cap(rt, fonts, "Enter", D2D_POINT_2F { x: right, y: top + lay.row_h / 2.0 }, s, &border, &sub)?;
            } else if compact {
                draw_text(&item.subtitle, &fonts.label, label_r, &badge); // shortcut hint
            } else {
                draw_text(kind_label(item.kind), &fonts.label, label_r, &badge);
            }
            // Title with highlighted ranges, subtitle below (one line for actions).
            let tx = lay.pad + 12.0 * s + lay.icon + 12.0 * s;
            let tw = (label_r.left - 8.0 * s - tx).max(10.0);
            let title = wide(&item.title);
            let line_h = if compact { lay.row_h } else { lay.row_h * 0.5 };
            let layout = fonts.dw.CreateTextLayout(&title, &fonts.title, tw, line_h)?;
            for (start, len) in crate::portable::utf16_ranges(&item.title, &item.highlight) {
                let range = DWRITE_TEXT_RANGE { startPosition: start, length: len };
                layout.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, range)?;
                layout.SetDrawingEffect(&accent.cast::<windows::core::IUnknown>()?, range)?;
            }
            if compact {
                rt.DrawTextLayout(D2D_POINT_2F { x: tx, y: top }, &layout, &text, D2D1_DRAW_TEXT_OPTIONS_NONE);
                continue;
            }
            rt.DrawTextLayout(D2D_POINT_2F { x: tx, y: top + lay.row_h * 0.07 }, &layout, &text, D2D1_DRAW_TEXT_OPTIONS_NONE);
            let subtitle = fit_path(fonts, &item.subtitle, tw);
            draw_text(&subtitle, &fonts.sub, rect(tx, top + lay.row_h * 0.5, tx + tw, top + lay.row_h * 0.92), &sub);
        }

        // Scroll position when there are more rows than fit.
        if f.items.len() > f.visible_rows && f.visible_rows > 0 {
            let track_top = lay.list_top();
            let track_h = f.visible_rows as f32 * lay.row_h;
            let thumb_h = (track_h * f.visible_rows as f32 / f.items.len() as f32).max(24.0 * s);
            let max_scroll = (f.items.len() - f.visible_rows) as f32;
            let y = track_top + (track_h - thumb_h) * (f.scroll as f32 / max_scroll).min(1.0);
            let x = lay.width - 4.0 * s;
            let thumb = D2D1_ROUNDED_RECT { rect: rect(x - 1.5 * s, y, x + 1.5 * s, y + thumb_h), radiusX: 1.5 * s, radiusY: 1.5 * s };
            rt.FillRoundedRectangle(&thumb, &border);
        }

        // Footer: divider, status left, key hints right.
        if lay.footer_h > 0.0 {
            let fy = h - lay.footer_h;
            if rows > 0 {
                line(fy); // (with no rows the query divider already separates)
            }
            let fr = rect(16.0 * s, fy, lay.width - 16.0 * s, h);
            draw_text(f.footer.0, &fonts.footer, fr, &sub);
            draw_text(f.footer.1, &fonts.footer_right, fr, &badge);
        }
    }
    Ok(())
}

/// Width of `t` in `fmt`.
fn text_width(fonts: &Fonts, fmt: &IDWriteTextFormat, t: &str) -> f32 {
    let w = wide(t);
    // SAFETY: plain DirectWrite layout + metrics query.
    unsafe {
        fonts
            .dw
            .CreateTextLayout(&w, fmt, 100_000.0, 100.0)
            .and_then(|l| {
                let mut m = DWRITE_TEXT_METRICS::default();
                l.GetMetrics(&mut m).map(|_| m.widthIncludingTrailingWhitespace)
            })
            .unwrap_or(0.0)
    }
}

/// Shorten a path in the middle so the informative end stays visible:
/// `C:\Users\me\…\project\src`. Other text is returned unchanged
/// (DirectWrite trims it at the end).
fn fit_path(fonts: &Fonts, path: &str, max_w: f32) -> String {
    let is_path = path.len() > 3 && (path.as_bytes()[1] == b':' || path.starts_with("\\\\"));
    if !is_path || text_width(fonts, &fonts.sub, path) <= max_w {
        return path.to_string();
    }
    let parts: Vec<&str> = path.split('\\').collect();
    if parts.len() < 3 {
        return path.to_string();
    }
    // Keep the root and as many trailing components as fit.
    let head = parts[0];
    let mut best = format!("{head}\\…\\{}", parts[parts.len() - 1]);
    for k in (1..parts.len() - 1).rev() {
        let candidate = format!("{head}\\…\\{}", parts[k..].join("\\"));
        if text_width(fonts, &fonts.sub, &candidate) <= max_w {
            best = candidate;
        } else {
            break;
        }
    }
    best
}

/// A small outlined key cap (`Enter`) whose right edge / vertical centre is `at`.
fn key_cap(rt: &ID2D1RenderTarget, fonts: &Fonts, key: &str, at: D2D_POINT_2F, s: f32, frame: &ID2D1SolidColorBrush, ink: &ID2D1SolidColorBrush) -> Result<()> {
    let (right, cy) = (at.x, at.y);
    let tw = text_width(fonts, &fonts.footer, key);
    let (w, h) = (tw + 14.0 * s, 20.0 * s);
    let r = rect(right - w, cy - h / 2.0, right, cy + h / 2.0);
    let k = wide(key);
    // SAFETY: drawing between BeginDraw/EndDraw.
    unsafe {
        rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 4.0 * s, radiusY: 4.0 * s }, frame, s.max(1.0), None);
        let inner = rect(r.left + 7.0 * s, r.top, r.right - 7.0 * s, r.bottom);
        rt.DrawText(&k, &fonts.footer, &inner, ink, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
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
