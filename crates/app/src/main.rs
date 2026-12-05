#![cfg_attr(windows, windows_subsystem = "windows")]
//! listary-reimpl desktop application.
//!
//! ```text
//! listary-reimpl.exe            run in the tray (double Ctrl opens the launcher)
//! listary-reimpl.exe --show     run and open the launcher immediately
//! listary-reimpl.exe --screenshot out.png --query "text" [--dark] [--index snapshot]
//! listary-reimpl.exe --screenshot-search out.png --query "text" [--dark] [--index snapshot] [--sort name|path|date]
//! listary-reimpl.exe --selftest-quickswitch <folder>   (exit code 0 = pass)
//! listary-reimpl.exe --selftest-fileapps <fixture dir>  (exit code 0 = pass)
//! listary-reimpl.exe --selftest-dialog                   (exit code 0 = pass)
//! ```

#[cfg(any(windows, test))]
mod filesearch;
#[cfg(any(windows, test))]
mod items;
#[cfg(any(windows, test))]
mod portable;

#[cfg(windows)]
mod actions;
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod darkui;
#[cfg(windows)]
mod dialogbar;
#[cfg(windows)]
mod favorites;
#[cfg(windows)]
mod fileapps;
#[cfg(windows)]
mod hotkey;
#[cfg(windows)]
mod icons;
#[cfg(windows)]
mod indexer;
#[cfg(windows)]
mod mouse;
#[cfg(windows)]
mod options;
#[cfg(windows)]
mod popupmenu;
#[cfg(windows)]
mod quickswitch;
#[cfg(windows)]
mod render;
#[cfg(windows)]
mod screenshot;
#[cfg(windows)]
mod searchwin;
#[cfg(windows)]
mod selftest;
#[cfg(windows)]
mod selftest_browser;
#[cfg(windows)]
mod selftest_dialog;
#[cfg(windows)]
mod selftest_fileapps;
#[cfg(windows)]
mod shellmenu;
#[cfg(windows)]
mod shellwin;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod uia;
#[cfg(windows)]
mod util;

#[cfg(not(windows))]
fn main() {
    eprintln!("listary-reimpl is a Windows application; the portable crates are exercised by `cargo test`.");
}

#[cfg(windows)]
fn main() {
    if let Err(e) = app::run() {
        util::log(&format!("fatal: {e}"));
        std::process::exit(1);
    }
}
