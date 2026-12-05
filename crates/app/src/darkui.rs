//! The native dialogs (Options, Favorites, the favorite name box) in the
//! app's colours, light or dark like the launcher:
//!
//! * the title bar through DWM (`DWMWA_USE_IMMERSIVE_DARK_MODE`);
//! * background, labels, edit boxes and lists through `WM_CTLCOLOR*` and
//!   `WM_ERASEBKGND`, from the launcher's palette;
//! * buttons, edit borders and scroll bars through the system's dark
//!   control themes (`DarkMode_Explorer`, `DarkMode_CFD`).
//!
//! A themed check box draws its text black whatever `WM_CTLCOLORBTN` says,
//! so the dialogs pair a text-less check box with a clickable label.

use crate::render::Palette;
use crate::util::WStr;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

thread_local! {
    /// Top-level dialog → its palette.
    static PALETTES: RefCell<HashMap<isize, Palette>> = RefCell::new(HashMap::new());
    /// Solid brushes by colour (few, kept for the process).
    static BRUSHES: RefCell<HashMap<u32, isize>> = RefCell::new(HashMap::new());
}

static OFFSCREEN: AtomicBool = AtomicBool::new(false);

/// Screenshot checks: dialogs are created transparent, click-through and
/// never activated.
pub fn set_offscreen(on: bool) {
    OFFSCREEN.store(on, Ordering::SeqCst);
}

pub fn offscreen() -> bool {
    OFFSCREEN.load(Ordering::SeqCst)
}

/// Extra extended styles for a dialog window.
pub fn ex_style() -> WINDOW_EX_STYLE {
    if offscreen() { WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT } else { WINDOW_EX_STYLE(0) }
}

thread_local! {
    static FORCED: std::cell::Cell<Option<Palette>> = const { std::cell::Cell::new(None) };
}

/// Screenshot checks: a given palette instead of the launcher's.
pub fn force_palette(p: Option<Palette>) {
    FORCED.with(|f| f.set(p));
}

/// The palette the dialogs use now (the launcher's).
pub fn palette() -> Palette {
    FORCED.with(|f| f.get()).unwrap_or_else(crate::app::current_palette)
}

fn colorref(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF))
}

fn brush(rgb: u32) -> HBRUSH {
    BRUSHES.with(|b| {
        let mut b = b.borrow_mut();
        // SAFETY: plain brush creation; kept for the process.
        HBRUSH(*b.entry(rgb).or_insert_with(|| unsafe { CreateSolidBrush(colorref(rgb)).0 as isize }) as *mut _)
    })
}

fn is_dark(p: &Palette) -> bool {
    p.bg != crate::render::LIGHT.bg
}

fn palette_of(hwnd: HWND) -> Palette {
    // SAFETY: plain query.
    let top = unsafe { GetAncestor(hwnd, GA_ROOT) };
    PALETTES.with(|m| m.borrow().get(&(top.0 as isize)).copied()).unwrap_or_else(palette)
}

/// Colour `hwnd` and its controls with `p` (call after creating the
/// controls; again when the theme changes).
pub fn style(hwnd: HWND, p: Palette) {
    PALETTES.with(|m| {
        let mut m = m.borrow_mut();
        // SAFETY: plain query (forget windows that are gone).
        m.retain(|h, _| unsafe { IsWindow(HWND(*h as *mut _)).as_bool() });
        m.insert(hwnd.0 as isize, p);
    });
    let dark = is_dark(&p);
    // SAFETY: attribute and theme changes on our own windows.
    unsafe {
        if offscreen() {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
        }
        let v = BOOL::from(dark);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const _ as *const _, std::mem::size_of::<BOOL>() as u32);
        unsafe extern "system" fn each(child: HWND, lp: LPARAM) -> BOOL {
            let dark = lp.0 != 0;
            let class = crate::shellwin::class_name(child).to_ascii_lowercase();
            // SAFETY: plain query.
            let multiline = class == "edit" && unsafe { GetWindowLongW(child, GWL_STYLE) } as u32 & ES_MULTILINE as u32 != 0;
            let theme = match class.as_str() {
                // (its scroll bar only turns dark with the Explorer theme)
                "edit" if multiline => Some(if dark { "DarkMode_Explorer" } else { "Explorer" }),
                "button" | "listbox" => Some(if dark { "DarkMode_Explorer" } else { "Explorer" }),
                "edit" | "combobox" => Some(if dark { "DarkMode_CFD" } else { "" }),
                _ => None,
            };
            if let Some(t) = theme {
                let w = WStr::new(t);
                // SAFETY: theme change on our own control.
                unsafe {
                    let _ = SetWindowTheme(child, if t.is_empty() { PCWSTR::null() } else { w.pcwstr() }, PCWSTR::null());
                }
            }
            true.into()
        }
        let _ = EnumChildWindows(hwnd, Some(each), LPARAM(dark as isize));
        let _ = RedrawWindow(hwnd, None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
    }
}

/// The dialog's colour messages; `None` for everything else.
pub fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let p = || palette_of(hwnd);
    match msg {
        WM_ERASEBKGND => {
            let p = p();
            let mut rc = RECT::default();
            // SAFETY: filling the DC we were given.
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
                FillRect(HDC(wparam.0 as *mut _), &rc, brush(p.bg));
            }
            Some(LRESULT(1))
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let p = p();
            let ctl = HWND(lparam.0 as *mut _);
            // Edit boxes (read-only ones come as WM_CTLCOLORSTATIC) and lists
            // sit on the input colour; labels and buttons on the window's.
            let input = matches!(msg, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX) || crate::shellwin::class_name(ctl).eq_ignore_ascii_case("edit");
            let bg = if input { p.input_bg } else { p.bg };
            let hdc = HDC(wparam.0 as *mut _);
            // SAFETY: colours on the DC the control paints with.
            unsafe {
                SetTextColor(hdc, colorref(p.text));
                SetBkColor(hdc, colorref(bg));
            }
            Some(LRESULT(brush(bg).0 as isize))
        }
        _ => None,
    }
}
