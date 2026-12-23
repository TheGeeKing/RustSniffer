#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cli;
mod map;
mod report;
mod settings;
mod shell;
mod start;
mod task;
mod view;

use eframe::egui;

fn main() -> eframe::Result {
    let commands = cli::parse(cli::arguments());
    rustsniffer::win::enable_backup_privilege();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([480.0, 320.0]),
        ..Default::default()
    };
    eframe::run_native(
        "RustSniffer",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx, commands)))),
    )
}
