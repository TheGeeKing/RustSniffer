use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, Context, Event, Key, Modifiers, PointerButton, Pos2, Rect, RichText, Ui,
    UserAttentionType, ViewportBuilder, ViewportCommand, ViewportId, pos2, vec2,
};
use rustsniffer::config::Config;
use rustsniffer::format;
use rustsniffer::scan::{Options, Pass, Scan};
use rustsniffer::snapshot;
use rustsniffer::tree::{CASE_MATTERS, NodeId, ROOT, same_name};

use crate::cli::{self, Commands, Request, Source};
use crate::map::{self, Action};
use crate::report::{self, Job, ReportWindow};
use crate::settings::SettingsWindow;
use crate::shell::{Choice, Menu};
use crate::start::Start;
use crate::tabs::{self, Tab};
use crate::task::{Task, poll};
use crate::toolbar;
use crate::updates::Updates;
use crate::view::{OwnWindow, Settings, View, filter_help};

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
    menu: Menu,
}

/// A file or folder on its way to the trash.
#[cfg(unix)]
struct Trashing {
    scan: Arc<Scan>,
    /// The folder it was in.
    folder: NodeId,
    task: Option<Task<Result<(), String>>>,
}

pub struct App {
    views: Vec<View>,
    next_id: u64,
    /// Front tab of the main window.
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
    /// View whose own window shows the export dialog, if not the main window.
    report_in: Option<u64>,
    menu: Option<OpenMenu>,
    #[cfg(unix)]
    trashing: Vec<Trashing>,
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
    updates: Updates,
    space_checked: Instant,
    icon: Arc<egui::IconData>,
    /// Times the graphics card was lost.
    recoveries: u32,
}

impl App {
    pub fn new(ctx: &Context, commands: Result<Commands, String>) -> Self {
        let (config, warning) = Config::load();
        // Scripts should not depend on the network, nor change the program.
        let is_script = commands.as_ref().is_ok_and(|commands| commands.autoclose);
        let mut app = Self::with_config(ctx, config, commands);
        if !is_script {
            app.updates.start(ctx, &app.config);
        }
        if let Some(warning) = warning {
            app.report_error(warning);
        }
        app
    }

    fn with_config(ctx: &Context, config: Config, commands: Result<Commands, String>) -> Self {
        ctx.set_theme(egui::Theme::Dark);
        toolbar::install_icons(ctx, 0);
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
            report_in: None,
            menu: None,
            #[cfg(unix)]
            trashing: Vec::new(),
            log: Vec::new(),
            log_open: false,
            log_seen: 0,
            log_muted: false,
            filter_help_open: false,
            keys_help_open: false,
            command_help_open: false,
            autoclose: false,
            job: None,
            updates: Updates::default(),
            space_checked: Instant::now(),
            icon: Arc::new(crate::icon()),
            recoveries: 0,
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

    /// Moves on to a new window, after the graphics card took the last one.
    pub fn recover(&mut self, ctx: &Context, reason: String) {
        self.recoveries += 1;
        toolbar::install_icons(ctx, self.recoveries);
        for view in &mut self.views {
            view.forget_image();
            let viewport = own_viewport(view.id);
            let last = ctx.input(|i| i.raw.viewports.get(&viewport).cloned());
            if let (Some(window), Some(last)) = (&mut view.window, last) {
                window.position = last.outer_rect.map(|rect| rect.min).or(window.position);
                window.size = last.inner_rect.map(|rect| rect.size()).or(window.size);
            }
        }
        self.log(format!("The window was opened again after the graphics card failed: {reason}"));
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
            streams: self.config.scan_streams,
            watch: self.config.live_updates,
            ..Default::default()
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
                        scan.on_change(move || {
                            ctx.request_repaint_after_for(map::LIVE_INTERVAL, ViewportId::ROOT);
                        });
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

    fn view(&mut self, id: u64) -> Option<&mut View> {
        self.views.iter_mut().find(|view| view.id == id)
    }

    /// Ids of the views in the main window, in tab order.
    fn docked(&self) -> Vec<u64> {
        self.views.iter().filter(|view| view.window.is_none()).map(|view| view.id).collect()
    }

    /// Makes sure that the front tab is one of the main window. `index` is
    /// where the last one was.
    fn fix_active(&mut self, index: usize) {
        let docked = self.docked();
        if !docked.contains(&self.active) {
            let next = index.min(docked.len().saturating_sub(1));
            self.active = docked.get(next).copied().unwrap_or(0);
        }
    }

    fn close_view(&mut self, id: u64) {
        let index = self.docked().iter().position(|&docked| docked == id);
        self.views.retain(|view| view.id != id);
        if self.report_in == Some(id) {
            self.report = None;
            self.report_in = None;
        }
        self.fix_active(index.unwrap_or(0));
    }

    /// Moves a view to a window of its own.
    fn detach(&mut self, id: u64, position: Option<Pos2>) {
        let index = self.docked().iter().position(|&docked| docked == id);
        if let Some(view) = self.view(id) {
            view.window = Some(OwnWindow { position, size: None });
        }
        self.fix_active(index.unwrap_or(0));
    }

    /// Moves a view back to the main window.
    fn dock(&mut self, ctx: &Context, id: u64) {
        if let Some(view) = self.view(id) {
            view.window = None;
            self.active = id;
            if self.report_in == Some(id) {
                self.report_in = None;
            }
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
        }
    }

    fn open_start(&mut self, ctx: &Context) {
        self.start.refresh(ctx);
        // Without tabs, the main window shows it anyway.
        self.start_open = !self.docked().is_empty();
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
    }

    fn open_report(&mut self, id: u64) {
        let Some(view) = self.view(id) else {
            return;
        };
        let report = ReportWindow::new(view);
        self.report_in = view.window.map(|_| id);
        self.report = Some(report);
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

    /// Handles keys pressed in the window of a view.
    fn handle_keys(&mut self, ctx: &Context, id: u64) {
        const CTRL: Modifiers = Modifiers::COMMAND;
        const KEYS: [Shortcut; 10] = [
            (CTRL, Key::ArrowUp, View::go_up),
            (CTRL, Key::Home, View::go_home),
            (CTRL, Key::Plus, |view| view.change_detail(1)),
            (CTRL, Key::Equals, |view| view.change_detail(1)),
            (CTRL, Key::Minus, |view| view.change_detail(-1)),
            (CTRL, Key::T, View::toggle_style),
            (CTRL, Key::L, View::toggle_kind),
            (CTRL, Key::F, |view| view.show_free = !view.show_free),
            (CTRL, Key::U, |view| view.show_unknown = !view.show_unknown),
            (Modifiers::NONE, Key::F5, View::toggle_scan),
        ];
        let typing = ctx.egui_wants_keyboard_input();
        if ctx.input_mut(|i| i.consume_key(CTRL, Key::N)) {
            self.open_start(ctx);
        }
        if self.start_open && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.start_open = false;
        }
        let close = ctx.input_mut(|i| i.consume_key(CTRL, Key::W));
        let (next, move_view) =
            ctx.input_mut(|i| (i.consume_key(CTRL, Key::Tab), i.consume_key(CTRL, Key::M)));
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
        let Some(view) = self.view(id) else {
            return;
        };
        let is_docked = view.window.is_none();
        // Run here because scans must not be locked while the input is.
        for command in commands {
            command(view);
        }
        match digit {
            Some(0) => view.clear_tags(),
            Some(tag) => view.toggle_tag(tag),
            None => {}
        }
        if next && is_docked {
            let docked = self.docked();
            let index = docked.iter().position(|&docked| docked == id).unwrap_or(0);
            self.active = docked[(index + 1) % docked.len()];
        }
        if move_view && is_docked {
            self.detach(id, None);
        } else if move_view {
            self.dock(ctx, id);
        }
        if close {
            self.close_view(id);
        }
    }

    fn menu_bar(&mut self, ui: &mut Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("New view...  (Ctrl+N)").clicked() {
                    ui.close();
                    self.open_start(ui.ctx());
                }
                let has_view = !self.docked().is_empty();
                if ui.add_enabled(has_view, egui::Button::new("Export...")).clicked() {
                    ui.close();
                    self.open_report(self.active);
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
                let has_view = !self.docked().is_empty();
                let detach = egui::Button::new("Move tab to its own window  (Ctrl+M)");
                if ui.add_enabled(has_view, detach).clicked() {
                    ui.close();
                    self.detach(self.active, None);
                }
                let detached: Vec<u64> =
                    self.views.iter().filter(|v| v.window.is_some()).map(|v| v.id).collect();
                let gather = egui::Button::new("Bring all windows back as tabs");
                if ui.add_enabled(!detached.is_empty(), gather).clicked() {
                    ui.close();
                    detached.into_iter().for_each(|id| self.dock(ui.ctx(), id));
                }
                ui.separator();
                ui.checkbox(&mut self.tiled, "Show all tabs side by side");
                ui.checkbox(&mut self.log_open, "Log");
            });
            ui.menu_button("Help", |ui| {
                self.filter_help_open |= ui.button("Filters").clicked();
                self.keys_help_open |= ui.button("Keyboard and mouse").clicked();
                self.command_help_open |= ui.button("Command line").clicked();
                ui.separator();
                self.updates.open |= ui.button("Updates").clicked();
            });
            self.updates.menu_button(ui);
            if !self.opening.is_empty() {
                ui.separator();
                ui.spinner();
                ui.weak("Opening...");
            }
        });
    }

    fn tab_strip(&mut self, ui: &mut Ui) {
        let tabs: Vec<Tab> = self
            .views
            .iter()
            .filter(|view| view.window.is_none())
            .map(|view| Tab {
                id: view.id,
                icon: view.icon(),
                title: view.short_title(),
                hint: view.title(),
                activity: view.activity(),
            })
            .collect();
        match tabs::show(ui, &tabs, self.active) {
            None => return,
            Some(tabs::Action::New) => self.open_start(ui.ctx()),
            Some(tabs::Action::Select(id)) => self.active = id,
            Some(tabs::Action::Close(id)) => self.close_view(id),
            Some(tabs::Action::CloseOthers(id)) => {
                let others = tabs.iter().map(|tab| tab.id).filter(|&other| other != id);
                others.for_each(|other| self.close_view(other));
            }
            Some(tabs::Action::Move(id, to)) => self.move_tab(id, to),
            Some(tabs::Action::Detach(id, position)) => self.detach(id, position),
        }
        ui.ctx().request_repaint();
    }

    /// Moves a tab to a position among the tabs.
    fn move_tab(&mut self, id: u64, to: usize) {
        let target = self.docked().get(to).copied();
        let index = |id| self.views.iter().position(|view| view.id == id);
        if let Some(target) = target
            && let (Some(from), Some(to)) = (index(id), index(target))
        {
            let view = self.views.remove(from);
            self.views.insert(to, view);
        }
    }

    /// Shows the views that have windows of their own.
    fn own_windows(&mut self, ctx: &Context) {
        let windows: Vec<(u64, OwnWindow, String)> = self
            .views
            .iter()
            .filter_map(|view| Some((view.id, view.window?, view.title())))
            .collect();
        for (id, window, title) in windows {
            let mut builder = ViewportBuilder::default()
                .with_title(format!("{title} - RustSniffer"))
                .with_icon(Arc::clone(&self.icon))
                .with_inner_size(window.size.unwrap_or(vec2(1000.0, 720.0)))
                .with_min_inner_size([420.0, 300.0]);
            if let Some(position) = window.position {
                builder = builder.with_position(position);
            }
            let viewport = own_viewport(id);
            ctx.show_viewport_immediate(viewport, builder, |ui, _| self.own_window(ui, id));
        }
    }

    fn own_window(&mut self, ui: &mut Ui, id: u64) {
        let ctx = ui.ctx().clone();
        self.accept_drops(&ctx);
        self.handle_keys(&ctx, id);
        egui::Panel::top(egui::Id::unique(("window bar", id))).show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                let hint = "Show this view as a tab of the main window (Ctrl+M)";
                if ui.button("Back to tabs").on_hover_text(hint).clicked() {
                    self.dock(&ctx, id);
                }
                if ui.button("Export...").clicked() {
                    self.open_report(id);
                }
                if ui.button("New view...").on_hover_text("Ctrl+N").clicked() {
                    self.open_start(&ctx);
                }
            });
        });
        let frame = egui::Frame::new().fill(ui.visuals().panel_fill);
        egui::CentralPanel::no_frame().frame(frame).show(ui, |ui| {
            let rect = ui.available_rect_before_wrap();
            self.show_view(ui, id, rect);
        });
        if self.report_in == Some(id) {
            self.report_window(&ctx);
        }
        let is_window = ctx.viewport_id() != ViewportId::ROOT;
        if is_window && ctx.input(|i| i.viewport().close_requested()) {
            self.close_view(id);
            ctx.request_repaint();
        }
    }

    /// Shows the front tab, or all tabs side by side.
    fn show_tabs(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap();
        let shown = if self.tiled { self.docked() } else { vec![self.active] };
        let columns = (shown.len() as f32).sqrt().ceil() as usize;
        let rows = shown.len().div_ceil(columns);
        let cell = vec2(area.width() / columns as f32, area.height() / rows as f32);
        for (place, &id) in shown.iter().enumerate() {
            let corner = vec2((place % columns) as f32 * cell.x, (place / columns) as f32 * cell.y);
            let rect = Rect::from_min_size(area.min + corner, cell);
            if shown.len() == 1 {
                self.show_view(ui, id, rect);
                continue;
            }
            let rect = rect.shrink(2.0);
            if ui.input(|i| i.pointer.any_pressed()) && ui.rect_contains_pointer(rect) {
                self.active = id;
            }
            self.show_view(ui, id, rect);
            if id == self.active {
                let stroke = ui.visuals().selection.stroke;
                ui.painter().rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Outside);
            }
        }
    }

    fn show_view(&mut self, ui: &mut Ui, id: u64, rect: Rect) {
        let Some(view) = self.views.iter_mut().find(|view| view.id == id) else {
            return;
        };
        let settings = Settings {
            config: &self.config,
            revision: self.config_revision,
            classes: &self.classes,
        };
        let builder = egui::UiBuilder::new().max_rect(rect).id_salt(id);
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
            // A menu of our own just moves to the next element.
            Some(Action::Menu(node)) if cfg!(unix) || self.menu.is_none() => {
                self.open_menu(ui.ctx(), id, node);
            }
            _ => {}
        }
        // Part of the window that this view is in.
        #[cfg(unix)]
        if self.menu.as_ref().is_some_and(|menu| menu.view == id) {
            self.poll_menu(ui.ctx());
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
        self.menu = Some(OpenMenu {
            view,
            node,
            menu: Menu::open(ctx, path, !scan.is_snapshot, node == ROOT),
        });
    }

    fn poll_menu(&mut self, ctx: &Context) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        let Some(choice) = menu.menu.poll(ctx) else {
            return;
        };
        let (id, node) = (menu.view, menu.node);
        self.menu = None;
        let view = self.views.iter_mut().find(|view| view.id == id);
        match (choice, view) {
            (Choice::Zoom, Some(view)) => view.zoom_to(node),
            (Choice::CopyPath, Some(view)) => ctx.copy_text(view.scan.tree().path(node)),
            #[cfg(unix)]
            (Choice::Trash(path), Some(view)) => {
                let scan = Arc::clone(&view.scan);
                let folder = scan.tree().node(node).parent().unwrap_or(ROOT);
                let task = Task::new(ctx, move || crate::shell::move_to_trash(&path));
                self.trashing.push(Trashing { scan, folder, task: Some(task) });
            }
            (Choice::Failed(error), _) => self.report_error(format!("Menu: {error}")),
            _ => {}
        }
    }

    #[cfg(unix)]
    fn poll_trash(&mut self) {
        let mut errors = Vec::new();
        self.trashing.retain_mut(|trashing| {
            match poll(&mut trashing.task) {
                // Live updates may be off, or not cover this folder.
                Some(Ok(())) => trashing.scan.rescan_folder(trashing.folder),
                Some(Err(error)) => errors.push(error),
                None => {}
            }
            trashing.task.is_some()
        });
        errors.into_iter().for_each(|error| self.report_error(error));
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
        if self.report_in.is_none() {
            self.report_window(ctx);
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
        self.updates.window(ctx, &self.config);
        self.log_window(ctx);
    }

    fn report_window(&mut self, ctx: &Context) {
        let mut open = true;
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
    /// Work that must go on while all windows are minimized.
    pub fn background(&mut self, ctx: &Context) {
        self.poll_opening(ctx);
        self.run_outputs(ctx);
        if let Some(error) = self.updates.poll(ctx, &self.config) {
            self.log(error);
        }
        if self.space_checked.elapsed() > SPACE_INTERVAL {
            self.space_checked = Instant::now();
            self.scans().for_each(|scan| scan.refresh_space());
        }
        let ended = self.views.iter_mut().filter_map(|v| v.scan_ended().then_some(())).count() > 0;
        let is_focused =
            ctx.input(|i| i.raw.viewports.values().any(|window| window.focused == Some(true)));
        if ended && self.config.flash_when_done && !is_focused {
            let flash = UserAttentionType::Informational;
            let command = ViewportCommand::RequestUserAttention(flash);
            ctx.send_viewport_cmd_to(ViewportId::ROOT, command);
        }
    }

    /// Last thing to do before the program ends.
    pub fn close(&mut self) {
        self.updates.finish(&self.config);
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        #[cfg(windows)]
        self.poll_menu(&ctx);
        #[cfg(unix)]
        self.poll_trash();
        self.accept_drops(&ctx);
        self.handle_keys(&ctx, self.active);

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        let frame = egui::Frame::new().fill(ui.visuals().panel_fill);
        egui::CentralPanel::no_frame().frame(frame).show(ui, |ui| {
            if self.docked().is_empty() {
                let requests = start_screen(ui, &mut self.start);
                requests.into_iter().for_each(|request| self.open(&ctx, request));
                return;
            }
            self.tab_strip(ui);
            if !self.docked().is_empty() {
                self.show_tabs(ui);
            }
        });
        self.windows(&ctx);
        self.own_windows(&ctx);
        self.save_config(&ctx);
    }
}

/// Window of a view that is not a tab.
fn own_viewport(view: u64) -> ViewportId {
    ViewportId::from_hash_of(("view", view))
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
            ("Right-click", if cfg!(windows) { "Explorer menu" } else { "Menu" }),
            ("Backspace, mouse back", "Back"),
            ("Shift+Backspace, mouse forward", "Forward"),
            ("Ctrl+Up", "Up one level"),
            ("Ctrl+Home", "Home"),
            ("Ctrl + and -", "More or less detail"),
            ("Ctrl+1 to 4, or 1 to 4", "Tag the element under the mouse"),
            ("Ctrl+0, or 0", "Clear tags in the zoomed folder"),
            ("Ctrl+T", "Color by file type"),
            ("Ctrl+L", "Switch between boxes and tree"),
            ("Ctrl+F", "Free space"),
            ("Ctrl+U", "Unknown space"),
            ("F5", "Scan again, or stop"),
            ("Ctrl+N", "New view"),
            ("Ctrl+Tab", "Next tab"),
            ("Ctrl+M", "Move to its own window, or back to the tabs"),
            ("Drag a tab", "Reorder, or drop it off the strip for its own window"),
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

/// The part of `path` below `root`, ignoring case where the system does. `None` if it is elsewhere.
fn relative_to(path: &Path, root: &Path) -> Option<String> {
    let mut parts = path.components();
    for expected in root.components() {
        let part = parts.next()?;
        let (part, expected) = (part.as_os_str().to_str()?, expected.as_os_str().to_str()?);
        if part != expected && (CASE_MATTERS || !same_name(part, expected)) {
            return None;
        }
    }
    parts.as_path().to_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::path::MAIN_SEPARATOR;

    use super::*;

    #[cfg(windows)]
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

    struct Harness {
        ctx: Context,
        app: App,
        time: f64,
        /// Text drawn in the last frame.
        text: Vec<String>,
        /// Top left corner of each text.
        places: Vec<Pos2>,
    }

    impl Harness {
        fn new(args: &[&str]) -> Self {
            let ctx = Context::default();
            let commands = cli::parse(args.iter().map(|arg| arg.to_string()));
            let app = App::with_config(&ctx, Config::default(), commands);
            Self { ctx, app, time: 0.0, text: Vec::new(), places: Vec::new() }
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
            let mut output = self.ctx.run_ui(input, |ui| {
                app.background(ui.ctx());
                app.show(ui);
            });
            output.textures_delta.clear();
            self.text.clear();
            self.places.clear();
            for clipped in &output.shapes {
                collect_text(&clipped.shape, &mut self.text, &mut self.places);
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

        /// Clicks on the first text that is exactly this.
        fn click(&mut self, text: &str) {
            let index = self.text.iter().position(|t| t == text).expect("text is shown");
            let pos = self.places[index] + vec2(3.0, 5.0);
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
                self.frame(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
            }
            // Not a double-click with the next one.
            self.time += 1.0;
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

    fn collect_text(shape: &egui::Shape, out: &mut Vec<String>, places: &mut Vec<Pos2>) {
        match shape {
            egui::Shape::Text(text) => {
                out.push(text.galley.text().to_owned());
                places.push(text.pos);
            }
            egui::Shape::Vec(shapes) => {
                shapes.iter().for_each(|shape| collect_text(shape, out, places));
            }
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
            std::fs::write(path.join("music").join("song.mp3"), vec![0; 90_000]).unwrap();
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
    fn updates_are_offered_but_not_from_source() {
        let mut h = Harness::new(&[]);
        h.frame(vec![]);
        assert!(!h.shows("Update available"));
        h.app.updates = Updates::with_available();
        h.frame(vec![]);
        h.click("Update available");
        (0..3).for_each(|_| h.frame(vec![]));
        assert!(h.shows("Version 999.0.0 is available"), "{:?}", h.text);
        assert!(h.shows("built from source") && !h.shows("Download and install"));
    }

    #[test]
    fn tabs_reorder_and_move_to_windows() {
        let dir = TempDir::new("tabs");
        let mut h = Harness::new(&["scan", &dir.path("")]);
        h.wait(|app| app.views.iter().any(|view| !view.scan.is_running(Pass::Full)));
        let ctx = h.ctx.clone();
        for name in ["music", ""] {
            h.app.open(&ctx, Request::new(Source::Folder(dir.path(name))));
        }
        (0..60).for_each(|_| h.frame(vec![]));
        assert_eq!((h.app.docked(), h.app.active), (vec![1, 2, 3], 3));

        let tab =
            |h: &Harness, id| h.ctx.read_response(egui::Id::unique(("tab", id))).unwrap().rect;
        let drag = |h: &mut Harness, from: Pos2, to: Pos2| {
            let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
            h.frame(vec![Event::PointerMoved(from)]);
            h.frame(vec![Event::PointerButton { pos: from, button, pressed: true, modifiers }]);
            for step in 1..=10 {
                h.frame(vec![Event::PointerMoved(from.lerp(to, step as f32 / 10.0))]);
            }
            h.frame(vec![Event::PointerButton { pos: to, button, pressed: false, modifiers }]);
            h.frame(vec![]);
        };
        let (first, third) = (tab(&h, 1).center(), tab(&h, 3).center());
        drag(&mut h, first, third);
        assert_eq!((h.app.docked(), h.app.active), (vec![2, 3, 1], 1));

        let from = tab(&h, 2).center();
        drag(&mut h, from, from + vec2(0.0, 300.0));
        assert_eq!((h.app.docked(), h.app.active), (vec![3, 1], 3));
        assert!(h.shows("Back to tabs"));

        h.key(Key::M, Modifiers::COMMAND);
        assert_eq!(h.app.docked().len(), 1);
        h.app.dock(&ctx, 2);
        assert_eq!((h.app.docked().len(), h.app.active), (2, 2));
        h.app.close_view(2);
        assert_eq!((h.app.docked().len(), h.app.views.len()), (1, 2));
    }

    #[cfg(unix)]
    #[test]
    fn menu_zooms_and_asks_before_moving_to_the_trash() {
        let dir = TempDir::new("menu");
        let mut h = Harness::new(&["scan", &dir.path("")]);
        h.wait(|app| app.views.iter().any(|view| !view.scan.is_running(Pass::Full)));
        (0..60).for_each(|_| h.frame(vec![]));
        let open = |h: &mut Harness| {
            let index = h.text.iter().position(|text| text.contains("song.mp3")).unwrap();
            let pos = h.places[index] + vec2(3.0, 5.0);
            h.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let (button, modifiers) = (PointerButton::Secondary, Modifiers::NONE);
                h.frame(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
            }
            (0..5).for_each(|_| h.frame(vec![]));
            assert!(h.shows("Copy path") && h.app.menu.is_some());
        };

        open(&mut h);
        h.key(Key::Escape, Modifiers::NONE);
        assert!(h.app.menu.is_none());

        open(&mut h);
        h.click("Move to trash...");
        (0..5).for_each(|_| h.frame(vec![]));
        assert!(h.shows("Move to trash?") && h.app.trashing.is_empty());
        h.click("Cancel");
        assert!(h.app.menu.is_none() && h.app.trashing.is_empty());
        assert!(Path::new(&dir.path("music")).join("song.mp3").exists());

        (0..5).for_each(|_| h.frame(vec![]));
        open(&mut h);
        let root = h.app.views[0].root;
        h.click("Zoom here");
        (0..5).for_each(|_| h.frame(vec![]));
        assert_ne!(h.app.views[0].root, root);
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

    #[test]
    fn a_new_window_gets_everything_again() {
        let dir = TempDir::new("recover");
        let mut h = Harness::new(&["scan", &dir.path("")]);
        h.wait(|app| app.views.iter().any(|view| !view.scan.is_running(Pass::Full)));
        // Letters are sent to the graphics card once, and then only new ones.
        let sends_all_letters = |h: &mut Harness| {
            let app = &mut h.app;
            let mut output = h.ctx.run_ui(egui::RawInput::default(), |ui| app.show(ui));
            let letters = output.textures_delta.set.get(&egui::TextureId::default());
            let all = letters.is_some_and(|deltas| deltas.iter().any(|delta| delta.is_whole()));
            output.textures_delta.clear();
            all
        };
        assert!(!sends_all_letters(&mut h));
        for _ in 0..2 {
            let ctx = h.ctx.clone();
            h.app.recover(&ctx, "driver restarted".into());
            assert!(sends_all_letters(&mut h));
        }
        assert_eq!(h.app.views.len(), 1);
        assert!(h.app.log.last().unwrap().1.contains("driver restarted"));
        h.frame(vec![]);
        assert!(h.shows("music"));
    }

    #[test]
    fn tree_view_works_in_every_layout() {
        use rustsniffer::config::{Panes, ViewKind};

        let dir = TempDir::new("tree");
        let mut h = Harness::new(&["scan", &dir.path("")]);
        h.wait(|app| app.views.iter().any(|view| !view.scan.is_running(Pass::Full)));
        h.key(Key::L, Modifiers::COMMAND);
        assert!(h.app.views[0].kind == ViewKind::Tree);
        for panes in [Panes::Classic, Panes::Beside, Panes::Sidebar] {
            h.app.views[0].panes = panes;
            (0..4).for_each(|_| h.frame(vec![]));
            assert!(h.shows("music") && h.shows("photo.jpg") && h.shows("Share"), "{:?}", h.text);
            assert_eq!(h.shows("Audio/Music"), panes != Panes::Sidebar);
            // Closed until something in it is selected.
            assert!(!h.shows("song.mp3"));
        }
        let config = Config::default();
        let total = h.app.views[0].types().total(&config, "Audio/Music").unwrap();
        assert_eq!((total.files, total.bytes >= 90_000), (1, true));

        let song = h.app.views[0].scan.tree().find(&format!("music{MAIN_SEPARATOR}song.mp3"));
        *h.app.views[0].selected() = song;
        (0..3).for_each(|_| h.frame(vec![]));
        assert!(h.shows("song.mp3"));

        // The filter applies to the tree and the totals.
        h.app.views[0].set_filter("*.jpg", &config);
        h.app.views[0].panes = Panes::Classic;
        h.frame(vec![]);
        // Rows follow the tree and filters a moment later.
        std::thread::sleep(Duration::from_millis(60));
        (0..5).for_each(|_| h.frame(vec![]));
        assert!(h.shows("photo.jpg") && !h.shows("song.mp3"), "{:?}", h.text);
        assert_eq!(h.app.views[0].types().total(&config, "Audio/Music"), None);
    }

    #[test]
    fn tree_rows_follow_mouse_and_keyboard() {
        let dir = TempDir::new("rows");
        let mut h = Harness::new(&["scan", &dir.path("")]);
        h.wait(|app| app.views.iter().any(|view| !view.scan.is_running(Pass::Full)));
        h.key(Key::L, Modifiers::COMMAND);
        (0..4).for_each(|_| h.frame(vec![]));
        let name = |h: &mut Harness| {
            let id = h.app.views[0].selected().unwrap();
            h.app.views[0].scan.tree().name(id).to_owned()
        };
        h.click("music");
        assert_eq!(name(&mut h), "music");
        h.key(Key::ArrowRight, Modifiers::NONE);
        h.frame(vec![]);
        assert!(h.shows("song.mp3"));
        h.key(Key::ArrowDown, Modifiers::NONE);
        assert_eq!(name(&mut h), "song.mp3");
        h.key(Key::ArrowLeft, Modifiers::NONE);
        assert_eq!(name(&mut h), "music");
        h.key(Key::ArrowLeft, Modifiers::NONE);
        h.frame(vec![]);
        assert!(!h.shows("song.mp3"));

        // Biggest first, until sorted by name. Folders and files mix.
        let order = |h: &Harness| {
            let at = |name: &str| h.text.iter().position(|text| text == name);
            at("music") < at("photo.jpg")
        };
        assert!(order(&h));
        h.click("Name");
        h.frame(vec![]);
        assert!(order(&h));
        h.click("Name");
        h.frame(vec![]);
        assert!(!order(&h));
    }
}
