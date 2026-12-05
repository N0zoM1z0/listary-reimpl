//! `--selftest-browser`: the upload flow in a real browser.
//!
//! Starts a separate Firefox (`-no-remote`, a throw-away profile in a temp
//! folder: the user's Firefox and profile are not touched) on a local page
//! with a focused `<input type=file>`, brings it to the front and presses
//! Space once (Firefox opens its real upload dialog only for real user
//! input; neither script clicks nor WebDriver BiDi get the native dialog). Checks
//! that the dialog gets the search bar by itself (foreground hook — in this
//! process and in a running listary-reimpl, if any), that a file picked
//! through the bar reaches the page (the page shows it in its title), and
//! closes that Firefox again. Exit code 0 = passed.

use crate::app::Shared;
use crate::shellwin::{self, WindowKind};
use crate::util::{log, pump_for};
use lr_settings::{History, Settings, Store};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::UI::WindowsAndMessaging::*;

fn wait<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() > end {
            return None;
        }
        pump_for(Duration::from_millis(30));
    }
}

/// Visible top-level windows with their class and process id.
fn windows() -> Vec<(HWND, String, u32)> {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec below.
        let out = unsafe { &mut *(lp.0 as *mut Vec<(HWND, String, u32)>) };
        // SAFETY: plain queries.
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                out.push((hwnd, shellwin::class_name(hwnd), pid));
            }
        }
        true.into()
    }
    let mut out = Vec::new();
    // SAFETY: callback used only during the call.
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn exe_name(hwnd: HWND) -> String {
    shellwin::process_image(hwnd).map(|p| p.rsplit('\\').next().unwrap_or("").to_ascii_lowercase()).unwrap_or_default()
}

fn rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: plain query.
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    r
}

struct Report {
    ok: bool,
}

impl Report {
    fn check(&mut self, pass: bool, what: &str) {
        self.ok &= pass;
        let line = format!("{} {what}", if pass { "PASS" } else { "FAIL" });
        log(&format!("selftest-browser: {line}"));
        println!("{line}");
    }
    fn note(&self, what: &str) {
        log(&format!("selftest-browser: {what}"));
        println!("     {what}");
    }
}

fn firefox() -> Option<String> {
    ["C:\\Program Files\\Mozilla Firefox\\firefox.exe", "C:\\Program Files (x86)\\Mozilla Firefox\\firefox.exe"]
        .iter()
        .find(|p| std::path::Path::new(p).exists())
        .map(|p| p.to_string())
}

/// Stop only the Firefox processes started with our throw-away profile.
fn kill_test_firefox(profile: &str) {
    let script = format!(
        "Get-CimInstance Win32_Process -Filter \"Name='firefox.exe'\" | Where-Object {{ $_.CommandLine -like '*{}*' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}",
        profile.replace('\'', "''")
    );
    let _ = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

pub fn run() -> bool {
    let mut rep = Report { ok: true };
    let Some(ff) = firefox() else {
        println!("FAIL Firefox not found");
        return false;
    };
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("lr-browser-test-{pid}"));
    let profile = dir.join("firefox-profile");
    let file = dir.join(format!("upload-probe-{pid}.txt"));
    let page = dir.join("upload.html");
    let _ = std::fs::create_dir_all(&profile);
    let html = "<!doctype html><meta charset=utf-8><title>listary-reimpl upload test</title>\
        <body style='margin:0;font:20px sans-serif'><div id=s style='padding:40px'>listary-reimpl automatic upload test &mdash; please do not type</div>\
        <input type=file id=f style='position:fixed;left:0;top:0;width:100vw;height:100vh;opacity:0.01'>\
        <script>f.onchange=()=>{document.title='uploaded: '+f.files[0].name};\
        setInterval(()=>{if(document.activeElement!==f)f.focus()},200)</script>";
    // First-run screens off for the throw-away profile.
    let prefs = [
        "user_pref(\"browser.shell.checkDefaultBrowser\", false);",
        "user_pref(\"browser.aboutwelcome.enabled\", false);",
        "user_pref(\"browser.startup.homepage_override.mstone\", \"ignore\");",
        "user_pref(\"datareporting.policy.dataSubmissionPolicyBypassNotification\", true);",
        "user_pref(\"toolkit.telemetry.reportingpolicy.firstRun\", false);",
        "user_pref(\"datareporting.healthreport.uploadEnabled\", false);",
        "user_pref(\"app.update.disabledForTesting\", true);",
    ]
    .join("\n");
    if std::fs::write(&file, b"listary-reimpl upload probe\r\n").is_err() || std::fs::write(&page, html).is_err() || std::fs::write(profile.join("user.js"), prefs).is_err() {
        println!("FAIL cannot prepare {}", dir.display());
        return false;
    }
    let file_s = file.to_string_lossy().into_owned();
    let profile_s = profile.to_string_lossy().into_owned();
    let url = format!("file:///{}", page.to_string_lossy().replace('\\', "/"));
    let title_of_test = "listary-reimpl upload test";

    // This process: a private index of the test folder, bar + hooks.
    let mut table = lr_index::FileTable::new();
    let _ = lr_index::scan_folder(&mut table, &dir, &lr_index::ScanOptions { skip_dirs: vec!["firefox-profile".into()] });
    let store = Store::new(dir.join("lr-profile"));
    let index = crate::indexer::IndexService::from_table(store.clone(), table, "test index".into());
    let mut settings = Settings::default();
    settings.quick_switch.auto_switch = false;
    let shared = Arc::new(Shared::new(index, settings, History::default(), store));
    if let Err(e) = crate::app::test_start(shared.clone()) {
        println!("FAIL cannot start the app parts: {e}");
        return false;
    }

    let mut child = match std::process::Command::new(&ff).args(["-no-remote", "-profile", &profile_s, "-width", "900", "-height", "650", &url]).spawn()
    {
        Ok(c) => c,
        Err(e) => {
            println!("FAIL cannot start Firefox: {e}");
            return false;
        }
    };
    let before: Vec<HWND> = windows().into_iter().filter(|(_, c, _)| c == "#32770").map(|(h, _, _)| h).collect();
    let result = (|| -> Option<()> {
        let browser = wait(Duration::from_secs(30), || windows().into_iter().find(|(h, c, _)| c == "MozillaWindowClass" && crate::util::window_title(*h).contains(title_of_test)).map(|(h, _, _)| h));
        rep.check(browser.is_some(), "test Firefox showed the upload page (separate profile)");
        let browser = browser?;
        // Firefox opens file dialogs only for the active window: bring the
        // test browser to the front, as a user clicking in it would. Its
        // dialog then takes the foreground while it is being built — the
        // real upload timing.
        crate::app::force_foreground(browser);
        pump_for(Duration::from_millis(300));
        // SAFETY: plain query.
        rep.note(&format!("test Firefox in the foreground: {}", unsafe { GetForegroundWindow() } == browser));
        // Firefox opens a file dialog only for a real user action: press
        // Space on the focused file input — once, and only if the test
        // browser is still the foreground window at that instant.
        pump_for(Duration::from_millis(700));
        // SAFETY: plain query + one synthesised key press for our test window.
        unsafe {
            if GetForegroundWindow() == browser {
                use windows::Win32::UI::Input::KeyboardAndMouse::*;
                let key = |up: bool| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_SPACE, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
                };
                SendInput(&[key(false), key(true)], std::mem::size_of::<INPUT>() as i32);
            } else {
                rep.note("the test browser lost the foreground: no key sent");
            }
        }
        let t0 = Instant::now();
        let dlg = wait(Duration::from_secs(15), || {
            windows().into_iter().find(|(h, c, _)| c == "#32770" && !before.contains(h) && exe_name(*h) == "firefox.exe").map(|(h, _, _)| h)
        });
        rep.check(dlg.is_some(), "Firefox opened its upload dialog");
        if dlg.is_none() {
            rep.note(&format!("test page title: {:?}", crate::util::window_title(browser)));
            if let Some(i) = std::env::args().position(|a| a == "--shot") {
                if let Some(out) = std::env::args().nth(i + 1) {
                    let _ = crate::screenshot::capture_window(browser, &out);
                }
            }
            for (h, c, p) in windows().into_iter().filter(|(h, _, _)| exe_name(*h) == "firefox.exe") {
                rep.note(&format!("firefox window {:?} class {c} pid {p} title {:?}", h.0, crate::util::window_title(h)));
            }
        }
        let dlg = dlg?;
        // SAFETY: plain query.
        let foreground = unsafe { GetForegroundWindow() } == dlg;
        rep.note(&format!("dialog {:?}, foreground: {foreground}, after {:.0} ms", dlg.0, t0.elapsed().as_secs_f64() * 1e3));
        let kind = wait(Duration::from_secs(5), || (shellwin::classify(dlg) == WindowKind::FileDialog).then_some(()));
        rep.check(kind.is_some(), "recognised as a file dialog");

        // The bar must come by itself (foreground hook).
        let ours = wait(Duration::from_secs(3), || crate::dialogbar::state().filter(|(_, d, v)| *d == dlg && *v));
        rep.check(ours.is_some(), "search bar attached to the upload dialog by itself (this process)");
        let mine = std::process::id();
        let theirs = windows().into_iter().find(|(_, c, p)| c == "ListaryReimplDialogBar" && *p != mine);
        match theirs {
            Some((h, _, p)) => {
                let (b, d) = (rect(h), rect(dlg));
                rep.note(&format!("running listary-reimpl (pid {p}) shows its bar at ({}, {}), dialog bottom {}", b.left, b.top, d.bottom));
            }
            None => rep.note("no other listary-reimpl bar visible"),
        }
        if ours.is_none() {
            rep.note(&format!("classify now: {:?}; foreground now: {}", shellwin::classify(dlg), unsafe { GetForegroundWindow() } == dlg));
            crate::dialogbar::on_foreground(dlg);
            wait(Duration::from_secs(2), || crate::dialogbar::state().filter(|(_, d, v)| *d == dlg && *v))?;
        }

        // Pick the probe file through the bar → the page receives it.
        crate::dialogbar::open_search();
        crate::app::test_type(&format!("upload-probe-{pid}"));
        let items = wait(Duration::from_secs(5), || crate::app::test_results().filter(|v| !v.is_empty()));
        let index = items.as_ref().and_then(|v| v.iter().position(|i| i.target.eq_ignore_ascii_case(&file_s)));
        rep.check(index.is_some(), "the bar's search found the probe file");
        crate::app::test_enter(index?);
        let name = format!("upload-probe-{pid}.txt");
        let want = format!("uploaded: {name}");
        let got = wait(Duration::from_secs(10), || crate::util::window_title(browser).contains(&want).then_some(()));
        rep.check(got.is_some(), &format!("the page received the file (title {:?})", crate::util::window_title(browser)));
        // SAFETY: closing the test browser's window.
        unsafe {
            let _ = PostMessageW(browser, WM_CLOSE, windows::Win32::Foundation::WPARAM(0), LPARAM(0));
        }
        Some(())
    })();
    if result.is_none() {
        rep.ok = false;
    }
    rep.note("closing the test Firefox");
    for (h, _, _) in windows().into_iter().filter(|(h, c, _)| c == "MozillaWindowClass" && crate::util::window_title(*h).contains(title_of_test)) {
        // SAFETY: closing the test browser's window only.
        unsafe {
            let _ = PostMessageW(h, WM_CLOSE, windows::Win32::Foundation::WPARAM(0), LPARAM(0));
        }
    }
    let closed = wait(Duration::from_secs(10), || {
        let left = windows().into_iter().any(|(h, c, _)| (c == "MozillaWindowClass" && crate::util::window_title(h).contains(title_of_test)) || (c == "#32770" && exe_name(h) == "firefox.exe" && !before.contains(&h)));
        (!left).then_some(())
    });
    if closed.is_none() {
        rep.note("test Firefox did not close: stopping the processes of its profile");
        kill_test_firefox(&profile_s);
    }
    let _ = child.kill();
    let _ = child.try_wait();
    crate::dialogbar::detach();
    pump_for(Duration::from_millis(500));
    // Firefox lets go of its profile files a little after its window closed.
    for _ in 0..40 {
        if std::fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    println!("{}", if rep.ok { "browser upload test passed" } else { "browser upload test FAILED" });
    rep.ok
}
