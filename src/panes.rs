//! Tree view: folders, file types and shaded map in one of three arrangements.

use std::time::Duration;

use eframe::egui::{Frame, Id, Panel, Ui};
use rustsniffer::config::Panes;
use rustsniffer::tree::{NodeId, Tree};

use crate::cushion::Cushion;
use crate::folders::Folders;
use crate::map::{Action, Input};
use crate::types::Types;

#[derive(Default)]
pub struct TreeView {
    cushion: Cushion,
    folders: Folders,
    pub types: Types,
    /// The sidebar shows file types instead of folders.
    types_open: bool,
}

/// Where everything is, for one frame.
pub struct Place<'a> {
    /// Tells panels of different views apart.
    pub view: u64,
    pub panes: Panes,
    /// Folder at the top of the tree. The map shows the one in the input.
    pub base: NodeId,
    pub selected: &'a mut Option<NodeId>,
    pub hovered: &'a mut Option<NodeId>,
}

impl TreeView {
    pub fn forget_image(&mut self) {
        self.cushion.forget_image();
    }

    pub fn show<T: std::ops::Deref<Target = Tree>>(
        &mut self,
        ui: &mut Ui,
        input: &Input,
        place: Place,
        tree: impl Fn() -> T,
    ) -> Option<Action> {
        let Place { view, panes, base, selected, hovered } = place;
        match self.types.advance(&tree(), input, base) {
            Some(Duration::ZERO) => ui.ctx().request_repaint(),
            Some(wait) => ui.ctx().request_repaint_after(wait),
            None => {}
        }
        *hovered = None;
        let id = |name| Id::unique((name, view, panes));
        let (width, height) = (ui.available_width(), ui.available_height());
        let frame = Frame::new().fill(ui.visuals().panel_fill);
        let config = input.config;
        let Self { cushion, folders, types, types_open } = self;
        let mut show_folders =
            |ui: &mut Ui| folders.show(ui, input, base, selected, hovered, &tree);
        let from_folders = match panes {
            Panes::Classic => {
                let top = Panel::top(id("top")).resizable(true).frame(frame);
                let top = top.default_size(height * 0.4).size_range(80.0..=height * 0.8);
                top.show(ui, |ui| {
                    let right = Panel::right(id("types")).resizable(true).frame(frame);
                    let right = right.default_size(240.0).size_range(140.0..=width * 0.6);
                    right.show(ui, |ui| types.list(ui, config));
                    show_folders(ui)
                })
                .inner
            }
            Panes::Beside => {
                let bottom = Panel::bottom(id("types")).resizable(false).frame(frame);
                bottom.show(ui, |ui| types.strip(ui, config));
                let left = Panel::left(id("folders")).resizable(true).frame(frame);
                let left = left.default_size(width * 0.38).size_range(160.0..=width * 0.8);
                left.show(ui, show_folders).inner
            }
            Panes::Sidebar => {
                let left = Panel::left(id("sidebar")).resizable(true).frame(frame);
                let left = left.default_size(width * 0.28).size_range(160.0..=width * 0.8);
                left.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.selectable_value(types_open, false, "Folders");
                        ui.selectable_value(types_open, true, "File types");
                    });
                    if *types_open {
                        types.list(ui, config);
                        return None;
                    }
                    show_folders(ui)
                })
                .inner
            }
        };
        let highlight = types.highlight;
        let from_map = cushion.show(ui, input, highlight, selected, hovered, &tree);
        from_folders.or(from_map)
    }
}
