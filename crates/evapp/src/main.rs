//! event-viewer-rs: a fast, non-blocking replacement for the Windows Event Viewer.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod dialog;
#[cfg(windows)]
mod dialogs;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod timefmt;

#[cfg(windows)]
fn main() {
    app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("event-viewer-rs runs on Windows only.");
    std::process::exit(1);
}
