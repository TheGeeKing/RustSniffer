//! A small menu of our own, as there is no system menu to borrow.

use std::path::Path;
use std::process::{Command, Stdio};
use std::{io, thread};

use eframe::egui::{Align, Area, Context, Frame, Id, Key, Layout, Order, Pos2, Ui};

use super::Choice;

const SHOW_IN_FOLDER: &str =
    if cfg!(target_os = "macos") { "Show in Finder" } else { "Show in file manager" };

pub struct Menu {
    path: String,
    /// Offer the commands that act on the real file.
    is_live: bool,
    at: Pos2,
    /// False until the click that opened the menu is over.
    is_shown: bool,
}

impl Menu {
    /// Opens the menu at the mouse.
    pub fn open(ctx: &Context, path: String, is_live: bool) -> Self {
        let at = ctx.input(|i| i.pointer.interact_pos()).unwrap_or_default();
        ctx.request_repaint();
        Self { path, is_live, at, is_shown: false }
    }

    /// Shows the menu in the current window. Returns the choice once it closes.
    pub fn poll(&mut self, ctx: &Context) -> Option<Choice> {
        let area = Area::new(Id::unique("file menu")).order(Order::Foreground).fixed_pos(self.at);
        let shown = area
            .constrain(true)
            .show(ctx, |ui| Frame::menu(ui.style()).show(ui, |ui| self.items(ui)).inner);
        if shown.inner.is_some() {
            return shown.inner;
        }
        let is_left =
            shown.response.clicked_elsewhere() || ctx.input(|i| i.key_pressed(Key::Escape));
        let was_shown = std::mem::replace(&mut self.is_shown, true);
        (was_shown && is_left).then_some(Choice::Nothing)
    }

    fn items(&self, ui: &mut Ui) -> Option<Choice> {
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

/// Starts a program and leaves it running.
fn start(command: &mut Command) -> io::Result<()> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).spawn()?;
    thread::spawn(move || child.wait());
    Ok(())
}
