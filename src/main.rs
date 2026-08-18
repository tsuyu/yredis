//! Redis management and performance tool for Windows.
//!
//! A native desktop client: the UI thread renders, one worker thread per Redis
//! server does all network IO, and a host agent samples Windows counters.

// Hide the console window in release builds while keeping it for `cargo run`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod advisor;
mod app;
mod audit;
mod config;
mod host;
mod metrics;
mod rds;
mod ui;
mod util;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([1024.0, 640.0])
            .with_title("Redis Management Tool"),
        ..Default::default()
    };

    eframe::run_native(
        "Redis Management Tool",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
