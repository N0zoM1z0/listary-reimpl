//! Global keyboard input: double-Ctrl, chord hotkeys, Quick Switch's Ctrl+G
//! inside file dialogs, and type-to-search in Explorer / file dialogs.
//!
//! Double-Ctrl and the context-sensitive keys need a low-level keyboard hook
//! (`WH_KEYBOARD_LL`, runs on our UI thread, no DLL injection). Plain chords
//! go through `RegisterHotKey`. The hook only posts messages to the main
//! window and returns quickly.

use crate::shellwin::{self, WindowKind};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_APP_SHOW: u32 = WM_APP + 1;
pub const WM_APP_QUICK_SWITCH: u32 = WM_APP + 2;
/// wparam = UTF-16 code unit typed, lparam = target window.
pub const WM_APP_TYPE_TO_SEARCH: u32 = WM_APP + 3;

const TAP_MAX_MS: u32 = 300;
const GAP_MAX_MS: u32 = 400;

static TARGET: AtomicIsize = AtomicIsize::new(0);
static DOUBLE_CTRL: AtomicBool = AtomicBool::new(true);
static QUICK_SWITCH_KEY: AtomicU32 = AtomicU32::new(0); // vk with Ctrl, 0 = off
static TYPE_TO_SEARCH: AtomicBool = AtomicBool::new(true);
static SUSPENDED: AtomicBool = AtomicBool::new(false);

// Double-Ctrl state (only touched on the hook thread).
static CTRL_DOWN_AT: AtomicU32 = AtomicU32::new(0);
static CTRL_CLEAN: AtomicBool = AtomicBool::new(false);
static LAST_TAP_AT: AtomicU32 = AtomicU32::new(0);
static OTHER_KEY_DOWN: AtomicBool = AtomicBool::new(false);

pub struct Config {
    pub double_ctrl: bool,
    /// Ctrl+<vk> that triggers Quick Switch in file dialogs (0 = off).
    pub quick_switch_vk: u32,
    pub type_to_search: bool,
}

/// Install the hook; messages go to `target`.
pub fn install(target: HWND, cfg: &Config) -> windows::core::Result<HHOOK> {
    TARGET.store(target.0 as isize, Ordering::SeqCst);
    reconfigure(cfg);
    // SAFETY: global LL hook procedure in this module.
    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc_ll), None, 0) }
}

pub fn reconfigure(cfg: &Config) {
    DOUBLE_CTRL.store(cfg.double_ctrl, Ordering::SeqCst);
    QUICK_SWITCH_KEY.store(cfg.quick_switch_vk, Ordering::SeqCst);
    TYPE_TO_SEARCH.store(cfg.type_to_search, Ordering::SeqCst);
}

/// Pause everything while the launcher itself has focus.
pub fn suspend(on: bool) {
    SUSPENDED.store(on, Ordering::SeqCst);
}

fn target() -> HWND {
    HWND(TARGET.load(Ordering::SeqCst) as *mut _)
}

fn is_ctrl(vk: u32) -> bool {
    vk == VK_CONTROL.0 as u32 || vk == VK_LCONTROL.0 as u32 || vk == VK_RCONTROL.0 as u32
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: plain query.
    unsafe { GetAsyncKeyState(vk.0 as i32) < 0 }
}

unsafe extern "system" fn proc_ll(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for WH_KEYBOARD_LL lparam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let injected = k.flags.0 & LLKHF_INJECTED.0 != 0;
        let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
        // A Listary menu that could not take the foreground still gets its keys.
        if down && crate::popupmenu::is_open() && crate::popupmenu::key_from_hook(k.vkCode) {
            return LRESULT(1);
        }
        if !injected && handle(k.vkCode, k.time, down) {
            return LRESULT(1); // swallow
        }
    }
    // SAFETY: pass the event on.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Returns true to swallow the key.
fn handle(vk: u32, time: u32, down: bool) -> bool {
    // Double Ctrl.
    if is_ctrl(vk) {
        if down {
            if !CTRL_CLEAN.load(Ordering::Relaxed) && CTRL_DOWN_AT.load(Ordering::Relaxed) == 0 {
                CTRL_DOWN_AT.store(time, Ordering::Relaxed);
                CTRL_CLEAN.store(true, Ordering::Relaxed);
                OTHER_KEY_DOWN.store(false, Ordering::Relaxed);
            }
        } else {
            let started = CTRL_DOWN_AT.swap(0, Ordering::Relaxed);
            let clean = CTRL_CLEAN.swap(false, Ordering::Relaxed) && !OTHER_KEY_DOWN.load(Ordering::Relaxed);
            if clean && time.wrapping_sub(started) <= TAP_MAX_MS {
                let last = LAST_TAP_AT.load(Ordering::Relaxed);
                if last != 0 && time.wrapping_sub(last) <= GAP_MAX_MS {
                    LAST_TAP_AT.store(0, Ordering::Relaxed);
                    if DOUBLE_CTRL.load(Ordering::SeqCst) && !shellwin::foreground_is_fullscreen() {
                        crate::util::post(target(), WM_APP_SHOW, 0, 0);
                    }
                } else {
                    LAST_TAP_AT.store(time, Ordering::Relaxed);
                }
            } else {
                LAST_TAP_AT.store(0, Ordering::Relaxed);
            }
        }
        return false;
    }
    if down {
        OTHER_KEY_DOWN.store(true, Ordering::Relaxed);
        LAST_TAP_AT.store(0, Ordering::Relaxed);
    } else {
        return false;
    }
    if SUSPENDED.load(Ordering::SeqCst) {
        return false;
    }

    // Context-sensitive keys: only over Explorer / file dialogs.
    let qs = QUICK_SWITCH_KEY.load(Ordering::SeqCst);
    let ctrl = key_down(VK_CONTROL);
    let alt = key_down(VK_MENU);
    let win = key_down(VK_LWIN) || key_down(VK_RWIN);
    if qs != 0 && vk == qs && ctrl && !alt && !win {
        let fg = shellwin::foreground();
        if shellwin::classify(fg).is_dialog() {
            crate::util::post(target(), WM_APP_QUICK_SWITCH, 0, fg.0 as isize);
            return true;
        }
        return false;
    }
    if TYPE_TO_SEARCH.load(Ordering::SeqCst) && !ctrl && !alt && !win {
        let is_letter_or_digit = (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk);
        if is_letter_or_digit {
            let fg = shellwin::foreground();
            if matches!(shellwin::classify(fg), WindowKind::Explorer | WindowKind::FileDialog) && shellwin::focus_in_item_view(fg) {
                // (Third-party file managers keep their own type-ahead.)
                let ch = if (0x41..=0x5A).contains(&vk) { vk + 0x20 } else { vk };
                crate::util::post(target(), WM_APP_TYPE_TO_SEARCH, ch as usize, fg.0 as isize);
                return true;
            }
        }
    }
    false
}

/// Parse `"Ctrl+Alt+Space"` into `RegisterHotKey` modifiers and a virtual key.
pub fn parse_chord(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key = None;
    for part in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" => mods |= MOD_WIN,
            "space" => key = Some(VK_SPACE.0 as u32),
            "tab" => key = Some(VK_TAB.0 as u32),
            "enter" => key = Some(VK_RETURN.0 as u32),
            p if p.len() == 1 && p.as_bytes()[0].is_ascii_alphanumeric() => key = Some(p.as_bytes()[0].to_ascii_uppercase() as u32),
            p if p.starts_with('f') && p[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) => {
                key = Some(VK_F1.0 as u32 + p[1..].parse::<u32>().unwrap() - 1)
            }
            _ => return None,
        }
    }
    key.map(|k| (mods | MOD_NOREPEAT, k))
}

/// Register a chord hotkey on `hwnd` (WM_HOTKEY with `id`).
pub fn register_chord(hwnd: HWND, id: i32, chord: &str) -> bool {
    match parse_chord(chord) {
        // SAFETY: plain registration on our window.
        Some((mods, vk)) => unsafe { RegisterHotKey(hwnd, id, mods, vk).is_ok() },
        None => false,
    }
}
