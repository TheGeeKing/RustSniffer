#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cli;
mod cushion;
mod folders;
mod graphics;
mod icon;
mod map;
mod panes;
mod report;
mod settings;
mod shell;
mod start;
mod tabs;
mod task;
mod toolbar;
mod types;
mod updates;
mod view;

use eframe::egui;
#[cfg(windows)]
use rustsniffer::elevated;

fn main() -> eframe::Result {
    let arguments = cli::arguments();
    #[cfg(windows)]
    if let [command, rest @ ..] = &arguments[..]
        && command == elevated::COMMAND
    {
        // Errors show up at the other end, as a closed pipe.
        let _ = elevated::serve(rest);
        return Ok(());
    }
    let commands = cli::parse(arguments);
    #[cfg(windows)]
    rustsniffer::win::enable_backup_privilege();
    let window = egui::ViewportBuilder::default()
        .with_icon(icon())
        .with_inner_size([1280.0, 840.0])
        .with_min_inner_size([480.0, 320.0]);
    graphics::run(window, |ctx| app::App::new(ctx, commands))
}

/// Icon of the windows. The program file has the same one.
fn icon() -> egui::IconData {
    let size = 64;
    egui::IconData { rgba: icon::draw(size), width: size as u32, height: size as u32 }
}
