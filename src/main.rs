//! memwarden - Windows memory dashboard (read-only in this version).

// Hide the console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("memwarden currently supports Windows only");

use eframe::egui;

rust_i18n::i18n!("locales", fallback = "en");

mod activity;
mod app;
mod audio;
mod bridge;
mod classify;
mod close;
mod composition;
mod driverscan;
mod elevate;
mod growth;
mod history;
mod i18n;
mod integration;
mod journal;
mod journalview;
mod priority;
mod pagefile;
mod pfngrid;
mod pfnlayout;
mod pfnmap;
mod pfnview;
mod pooltag;
mod poolview;
mod process;
mod proctree;
mod sampler;
mod system;
mod theme;
mod tray;
mod trim;

fn main() -> eframe::Result {
    // Started by "restart as administrator": wait until the old instance has
    // exited, so it has restored priorities, saved settings and released the
    // browser pipe before this one starts. Other arguments are ignored.
    if let Some(prev) = elevate::parse_after(std::env::args_os().skip(1))
        && elevate::wait_for_exit(prev, elevate::WAIT) == elevate::Waited::TimedOut
    {
        eprintln!("memwarden: the previous instance (PID {}) is still running after {} s; starting anyway", prev.0, elevate::WAIT.as_secs());
    }
    // The same picture as the executable's icon (embedded by build.rs).
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")).expect("icon is a valid PNG");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("memwarden")
            .with_icon(icon)
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([1140.0, 680.0]),
        ..Default::default()
    };
    eframe::run_native(
        "memwarden",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
