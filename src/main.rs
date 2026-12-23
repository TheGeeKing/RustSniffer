#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cli;
mod cushion;
mod folders;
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
mod view;

use eframe::egui;
use rustsniffer::elevated;

fn main() -> eframe::Result {
    let arguments = cli::arguments();
    if let [command, pipe] = &arguments[..]
        && command == elevated::COMMAND
    {
        // Errors show up at the other end, as a closed pipe.
        let _ = elevated::serve(pipe);
        return Ok(());
    }
    let commands = cli::parse(arguments);
    rustsniffer::win::enable_backup_privilege();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon())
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

/// Window icon: a folder with a few blocks inside.
fn icon() -> egui::IconData {
    const SIZE: usize = 32;
    // Left, top, right, bottom and color. Later ones cover earlier ones.
    const BLOCKS: [([usize; 4], [u8; 3]); 5] = [
        ([0, 0, 32, 32], [0x7a, 0x5a, 0x30]),
        ([2, 2, 30, 30], [0xf2, 0xca, 0x90]),
        ([4, 8, 17, 28], [0x4f, 0x8f, 0xd0]),
        ([19, 8, 28, 17], [0xd8, 0x70, 0x50]),
        ([19, 19, 28, 28], [0x70, 0xb8, 0x70]),
    ];
    let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
    for i in 0..SIZE * SIZE {
        let (x, y) = (i % SIZE, i / SIZE);
        let covers = |b: &&([usize; 4], [u8; 3])| {
            let [left, top, right, bottom] = b.0;
            (left..right).contains(&x) && (top..bottom).contains(&y)
        };
        let [r, g, b] = BLOCKS.iter().rfind(covers).map_or([0; 3], |block| block.1);
        rgba.extend([r, g, b, 255]);
    }
    egui::IconData { rgba, width: SIZE as u32, height: SIZE as u32 }
}
