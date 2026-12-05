//! The Windows context menu of a path, read on its own thread.
//!
//! Building a context menu loads every shell extension registered for the
//! item, which can take seconds; the reference therefore lists the menu
//! asynchronously under the built-in actions. This thread (STA, with a
//! message loop, as shell extensions expect) builds the menu, flattens it
//! into `(title, command)` pairs (`Open with › Notepad`), and later invokes
//! the chosen command on the same `IContextMenu`.

use crate::util::{from_wide, log, post};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{CMF_NORMAL, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, IContextMenu, IContextMenu2, IContextMenu3};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCSTR, PCWSTR, PWSTR};

const WM_JOB: u32 = WM_APP + 1;
/// `CMINVOKECOMMANDINFOEX` carries UTF-16 verbs.
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
const MAX_ENTRIES: usize = 300;

enum Job {
    Load { seq: u64, path: String, owner: isize, notify: u32 },
    Invoke { seq: u64, cmd: u32, owner: isize },
}

struct Worker {
    tx: Sender<Job>,
    thread: u32,
}

static WORKER: OnceLock<Mutex<Worker>> = OnceLock::new();
/// Flattened menu entries: (title, command id).
pub type Entries = Vec<(String, u32)>;

/// The latest menu read: (request sequence, entries).
static LOADED: Mutex<Option<(u64, Entries)>> = Mutex::new(None);

fn worker() -> &'static Mutex<Worker> {
    WORKER.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let (id_tx, id_rx) = channel();
        std::thread::Builder::new()
            .name("shell-menu".into())
            .spawn(move || {
                // SAFETY: per-thread OLE init; create the message queue before
                // announcing the thread id (PostThreadMessage needs it).
                unsafe {
                    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    let _ = OleInitialize(None);
                    let mut msg = MSG::default();
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                    let _ = id_tx.send(GetCurrentThreadId());
                }
                let mut current: Option<(u64, IContextMenu, HMENU)> = None;
                let mut msg = MSG::default();
                // SAFETY: standard message loop for this thread.
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    if msg.hwnd.0.is_null() && msg.message == WM_JOB {
                        // Of several queued menu requests only the latest
                        // matters (the selection moved on); warm-ups and
                        // commands all run.
                        let jobs: Vec<Job> = rx.try_iter().collect();
                        let last_load = jobs.iter().rposition(|j| matches!(j, Job::Load { seq, .. } if *seq != 0));
                        for (i, job) in jobs.into_iter().enumerate() {
                            if matches!(job, Job::Load { seq, .. } if seq != 0) && Some(i) != last_load {
                                continue;
                            }
                            run(job, &mut current);
                        }
                        continue;
                    }
                    // SAFETY: dispatching this thread's messages (extension windows).
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            })
            .expect("spawn shell menu thread");
        let thread = id_rx.recv().unwrap_or(0);
        Mutex::new(Worker { tx, thread })
    })
}

fn send(job: Job) {
    let w = worker().lock().unwrap();
    if w.tx.send(job).is_ok() {
        // SAFETY: wakes the worker's message loop.
        unsafe {
            let _ = PostThreadMessageW(w.thread, WM_JOB, WPARAM(0), LPARAM(0));
        }
    }
}

static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A fresh request number (shared by every window that reads menus).
pub fn next_seq() -> u64 {
    SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

/// Read the context menu of `path`; `owner` gets `notify(seq, 0)` when done.
pub fn load(seq: u64, path: &str, owner: HWND, notify: u32) {
    send(Job::Load { seq, path: path.to_string(), owner: owner.0 as isize, notify });
}

/// Read the menus of `paths` once and drop them: loads the shell extensions
/// so the first real request is fast.
pub fn warm(paths: &[String]) {
    for p in paths.iter().filter(|p| !p.is_empty()) {
        send(Job::Load { seq: 0, path: p.clone(), owner: 0, notify: WM_NULL });
    }
}

/// Entries of request `seq`, once read.
pub fn take(seq: u64) -> Option<Entries> {
    let mut l = LOADED.lock().unwrap();
    match l.as_ref() {
        Some((s, _)) if *s == seq => l.take().map(|(_, e)| e),
        _ => None,
    }
}

/// Run command `cmd` of the menu read for `seq`.
pub fn invoke(seq: u64, cmd: u32, owner: HWND) {
    send(Job::Invoke { seq, cmd, owner: owner.0 as isize });
}

fn run(job: Job, current: &mut Option<(u64, IContextMenu, HMENU)>) {
    match job {
        Job::Load { seq, path, owner, notify } => {
            if let Some((_, _, menu)) = current.take() {
                // SAFETY: our own menu from the previous request.
                unsafe {
                    let _ = DestroyMenu(menu);
                }
            }
            let owner = HWND(owner as *mut _);
            let mut entries = Vec::new();
            let t0 = std::time::Instant::now();
            match build(owner, &path) {
                Ok((cm, menu)) => {
                    let built = t0.elapsed();
                    walk(&cm, menu, "", 0, &mut entries);
                    log(&format!("context menu: built in {built:.0?}, read in {:.0?}, {} entries", t0.elapsed() - built, entries.len()));
                    *current = Some((seq, cm, menu));
                }
                Err(e) => log(&format!("context menu {path}: {e}")),
            }
            *LOADED.lock().unwrap() = Some((seq, entries));
            post(owner, notify, seq as usize, 0);
        }
        Job::Invoke { seq, cmd, owner } => {
            let Some((s, cm, _)) = current.as_ref() else { return };
            if *s != seq || cmd == 0 {
                return;
            }
            let verb = (cmd - 1) as usize;
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_UNICODE,
                hwnd: HWND(owner as *mut _),
                lpVerb: PCSTR(verb as *const u8),
                lpVerbW: PCWSTR(verb as *const u16),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            // SAFETY: invoking a command of the menu built on this thread.
            if let Err(e) = unsafe { cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO) } {
                log(&format!("context menu command {cmd}: {e}"));
            }
        }
    }
}

fn build(owner: HWND, path: &str) -> windows::core::Result<(IContextMenu, HMENU)> {
    let cm = crate::actions::shell_context_menu(owner, path)?;
    // SAFETY: the menu is owned by the caller (destroyed with the next request).
    unsafe {
        let menu = CreatePopupMenu()?;
        cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL)?;
        Ok((cm, menu))
    }
}

/// `&Open with…\tCtrl+O` → `Open with…`; `打开(&O)` → `打开`.
fn clean(label: &str) -> String {
    let label = label.split('\t').next().unwrap_or("");
    // East Asian menus spell the access key out: "打开(&O)", "复制到文件夹(&F)...".
    let mut owned = label.to_string();
    while let Some(i) = owned.find("(&") {
        let rest = &owned[i + 2..];
        let mut it = rest.char_indices();
        match (it.next(), it.next()) {
            (Some(_), Some((j, ')'))) => {
                let end = i + 2 + j + 1;
                owned.replace_range(i..end, "");
                owned = owned.replace(" ...", "...");
            }
            _ => break,
        }
    }
    let label = owned.trim_end();
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// Flatten `menu` into `prefix › title` entries, filling dynamic submenus
/// (Send to, Open with) the way a real popup would.
fn walk(cm: &IContextMenu, menu: HMENU, prefix: &str, depth: u32, out: &mut Vec<(String, u32)>) {
    // SAFETY: reading menu items into local buffers.
    unsafe {
        let n = GetMenuItemCount(menu);
        for i in 0..n.max(0) as u32 {
            if out.len() >= MAX_ENTRIES {
                return;
            }
            let mut mii = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_SUBMENU | MIIM_STRING,
                ..Default::default()
            };
            if GetMenuItemInfoW(menu, i, true, &mut mii).is_err() || mii.fType.0 & MFT_SEPARATOR.0 != 0 || mii.fState.0 & MFS_DISABLED.0 != 0 {
                continue;
            }
            let mut buf = vec![0u16; mii.cch as usize + 1];
            mii.dwTypeData = PWSTR(buf.as_mut_ptr());
            mii.cch += 1;
            if GetMenuItemInfoW(menu, i, true, &mut mii).is_err() {
                continue;
            }
            let title = clean(&from_wide(&buf));
            if title.is_empty() {
                continue; // owner-drawn
            }
            if !mii.hSubMenu.is_invalid() {
                if depth < 2 {
                    if let Ok(cm3) = cm.cast::<IContextMenu3>() {
                        let _ = cm3.HandleMenuMsg2(WM_INITMENUPOPUP, WPARAM(mii.hSubMenu.0 as usize), LPARAM(i as isize), None);
                    } else if let Ok(cm2) = cm.cast::<IContextMenu2>() {
                        let _ = cm2.HandleMenuMsg(WM_INITMENUPOPUP, WPARAM(mii.hSubMenu.0 as usize), LPARAM(i as isize));
                    }
                    walk(cm, mii.hSubMenu, &format!("{prefix}{title} \u{203A} "), depth + 1, out);
                }
            } else if mii.wID >= 1 {
                out.push((format!("{prefix}{title}"), mii.wID));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn labels() {
        assert_eq!(super::clean("&Open with…\tCtrl+O"), "Open with…");
        assert_eq!(super::clean("Save && exit"), "Save & exit");
        assert_eq!(super::clean("打开(&O)"), "打开");
        assert_eq!(super::clean("用记事本打开 (&N)"), "用记事本打开");
        assert_eq!(super::clean("复制到文件夹(&F)..."), "复制到文件夹...");
    }
}
