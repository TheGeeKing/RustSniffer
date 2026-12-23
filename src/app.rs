use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, Context, Event, Key, Modifiers, PointerButton, Rect, RichText, Ui, UserAttentionType,
    ViewportCommand, pos2, vec2,
};
use rustsniffer::config::Config;
use rustsniffer::format;
use rustsniffer::scan::{Options, Pass, Scan};
use rustsniffer::snapshot;
use rustsniffer::tree::{NodeId, same_name};

use crate::cli::{self, Commands, Request, Source};
use crate::map::Action;
use crate::report::{self, Job, ReportWindow};
use crate::settings::SettingsWindow;
use crate::shell::{self, Choice};
use crate::start::Start;
use crate::task::{Task, poll};
use crate::view::{Settings, View, filter_help};

const SPACE_INTERVAL: Duration = Duration::from_secs(2);

/// Key combination and what it does to the active view.
type Shortcut = (Modifiers, Key, fn(&mut View));

/// A scan or snapshot being opened in the background.
struct Opening {
    request: Request,
    task: Option<Task<io::Result<Scan>>>,
}

struct OpenMenu {
    view: u64,
    node: NodeId,
    choice: Option<Task<Choice>>,
}

pub struct App {
    views: Vec<View>,
    next_id: u64,
    active: u64,
    tiled: bool,
    opening: Vec<Opening>,
    config: Config,
    saved_config: Config,
    config_revision: u64,
    classes: HashMap<String, usize>,
    start: Start,
    start_open: bool,
    settings: Option<SettingsWindow>,
    report: Option<ReportWindow>,
    menu: Option<OpenMenu>,
    log: Vec<(SystemTime, String)>,
    log_open: bool,
    /// Entries seen when the log was last looked at.
    log_seen: u64,
    /// The user does not want the log to open by itself again.
    log_muted: bool,
    filter_help_open: bool,
    keys_help_open: bool,
    command_help_open: bool,
    autoclose: bool,
    /// Report being written for a command line export.
    job: Option<Job>,
    space_checked: Instant,
}

impl App {
    pub fn new(ctx: &Context, commands: Result<Commands, String>) -> Self {
        let (config, warning) = Config::load();
        let mut app = Self::with_config(ctx, config, commands);
        if let Some(warning) = warning {
            app.report_error(warning);
        }
        app
    }

    fn with_config(ctx: &Context, config: Config, commands: Result<Commands, String>) -> Self {
        ctx.set_theme(egui::Theme::Dark);
        // Ctrl with + and - changes the detail level instead.
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
        let mut app = Self {
            views: Vec::new(),
            next_id: 0,
            active: 0,
            tiled: false,
            opening: Vec::new(),
            classes: config.class_index(),
            saved_config: config.clone(),
            config,
            config_revision: 0,
            start: Start::new(ctx),
            start_open: false,
            settings: None,
            report: None,
            menu: None,
            log: Vec::new(),
            log_open: false,
            log_seen: 0,
            log_muted: false,
            filter_help_open: false,
            keys_help_open: false,
            command_help_open: false,
            autoclose: false,
            job: None,
            space_checked: Instant::now(),
        };
        match commands {
            Ok(commands) => {
                app.command_help_open = commands.help;
                app.autoclose = commands.autoclose
                    && commands.requests.iter().any(|request| !request.outputs.is_empty());
                for request in commands.requests {
                    app.open(ctx, request);
                }
            }
            Err(error) => {
                app.report_error(error);
                app.command_help_open = true;
            }
        }
        app
    }

    fn log(&mut self, text: String) {
        self.log.push((SystemTime::now(), text));
    }

    /// Logs a problem and shows it.
    fn report_error(&mut self, text: String) {
        self.log(text);
        self.log_open = true;
        // Whoever started this from a script should get to see what went wrong.
        self.autoclose = false;
    }

    fn open(&mut self, ctx: &Context, request: Request) {
        let options = Options {
            threads: None,
            streams: self.config.scan_streams,
            watch: self.config.live_updates,
        };
        let task = match &request.source {
            Source::Folder(path) => {
                if let Some((scan, base)) = self.find_scan(path) {
                    self.add_view(scan, base, request);
                    return;
                }
                let path = PathBuf::from(path);
                Task::new(ctx, move || Scan::start(&path, options))
            }
            Source::Snapshot(path) => {
                let path = PathBuf::from(path);
                Task::new(ctx, move || snapshot::load(&path))
            }
        };
        self.opening.push(Opening { request, task: Some(task) });
    }

    /// Looks for an open scan that already covers a folder.
    fn find_scan(&self, path: &str) -> Option<(Arc<Scan>, NodeId)> {
        let path = std::path::absolute(path).ok()?;
        self.views.iter().filter(|view| !view.scan.is_snapshot).find_map(|view| {
            let inside = relative_to(&path, &view.scan.path)?;
            let base = view.scan.tree().find(&inside)?;
            Some((Arc::clone(&view.scan), base))
        })
    }

    fn add_view(&mut self, scan: Arc<Scan>, base: NodeId, request: Request) {
        self.next_id += 1;
        let mut view = View::new(self.next_id, scan, base, &self.config);
        view.set_filter(&request.filter, &self.config);
        view.outputs = request.outputs;
        if let Some(error) = view.filter_error() {
            let error = format!("Filter {:?}: {error}", request.filter);
            // Exporting without the filter would not be what was asked for.
            view.outputs.clear();
            self.report_error(error);
        }
        self.active = view.id;
        self.views.push(view);
    }

    fn poll_opening(&mut self, ctx: &Context) {
        for mut opening in std::mem::take(&mut self.opening) {
            match poll(&mut opening.task) {
                None => self.opening.push(opening),
                Some(Ok(scan)) => {
                    // Another request may have opened the same folder meanwhile.
                    let known = match &opening.request.source {
                        Source::Folder(path) => self.find_scan(path),
                        Source::Snapshot(_) => None,
                    };
                    let (scan, base) = known.unwrap_or_else(|| {
                        let ctx = ctx.clone();
                        scan.on_change(move || ctx.request_repaint());
                        (Arc::new(scan), rustsniffer::tree::ROOT)
                    });
                    self.add_view(scan, base, opening.request);
                }
                Some(Err(error)) => {
                    let (Source::Folder(path) | Source::Snapshot(path)) = &opening.request.source;
                    self.report_error(format!("Cannot open {path}: {error}"));
                }
            }
        }
    }

    fn active_view(&mut self) -> Option<&mut View> {
        let index = self.views.iter().position(|view| view.id == self.active);
        self.views.get_mut(index.unwrap_or(0))
    }

    fn close_view(&mut self, id: u64) {
        let index = self.views.iter().position(|view| view.id == id);
        if let Some(index) = index {
            self.views.remove(index);
            if self.active == id {
                let next = index.min(self.views.len().saturating_sub(1));
                self.active = self.views.get(next).map_or(0, |view| view.id);
            }
        }
    }

    fn accept_drops(&mut self, ctx: &Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for file in dropped {
            let path = file.path();
            let text = path.to_string_lossy().into_owned();
            let source = if path.is_dir() { Source::Folder(text) } else { Source::Snapshot(text) };
            self.start_open = false;
            self.open(ctx, Request::new(source));
        }
    }

    fn handle_keys(&mut self, ctx: &Context) {
        const CTRL: Modifiers = Modifiers::COMMAND;
        const KEYS: [Shortcut; 9] = [
            (CTRL, Key::ArrowUp, View::go_up),
            (CTRL, Key::Home, View::go_home),
            (CTRL, Key::Plus, |view| view.change_detail(1)),
            (CTRL, Key::Equals, |view| view.change_detail(1)),
            (CTRL, Key::Minus, |view| view.change_detail(-1)),
            (CTRL, Key::T, View::toggle_style),
            (CTRL, Key::F, |view| view.show_free = !view.show_free),
            (CTRL, Key::U, |view| view.show_unknown = !view.show_unknown),
            (Modifiers::NONE, Key::F5, View::toggle_scan),
        ];
        let typing = ctx.egui_wants_keyboard_input();
        if ctx.input_mut(|i| i.consume_key(CTRL, Key::N)) {
            self.start.refresh(ctx);
            self.start_open = !self.views.is_empty();
        }
        if self.start_open && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.start_open = false;
        }
        let close = ctx.input_mut(|i| i.consume_key(CTRL, Key::W));
        if ctx.input_mut(|i| i.consume_key(CTRL, Key::Tab)) && !self.views.is_empty() {
            let index = self.views.iter().position(|view| view.id == self.active);
            self.active = self.views[index.map_or(0, |i| (i + 1) % self.views.len())].id;
        }
        let digit = ctx.input(|i| pressed_digit(&i.events, !typing));
        let commands: Vec<fn(&mut View)> = ctx.input_mut(|i| {
            let mut commands: Vec<fn(&mut View)> = Vec::new();
            let forward = !typing && i.consume_key(Modifiers::SHIFT, Key::Backspace);
            let back = !typing && i.consume_key(Modifiers::NONE, Key::Backspace);
            if forward || i.pointer.button_pressed(PointerButton::Extra2) {
                commands.push(View::go_forward);
            } else if back || i.pointer.button_pressed(PointerButton::Extra1) {
                commands.push(View::go_back);
            }
            for (modifiers, key, command) in KEYS {
                if i.consume_key(modifiers, key) {
                    commands.push(command);
                }
            }
            commands
        });
        let Some(view) = self.active_view() else {
            return;
        };
        // Run here because scans must not be locked while the input is.
        for command in commands {
            command(view);
        }
        match digit {
            Some(0) => view.clear_tags(),
            Some(tag) => view.toggle_tag(tag),
            None => {}
        }
        if close {
            let id = view.id;
            self.close_view(id);
        }
    }

    fn menu_bar(&mut self, ui: &mut Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("New view...  (Ctrl+N)").clicked() {
                    ui.close();
                    self.start.refresh(ui.ctx());
                    self.start_open = !self.views.is_empty();
                }
                let has_view = !self.views.is_empty();
                if ui.add_enabled(has_view, egui::Button::new("Export...")).clicked() {
                    ui.close();
                    self.report = self.active_view().map(|view| ReportWindow::new(view));
                }
                if ui.add_enabled(has_view, egui::Button::new("Close view  (Ctrl+W)")).clicked() {
                    ui.close();
                    self.close_view(self.active);
                }
                ui.separator();
                if ui.button("Settings...").clicked() {
                    ui.close();
                    self.settings.get_or_insert_with(SettingsWindow::new);
                }
                ui.separator();
                if ui.button("Exit").clicked() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
            });
            ui.menu_button("Window", |ui| {
                ui.checkbox(&mut self.tiled, "Show all views side by side");
                ui.checkbox(&mut self.log_open, "Log");
            });
            ui.menu_button("Help", |ui| {
                self.filter_help_open |= ui.button("Filters").clicked();
                self.keys_help_open |= ui.button("Keyboard and mouse").clicked();
                self.command_help_open |= ui.button("Command line").clicked();
            });
            ui.separator();

            let mut closed = None;
            egui::ScrollArea::horizontal().show(ui, |ui| {
                for view in &self.views {
                    let response =
                        ui.selectable_value(&mut self.active, view.id, short(&view.title()));
                    let close = ui.small_button("✖").on_hover_text("Close (Ctrl+W)");
                    if close.clicked() || response.middle_clicked() {
                        closed = Some(view.id);
                    }
                }
                if !self.opening.is_empty() {
                    ui.spinner();
                }
            });
            if let Some(id) = closed {
                self.close_view(id);
            }
        });
    }

    fn show_views(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap();
        let shown: Vec<usize> = if self.tiled {
            (0..self.views.len()).collect()
        } else {
            let active = self.views.iter().position(|view| view.id == self.active);
            vec![active.unwrap_or(0)]
        };
        let columns = (shown.len() as f32).sqrt().ceil() as usize;
        let rows = shown.len().div_ceil(columns);
        let cell = vec2(area.width() / columns as f32, area.height() / rows as f32);
        let mut opened = None;
        for (place, &index) in shown.iter().enumerate() {
            let corner = vec2((place % columns) as f32 * cell.x, (place / columns) as f32 * cell.y);
            let mut rect = Rect::from_min_size(area.min + corner, cell);
            if shown.len() > 1 {
                rect = rect.shrink(2.0);
                let pressed = ui.input(|i| i.pointer.any_pressed());
                if pressed && ui.rect_contains_pointer(rect) {
                    self.active = self.views[index].id;
                }
            }
            let view = &mut self.views[index];
            let settings = Settings {
                config: &self.config,
                revision: self.config_revision,
                classes: &self.classes,
            };
            let builder = egui::UiBuilder::new().max_rect(rect).id_salt(view.id);
            let action = ui.scope_builder(builder, |ui| {
                ui.set_clip_rect(rect);
                view.show(ui, settings)
            });
            match action.inner {
                Some(Action::Zoom(node)) => {
                    // The box around everything leads back out.
                    if node == view.root {
                        view.go_up();
                    } else {
                        view.zoom_to(node);
                    }
                    ui.ctx().request_repaint();
                }
                Some(Action::Menu(node)) => opened = Some((view.id, node)),
                None => {}
            }
            if shown.len() > 1 && view.id == self.active {
                let stroke = ui.visuals().selection.stroke;
                ui.painter().rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Outside);
            }
        }
        if let Some((id, node)) = opened
            && self.menu.is_none()
        {
            self.open_menu(ui.ctx(), id, node);
        }
    }

    fn open_menu(&mut self, ctx: &Context, view: u64, node: NodeId) {
        let Some(scan) = self.views.iter().find(|v| v.id == view).map(|v| Arc::clone(&v.scan))
        else {
            return;
        };
        // A stream has no menu of its own, so use the one of its file.
        let path = {
            let tree = scan.tree();
            let is_stream = tree.node(node).flags & rustsniffer::tree::flags::STREAM != 0;
            let path = tree.path(node);
            match path.rfind(':').filter(|_| is_stream) {
                Some(end) => path[..end].to_owned(),
                None => path,
            }
        };
        let wake = ctx.clone();
        let choice = shell::show_menu(path, !scan.is_snapshot, move || wake.request_repaint());
        self.menu = Some(OpenMenu { view, node, choice: Some(Task::from_receiver(choice)) });
    }

    fn poll_menu(&mut self, ctx: &Context) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        let choice = poll(&mut menu.choice);
        let (id, node) = (menu.view, menu.node);
        if menu.choice.is_none() {
            self.menu = None;
        }
        let view = self.views.iter_mut().find(|view| view.id == id);
        match (choice, view) {
            (Some(Choice::Zoom), Some(view)) => view.zoom_to(node),
            (Some(Choice::CopyPath), Some(view)) => ctx.copy_text(view.scan.tree().path(node)),
            (Some(Choice::Failed(error)), _) => self.report_error(format!("Menu: {error}")),
            _ => {}
        }
    }

    /// Writes reports asked for on the command line, one at a time.
    fn run_outputs(&mut self, ctx: &Context) {
        if self.views.iter_mut().any(|view| std::mem::take(&mut view.touched)) {
            let pending = self.views.iter().any(|view| !view.outputs.is_empty());
            self.views.iter_mut().for_each(|view| view.outputs.clear());
            self.autoclose = false;
            if pending {
                self.log("Remaining exports were called off".into());
            }
        }
        if let Some(job) = &mut self.job {
            match job.poll() {
                None => return,
                Some(Ok(path)) => self.log(format!("Saved {}", path.display())),
                Some(Err(error)) => self.report_error(error),
            }
            self.job = None;
        }
        let scanning = self.views.iter().any(|view| view.scan.is_running(Pass::Full));
        if scanning || !self.opening.is_empty() {
            return;
        }
        let next = self.views.iter_mut().find(|view| !view.outputs.is_empty());
        let Some(view) = next else {
            if self.autoclose {
                self.autoclose = false;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            return;
        };
        let output = view.outputs.remove(0);
        let source = report::Source::new(view);
        let template = match &output.template {
            None => None,
            Some(name) => match self.config.templates.iter().find(|t| t.name == *name) {
                Some(template) => Some(template.clone()),
                None => {
                    self.report_error(format!("There is no export configuration named {name:?}"));
                    ctx.request_repaint();
                    return;
                }
            },
        };
        self.job = Some(Job::new(ctx, source, template, output.file.into()));
    }

    fn windows(&mut self, ctx: &Context) {
        let mut requests = Vec::new();
        if self.start_open {
            egui::Window::new("New view")
                .open(&mut self.start_open)
                .default_width(420.0)
                .show(ctx, |ui| requests = self.start.show(ui));
        }
        if !requests.is_empty() {
            self.start_open = false;
            requests.into_iter().for_each(|request| self.open(ctx, request));
        }

        let mut open = true;
        if let Some(settings) = &mut self.settings {
            egui::Window::new("Settings")
                .open(&mut open)
                .default_pos([120.0, 110.0])
                .default_width(560.0)
                .show(ctx, |ui| settings.show(ui, &mut self.config));
        }
        if !open {
            self.settings = None;
        }
        open = true;
        if let Some(report) = &mut self.report {
            egui::Window::new("Export")
                .open(&mut open)
                .default_pos([120.0, 110.0])
                .default_width(620.0)
                .show(ctx, |ui| report.show(ui, &mut self.config));
        }
        if !open {
            self.report = None;
        }

        egui::Window::new("Filters").open(&mut self.filter_help_open).show(ctx, |ui| {
            filter_help(ui);
            ui.separator();
            ui.label("Names, types and tags are alternatives. All other parts must hold too.");
            ui.label("Deleting a folder from its menu deletes files hidden by the filter as well.");
        });
        egui::Window::new("Keyboard and mouse").open(&mut self.keys_help_open).show(ctx, keys_help);
        egui::Window::new("Command line")
            .open(&mut self.command_help_open)
            .default_width(620.0)
            .show(ctx, |ui| ui.monospace(cli::HELP));
        self.log_window(ctx);
    }

    fn log_total(&self) -> u64 {
        self.scans().map(|scan| scan.log_total()).sum::<u64>() + self.log.len() as u64
    }

    /// Open scans, each once.
    fn scans(&self) -> impl Iterator<Item = &Arc<Scan>> {
        self.views.iter().enumerate().filter_map(|(i, view)| {
            let shown = self.views[..i].iter().any(|v| Arc::ptr_eq(&v.scan, &view.scan));
            (!shown).then_some(&view.scan)
        })
    }

    fn log_window(&mut self, ctx: &Context) {
        let total = self.log_total();
        if self.config.popup_log
            && self.config.log_warnings
            && !self.log_muted
            && total > self.log_seen
        {
            self.log_open = true;
        }
        self.log_seen = total;
        if !self.log_open {
            return;
        }
        let mut entries: Vec<(SystemTime, String)> = self.log.clone();
        if self.config.log_warnings {
            for scan in self.scans() {
                entries.extend(scan.log().iter().map(|entry| (entry.time, entry.text.clone())));
            }
        }
        entries.sort_by_key(|entry| entry.0);
        let mut open = true;
        let mut mute = false;
        egui::Window::new("Log").open(&mut open).default_size([640.0, 260.0]).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Copy").clicked() {
                    let text: Vec<String> = entries.iter().map(line).collect();
                    ui.ctx().copy_text(text.join("\r\n"));
                }
                mute = ui
                    .button("Close and keep closed")
                    .on_hover_text("Do not open by itself again until restart")
                    .clicked();
            });
            ui.separator();
            let height = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::both().auto_shrink(false).stick_to_bottom(true).show_rows(
                ui,
                height,
                entries.len(),
                |ui, rows| {
                    for entry in &entries[rows] {
                        ui.add(egui::Label::new(line(entry)).extend());
                    }
                },
            );
        });
        self.log_muted |= mute;
        self.log_open = open && !mute;
    }

    fn save_config(&mut self, ctx: &Context) {
        if self.config == self.saved_config {
            return;
        }
        self.config_revision += 1;
        self.classes = self.config.class_index();
        // While dragging a slider or typing, wait for the result.
        if ctx.input(|i| i.pointer.any_down()) || ctx.egui_wants_keyboard_input() {
            return;
        }
        self.saved_config = self.config.clone();
        if let Err(error) = self.config.save() {
            self.report_error(error);
        }
    }
}

impl App {
    fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll_opening(&ctx);
        self.poll_menu(&ctx);
        self.accept_drops(&ctx);
        self.handle_keys(&ctx);
        self.run_outputs(&ctx);
        if self.space_checked.elapsed() > SPACE_INTERVAL {
            self.space_checked = Instant::now();
            self.scans().for_each(|scan| scan.refresh_space());
        }
        let ended = self.views.iter_mut().filter_map(|v| v.scan_ended().then_some(())).count() > 0;
        if ended && self.config.flash_when_done && !ctx.input(|i| i.focused) {
            let flash = UserAttentionType::Informational;
            ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(flash));
        }

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::CentralPanel::no_frame().show(ui, |ui| {
            if self.views.is_empty() {
                let requests = start_screen(ui, &mut self.start);
                requests.into_iter().for_each(|request| self.open(&ctx, request));
            } else {
                self.show_views(ui);
            }
        });
        self.windows(&ctx);
        self.save_config(&ctx);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}

fn start_screen(ui: &mut Ui, start: &mut Start) -> Vec<Request> {
    let area = ui.available_rect_before_wrap();
    let width = 460.0f32.min(area.width() - 20.0);
    let corner = pos2(area.center().x - width / 2.0, area.min.y + 30.0);
    let rect = Rect::from_min_max(corner, pos2(corner.x + width, area.max.y));
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        egui::ScrollArea::vertical()
            .show(ui, |ui| {
                ui.heading("Choose your space");
                ui.add_space(8.0);
                start.show(ui)
            })
            .inner
    })
    .inner
}

fn keys_help(ui: &mut Ui) {
    egui::Grid::new("keys").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
        for (key, action) in [
            ("Click", "Select, and open one more level"),
            ("Double-click", "Zoom in, or out on the outer box"),
            ("Right-click", "Explorer menu"),
            ("Backspace, mouse back", "Back"),
            ("Shift+Backspace, mouse forward", "Forward"),
            ("Ctrl+Up", "Up one level"),
            ("Ctrl+Home", "Home"),
            ("Ctrl + and -", "More or less detail"),
            ("Ctrl+1 to 4, or 1 to 4", "Tag the element under the mouse"),
            ("Ctrl+0, or 0", "Clear tags in the zoomed folder"),
            ("Ctrl+T", "Color by file type"),
            ("Ctrl+F", "Free space"),
            ("Ctrl+U", "Unknown space"),
            ("F5", "Scan again, or stop"),
            ("Ctrl+N", "New view"),
            ("Ctrl+Tab", "Next view"),
            ("Ctrl+W", "Close view"),
        ] {
            ui.label(RichText::new(key).strong());
            ui.label(action);
            ui.end_row();
        }
    });
}

fn line((time, text): &(SystemTime, String)) -> String {
    let seconds = time.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!("{}  {text}", format::time(seconds as u32, "%H:%M:%S"))
}

/// Keeps the end of a long title, which says more than the start.
fn short(title: &str) -> String {
    const MAX: usize = 32;
    let length = title.chars().count();
    if length <= MAX {
        return title.to_owned();
    }
    let end: String = title.chars().skip(length - MAX + 1).collect();
    format!("…{end}")
}

/// Digit pressed with Ctrl, or alone if `plain` is set. Uses the position of
/// the key, since some layouts need Shift for digits.
fn pressed_digit(events: &[Event], plain: bool) -> Option<u8> {
    const KEYS: [Key; 5] = [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4];
    events.iter().find_map(|event| {
        let Event::Key { key, physical_key, pressed: true, repeat: false, modifiers } = event
        else {
            return None;
        };
        let wanted = modifiers.command && !modifiers.alt || plain && modifiers.is_none();
        let digit = KEYS.iter().position(|k| k == key || Some(*k) == *physical_key)?;
        wanted.then_some(digit as u8)
    })
}

/// The part of `path` below `root`, ignoring case. `None` if it is elsewhere.
fn relative_to(path: &Path, root: &Path) -> Option<String> {
    let mut parts = path.components();
    for expected in root.components() {
        let part = parts.next()?;
        let (part, expected) = (part.as_os_str().to_str()?, expected.as_os_str().to_str()?);
        if !same_name(part, expected) {
            return None;
        }
    }
    parts.as_path().to_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_folders_inside_a_scan() {
        let relative = |path: &str, root: &str| relative_to(Path::new(path), Path::new(root));
        assert_eq!(relative(r"C:\Users\me", r"c:\").as_deref(), Some(r"Users\me"));
        assert_eq!(relative(r"C:\Users", r"C:\users").as_deref(), Some(""));
        assert_eq!(relative(r"C:\Users2", r"C:\Users"), None);
        assert_eq!(relative(r"C:\", r"C:\Users"), None);
    }

    #[test]
    fn digits_work_on_any_layout() {
        let event = |key, physical_key, modifiers| Event::Key {
            key,
            physical_key,
            pressed: true,
            repeat: false,
            modifiers,
        };
        // On a French keyboard, the key for 1 gives & without Shift.
        let french = [event(Key::Questionmark, Some(Key::Num1), Modifiers::NONE)];
        assert_eq!(pressed_digit(&french, true), Some(1));
        assert_eq!(pressed_digit(&french, false), None);
        let ctrl = [event(Key::Num4, None, Modifiers::COMMAND)];
        assert_eq!(pressed_digit(&ctrl, false), Some(4));
    }

    #[test]
    fn long_titles_keep_their_end() {
        assert_eq!(short("abc"), "abc");
        let title = short(&"x".repeat(100));
        assert_eq!(title.chars().count(), 32);
    }

    struct Harness {
        ctx: Context,
        app: App,
        time: f64,
        /// Text drawn in the last frame.
        text: Vec<String>,
    }

    impl Harness {
        fn new(args: &[&str]) -> Self {
            let ctx = Context::default();
            let commands = cli::parse(args.iter().map(|arg| arg.to_string()));
            let app = App::with_config(&ctx, Config::default(), commands);
            Self { ctx, app, time: 0.0, text: Vec::new() }
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 1000.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let app = &mut self.app;
            let mut output = self.ctx.run_ui(input, |ui| app.show(ui));
            output.textures_delta.clear();
            self.text.clear();
            for clipped in &output.shapes {
                collect_text(&clipped.shape, &mut self.text);
            }
            // What egui draws over widgets that share an id.
            let clash = self.text.iter().find(|text| text.contains("use of"));
            assert_eq!(clash, None);
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            for pressed in [true, false] {
                let physical_key = None;
                let repeat = false;
                self.frame(vec![Event::Key { key, physical_key, pressed, repeat, modifiers }]);
            }
        }

        fn wait(&mut self, done: impl Fn(&App) -> bool) {
            let start = Instant::now();
            while !done(&self.app) {
                assert!(start.elapsed() < Duration::from_secs(20), "timed out");
                self.frame(vec![]);
                std::thread::sleep(Duration::from_millis(2));
            }
            self.frame(vec![]);
        }

        fn shows(&self, text: &str) -> bool {
            self.text.iter().any(|t| t.contains(text))
        }
    }

    fn collect_text(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect_text(shape, out)),
            _ => {}
        }
    }

    /// Folder that is deleted at the end of a test.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let name = format!("rustsniffer-app-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::create_dir_all(path.join("music")).unwrap();
            std::fs::write(path.join("photo.jpg"), vec![0; 50_000]).unwrap();
            std::fs::write(path.join(r"music\song.mp3"), vec![0; 90_000]).unwrap();
            Self(path)
        }

        fn path(&self, name: &str) -> String {
            self.0.join(name).to_str().unwrap().to_owned()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn views_filter_navigate_and_share_scans() {
        let dir = TempDir::new("views");
        let mut h = Harness::new(&["scan", &dir.path(""), "filter", "*.jpg"]);
        h.wait(|app| app.views.iter().any(|view| !view.scan.is_running(Pass::Full)));
        (0..60).for_each(|_| h.frame(vec![]));
        assert!(h.shows("photo.jpg") && !h.shows("song.mp3"), "{:?}", h.text);

        let ctx = h.ctx.clone();
        h.app.open(&ctx, Request::new(Source::Folder(dir.path("music"))));
        assert_eq!(h.app.views.len(), 2);
        assert!(Arc::ptr_eq(&h.app.views[0].scan, &h.app.views[1].scan));
        h.app.tiled = true;
        (0..60).for_each(|_| h.frame(vec![]));
        assert!(h.shows("photo.jpg") && h.shows("song.mp3"));

        h.key(Key::Tab, Modifiers::COMMAND);
        let root = h.app.views[0].root;
        let music = h.app.views[1].root;
        h.app.views[0].zoom_to(music);
        h.key(Key::ArrowUp, Modifiers::COMMAND);
        assert_eq!(h.app.views[0].root, root);
        h.key(Key::Backspace, Modifiers::NONE);
        assert_eq!(h.app.views[0].root, music);
        h.key(Key::Backspace, Modifiers::SHIFT);
        assert_eq!(h.app.views[0].root, root);
        let detail = h.app.views[0].detail;
        h.key(Key::Minus, Modifiers::COMMAND);
        assert_eq!(h.app.views[0].detail, detail - 1);
        h.key(Key::W, Modifiers::COMMAND);
        assert_eq!(h.app.views.len(), 1);
    }

    #[test]
    fn double_click_on_the_outer_box_zooms_out() {
        let dir = TempDir::new("zoom-out");
        let mut h = Harness::new(&["scan", &dir.path("")]);
        h.wait(|app| app.views.iter().any(|view| !view.scan.is_running(Pass::Full)));
        let top = h.app.views[0].root;
        let music = h.app.views[0].scan.tree().find("music").unwrap();
        h.app.views[0].zoom_to(music);
        (0..60).for_each(|_| h.frame(vec![]));

        // Just above the status bar, on the border of the outer box.
        let pos = (900..1000)
            .rev()
            .map(|y| pos2(700.0, y as f32))
            .find(|&pos| {
                h.frame(vec![Event::PointerMoved(pos)]);
                h.app.views[0].hovered() == Some(music)
            })
            .unwrap();
        let button = PointerButton::Primary;
        let modifiers = Modifiers::NONE;
        for pressed in [true, false, true, false] {
            h.frame(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
        }
        assert_eq!(h.app.views[0].root, top);
    }

    #[test]
    fn exports_run_in_order_and_close_the_program() {
        let dir = TempDir::new("export");
        let target = TempDir::new("export-target");
        let (csv, snapshot) = (target.path("out.csv"), target.path("out.rsnif"));
        let args = ["scan", &dir.path(""), "export", "CSV", &csv, "save", &snapshot, "autoclose"];
        let mut h = Harness::new(&args);
        // Turned off again when the program is told to close.
        assert!(h.app.autoclose);
        h.wait(|app| !app.autoclose);
        assert!(!h.app.log_open, "{:?}", h.app.log);
        assert!(std::fs::read_to_string(&csv).unwrap().contains("song.mp3"));

        let mut h = Harness::new(&["load", &snapshot]);
        h.wait(|app| !app.views.is_empty());
        (0..60).for_each(|_| h.frame(vec![]));
        assert!(h.shows("song.mp3") && h.shows("Snapshot"));
        h.key(Key::F5, Modifiers::NONE);
        assert!(!h.app.views[0].scan.is_running(Pass::Full));
    }

    #[test]
    fn problems_are_logged_and_stop_autoclose() {
        let dir = TempDir::new("problems");
        let out = dir.path("out.csv");
        let mut h =
            Harness::new(&["scan", &dir.path(""), "export", "No such name", &out, "autoclose"]);
        h.wait(|app| app.log_open);
        assert!(!h.app.autoclose);
        (0..5).for_each(|_| h.frame(vec![]));
        assert!(h.shows("No such name"));

        let mut h = Harness::new(&["scan", &dir.path("missing")]);
        h.wait(|app| app.log_open);
        assert!(h.app.views.is_empty());
    }

    #[test]
    fn every_window_draws() {
        let dir = TempDir::new("windows");
        let mut h = Harness::new(&["scan", &dir.path("")]);
        h.wait(|app| !app.views.is_empty());
        h.app.settings = Some(SettingsWindow::new());
        h.app.report = Some(ReportWindow::new(&h.app.views[0]));
        h.app.log_open = true;
        h.app.filter_help_open = true;
        h.app.keys_help_open = true;
        h.app.command_help_open = true;
        h.key(Key::N, Modifiers::COMMAND);
        (0..10).for_each(|_| h.frame(vec![]));
        for title in ["Settings", "Export", "Log", "Filters", "Command line", "New view"] {
            assert!(h.shows(title), "{title}");
        }
    }
}
