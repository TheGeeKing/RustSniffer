#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod sniffer_view;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    // An optional folder argument is scanned right away.
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([480.0, 320.0]),
        ..Default::default()
    };
    eframe::run_native(
        "RustSniffer",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx, path)))),
    )
}
