//! A small menu of our own, as there is no system menu to borrow.

use std::path::Path;
use std::process::{Command, Stdio};
use std::{io, thread};

use eframe::egui::{Align, Area, Context, Frame, Id, Key, Layout, Modal, Order, Pos2, Sides, Ui};

use super::Choice;

const SHOW_IN_FOLDER: &str =
    if cfg!(target_os = "macos") { "Show in Finder" } else { "Show in file manager" };

pub struct Menu {
    path: String,
    /// Offer the commands that act on the real file.
    is_live: bool,
    is_root: bool,
    at: Pos2,
    /// False until the click that opened the menu is over.
    is_shown: bool,
    /// Asking whether to move the element to the trash.
    is_asking: bool,
}

impl Menu {
    /// Opens the menu at the mouse.
    pub fn open(ctx: &Context, path: String, is_live: bool, is_root: bool) -> Self {
        let at = ctx.input(|i| i.pointer.interact_pos()).unwrap_or_default();
        ctx.request_repaint();
        Self { path, is_live, is_root, at, is_shown: false, is_asking: false }
    }

    /// Shows the menu in the current window. Returns the choice once it closes.
    pub fn poll(&mut self, ctx: &Context) -> Option<Choice> {
        if self.is_asking {
            return self.ask(ctx);
        }
        let area = Area::new(Id::unique("file menu")).order(Order::Foreground).fixed_pos(self.at);
        let shown = area
            .constrain(true)
            .show(ctx, |ui| Frame::menu(ui.style()).show(ui, |ui| self.items(ui)).inner);
        if shown.inner.is_some() {
            return shown.inner;
        }
        if self.is_asking {
            ctx.request_repaint();
            return None;
        }
        let is_left =
            shown.response.clicked_elsewhere() || ctx.input(|i| i.key_pressed(Key::Escape));
        let was_shown = std::mem::replace(&mut self.is_shown, true);
        (was_shown && is_left).then_some(Choice::Nothing)
    }

    /// Asks before anything is moved to the trash.
    fn ask(&self, ctx: &Context) -> Option<Choice> {
        let modal = Modal::new(Id::unique("trash")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Move to trash?");
            ui.add_space(8.0);
            ui.label(&self.path);
            if Path::new(&self.path).symlink_metadata().is_ok_and(|data| data.is_dir()) {
                ui.label("Everything in this folder goes with it, even what a filter hides.");
            }
            ui.weak("The space is only free again once the trash is emptied.");
            ui.add_space(12.0);
            let buttons = |ui: &mut Ui| {
                // Laid out from the right.
                let confirmed = ui.button("Move to trash").clicked();
                let cancelled = ui.button("Cancel").clicked();
                match (confirmed, cancelled) {
                    (true, _) => Some(Choice::Trash(self.path.clone())),
                    (_, true) => Some(Choice::Nothing),
                    _ => None,
                }
            };
            Sides::new().show(ui, |_| {}, buttons).1
        });
        let is_left = modal.should_close();
        modal.inner.or_else(|| is_left.then_some(Choice::Nothing))
    }

    fn items(&mut self, ui: &mut Ui) -> Option<Choice> {
        ui.set_max_width(180.0);
        let mut choice = None;
        ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
            if ui.button("Zoom here").clicked() {
                choice = Some(Choice::Zoom);
            }
            if ui.button("Copy path").clicked() {
                choice = Some(Choice::CopyPath);
            }
            if !self.is_live {
                return;
            }
            ui.separator();
            let path = Path::new(&self.path);
            if ui.button("Open").clicked() {
                choice = Some(outcome(open(path)));
            }
            if ui.button(SHOW_IN_FOLDER).clicked() {
                choice = Some(outcome(show_in_folder(path)));
            }
            // The scanned folder itself could be a whole drive.
            if !self.is_root {
                ui.separator();
                self.is_asking = ui.button("Move to trash...").clicked();
            }
        });
        choice
    }
}

fn outcome(result: io::Result<()>) -> Choice {
    result.map_or_else(|error| Choice::Failed(error.to_string()), |()| Choice::Nothing)
}

fn open(path: &Path) -> io::Result<()> {
    path.symlink_metadata()?;
    start(Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" }).arg(path))
}

fn show_in_folder(path: &Path) -> io::Result<()> {
    if cfg!(target_os = "macos") {
        path.symlink_metadata()?;
        start(Command::new("open").arg("-R").arg(path))
    } else {
        // There is no common way to have the file selected as well.
        open(path.parent().unwrap_or(path))
    }
}

/// Moves a file or folder to the trash of the desktop. Can take a while.
pub fn move_to_trash(path: &str) -> Result<(), String> {
    trash(path).map_err(|error| format!("Cannot move {path} to the trash: {error}"))
}

#[cfg(target_os = "macos")]
fn trash(path: &str) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| error.localizedDescription().to_string())
}

#[cfg(not(target_os = "macos"))]
fn trash(path: &str) -> Result<(), String> {
    // Comes with GLib, which nearly every desktop has.
    let output = Command::new("gio").args(["trash", path]).stdin(Stdio::null()).output();
    match output {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err("the program gio is not installed".into())
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Starts a program and leaves it running.
fn start(command: &mut Command) -> io::Result<()> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).spawn()?;
    thread::spawn(move || child.wait());
    Ok(())
}
