//! Stand-in dialogs for the Win32 file-app adapters (test fixture).
//!
//! Copied as `WinRAR.exe` / `Explzh.exe`; the file name picks the layout:
//!
//! * `WinRAR.exe`: `#32770` with tab control 12320 and a `#32770` page
//!   holding the path combo box 101 (edit 1001) and the "Display" button 102.
//! * `Explzh.exe`: the extract dialog (edit 1001, "Display" button 1230), or
//!   with `--settings` the tabbed dialog (tab 1292, path edit 1314).
//!
//! Clicking "Display" sets the window title to `displayed:<path>`.
//! Usage: `<exe> [--settings] [--offscreen] [initial folder]`

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    win::run();
}

#[cfg(windows)]
mod win {
    use windows::Win32::Foundation::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Controls::{ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx};
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCWSTR, w};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// The top-level dialog whose title reports clicks.
    static mut TOP: HWND = HWND(std::ptr::null_mut());
    /// The path edit read when "Display" is clicked.
    static mut EDIT: HWND = HWND(std::ptr::null_mut());

    unsafe extern "system" fn on_command(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, display_id: usize) -> LRESULT {
        // SAFETY: single-threaded fixture; statics written before the message loop.
        unsafe {
            if msg == WM_COMMAND && (wparam.0 & 0xFFFF) == display_id && (wparam.0 >> 16) as u32 == BN_CLICKED {
                let mut buf = [0u16; 1024];
                let n = GetWindowTextW(EDIT, &mut buf);
                let title = wide(&format!("displayed:{}", String::from_utf16_lossy(&buf[..n.max(0) as usize])));
                let _ = SetWindowTextW(TOP, PCWSTR(title.as_ptr()));
                return LRESULT(0);
            }
            if msg == WM_CLOSE {
                PostQuitMessage(0);
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
    }

    #[allow(clippy::too_many_arguments)] // a fixture helper mirroring CreateWindowExW
    unsafe fn child(parent: HWND, class: PCWSTR, text: &str, style: u32, id: i32, x: i32, y: i32, w: i32, h: i32) -> HWND {
        let t = wide(text);
        // SAFETY: plain child window creation.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                x,
                y,
                w,
                h,
                parent,
                HMENU(id as isize as *mut _),
                GetModuleHandleW(None).unwrap_or_default(),
                None,
            )
            .unwrap_or_default()
        }
    }

    pub fn run() {
        let exe = std::env::current_exe().unwrap_or_default();
        let mode = exe.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let args: Vec<String> = std::env::args().skip(1).collect();
        let settings = args.iter().any(|a| a == "--settings");
        let pos = if args.iter().any(|a| a == "--offscreen") { -10000 } else { CW_USEDEFAULT };
        let initial = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| r"C:\Windows".into());
        // SAFETY: fixture window setup on the main thread.
        unsafe {
            let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_TAB_CLASSES };
            let _ = InitCommonControlsEx(&icc);
            let title = wide(if mode == "winrar" { "Extraction path and options" } else { "Explzh" });
            let top = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("#32770"),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                pos,
                pos,
                520,
                260,
                None,
                None,
                GetModuleHandleW(None).unwrap_or_default(),
                None,
            )
            .expect("create dialog");
            TOP = top;
            let combo_style = (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32;
            if mode == "winrar" {
                child(top, w!("SysTabControl32"), "", 0, 12320, 4, 4, 500, 220);
                let page = child(top, w!("#32770"), "General", 0, 0, 12, 30, 480, 180);
                let combo = child(page, w!("COMBOBOX"), "", combo_style, 101, 8, 8, 400, 200);
                child(page, w!("BUTTON"), "Display", BS_PUSHBUTTON as u32, 102, 8, 60, 100, 28);
                EDIT = GetDlgItem(combo, 1001).unwrap_or_default();
                let t = wide(&initial);
                let _ = SetWindowTextW(EDIT, PCWSTR(t.as_ptr()));
                let _ = SetWindowSubclass(page, Some(on_command), 1, 102);
            } else if settings {
                child(top, w!("SysTabControl32"), "", 0, 1292, 4, 4, 500, 220);
                EDIT = child(top, w!("EDIT"), &initial, WS_BORDER.0 | ES_AUTOHSCROLL as u32, 1314, 12, 40, 400, 24);
            } else {
                EDIT = child(top, w!("EDIT"), &initial, WS_BORDER.0 | ES_AUTOHSCROLL as u32, 1001, 12, 12, 400, 24);
                child(top, w!("BUTTON"), "Display", BS_PUSHBUTTON as u32, 1230, 12, 50, 100, 28);
            }
            let display = if mode == "winrar" { 0 } else { 1230 };
            let _ = SetWindowSubclass(top, Some(on_command), 1, display);
            let _ = ShowWindow(top, SW_SHOWNOACTIVATE);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}
