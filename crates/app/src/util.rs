//! Small Win32 helpers shared by the UI modules.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::PCWSTR;

/// NUL-terminated UTF-16 copy of `s`.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Keeps a NUL-terminated buffer alive while handing out a `PCWSTR`.
pub struct WStr(Vec<u16>);

impl WStr {
    pub fn new(s: &str) -> WStr {
        WStr(wide(s))
    }
    pub fn pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
}

/// Read a NUL-terminated or full UTF-16 buffer.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Post a message without caring whether the window still exists.
pub fn post(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) {
    // SAFETY: PostMessageW only reads its arguments.
    unsafe {
        let _ = PostMessageW(hwnd, msg, WPARAM(wparam), LPARAM(lparam));
    }
}

/// Simple file logger in the data directory (no telemetry: local only).
pub fn log(msg: &str) {
    use std::io::Write;
    if let Some(dir) = std::env::var_os("APPDATA") {
        let d = std::path::Path::new(&dir).join("listary-reimpl");
        let _ = std::fs::create_dir_all(&d);
        let p = d.join("app.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "[{}] {msg}", crate::portable::now());
        }
    }
}

/// Run this thread's message loop for `d` (offscreen checks).
pub fn pump_for(d: std::time::Duration) {
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
    let end = std::time::Instant::now() + d;
    let mut msg = MSG::default();
    while std::time::Instant::now() < end {
        // SAFETY: standard message pumping on this thread.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// `LR_TRACE=1`: print how long UI steps take (stderr), for diagnosis.
pub fn trace(what: &str, since: std::time::Instant) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("LR_TRACE").is_some()) {
        eprintln!("[trace] {what}: {:.1} ms", since.elapsed().as_secs_f64() * 1e3);
    }
}

/// A window's title.
pub fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: buffer sized as passed.
    let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}
