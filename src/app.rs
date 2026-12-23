use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Align, Key, Layout, PointerButton, ProgressBar, RichText, Ui};
use rustsniffer::drives::{self, Drive};
use rustsniffer::format::{bytes, count};
use rustsniffer::scan::Scan;
use rustsniffer::tree::{ROOT, SizeMode};

use crate::sniffer_view::{Action, MAX_DETAIL, SnifferView};

struct Session {
    path: PathBuf,
    scan: Scan,
    view: SnifferView,
}

pub struct App {
    session: Option<Session>,
    mode: SizeMode,
    drives: Vec<Drive>,
    /// Listed in the background: a dead network drive can block for seconds.
    drives_loading: Option<Receiver<Vec<Drive>>>,
    folder_dialog: Option<Receiver<Option<PathBuf>>>,
    error: Option<String>,
}

impl App {
    pub fn new(ctx: &egui::Context, path: Option<PathBuf>) -> Self {
        ctx.set_theme(egui::Theme::Dark);
        let mut app = Self {
            session: None,
            mode: SizeMode::OnDisk,
            drives: Vec::new(),
            drives_loading: None,
            folder_dialog: None,
            error: None,
        };
        app.refresh_drives(ctx);
        if let Some(path) = path {
            app.open(&path);
        }
        app
    }

    fn open(&mut self, path: &Path) {
        // Stop the previous scan first so both do not compete for the disk.
        self.session = None;
        match Scan::start(path) {
            Ok(scan) => {
                self.error = None;
                self.session = Some(Session {
                    path: path.to_owned(),
                    scan,
                    view: SnifferView::new(),
                });
            }
            Err(error) => self.error = Some(format!("Cannot open {}: {error}", path.display())),
        }
    }

    fn refresh_drives(&mut self, ctx: &egui::Context) {
        self.drives_loading = Some(in_background(ctx, drives::list));
    }

    fn pick_folder(&mut self, ctx: &egui::Context) {
        if self.folder_dialog.is_none() {
            self.folder_dialog = Some(in_background(ctx, || rfd::FileDialog::new().pick_folder()));
        }
    }

    fn poll_background(&mut self) {
        if let Some(drives) = poll(&mut self.drives_loading) {
            self.drives = drives;
        }
        if let Some(Some(path)) = poll(&mut self.folder_dialog) {
            self.open(&path);
        }
    }

    fn handle_keys(&mut self, ui: &Ui) {
        let Some(session) = &mut self.session else {
            return;
        };
        let (up, more, less, rescan) = ui.input(|i| {
            (
                i.key_pressed(Key::Backspace) || i.pointer.button_pressed(PointerButton::Extra1),
                i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals),
                i.key_pressed(Key::Minus),
                i.key_pressed(Key::F5),
            )
        });
        if up {
            session.view.zoom_out(&session.scan.tree());
        }
        if more {
            session.view.detail = (session.view.detail + 1).min(MAX_DETAIL);
        }
        if less {
            session.view.detail = (session.view.detail - 1).max(1);
        }
        if rescan {
            let path = session.path.clone();
            self.open(&path);
        }
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        let mut home = false;
        let mut rescan = false;
        ui.horizontal(|ui| {
            home = ui.button("Drives").clicked();
            if ui.button("Folder...").clicked() {
                self.pick_folder(ui.ctx());
            }
            let Some(session) = &mut self.session else {
                return;
            };
            rescan = ui.button("Rescan").on_hover_text("F5").clicked();
            ui.separator();

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let view = &mut session.view;
                if ui
                    .small_button("+")
                    .on_hover_text("Show more levels")
                    .clicked()
                {
                    view.detail = (view.detail + 1).min(MAX_DETAIL);
                }
                ui.label(format!("Detail {}", view.detail));
                if ui
                    .small_button("-")
                    .on_hover_text("Show fewer levels")
                    .clicked()
                {
                    view.detail = (view.detail - 1).max(1);
                }
                ui.separator();
                ui.selectable_value(&mut self.mode, SizeMode::Logical, "Logical");
                ui.selectable_value(&mut self.mode, SizeMode::OnDisk, "On disk");
                ui.separator();

                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    egui::ScrollArea::horizontal()
                        .stick_to_right(true)
                        .show(ui, |ui| breadcrumbs(ui, session));
                });
            });
        });
        if home {
            self.session = None;
            self.refresh_drives(ui.ctx());
        } else if rescan && let Some(session) = &self.session {
            let path = session.path.clone();
            self.open(&path);
        }
    }

    fn status_bar(&self, ui: &mut Ui) {
        let Some(session) = &self.session else {
            return;
        };
        let (root, items) = {
            let tree = session.scan.tree();
            (*tree.node(ROOT), tree.len() as u64)
        };
        let files = root.files as u64;
        let seconds = session.scan.elapsed().as_secs_f64();
        ui.horizontal(|ui| {
            if session.scan.is_done() {
                ui.label(format!("Scanned in {seconds:.1} s"));
            } else {
                ui.spinner();
                ui.label(format!("Scanning... {seconds:.0} s"));
            }
            ui.separator();
            ui.label(bytes(root.size(self.mode)));
            ui.separator();
            ui.label(format!(
                "{} files, {} folders",
                count(files),
                count(items - files)
            ));
            if let Some(error) = &self.error {
                ui.separator();
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            let unreadable = session.scan.unreadable();
            if unreadable > 0 {
                ui.separator();
                ui.label(format!("{} folders not readable", count(unreadable)))
                    .on_hover_text("Usually system folders. Run as administrator to include more.");
            }
        });
    }

    fn start_screen(&mut self, ui: &mut Ui) {
        let mut chosen = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.set_max_width(460.0);
                ui.add_space(40.0);
                ui.heading("Choose a drive to scan");
                ui.add_space(12.0);
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                    ui.add_space(12.0);
                }
                for drive in &self.drives {
                    let used = drive.total.saturating_sub(drive.free);
                    let title = if drive.label.is_empty() {
                        drive.root.clone()
                    } else {
                        format!("{}  {}", drive.root, drive.label)
                    };
                    let button = egui::Button::new(RichText::new(title).size(16.0))
                        .min_size(egui::vec2(460.0, 32.0));
                    if ui.add(button).clicked() {
                        chosen = Some(PathBuf::from(&drive.root));
                    }
                    ui.add(
                        ProgressBar::new((used as f64 / drive.total as f64) as f32).text(format!(
                            "{} free of {}",
                            bytes(drive.free),
                            bytes(drive.total)
                        )),
                    );
                    ui.add_space(12.0);
                }
                if self.drives_loading.is_some() {
                    ui.spinner();
                }
            });
        });
        if let Some(path) = chosen {
            self.open(&path);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.poll_background();
        self.handle_keys(ui);
        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        if self.session.is_some() {
            egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        }
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let Some(session) = &mut self.session else {
                self.start_screen(ui);
                return;
            };
            if !session.scan.is_done() {
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
            let scan = &session.scan;
            match session.view.show(ui, self.mode, || scan.tree()) {
                Some(Action::Reveal(id)) => {
                    let path = scan.tree().path(id);
                    if let Err(error) = reveal(&path) {
                        self.error = Some(format!("Cannot open Explorer: {error}"));
                    }
                }
                Some(Action::CopyPath(id)) => ui.ctx().copy_text(scan.tree().path(id)),
                None => {}
            }
        });
    }
}

fn breadcrumbs(ui: &mut Ui, session: &mut Session) {
    let crumbs: Vec<_> = {
        let tree = session.scan.tree();
        let ids = tree.ancestry(session.view.root);
        ids.into_iter()
            .map(|id| (id, tree.name(id).to_owned()))
            .collect()
    };
    for (i, (id, name)) in crumbs.iter().enumerate() {
        if i > 0 {
            ui.weak(">");
        }
        if ui
            .selectable_label(*id == session.view.root, name)
            .clicked()
        {
            session.view.root = *id;
        }
    }
}

fn reveal(path: &str) -> std::io::Result<()> {
    // Explorer has its own quoting rules. Paths cannot contain quotes.
    Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{path}\""))
        .spawn()
        .map(drop)
}

/// Runs `work` on its own thread and wakes the UI when it finishes.
fn in_background<T: Send + 'static>(
    ctx: &egui::Context,
    work: impl FnOnce() -> T + Send + 'static,
) -> Receiver<T> {
    let (sender, receiver) = mpsc::channel();
    let ctx = ctx.clone();
    thread::spawn(move || {
        // Fails only if the result is no longer wanted.
        let _ = sender.send(work());
        ctx.request_repaint();
    });
    receiver
}

fn poll<T>(slot: &mut Option<Receiver<T>>) -> Option<T> {
    let value = slot.as_ref()?.try_recv().ok()?;
    *slot = None;
    Some(value)
}
