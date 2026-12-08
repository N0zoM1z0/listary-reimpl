//! `--selftest-dialog`: the file-dialog integration end to end, the way a
//! browser's upload dialog is used.
//!
//! A second copy of this program (`--dialog-fixture <folder>`) opens the
//! system Open dialog (`IFileOpenDialog`, what Chrome / Edge / Firefox show
//! for `<input type=file>`) and prints the file the dialog returns. This
//! process, with a private index of a temporary folder and private
//! settings / history, then checks:
//!
//! 1. the dialog is recognised as a file dialog;
//! 2. the search bar appears centred under it;
//! 3. the bar's folder delivery moves the dialog (address bar);
//! 4. the bar's search field opens the launcher bound to the dialog; a
//!    file found there and confirmed with Enter is what the dialog returns
//!    to its program (the "upload");
//! 5. the pick is remembered for that program's History menu.
//!
//! Exit code 0 = everything passed.

use crate::app::Shared;
use crate::selftest::window_texts;
use crate::shellwin::{self, WindowKind};
use crate::util::{log, pump_for};
use lr_settings::{History, Settings, Store};
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// The child: an Open dialog in `folder`; prints the chosen path.
/// Exit code 0 = a file was chosen, 2 = cancelled.
pub fn fixture(folder: &str) -> i32 {
    // SAFETY: modal dialog on this (COM-initialised) thread.
    unsafe {
        let Ok(dlg) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else { return 3 };
        let _ = dlg.SetTitle(w!("lr-dialog-fixture: choose a file to upload"));
        let opts = dlg.GetOptions().unwrap_or_default();
        let _ = dlg.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        let f = crate::util::WStr::new(folder);
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(f.pcwstr(), None) {
            let _ = dlg.SetFolder(&item);
        }
        if dlg.Show(None).is_err() {
            return 2;
        }
        let Ok(item) = dlg.GetResult() else { return 2 };
        let Ok(p) = item.GetDisplayName(SIGDN_FILESYSPATH) else { return 2 };
        println!("{}", p.to_string().unwrap_or_default());
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        0
    }
}

fn dialog_of(pid: u32) -> Option<HWND> {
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
            if p == ctx.pid && IsWindowVisible(hwnd).as_bool() && shellwin::class_name(hwnd) == "#32770" {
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

/// Pump messages until `f` yields or `timeout` passes.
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

fn rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: plain queries into a local RECT.
    unsafe {
        use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            let _ = GetWindowRect(hwnd, &mut r);
        }
    }
    r
}

struct Report {
    ok: bool,
    lines: Vec<String>,
}

impl Report {
    fn check(&mut self, pass: bool, what: &str) {
        self.ok &= pass;
        let line = format!("{} {what}", if pass { "PASS" } else { "FAIL" });
        log(&format!("selftest-dialog: {line}"));
        println!("{line}");
        self.lines.push(line);
    }
    fn note(&mut self, what: &str) {
        log(&format!("selftest-dialog: {what}"));
        println!("     {what}");
    }
}

pub fn run() -> bool {
    let mut rep = Report { ok: true, lines: Vec::new() };
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("lr-dialog-test-{pid}"));
    let sub = dir.join("nav-target");
    let file = dir.join(format!("upload-probe-{pid}.txt"));
    if std::fs::create_dir_all(&sub).is_err() || std::fs::write(&file, b"listary-reimpl dialog self-test\r\n").is_err() {
        println!("FAIL cannot create {}", dir.display());
        return false;
    }
    let dir_s = dir.to_string_lossy().into_owned();
    let sub_s = sub.to_string_lossy().into_owned();
    let file_s = file.to_string_lossy().into_owned();

    // A private index of the test folder; private settings and history.
    let mut table = lr_index::FileTable::new();
    let _ = lr_index::scan_folder(&mut table, &dir, &lr_index::ScanOptions { skip_dirs: Vec::new() });
    let store = Store::new(dir.join("profile"));
    let index = crate::indexer::IndexService::from_table(store.clone(), table, "test index".into());
    let mut settings = Settings::default();
    settings.quick_switch.auto_switch = false; // keep the dialog where the test puts it
    let shared = Arc::new(Shared::new(index, settings, History::default(), store));
    if let Err(e) = crate::app::test_start(shared.clone()) {
        println!("FAIL cannot start the app parts: {e}");
        return false;
    }
    // As in the running app: warmed up shortly after start.
    crate::app::test_warm();
    pump_for(Duration::from_secs(3));

    let exe = std::env::current_exe().unwrap_or_default();
    let mut child = match std::process::Command::new(&exe).arg("--dialog-fixture").arg(&dir_s).stdout(std::process::Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            println!("FAIL cannot start the dialog fixture: {e}");
            return false;
        }
    };
    let result = (|| -> Option<()> {
        // 1. Recognised as a file dialog.
        let dlg = wait(Duration::from_secs(15), || dialog_of(child.id()));
        rep.check(dlg.is_some(), "the fixture's Open dialog appeared");
        let dlg = dlg?;
        let kind = wait(Duration::from_secs(5), || (shellwin::classify(dlg) == WindowKind::FileDialog).then_some(()));
        rep.check(kind.is_some(), &format!("recognised as a file dialog ({:?})", shellwin::classify(dlg)));

        // 2. The bar, centred under the dialog.
        let mut shown = wait(Duration::from_secs(3), || crate::dialogbar::state().filter(|(_, d, v)| *d == dlg && *v));
        if shown.is_none() {
            // Started from a background process the dialog may not get the
            // foreground: feed its foreground event by hand (same handler).
            rep.note("the dialog did not get the foreground (started from a background process): delivering its foreground event");
            crate::dialogbar::on_foreground(dlg);
            shown = wait(Duration::from_secs(2), || crate::dialogbar::state().filter(|(_, d, v)| *d == dlg && *v));
        }
        rep.check(shown.is_some(), "search bar shown for the dialog");
        let (bar, _, _) = shown?;
        pump_for(Duration::from_millis(200));
        let (b, d) = (rect(bar), rect(dlg));
        let centred = ((b.left + b.right) - (d.left + d.right)).abs() <= 4;
        let placed = b.top >= d.bottom || b.bottom <= d.top || (b.bottom <= d.bottom && b.top >= d.top);
        rep.check(centred && placed, &format!("bar {}x{} at ({}, {}), dialog bottom {}", b.right - b.left, b.bottom - b.top, b.left, b.top, d.bottom));
        if let Some(i) = std::env::args().position(|a| a == "--shot") {
            // Only the bar's own pixels (never the rest of the screen).
            if let Some(out) = std::env::args().nth(i + 1) {
                let _ = crate::screenshot::capture_window(bar, &out);
            }
        }

        // 2b. Double-click menu: empty space vs an item of the dialog's list.
        let view = shellwin::find_descendant(dlg, "SHELLDLL_DefView").and_then(|v| shellwin::find_descendant(v, "DirectUIHWND"));
        if let Some(view) = view {
            // Hit tests go by screen position: the dialog must be on top.
            crate::app::force_foreground(dlg);
            pump_for(Duration::from_millis(300));
            // (A user's folder window has been in front for a while before a
            // double-click: give the background connection a moment.)
            pump_for(Duration::from_millis(1000));
            let r = rect(view);
            // Below the two entries of the test folder: empty space.
            let (bx, by) = ((r.left + r.right) / 2, r.bottom - (r.bottom - r.top) / 3);
            // SAFETY: plain query.
            rep.note(&format!("dialog in the foreground: {}", unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } == dlg));

            // Double-click empty space → the Listary menu, first thing (cold
            // UI Automation, as on the first double-click after start; drawn
            // once); then close it from outside, as a click elsewhere does.
            static SHOWN: std::sync::Mutex<Option<f64>> = std::sync::Mutex::new(None);
            static T0: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
            *T0.lock().unwrap() = Some(Instant::now());
            unsafe extern "system" fn watch(_h: HWND, _m: u32, id: usize, _t: u32) {
                let wins = crate::popupmenu::open_windows();
                // SAFETY: plain query.
                if wins.first().is_some_and(|w| unsafe { IsWindowVisible(*w).as_bool() }) && crate::popupmenu::painted() {
                    let ms = T0.lock().unwrap().map(|t| t.elapsed().as_secs_f64() * 1e3);
                    *SHOWN.lock().unwrap() = ms;
                    // A press outside every menu window (what the mouse hook reports).
                    crate::popupmenu::mouse_down_at(windows::Win32::Foundation::POINT { x: -30000, y: -30000 });
                    // SAFETY: stop this timer.
                    unsafe {
                        let _ = KillTimer(None, id);
                    }
                }
            }
            // SAFETY: thread timer serviced by the menu loop.
            unsafe {
                SetTimer(None, 0, 10, Some(watch));
            }
            let _ = crate::mouse::install(crate::app::main_window());
            let packed = ((by as u16 as usize) << 16) | (bx as u16 as usize);
            // SAFETY: plain query (the message time base, like the hook's).
            let now = unsafe { GetMessageTime() } as u32;
            crate::mouse::on_click(windows::Win32::Foundation::WPARAM(packed), windows::Win32::Foundation::LPARAM(now as isize));
            crate::mouse::on_click(windows::Win32::Foundation::WPARAM(packed), windows::Win32::Foundation::LPARAM(now as isize + 80));
            let t_close = wait(Duration::from_secs(8), || {
                let shown = *SHOWN.lock().unwrap();
                (shown.is_some() && !crate::popupmenu::is_open()).then_some(())
            });
            let shown = *SHOWN.lock().unwrap();
            rep.check(shown.is_some(), &format!("double-click on empty space opened the menu ({shown:.0?} ms)"));
            rep.check(t_close.is_some(), "a click outside closed it");

            // SAFETY: plain query.
            let under = unsafe { WindowFromPoint(windows::Win32::Foundation::POINT { x: bx, y: by }) };
            // SAFETY: plain query.
            let ours = under == view || unsafe { IsChild(dlg, under).as_bool() };
            if !ours {
                // Another window (the user's) covers the dialog there: screen
                // hit tests would test that window.
                rep.note(&format!("hit tests skipped: another window ({}) covers the test dialog", shellwin::class_name(under)));
            } else {
                let blank = crate::uia::call(Duration::from_secs(3), move |a| crate::uia::is_blank_at(a, bx, by));
                let ct = crate::uia::call(Duration::from_secs(3), move |a| crate::uia::control_type_at(a, bx, by));
                rep.check(crate::mouse::is_item_view(under) && blank == Some(true), &format!("empty space of the file list counts as blank ({blank:?}, control type {ct:?})"));
                let key = dlg.0 as isize;
                let item = crate::uia::call(Duration::from_secs(3), move |a| crate::uia::first_item_center(a, key).and_then(|(x, y)| crate::uia::is_blank_at(a, x, y).map(|b| (x, y, b))));
                rep.check(item.is_some_and(|(_, _, b)| !b), &format!("an item of the file list does not ({item:?})"));
                // Details view: the strip left of a row's UIA rectangle is
                // that row's padding (Explorer opens the item there).
                let mut vr = windows::Win32::Foundation::RECT::default();
                // SAFETY: plain query.
                let _ = unsafe { GetWindowRect(view, &mut vr) };
                let pad = crate::uia::call(Duration::from_secs(3), move |a| {
                    let r = crate::uia::first_item_rect(a, key)?;
                    let (x, y) = ((vr.left + r.left) / 2, (r.top + r.bottom) / 2);
                    Some((r.left - vr.left, x, y, crate::uia::is_blank_at(a, x, y)?))
                });
                match pad {
                    Some((gap, x, y, blank)) if gap >= 4 => rep.check(!blank, &format!("the left padding of a Details row does not either ({gap} px, at {x},{y})")),
                    _ => rep.note(&format!("no left padding before the first row to test ({pad:?})")),
                }
            }


        } else {
            rep.check(false, "file list (DirectUIHWND) found in the dialog");
        }

        // 3. Folder delivery (what the ★ / 🕒 / 📂 menus do).
        pump_for(Duration::from_millis(800)); // let any other Quick Switch settle first
        let moved = crate::dialogbar::deliver(&shared, dlg, &sub_s, true);
        let address = wait(Duration::from_secs(5), || {
            let t = window_texts(dlg, "ToolbarWindow32");
            t.iter().any(|s| s.to_lowercase().contains(&sub_s.to_lowercase())).then_some(t)
        });
        rep.check(moved && address.is_some(), &format!("dialog moved to {sub_s}"));

        // 3b. The dialog's folder (from its address bar), and favorites: the
        // menu's Favorites title has ☆; it adds the folder with a name.
        let here = wait(Duration::from_secs(3), || shellwin::current_folder(dlg).filter(|f| f.eq_ignore_ascii_case(&sub_s)));
        rep.check(here.is_some(), &format!("current folder of the dialog read ({:?})", shellwin::current_folder(dlg)));
        favorites_check(&mut rep, &shared, &sub_s);

        // 3c. This PC (a place, not a folder). Quick Access / Home is never
        // sent to a file dialog (they cannot show it: "catastrophic
        // failure"): checked without touching the dialog.
        let shown = crate::favorites::resolve(lr_settings::model::THIS_PC).1.unwrap_or_default();
        let went = shellwin::navigate(dlg, &lr_settings::model::shell_form(lr_settings::model::THIS_PC));
        let address = wait(Duration::from_secs(5), || window_texts(dlg, "ToolbarWindow32").into_iter().find(|t| !shown.is_empty() && t.contains(&shown)));
        rep.check(went && address.is_some(), &format!("dialog went to This PC ({shown}: {address:?})"));
        let qa = lr_settings::model::shell_form(lr_settings::model::QUICK_ACCESS);
        let offered = crate::favorites::entries(&shared, Some(&sub_s), true).iter().any(|e| matches!(&e.kind, crate::popupmenu::Kind::File(p) if p.eq_ignore_ascii_case(&qa)));
        rep.check(!shellwin::dialog_can_open(&qa) && !offered, "Quick Access is kept out of file dialogs (menus and navigation)");
        let back = shellwin::navigate(dlg, &sub_s) && wait(Duration::from_secs(5), || shellwin::current_folder(dlg).filter(|f| f.eq_ignore_ascii_case(&sub_s))).is_some();
        rep.check(back, "and back to the test folder");

        // 4. Search field → launcher bound to the dialog → file into the dialog.
        crate::dialogbar::open_search();
        let query = format!("upload-probe-{pid}");
        crate::app::test_type(&query);
        let items = wait(Duration::from_secs(5), || crate::app::test_results().filter(|v| !v.is_empty()));
        let index = items.as_ref().and_then(|v| v.iter().position(|i| i.target.eq_ignore_ascii_case(&file_s)));
        rep.check(index.is_some(), &format!("launcher found {query}.txt"));
        crate::app::test_enter(index?);
        let exited = wait(Duration::from_secs(10), || child.try_wait().ok().flatten());
        let mut out = String::new();
        if let Some(mut so) = child.stdout.take() {
            let _ = so.read_to_string(&mut out);
        }
        let got = out.trim().to_string();
        rep.check(exited.is_some_and(|s| s.success()) && got.eq_ignore_ascii_case(&file_s), &format!("the dialog returned the picked file ({got})"));

        // 5. Remembered for this program's History menu.
        let app = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let remembered = shared.history.lock().unwrap().dialog_files_of(&app, 10).iter().any(|f| f.path.eq_ignore_ascii_case(&file_s));
        rep.check(remembered, &format!("remembered in the History menu of {app}"));
        let places = shared.history.lock().unwrap().recent_folders(50).iter().any(|p| lr_settings::model::is_shell_path(&p.path));
        rep.check(!places, "This PC / Quick Access are not kept as recent folders");

        // 6. The launcher's wheel: one row per notch; touchpad steps add up;
        // the selection stays.
        let steps = crate::app::test_wheel(20, &[-120, -120, -40, -40, -40, 120, -120 * 30]);
        let scrolls: Vec<usize> = steps.iter().map(|s| s.0).collect();
        let last = *scrolls.last().unwrap_or(&0);
        let ok = scrolls.get(..6) == Some(&[1, 2, 2, 2, 3, 2][..]) && last > 3 && steps.iter().all(|s| s.1 == 0);
        rep.check(ok, &format!("launcher wheel scrolls one row per notch ({scrolls:?})"));
        Some(())
    })();
    if result.is_none() {
        rep.ok = false;
    }
    let _ = child.kill();
    let _ = child.wait();
    crate::dialogbar::detach();
    let _ = std::fs::remove_dir_all(&dir);
    if !rep.ok && crate::selftest::another_instance_running() {
        println!("note: a running listary-reimpl acts on new dialogs too (Quick Switch); exit it for a clean run");
    }
    println!("{}", if rep.ok { "file dialog integration passed" } else { "file dialog integration FAILED" });
    rep.ok
}

/// The Favorites title's ☆ → "Add to favorites" (named) → listed, ★ now.
fn favorites_check(rep: &mut Report, shared: &Arc<Shared>, folder: &str) {
    use crate::popupmenu::{self, Kind, Picked};
    let entries = crate::favorites::entries(shared, Some(folder), false);
    let star = entries.first().and_then(|e| e.action.as_ref()).map(|a| a.1);
    rep.check(star == Some(popupmenu::GLYPH_STAR), "the menu's Favorites title has ☆ (add this folder)");
    let defaults = entries.iter().filter(|e| matches!(e.kind, Kind::Folder(_) | Kind::File(_))).map(|e| e.label.clone()).collect::<Vec<_>>();
    rep.check(defaults.len() >= 5, &format!("default favorites listed ({})", defaults.join(", ")));

    // Click the ☆ (the menu's own mouse handling).
    unsafe extern "system" fn click_star(_h: HWND, _m: u32, id: usize, _t: u32) {
        let root = crate::popupmenu::open_windows().first().copied();
        if let (Some(root), Some(pt), true) = (root, crate::popupmenu::test_action_point(), crate::popupmenu::painted()) {
            let lp = windows::Win32::Foundation::LPARAM((((pt.y as u16 as u32) << 16) | pt.x as u16 as u32) as isize);
            // SAFETY: posting to our own menu window; stop this timer.
            unsafe {
                let _ = PostMessageW(root, WM_MOUSEMOVE, windows::Win32::Foundation::WPARAM(0), lp);
                let _ = PostMessageW(root, WM_LBUTTONUP, windows::Win32::Foundation::WPARAM(0), lp);
                let _ = KillTimer(None, id);
            }
        }
    }
    // SAFETY: thread timer serviced by the menu loop.
    unsafe {
        SetTimer(None, 0, 50, Some(click_star));
    }
    popupmenu::set_invisible(true);
    let picked = popupmenu::track(entries, windows::Win32::Foundation::POINT { x: 200, y: 200 }, crate::app::palette_for(lr_settings::model::Theme::Light));
    popupmenu::set_invisible(false);
    rep.check(picked == Some(Picked::Id(crate::favorites::ADD)), &format!("clicking ☆ asks to add the folder ({picked:?})"));

    // The name dialog: type a name, OK.
    unsafe extern "system" fn confirm(_h: HWND, _m: u32, id: usize, _t: u32) {
        if let Some(d) = crate::favorites::dialog_window() {
            crate::favorites::test_set_name("Probe favorite");
            // SAFETY: posting to our own window; stop this timer.
            unsafe {
                let _ = PostMessageW(d, WM_COMMAND, windows::Win32::Foundation::WPARAM(IDOK.0 as usize), windows::Win32::Foundation::LPARAM(0));
                let _ = KillTimer(None, id);
            }
        }
    }
    // SAFETY: thread timer serviced by the dialog loop.
    unsafe {
        SetTimer(None, 0, 50, Some(confirm));
    }
    crate::favorites::add_or_edit(shared, folder);
    let added = shared.settings.read().unwrap().favorites.iter().any(|f| f.name == "Probe favorite" && f.path.eq_ignore_ascii_case(folder));
    let saved = shared.store.load_settings().map(|s| s.favorites.iter().any(|f| f.name == "Probe favorite")).unwrap_or(false);
    rep.check(added && saved, "named \"Probe favorite\" in the dialog: added and saved");
    let again = crate::favorites::entries(shared, Some(folder), false);
    let listed = again.iter().any(|e| e.label == "Probe favorite" && matches!(&e.kind, Kind::Folder(p) if p.eq_ignore_ascii_case(folder)));
    let filled = again.first().and_then(|e| e.action.as_ref()).map(|a| a.1) == Some(popupmenu::GLYPH_STAR_FILLED);
    rep.check(listed && filled, "listed under Favorites, and the title shows ★ for this folder");
}
