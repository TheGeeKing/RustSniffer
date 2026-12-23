//! "Choose your space": where to start a scan or open a snapshot.

use std::path::PathBuf;

use eframe::egui::{self, Context, Key, ProgressBar, RichText, TextEdit, Ui};
use rustsniffer::drives::{self, Drive};
use rustsniffer::format::bytes;
use rustsniffer::snapshot;

use crate::cli::{Request, Source, split_paths};
use crate::task::{Task, poll};

const EXAMPLE: &str = if cfg!(windows) { r"C:\Users;\\server\share" } else { "/home;/mnt/share" };

#[derive(PartialEq)]
enum Tab {
    Folders,
    Snapshots,
}

pub struct Start {
    tab: Tab,
    paths: String,
    file: String,
    drives: Vec<Drive>,
    /// Listed in the background: a dead network drive can block for seconds.
    loading: Option<Task<Vec<Drive>>>,
    folder_dialog: Option<Task<Option<PathBuf>>>,
    file_dialog: Option<Task<Option<PathBuf>>>,
}

impl Start {
    pub fn new(ctx: &Context) -> Self {
        Self {
            tab: Tab::Folders,
            paths: String::new(),
            file: String::new(),
            drives: Vec::new(),
            loading: Some(Task::new(ctx, drives::list)),
            folder_dialog: None,
            file_dialog: None,
        }
    }

    pub fn refresh(&mut self, ctx: &Context) {
        self.loading = Some(Task::new(ctx, drives::list));
    }

    /// Returns the views to open once the user decides.
    pub fn show(&mut self, ui: &mut Ui) -> Vec<Request> {
        if let Some(drives) = poll(&mut self.loading) {
            self.drives = drives;
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Folders, "Drives and folders");
            ui.selectable_value(&mut self.tab, Tab::Snapshots, "Snapshots");
        });
        ui.add_space(8.0);
        match self.tab {
            Tab::Folders => self.folders(ui),
            Tab::Snapshots => self.snapshots(ui),
        }
    }

    fn folders(&mut self, ui: &mut Ui) -> Vec<Request> {
        if let Some(Some(path)) = poll(&mut self.folder_dialog) {
            if !self.paths.trim().is_empty() {
                self.paths.push(';');
            }
            self.paths.push_str(&path.to_string_lossy());
        }
        let mut chosen = String::new();
        for drive in &self.drives {
            let used = drive.space.total.saturating_sub(drive.space.free);
            let title = format!("{}  {}", drive.root, drive.label);
            let button = egui::Button::new(RichText::new(title.trim()).size(16.0))
                .min_size(egui::vec2(ui.available_width(), 30.0));
            if ui.add(button).clicked() {
                chosen = drive.root.clone();
            }
            let text = format!("{} free of {}", bytes(drive.space.free), bytes(drive.space.total));
            ui.add(ProgressBar::new(used as f32 / drive.space.total as f32).text(text));
            ui.add_space(8.0);
        }
        if self.loading.is_some() {
            ui.spinner();
        }
        ui.separator();
        ui.label("Or folders, separated by ;");
        let entered = path_field(ui, &mut self.paths, EXAMPLE, |ctx| {
            if self.folder_dialog.is_none() {
                let pick = || rfd::FileDialog::new().pick_folder();
                self.folder_dialog = Some(Task::new(ctx, pick));
            }
        });
        if entered {
            chosen = std::mem::take(&mut self.paths);
        }
        ui.weak("You can also drop folders or snapshots on the window.");
        split_paths(&chosen).map(|path| Request::new(Source::Folder(path))).collect()
    }

    fn snapshots(&mut self, ui: &mut Ui) -> Vec<Request> {
        if let Some(Some(path)) = poll(&mut self.file_dialog) {
            self.file = path.to_string_lossy().into_owned();
        }
        ui.label("Open a scan saved earlier, or a text list written by du -a.");
        let entered = path_field(ui, &mut self.file, "scan.rsnif", |ctx| {
            if self.file_dialog.is_none() {
                let pick = || {
                    rfd::FileDialog::new()
                        .add_filter("Snapshots and du lists", &[snapshot::EXTENSION, "du", "txt"])
                        .add_filter("All files", &["*"])
                        .pick_file()
                };
                self.file_dialog = Some(Task::new(ctx, pick));
            }
        });
        let chosen = if entered { std::mem::take(&mut self.file) } else { String::new() };
        split_paths(&chosen).map(|path| Request::new(Source::Snapshot(path))).collect()
    }
}

/// Text field with browse and start buttons. Returns true to start.
fn path_field(ui: &mut Ui, text: &mut String, hint: &str, browse: impl FnOnce(&Context)) -> bool {
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 130.0).max(100.0);
        let response = ui.add(TextEdit::singleline(text).hint_text(hint).desired_width(width));
        if ui.button("Browse...").clicked() {
            browse(ui.ctx());
        }
        let entered = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let ready = !text.trim().is_empty();
        ui.add_enabled(ready, egui::Button::new("Start")).clicked() || ready && entered
    })
    .inner
}
