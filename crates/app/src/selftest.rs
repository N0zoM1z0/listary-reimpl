//! `--selftest-quickswitch <folder>`: Quick Switch end-to-end check.
//!
//! Opens a standard (Vista-style) Save dialog in this process, lets a
//! background thread find it, navigate it with the same code Quick Switch
//! uses (`shellwin::dialog_navigate`), verify that the dialog's address bar
//! now shows the target folder, and close it. Exit code 0 = pass.

use crate::shellwin::{self, WindowKind};
use crate::util::{WStr, log};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{FileSaveDialog, IFileSaveDialog};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const TITLE: &str = "lr-quickswitch-selftest";

static PASSED: AtomicBool = AtomicBool::new(false);

pub(crate) fn window_texts(parent: HWND, class: &str) -> Vec<String> {
    struct Ctx<'a> {
        class: &'a str,
        out: Vec<String>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Ctx below.
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        if shellwin::class_name(hwnd) == ctx.class {
            let mut buf = vec![0u16; 1024];
            // SAFETY: buffer sized as passed.
            let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
            ctx.out.push(String::from_utf16_lossy(&buf[..n.max(0) as usize]));
        }
        true.into()
    }
    let mut ctx = Ctx { class, out: Vec::new() };
    // SAFETY: callback used only during the call.
    unsafe {
        let _ = EnumChildWindows(parent, Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.out
}

/// `class#id` of every descendant (diagnostics).
fn describe(parent: HWND) -> String {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec below.
        let out = unsafe { &mut *(lp.0 as *mut Vec<String>) };
        // SAFETY: plain query.
        let id = unsafe { GetDlgCtrlID(hwnd) };
        out.push(format!("{}#{id:x}", shellwin::class_name(hwnd)));
        true.into()
    }
    let mut out: Vec<String> = Vec::new();
    // SAFETY: callback used only during the call.
    unsafe {
        let _ = EnumChildWindows(parent, Some(cb), LPARAM(&mut out as *mut Vec<String> as isize));
    }
    out.join(" ")
}

fn driver(target: String) {
    let title = WStr::new(TITLE);
    let deadline = Instant::now() + Duration::from_secs(10);
    let dlg = loop {
        // SAFETY: plain lookup.
        if let Ok(h) = unsafe { FindWindowW(w!("#32770"), title.pcwstr()) } {
            break Some(h);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let Some(dlg) = dlg else {
        log("selftest: dialog not found");
        return;
    };
    // The file-name box is created after the dialog window itself.
    let mut kind = shellwin::classify(dlg);
    for _ in 0..30 {
        if kind == WindowKind::FileDialog {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
        kind = shellwin::classify(dlg);
    }
    if kind != WindowKind::FileDialog {
        log(&format!("selftest: not recognised as a file dialog; tree {}", describe(dlg)));
    }
    let navigated = kind == WindowKind::FileDialog && shellwin::dialog_navigate(dlg, &target);
    let want = target.trim_end_matches('\\').to_lowercase();
    let mut seen = Vec::new();
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(200));
        seen = window_texts(dlg, "ToolbarWindow32");
        if seen.iter().any(|t| t.to_lowercase().trim_end_matches('\\').ends_with(&want)) {
            PASSED.store(true, Ordering::SeqCst);
            break;
        }
    }
    log(&format!("selftest: kind={kind:?} navigated={navigated} passed={} address={seen:?}", PASSED.load(Ordering::SeqCst)));
    // SAFETY: closing the dialog we opened.
    unsafe {
        let _ = PostMessageW(dlg, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

pub fn run(target: &str) -> windows::core::Result<bool> {
    let t = target.to_string();
    let worker = std::thread::spawn(move || driver(t));
    // SAFETY: modal dialog on this (COM-initialised) thread.
    unsafe {
        let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        let title = WStr::new(TITLE);
        dlg.SetTitle(title.pcwstr())?;
        dlg.SetFileName(w!("quickswitch-test.txt"))?;
        let _ = dlg.Show(None); // returns "cancelled" once the driver closes it
    }
    let _ = worker.join();
    let passed = PASSED.load(Ordering::SeqCst);
    if !passed && another_instance_running() {
        let note = "a running listary-reimpl may have auto-switched the test dialog (Quick Switch); exit it and run the test again";
        log(&format!("selftest: {note}"));
        println!("{note}");
    }
    Ok(passed)
}

/// The tray app holds this mutex while it runs.
pub(crate) fn another_instance_running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    // SAFETY: plain open + close of a named mutex.
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\listary-reimpl-single-instance")) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}
