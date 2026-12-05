//! `--selftest-fileapps <fixture dir>`: the file-app adapters against
//! stand-in windows (`tools/fixtures/fileapps/WpfFixture.cs` copied as
//! `Files.exe`, `OneCommander.exe`, `wps.exe`; `examples/fixture_dialogs.rs`
//! copied as `WinRAR.exe`, `Explzh.exe`; `scripts/build-fixtures.sh`).
//!
//! Each fixture is started offscreen, then detected, asked for its folder,
//! navigated, and checked through what it reports back (its path box or
//! its title). An optional second argument picks cases by executable
//! name (`wps`, `explzh`). Exit code 0 = every case passed.

use crate::fileapps::{self, FileApp};
use crate::shellwin::{self, WindowKind};
use crate::util::log;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;

struct Case {
    exe: &'static str,
    extra: &'static [&'static str],
    app: FileApp,
}

const CASES: [Case; 6] = [
    Case { exe: "Files.exe", extra: &[], app: FileApp::Files },
    Case { exe: "OneCommander.exe", extra: &[], app: FileApp::OneCommander },
    Case { exe: "wps.exe", extra: &[], app: FileApp::WpsDialog },
    Case { exe: "WinRAR.exe", extra: &[], app: FileApp::WinRarExtract },
    Case { exe: "Explzh.exe", extra: &[], app: FileApp::Explzh },
    Case { exe: "Explzh.exe", extra: &["--settings"], app: FileApp::Explzh },
];

const INITIAL: &str = r"C:\Windows";

fn title(hwnd: HWND) -> String {
    let mut buf = [0u16; 1024];
    // SAFETY: buffer sized as passed.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Visible top-level window of process `pid` with a title.
fn window_of(pid: u32) -> Option<HWND> {
    struct Ctx {
        pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Ctx below.
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        let mut p = 0u32;
        // SAFETY: plain queries.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut p));
            if p == ctx.pid && IsWindowVisible(hwnd).as_bool() && GetWindowTextLengthW(hwnd) > 0 {
                ctx.found = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut ctx = Ctx { pid, found: None };
    // SAFETY: callback used only during the call.
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() > end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn same_path(a: &str, b: &str) -> bool {
    a.trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'))
}

/// Run one case; returns (passed, report line).
fn run_case(dir: &std::path::Path, case: &Case, target: &str) -> (bool, String) {
    let exe = dir.join(case.exe);
    let label = format!("{} {}", case.exe, case.extra.join(" ")).trim().to_string();
    let mut child = match std::process::Command::new(&exe).args(case.extra).arg("--offscreen").arg(INITIAL).spawn() {
        Ok(c) => c,
        Err(e) => return (false, format!("{label}: cannot start {}: {e}", exe.display())),
    };
    let result = (|| -> Result<String, String> {
        let hwnd = wait_for(Duration::from_secs(10), || window_of(child.id())).ok_or("no window")?;
        // WPS dialogs are recognised by a background UIA check: poll.
        let kind = wait_for(Duration::from_secs(5), || match shellwin::classify(hwnd) {
            WindowKind::App(a) => Some(a),
            _ => None,
        })
        .ok_or_else(|| format!("not detected (kind {:?})", shellwin::classify(hwnd)))?;
        if kind != case.app {
            return Err(format!("detected as {kind:?}"));
        }
        let mut notes = vec![format!("detected {}", kind.name())];
        if case.app != FileApp::WpsDialog {
            let folder = shellwin::current_folder(hwnd).ok_or("no current folder")?;
            if !same_path(&folder, INITIAL) {
                return Err(format!("current folder {folder:?}"));
            }
            notes.push("folder ok".into());
        }
        if case.app.provides_folders() {
            let listed = shellwin::open_folders().iter().any(|f| f.hwnd == hwnd && f.app == Some(case.app) && same_path(&f.path, INITIAL));
            if !listed {
                return Err("missing from the Quick Switch folder list".into());
            }
            notes.push("listed in Quick Switch".into());
        }
        let delivered = shellwin::navigate(hwnd, target);
        match case.app {
            FileApp::WpsDialog => {
                let text = wait_for(Duration::from_secs(10), || fileapps::wps_file_name(hwnd).filter(|t| same_path(t, target))).ok_or("file-name box not set")?;
                notes.push(format!("file-name box = {text:?}"));
                if delivered {
                    wait_for(Duration::from_secs(3), || title(hwnd).starts_with("opened:").then_some(())).ok_or("Enter not received")?;
                    notes.push("Enter delivered".into());
                } else {
                    notes.push("Enter withheld (dialog not in the foreground)".into());
                }
            }
            _ => {
                if !delivered {
                    return Err("navigate returned false".into());
                }
                wait_for(Duration::from_secs(10), || shellwin::current_folder(hwnd).filter(|f| same_path(f, target))).ok_or("folder did not change")?;
                notes.push("navigated".into());
                if case.extra.is_empty() && matches!(case.app, FileApp::WinRarExtract | FileApp::Explzh) {
                    let want = format!("displayed:{target}");
                    wait_for(Duration::from_secs(3), || (title(hwnd) == want).then_some(())).ok_or_else(|| format!("\"Display\" not pressed (title {:?})", title(hwnd)))?;
                    notes.push("\"Display\" pressed".into());
                }
            }
        }
        Ok(notes.join(", "))
    })();
    let _ = child.kill();
    let _ = child.wait();
    match result {
        Ok(n) => (true, format!("PASS {label}: {n}")),
        Err(e) => (false, format!("FAIL {label}: {e}")),
    }
}

/// Run every case, or only those whose executable name contains `only`.
pub fn run(dir: &str, only: Option<&str>) -> bool {
    let dir = std::path::Path::new(dir);
    let target = std::env::temp_dir().to_string_lossy().trim_end_matches('\\').to_string();
    let mut ok = true;
    for case in CASES.iter().filter(|c| only.is_none_or(|o| c.exe.to_ascii_lowercase().contains(&o.to_ascii_lowercase()))) {
        let (pass, line) = run_case(dir, case, &target);
        ok &= pass;
        log(&format!("selftest-fileapps: {line}"));
        println!("{line}");
    }
    if !ok && crate::selftest::another_instance_running() {
        println!("note: a running listary-reimpl auto-switches new dialogs too (Quick Switch); exit it for a clean run");
    }
    println!("{}", if ok { "all file-app adapters passed" } else { "file-app adapter self-test FAILED" });
    ok
}
