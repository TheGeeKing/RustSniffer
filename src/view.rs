//! One view of a scan: position, filter, toolbar and map.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, Key, Layout, Pos2, ProgressBar, RichText, TextEdit, Ui, Vec2,
};
use rustsniffer::config::{Config, Panes, Style, ViewKind};
#[cfg(windows)]
use rustsniffer::elevated;
use rustsniffer::filter::{Filter, Filtered, TAG_NAMES};
use rustsniffer::format::{bytes, count};
use rustsniffer::scan::{Pass, Scan};
use rustsniffer::tree::{NodeId, ROOT, SizeMode};

use crate::cli::Output;
use crate::map::{Action, Input, Map};
use crate::panes::{Place, TreeView};
use crate::tabs::Activity;
use crate::toolbar::{self, BLUE, GREEN, ORANGE, PURPLE, RED, Tool, YELLOW, icons};

pub const MAX_DETAIL: u16 = 50;
/// Time spent on filtering in each frame.
const FILTER_SLICE: Duration = Duration::from_millis(6);
/// After this long without mouse activity, a running scan redraws less often.
const IDLE: Duration = Duration::from_secs(2);
const IDLE_INTERVAL: Duration = Duration::from_millis(400);

pub struct View {
    pub id: u64,
    pub scan: Arc<Scan>,
    /// Set while the view has a window of its own.
    pub window: Option<OwnWindow>,
    /// Folder the view was opened on, which may be inside a larger scan.
    pub base: NodeId,
    /// Folder that fills the view.
    pub root: NodeId,
    back: Vec<NodeId>,
    forward: Vec<NodeId>,
    pub detail: u16,
    pub style: Style,
    pub show_free: bool,
    pub show_unknown: bool,
    pub mode: SizeMode,
    filter_text: String,
    /// Text of the filter in use.
    applied: String,
    filter_error: Option<String>,
    filtered: Option<Filtered>,
    /// Replaces `filtered` once it has seen the whole tree.
    next: Option<Filtered>,
    filter_revision: u64,
    pub kind: ViewKind,
    pub panes: Panes,
    map: Map,
    tree_view: TreeView,
    /// Reports requested on the command line and not written yet.
    pub outputs: Vec<Output>,
    /// The user changed something that calls automatic exports off.
    pub touched: bool,
    last_pointer: Instant,
    was_scanning: bool,
    #[cfg(windows)]
    is_admin: bool,
}

/// Where a window of a single view opens.
#[derive(Clone, Copy, Default)]
pub struct OwnWindow {
    /// Position on the screen, or `None` to let the system choose.
    pub position: Option<Pos2>,
    /// Size of the contents, or `None` for the usual one.
    pub size: Option<Vec2>,
}

/// Settings shared by all views.
#[derive(Clone, Copy)]
pub struct Settings<'a> {
    pub config: &'a Config,
    pub revision: u64,
    pub classes: &'a HashMap<String, usize>,
}

impl View {
    pub fn new(id: u64, scan: Arc<Scan>, base: NodeId, config: &Config) -> Self {
        Self {
            id,
            scan,
            window: None,
            base,
            root: base,
            back: Vec::new(),
            forward: Vec::new(),
            detail: config.detail,
            style: config.style,
            show_free: config.show_free,
            show_unknown: config.show_unknown,
            mode: config.size_mode,
            filter_text: String::new(),
            applied: String::new(),
            filter_error: None,
            filtered: None,
            next: None,
            filter_revision: 0,
            kind: config.view,
            panes: config.panes,
            map: Map::default(),
            tree_view: TreeView::default(),
            outputs: Vec::new(),
            touched: false,
            last_pointer: Instant::now(),
            was_scanning: true,
            #[cfg(windows)]
            is_admin: elevated::is_admin(),
        }
    }

    pub fn title(&self) -> String {
        if self.scan.is_snapshot {
            let name = self.scan.path.file_name().unwrap_or_default();
            return format!("[{}] {}", name.to_string_lossy(), self.scan.tree().path(self.base));
        }
        self.scan.tree().path(self.base)
    }

    /// Name of the folder without its path, for tabs.
    pub fn short_title(&self) -> String {
        if self.base != ROOT {
            return self.scan.tree().name(self.base).to_owned();
        }
        match self.scan.path.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => self.scan.path.display().to_string(),
        }
    }

    pub fn icon(&self) -> &'static str {
        if self.scan.is_snapshot {
            "📷"
        } else if self.base == ROOT && self.scan.space().is_some() {
            "💾"
        } else {
            "📁"
        }
    }

    pub fn activity(&self) -> Activity {
        if self.scan.is_running(Pass::Full) {
            let Some(space) = self.scan.space() else {
                return Activity::Busy;
            };
            let scanned = self.scan.tree().node(ROOT).size(SizeMode::OnDisk);
            let used = space.total.saturating_sub(space.free).max(1);
            Activity::Progress((scanned as f32 / used as f32).min(1.0))
        } else if self.scan.is_running(Pass::Folder) || self.scan.is_running(Pass::Closed) {
            Activity::Busy
        } else {
            Activity::Idle
        }
    }

    pub fn zoom_to(&mut self, id: NodeId) {
        let id = {
            let tree = self.scan.tree();
            let node = tree.node(id);
            if node.is_dir() { id } else { node.parent().unwrap_or(self.base) }
        };
        if id != self.root {
            self.back.push(self.root);
            self.forward.clear();
            self.root = id;
        }
    }

    pub fn go_back(&mut self) {
        if let Some(id) = self.back.pop() {
            self.forward.push(self.root);
            self.root = id;
        }
    }

    pub fn go_forward(&mut self) {
        if let Some(id) = self.forward.pop() {
            self.back.push(self.root);
            self.root = id;
        }
    }

    pub fn go_up(&mut self) {
        let parent = self.scan.tree().node(self.root).parent();
        if self.root != self.base
            && let Some(parent) = parent
        {
            self.map.selected = Some(self.root);
            self.zoom_to(parent);
        }
    }

    pub fn go_home(&mut self) {
        self.zoom_to(self.base);
    }

    pub fn change_detail(&mut self, step: i16) {
        self.detail = self.detail.saturating_add_signed(step).clamp(1, MAX_DETAIL);
    }

    pub fn toggle_scan(&mut self) {
        if self.scan.is_snapshot {
            return;
        }
        if self.scan.is_running(Pass::Full) {
            self.scan.stop(Pass::Full);
            self.touched = true;
        } else {
            self.scan.rescan();
        }
    }

    pub fn toggle_folder_scan(&mut self) {
        if self.scan.is_running(Pass::Folder) {
            self.scan.stop(Pass::Folder);
        } else {
            self.scan.rescan_folder(self.root);
        }
    }

    pub fn toggle_style(&mut self) {
        self.style = match self.style {
            Style::Flat => Style::Classes,
            Style::Classes => Style::Flat,
        };
    }

    /// Drops what was on the graphics card. It is made again when needed.
    pub fn forget_image(&mut self) {
        self.tree_view.forget_image();
    }

    pub fn toggle_kind(&mut self) {
        self.kind = match self.kind {
            ViewKind::Boxes => ViewKind::Tree,
            ViewKind::Tree => ViewKind::Boxes,
        };
    }

    /// Tags the element under the mouse, or removes that same tag.
    pub fn toggle_tag(&mut self, tag: u8) {
        if let Some(id) = self.map.hovered {
            let mut tree = self.scan.tree();
            let tag = if tree.node(id).tag == tag { 0 } else { tag };
            tree.set_tag(id, tag);
        }
    }

    #[cfg(test)]
    pub fn selected(&mut self) -> &mut Option<NodeId> {
        &mut self.map.selected
    }

    #[cfg(test)]
    pub fn types(&mut self) -> &mut crate::types::Types {
        &mut self.tree_view.types
    }

    #[cfg(test)]
    pub fn hovered(&self) -> Option<NodeId> {
        self.map.hovered
    }

    pub fn clear_tags(&mut self) {
        self.scan.tree().clear_tags(self.root);
    }

    pub fn set_filter(&mut self, text: &str, config: &Config) {
        self.filter_text = text.to_owned();
        self.apply_filter(config);
    }

    pub fn filter_error(&self) -> Option<&str> {
        self.filter_error.as_deref()
    }

    fn apply_filter(&mut self, config: &Config) {
        self.filter_error = None;
        match Filter::parse(&self.filter_text, &config.classes) {
            Ok(Some(filter)) => self.next = Some(Filtered::new(filter, &self.scan.tree())),
            Ok(None) => {
                self.next = None;
                self.filtered = None;
            }
            Err(error) => {
                self.filter_error = Some(error);
                return;
            }
        }
        self.applied = self.filter_text.clone();
        self.filter_revision += 1;
    }

    /// The filter in use, for exports.
    pub fn filter(&self) -> Option<Filter> {
        self.next.as_ref().or(self.filtered.as_ref()).map(|f| f.filter.clone())
    }

    /// Catches up with the tree. Returns the progress if more time is needed.
    fn advance_filter(&mut self) -> Option<f32> {
        let start = Instant::now();
        while self.next.is_some() || self.filtered.is_some() {
            let tree = self.scan.tree();
            if self.next.is_none()
                && let Some(current) = self.filtered.as_ref().filter(|f| f.is_stale(&tree))
            {
                // Keep showing the old result until the new one is complete.
                self.next = Some(Filtered::new(current.filter.clone(), &tree));
            }
            if let Some(next) = self.next.as_mut().filter(|n| n.is_stale(&tree)) {
                *next = Filtered::new(next.filter.clone(), &tree);
            }
            let is_next = self.next.is_some();
            let current = self.next.as_mut().or(self.filtered.as_mut())?;
            let done = current.advance(&tree, 20_000);
            let progress = current.progress(&tree);
            self.filter_revision += (is_next && done || !is_next) as u64;
            if done {
                if is_next {
                    self.filtered = self.next.take();
                }
                return None;
            }
            if start.elapsed() > FILTER_SLICE {
                return Some(progress);
            }
        }
        None
    }

    /// Moves out of folders that were deleted.
    fn leave_removed_folders(&mut self) {
        let tree = self.scan.tree();
        while self.root != self.base && tree.node(self.root).is_removed() {
            self.root = tree.node(self.root).parent().unwrap_or(ROOT);
        }
        self.back.retain(|&id| !tree.node(id).is_removed());
        self.forward.retain(|&id| !tree.node(id).is_removed());
    }

    /// Returns true once when a scan ends.
    pub fn scan_ended(&mut self) -> bool {
        let scanning = self.scan.is_running(Pass::Full);
        std::mem::replace(&mut self.was_scanning, scanning) && !scanning
    }

    pub fn show(&mut self, ui: &mut Ui, settings: Settings) -> Option<Action> {
        self.leave_removed_folders();
        let had_filter = self.filtered.is_some();
        let filtering = self.advance_filter();
        if filtering.is_some() || had_filter != self.filtered.is_some() {
            ui.ctx().request_repaint();
        }

        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        egui::Frame::new().inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
            self.toolbar(ui, settings.config);
            self.path_bar(ui, filtering);
        });
        self.status_bar(ui, settings.config);

        let scanning = [Pass::Full, Pass::Folder, Pass::Closed]
            .into_iter()
            .any(|pass| self.scan.is_running(pass));
        if ui.input(|i| i.pointer.velocity() != egui::Vec2::ZERO || i.pointer.any_down()) {
            self.last_pointer = Instant::now();
        }
        let mut interval = Duration::from_millis(1000 / settings.config.scan_fps.max(1) as u64);
        if settings.config.adaptive_fps && self.last_pointer.elapsed() > IDLE {
            interval = interval.max(IDLE_INTERVAL);
        }
        if scanning {
            ui.ctx().request_repaint_after(interval);
        }

        let (space, unknown, share) = {
            let tree = self.scan.tree();
            let size = |id| match &self.filtered {
                Some(filtered) => filtered.get(id).size(self.mode),
                None => tree.node(id).size(self.mode),
            };
            let share = size(self.root) as f32 / size(self.base).max(1) as f32;
            // Space is only comparable to the full contents of a drive.
            let space = self.scan.space().filter(|_| self.root == ROOT && self.filtered.is_none());
            let scanned = tree.node(ROOT).size(SizeMode::OnDisk);
            let unknown = space.map(|s| s.total.saturating_sub(s.free).saturating_sub(scanned));
            (space, unknown, share)
        };
        let input = Input {
            config: settings.config,
            config_revision: settings.revision,
            classes: settings.classes,
            root: self.root,
            is_drive: self.root == ROOT && self.scan.space().is_some(),
            mode: self.mode,
            style: self.style,
            detail: self.detail,
            free: space.filter(|_| self.show_free).map(|s| s.free),
            unknown: unknown.filter(|_| self.show_unknown),
            filtered: self.filtered.as_ref(),
            filter_revision: self.filter_revision,
            interval,
            scanning,
        };

        // How much of everything scanned is in view.
        let area = ui.available_rect_before_wrap();
        let mut bar = area;
        bar.max.x = bar.min.x + 5.0;
        ui.painter().rect_filled(bar, 0.0, ui.visuals().extreme_bg_color);
        bar.min.y = bar.max.y - bar.height() * share.clamp(0.0, 1.0);
        ui.painter().rect_filled(bar, 0.0, ui.visuals().selection.bg_fill);

        let mut map_area = area;
        map_area.min.x += 6.0;
        let scan = &self.scan;
        let map = &mut self.map;
        let tree_view = &mut self.tree_view;
        let (kind, view, panes, base) = (self.kind, self.id, self.panes, self.base);
        let mut show_contents = |ui: &mut Ui| match kind {
            ViewKind::Boxes => map.show(ui, &input, || scan.tree()),
            ViewKind::Tree => {
                let (selected, hovered) = (&mut map.selected, &mut map.hovered);
                let place = Place { view, panes, base, selected, hovered };
                tree_view.show(ui, &input, place, || scan.tree())
            }
        };
        ui.scope_builder(egui::UiBuilder::new().max_rect(map_area), |ui| {
            if !scan.is_snapshot {
                return show_contents(ui);
            }
            // Framed, to tell it from a live scan.
            let frame = egui::Frame::new().fill(Color32::from_rgb(90, 74, 120)).inner_margin(5);
            frame
                .show(ui, |ui| {
                    ui.colored_label(Color32::WHITE, format!("Snapshot {}", scan.path.display()));
                    show_contents(ui)
                })
                .inner
        })
        .inner
    }

    fn toolbar(&mut self, ui: &mut Ui, config: &Config) {
        ui.horizontal_wrapped(|ui| {
            let labels = config.toolbar_labels;
            ui.set_min_height(toolbar::height(labels));
            let tool = |ui: &mut Ui, enabled, icon, color, label, hint| {
                Tool { icon, label, hint, color, enabled, on: None }.show(ui, labels)
            };
            let toggle = |ui: &mut Ui, enabled, on, icon, color, label, hint| {
                Tool { icon, label, hint, color, enabled, on: Some(on) }.show(ui, labels)
            };
            let can_go_back = !self.back.is_empty();
            if tool(ui, can_go_back, icons::ARROW_CIRCLE_LEFT, BLUE, "Back", "Backspace") {
                self.go_back();
            }
            let can_go_forward = !self.forward.is_empty();
            let hint = "Shift+Backspace";
            if tool(ui, can_go_forward, icons::ARROW_CIRCLE_RIGHT, BLUE, "Forward", hint) {
                self.go_forward();
            }
            let inside = self.root != self.base;
            if tool(ui, inside, icons::ARROW_FAT_UP, YELLOW, "Up", "Up one level (Ctrl+Up)") {
                self.go_up();
            }
            let hint = "Back to where the view started (Ctrl+Home)";
            if tool(ui, inside, icons::HOUSE, BLUE, "Home", hint) {
                self.go_home();
            }
            toolbar::separator(ui, labels);
            let live = !self.scan.is_snapshot;
            let clicked = if self.scan.is_running(Pass::Full) {
                tool(ui, live, icons::STOP, RED, "Stop", "Stop the scan (F5)")
            } else {
                let hint = "Scan everything again (F5)";
                tool(ui, live, icons::ARROWS_CLOCKWISE, GREEN, "Scan", hint)
            };
            if clicked {
                self.toggle_scan();
            }
            let clicked = if self.scan.is_running(Pass::Folder) {
                tool(ui, live, icons::STOP, RED, "Folder", "Stop scanning this folder")
            } else {
                let hint = "Scan only the zoomed folder, ahead of the main scan";
                tool(ui, live && inside, icons::FOLDER_OPEN, YELLOW, "Folder", hint)
            };
            if clicked {
                self.toggle_folder_scan();
            }
            toolbar::separator(ui, labels);
            for (kind, icon, label, hint) in [
                (ViewKind::Boxes, icons::SQUARES_FOUR, "Boxes", "Nested boxes (Ctrl+L)"),
                (ViewKind::Tree, icons::TREE_VIEW, "Tree", "Folder tree and map (Ctrl+L)"),
            ] {
                if toggle(ui, true, self.kind == kind, icon, YELLOW, label, hint) {
                    self.kind = kind;
                }
            }
            toolbar::separator(ui, labels);
            if self.kind == ViewKind::Boxes {
                let hint = "Less detail (Ctrl -)";
                if tool(ui, self.detail > 1, icons::SQUARE, BLUE, "Less", hint) {
                    self.change_detail(-1);
                }
                let hint = "More detail (Ctrl +)";
                if tool(ui, self.detail < MAX_DETAIL, icons::GRID_NINE, BLUE, "More", hint) {
                    self.change_detail(1);
                }
                toolbar::separator(ui, labels);
                let classes = self.style == Style::Classes;
                let hint = "Color by file type (Ctrl+T)";
                if toggle(ui, true, classes, icons::PALETTE, ORANGE, "Types", hint) {
                    self.toggle_style();
                }
            } else {
                for (panes, icon, label, hint) in [
                    (Panes::Classic, icons::ROWS, "Classic", "Tree and file types above the map"),
                    (Panes::Beside, icons::COLUMNS, "Beside", "Tree beside the map"),
                    (
                        Panes::Sidebar,
                        icons::SIDEBAR_SIMPLE,
                        "Sidebar",
                        "Tree or file types beside a bigger map",
                    ),
                ] {
                    if toggle(ui, true, self.panes == panes, icon, ORANGE, label, hint) {
                        self.panes = panes;
                    }
                }
                toolbar::separator(ui, labels);
            }
            let drive = self.scan.space().is_some();
            let hint = "Show free space (Ctrl+F)";
            let icon = icons::CHART_PIE_SLICE;
            if toggle(ui, drive, drive && self.show_free, icon, GREEN, "Free", hint) {
                self.show_free = !self.show_free;
            }
            let hint = "Show space not scanned or not accessible (Ctrl+U)";
            let on = drive && self.show_unknown;
            if toggle(ui, drive, on, icons::GHOST, PURPLE, "Unknown", hint) {
                self.show_unknown = !self.show_unknown;
            }
            toolbar::separator(ui, labels);
            for (mode, icon, label, hint) in [
                (SizeMode::OnDisk, icons::HARD_DRIVE, "On disk", "Sizes as allocated on disk"),
                (SizeMode::Logical, icons::RULER, "Logical", "Sizes as file lengths"),
            ] {
                if toggle(ui, true, self.mode == mode, icon, BLUE, label, hint) {
                    self.mode = mode;
                }
            }
            toolbar::separator(ui, labels);

            let button = |ui: &mut Ui, enabled: bool, text: &str, hint: &str| {
                ui.add_enabled(enabled, egui::Button::new(text)).on_hover_text(hint).clicked()
            };
            let color = self.filter_error.as_ref().map(|_| ui.visuals().error_fg_color);
            let edit = TextEdit::singleline(&mut self.filter_text)
                .hint_text("Filter, e.g. *.jpg;>1mb")
                .desired_width(220.0)
                .text_color_opt(color);
            let response = ui.add(edit).on_hover_ui(filter_help);
            let entered = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if entered || button(ui, self.filter_text != self.applied, "Filter", "Apply (Enter)") {
                self.touched = true;
                self.apply_filter(config);
            }
            if button(
                ui,
                !self.applied.is_empty() || !self.filter_text.is_empty(),
                "Clear",
                "Remove the filter",
            ) {
                self.touched = true;
                self.set_filter("", config);
            }
            if let Some(error) = &self.filter_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });
    }

    fn path_bar(&mut self, ui: &mut Ui, filtering: Option<f32>) {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.progress(ui, filtering);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    egui::ScrollArea::horizontal().stick_to_right(true).show(ui, |ui| {
                        self.breadcrumbs(ui);
                    });
                });
            });
        });
    }

    fn progress(&self, ui: &mut Ui, filtering: Option<f32>) {
        let bar = |ui: &mut Ui, value: f32, text: String| {
            ui.add(ProgressBar::new(value).desired_width(150.0).text(text));
        };
        if let Some(value) = filtering {
            bar(ui, value, format!("Filtering {:.0}%", value * 100.0));
            return;
        }
        match self.activity() {
            Activity::Idle => {}
            Activity::Progress(value) => {
                bar(ui, value, format!("Scanning {:.0}%", value * 100.0));
            }
            Activity::Busy => {
                let folder = !self.scan.is_running(Pass::Full);
                ui.label(if folder { "Scanning folder..." } else { "Scanning..." });
                ui.spinner();
            }
        }
    }

    fn breadcrumbs(&mut self, ui: &mut Ui) {
        let crumbs: Vec<(NodeId, String)> = {
            let tree = self.scan.tree();
            let mut ids = tree.ancestry(self.root);
            ids.retain(|&id| id >= self.base);
            let name = |id| if id == self.base { tree.path(id) } else { tree.name(id).to_owned() };
            ids.into_iter().map(|id| (id, name(id))).collect()
        };
        for (i, (id, name)) in crumbs.into_iter().enumerate() {
            if i > 0 {
                ui.weak(">");
            }
            if ui.selectable_label(id == self.root, name).clicked() {
                self.zoom_to(id);
            }
        }
    }

    #[cfg(windows)]
    fn closed_folders_button(&self, ui: &mut Ui) {
        if self.scan.is_running(Pass::Closed) {
            ui.spinner();
            if ui.small_button("Stop").on_hover_text("Stop reading closed folders").clicked() {
                self.scan.stop(Pass::Closed);
            }
        } else if !self.scan.is_running(Pass::Full) && self.scan.can_read_closed() && !self.is_admin
        {
            let button = ui.small_button(format!("{SHIELD} Read as administrator"));
            let hint = "Adds only these folders, without a new scan. Windows asks first.";
            if button.on_hover_text(hint).clicked() {
                self.scan.read_closed(Box::new(elevated::launch_as_admin));
            }
        }
    }

    fn status_bar(&self, ui: &mut Ui, config: &Config) {
        let (size, files, tagged) = {
            let tree = self.scan.tree();
            let node = tree.node(self.root);
            let totals = self.filtered.as_ref().map(|f| f.get(self.root));
            let size = totals.map_or(node.size(self.mode), |t| t.size(self.mode));
            (size, totals.map_or(node.files, |t| t.files), node.tag)
        };
        egui::Panel::bottom(egui::Id::unique(("status", self.id))).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(format!("{} in {} files", bytes(size), count(files as u64)));
                if self.filtered.is_some() {
                    ui.weak("(filtered)");
                }
                if tagged > 0 {
                    ui.weak(format!("tagged {}", TAG_NAMES[tagged as usize - 1]));
                }
                if let Some(space) = self.scan.space() {
                    ui.separator();
                    ui.label(format!("{} free of {}", bytes(space.free), bytes(space.total)));
                }
                if self.scan.is_snapshot {
                    return;
                }
                ui.separator();
                let seconds = self.scan.elapsed().as_secs_f64();
                if self.scan.is_running(Pass::Full) {
                    ui.label(format!("{seconds:.0} s"));
                } else {
                    ui.label(format!("scanned in {seconds:.1} s"));
                }
                let unreadable = self.scan.unreadable();
                if unreadable > 0 {
                    ui.separator();
                    ui.label(format!("{} folders not readable", count(unreadable)))
                        .on_hover_text(CLOSED_HINT);
                    #[cfg(windows)]
                    self.closed_folders_button(ui);
                }
                ui.separator();
                if self.scan.missed_changes() {
                    let text = RichText::new("changes missed, scan again");
                    ui.colored_label(ui.visuals().warn_fg_color, text);
                } else if self.scan.is_watching() {
                    ui.weak("live");
                } else if config.live_updates {
                    ui.weak("no live updates here");
                }
            });
        });
    }
}

const CLOSED_HINT: &str = if cfg!(windows) {
    "Windows keeps them closed. The log has the list."
} else {
    "This user has no right to list them. The log has the list."
};

/// The shield that Windows shows on everything that asks for administrator rights.
#[cfg(windows)]
const SHIELD: &str = "🛡";

pub fn filter_help(ui: &mut Ui) {
    egui::Grid::new("filter help").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
        for (example, meaning) in [
            ("*.jpg;*.gif", "files with either name"),
            ("|*.jpg", "everything but these"),
            (r"\temp", "files in folders with this name, at any depth"),
            (">100mb", "bigger on disk"),
            ("logical<1kb", "smaller by file length"),
            (">1year", "not modified for a year"),
            ("access<2weeks", "used in the last two weeks (creation, modify, access)"),
            (":red or :1", "tagged red (yellow, green, blue, all)"),
            (":tag:red+green-blue", "red or green, but not blue"),
            (":attr:hidden+system", "with either attribute"),
            (":class:Video", "file types from the settings"),
            ("*.jpg;>1mb;<3months;|:red", "all of it combined"),
        ] {
            ui.monospace(example);
            ui.label(meaning);
            ui.end_row();
        }
    });
}
