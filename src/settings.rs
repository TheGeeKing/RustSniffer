//! Settings window. Changes apply right away.

use eframe::egui::{self, Slider, TextEdit, Ui};
use rustsniffer::config::{Color, Config, FileClass, Panes, Style, Updates, ViewKind};
use rustsniffer::tree::SizeMode;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Geometry,
    Animation,
    Behavior,
    Look,
    Styles,
}

pub struct SettingsWindow {
    tab: Tab,
}

impl SettingsWindow {
    pub fn new() -> Self {
        Self { tab: Tab::Geometry }
    }

    pub fn show(&mut self, ui: &mut Ui, config: &mut Config) {
        ui.horizontal(|ui| {
            for (tab, name) in [
                (Tab::Geometry, "Geometry"),
                (Tab::Animation, "Animation"),
                (Tab::Behavior, "Behavior"),
                (Tab::Look, "Look"),
                (Tab::Styles, "Colors"),
            ] {
                ui.selectable_value(&mut self.tab, tab, name);
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().max_height(460.0).show(ui, |ui| match self.tab {
            Tab::Geometry => geometry(ui, config),
            Tab::Animation => animation(ui, config),
            Tab::Behavior => behavior(ui, config),
            Tab::Look => look(ui, config),
            Tab::Styles => styles(ui, config),
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Restore defaults").on_hover_text("Keeps export configurations").clicked()
            {
                let templates = std::mem::take(&mut config.templates);
                *config = Config { templates, ..Config::default() };
            }
            ui.weak(rustsniffer::config::path().display().to_string());
        });
    }
}

fn geometry(ui: &mut Ui, config: &mut Config) {
    ui.add(Slider::new(&mut config.font_size, 8.0..=24.0).step_by(1.0).text("Element font size"));
    ui.add(Slider::new(&mut config.min_element, 2.0..=40.0).text("Minimum element size (pixels)"));
    ui.add(
        Slider::new(&mut config.proportion, 0.3..=3.0)
            .logarithmic(true)
            .text("Element proportions (1 is square, more is wider)"),
    );
    ui.checkbox(&mut config.sort, "Sort elements by size");
    ui.separator();
    ui.label("For new views");
    ui.horizontal(|ui| {
        ui.label("View");
        ui.selectable_value(&mut config.view, ViewKind::Boxes, "Boxes");
        ui.selectable_value(&mut config.view, ViewKind::Tree, "Tree and map");
    });
    ui.horizontal(|ui| {
        ui.label("Tree layout");
        ui.selectable_value(&mut config.panes, Panes::Classic, "Classic");
        ui.selectable_value(&mut config.panes, Panes::Beside, "Tree beside map");
        ui.selectable_value(&mut config.panes, Panes::Sidebar, "Sidebar");
    });
    ui.add(Slider::new(&mut config.detail, 1..=20).text("Detail level"));
    ui.checkbox(&mut config.show_free, "Show free space");
    ui.checkbox(&mut config.show_unknown, "Show space not scanned or not accessible");
    ui.horizontal(|ui| {
        ui.label("Sizes");
        ui.selectable_value(&mut config.size_mode, SizeMode::OnDisk, "On disk");
        ui.selectable_value(&mut config.size_mode, SizeMode::Logical, "Logical");
    });
}

fn animation(ui: &mut Ui, config: &mut Config) {
    ui.add(Slider::new(&mut config.zoom_ms, 0..=1500).text("Animation time (ms)"));
    ui.checkbox(&mut config.animate_zoom, "Animate zooming");
    ui.add(Slider::new(&mut config.scan_fps, 1..=60).text("Updates per second during a scan"));
    ui.checkbox(&mut config.adaptive_fps, "Update less often while the mouse is still");
}

fn behavior(ui: &mut Ui, config: &mut Config) {
    ui.label("For new scans");
    if cfg!(windows) {
        ui.checkbox(&mut config.scan_streams, "Scan alternate data streams (much slower)");
    }
    ui.checkbox(&mut config.live_updates, "Follow changes on disk");
    ui.separator();
    ui.checkbox(&mut config.blink, "Blink elements that change");
    ui.checkbox(
        &mut config.flash_when_done,
        "Flash the taskbar when a scan ends in the background",
    );
    ui.checkbox(&mut config.keep_tooltip, "Keep the tooltip open between elements");
    ui.checkbox(&mut config.tooltip_dates, "Show file dates in the tooltip");
    ui.checkbox(&mut config.tooltip_ages, "Show file ages in the tooltip");
    ui.checkbox(&mut config.log_warnings, "Log folders that cannot be read");
    ui.checkbox(&mut config.popup_log, "Open the log when something is added");
    // Others are updated by whoever built them.
    if rustsniffer::update::is_supported() {
        updates(ui, config);
    }
}

fn updates(ui: &mut Ui, config: &mut Config) {
    ui.separator();
    ui.horizontal(|ui| {
        ui.label("New versions");
        ui.selectable_value(&mut config.updates, Updates::Install, "Install when closing");
        ui.selectable_value(&mut config.updates, Updates::Ask, "Ask first");
        ui.selectable_value(&mut config.updates, Updates::Off, "Do not check");
    });
}

fn look(ui: &mut Ui, config: &mut Config) {
    ui.horizontal(|ui| {
        ui.label("Toolbar");
        ui.selectable_value(&mut config.toolbar_labels, true, "Icons with labels");
        ui.selectable_value(&mut config.toolbar_labels, false, "Icons only");
    });
    ui.separator();
    ui.add(Slider::new(&mut config.level_contrast, 0.0..=1.0).text("Level contrast"));
    ui.add(Slider::new(&mut config.border_contrast, 0.0..=1.0).text("Border contrast"));
    ui.checkbox(&mut config.cushions, "Shaded texture on the map of the tree view");
    ui.checkbox(&mut config.highlight_hover, "Highlight the element under the mouse");
    ui.add(Slider::new(&mut config.halo_levels, 0..=10).text("Parents highlighted with it"));
    ui.checkbox(&mut config.mouse_trail, "Leave a trail behind the mouse");
    ui.checkbox(&mut config.drop_shadow, "Shadow around the selected element");
}

fn styles(ui: &mut Ui, config: &mut Config) {
    ui.horizontal(|ui| {
        ui.label("Style of new views");
        for style in [Style::Flat, Style::Classes] {
            ui.selectable_value(&mut config.style, style, style.to_string());
        }
    });
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        for (color, name) in [
            (&mut config.drive_color, "Drive"),
            (&mut config.folder_color, "Folder"),
            (&mut config.file_color, "File"),
            (&mut config.free_color, "Free space"),
            (&mut config.unknown_color, "Unknown space"),
        ] {
            ui.color_edit_button_srgb(&mut color.0);
            ui.label(name);
            ui.add_space(8.0);
        }
    });
    ui.separator();
    ui.label("File classes. An extension listed twice belongs to the first one.");
    let mut removed = None;
    let mut raised = None;
    egui::Grid::new("classes").num_columns(4).show(ui, |ui| {
        for (i, class) in config.classes.iter_mut().enumerate() {
            ui.color_edit_button_srgb(&mut class.color.0);
            ui.add_sized([110.0, 20.0], TextEdit::singleline(&mut class.name));
            ui.add_sized([330.0, 20.0], TextEdit::singleline(&mut class.extensions));
            ui.horizontal(|ui| {
                if ui.add_enabled(i > 0, egui::Button::new("⬆")).on_hover_text("Move up").clicked()
                {
                    raised = Some(i);
                }
                if ui.button("✖").on_hover_text("Remove this class").clicked() {
                    removed = Some(i);
                }
            });
            ui.end_row();
        }
    });
    if let Some(i) = raised {
        config.classes.swap(i, i - 1);
    }
    if let Some(i) = removed {
        config.classes.remove(i);
    }
    if ui.button("Add class").clicked() {
        config.classes.push(FileClass {
            name: "New class".into(),
            extensions: String::new(),
            color: Color([0x88, 0x88, 0x88]),
        });
    }
}
