//! Export window: snapshots and text reports of the current view.

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::egui::{self, ComboBox, Context, TextEdit, Ui};
use rustsniffer::config::Config;
use rustsniffer::export::{self, BlockSort, FineSort, Progress, Selection, Template};
use rustsniffer::filter::Filter;
use rustsniffer::format::count;
use rustsniffer::scan::Scan;
use rustsniffer::snapshot;
use rustsniffer::tree::NodeId;

use crate::task::{Task, poll};
use crate::view::View;

const PREVIEW_ELEMENTS: u64 = 60;
const PREVIEW_DELAY: Duration = Duration::from_millis(400);

/// What is exported: the zoomed folder, as filtered when asked for.
#[derive(Clone)]
pub struct Source {
    scan: Arc<Scan>,
    root: NodeId,
    filter: Option<Filter>,
}

impl Source {
    pub fn new(view: &View) -> Self {
        Self { scan: Arc::clone(&view.scan), root: view.root, filter: view.filter() }
    }

    fn selection(&self) -> Selection<'_> {
        Selection { scan: &self.scan, root: self.root, filter: self.filter.clone() }
    }
}

/// An export running in the background.
pub struct Job {
    task: Option<Task<Result<PathBuf, String>>>,
    pub progress: Arc<Progress>,
}

impl Job {
    /// Writes a report, or a snapshot without a template.
    pub fn new(ctx: &Context, source: Source, template: Option<Template>, path: PathBuf) -> Self {
        let progress = Arc::new(Progress::default());
        let shared = Arc::clone(&progress);
        let task = Task::new(ctx, move || {
            let failed = |e: String| format!("Cannot write {}: {e}", path.display());
            match template {
                None => snapshot::save(&source.selection(), &path, &shared)
                    .map_err(|e| failed(e.to_string()))?,
                Some(template) => {
                    let file = File::create(&path).map_err(|e| failed(e.to_string()))?;
                    let out = BufWriter::new(file);
                    export::write(&source.selection(), &template, u64::MAX, &shared, out)
                        .map_err(failed)?;
                }
            }
            Ok(path)
        });
        Self { task: Some(task), progress }
    }

    pub fn poll(&mut self) -> Option<Result<PathBuf, String>> {
        poll(&mut self.task)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    General,
    Header,
    Detail,
    Footer,
}

pub struct ReportWindow {
    source: Source,
    /// Position in the list of templates. `None` is a snapshot.
    template: Option<usize>,
    editing: bool,
    tab: Tab,
    preview: String,
    preview_error: bool,
    preview_task: Option<Task<Result<String, String>>>,
    /// When the preview went out of date.
    changed: Option<Instant>,
    save_dialog: Option<Task<Option<PathBuf>>>,
    job: Option<Job>,
    message: String,
}

impl ReportWindow {
    pub fn new(view: &View) -> Self {
        Self {
            source: Source::new(view),
            template: None,
            editing: false,
            tab: Tab::Detail,
            preview: String::new(),
            preview_error: false,
            preview_task: None,
            changed: None,
            save_dialog: None,
            job: None,
            message: String::new(),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, config: &mut Config) {
        self.template = self.template.filter(|&i| i < config.templates.len());
        let before = self.template.map(|i| config.templates[i].clone());
        let selected = self.template;

        ui.horizontal(|ui| self.choose(ui, config));
        if let Some(template) = self.template.map(|i| &mut config.templates[i]) {
            if self.editing {
                ui.separator();
                self.edit(ui, template);
            }
        } else {
            ui.label("Saves everything in the current view, including tags, to open again later.");
        }

        let template = self.template.map(|i| &config.templates[i]);
        if selected != self.template || before.as_ref() != template {
            self.changed = Some(Instant::now());
        }
        ui.separator();
        self.preview(ui, template);
        ui.separator();
        ui.horizontal(|ui| self.export(ui, template));
    }

    fn choose(&mut self, ui: &mut Ui, config: &mut Config) {
        const SNAPSHOT: &str = "RustSniffer snapshot";
        let name = self.template.map_or(SNAPSHOT, |i| &config.templates[i].name);
        ComboBox::from_id_salt("template").width(220.0).selected_text(name).show_ui(ui, |ui| {
            ui.selectable_value(&mut self.template, None, SNAPSHOT);
            for (i, template) in config.templates.iter().enumerate() {
                ui.selectable_value(&mut self.template, Some(i), &template.name);
            }
        });
        if ui.selectable_label(self.editing, "🔧 Edit").clicked() {
            self.editing = !self.editing;
            // A snapshot has nothing to edit, so go on with the first template.
            if self.editing && self.template.is_none() {
                if config.templates.is_empty() {
                    config.templates.push(new_template());
                }
                self.template = Some(0);
            }
        }
        if !self.editing {
            return;
        }
        if ui.button("New").clicked() {
            config.templates.push(new_template());
            self.template = Some(config.templates.len() - 1);
        }
        if let Some(i) = self.template {
            if ui.button("Duplicate").clicked() {
                let mut copy = config.templates[i].clone();
                copy.name.push_str(" (copy)");
                config.templates.push(copy);
                self.template = Some(config.templates.len() - 1);
            } else if ui.button("Delete").clicked() {
                config.templates.remove(i);
                self.template = None;
                self.editing = false;
            }
        }
    }

    fn edit(&mut self, ui: &mut Ui, template: &mut Template) {
        ui.horizontal(|ui| {
            for (tab, name) in [
                (Tab::General, "General"),
                (Tab::Header, "Header"),
                (Tab::Detail, "Detail"),
                (Tab::Footer, "Footer"),
            ] {
                ui.selectable_value(&mut self.tab, tab, name);
            }
        });
        let text = match self.tab {
            Tab::General => {
                general(ui, template);
                return;
            }
            Tab::Header => &mut template.header,
            Tab::Detail => &mut template.detail,
            Tab::Footer => &mut template.footer,
        };
        ui.push_id(self.tab as u8, |ui| {
            let editor = TextEdit::multiline(text).code_editor().desired_rows(7);
            let output = editor.desired_width(f32::INFINITY).show(ui);
            let cursor = output.cursor_range.map(|range| range.primary.index.into());
            let mut inserted = None;
            output.response.response.context_menu(|ui| {
                ui.menu_button("Tags", |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for tag in export::TAGS {
                            if ui.button(*tag).clicked() {
                                inserted = Some(format!("<%{tag}%>"));
                                ui.close();
                            }
                        }
                    });
                });
                ui.menu_button("Commands", |ui| {
                    for command in export::COMMANDS {
                        if ui.button(*command).clicked() {
                            inserted = Some(command.to_string());
                            ui.close();
                        }
                    }
                });
            });
            if let Some(new) = inserted {
                let characters: usize = cursor.unwrap_or(usize::MAX);
                let at = text.char_indices().nth(characters).map_or(text.len(), |(i, _)| i);
                text.insert_str(at, &new);
            }
        });
        ui.weak("Right-click in the editor to insert tags and commands.");
    }

    fn preview(&mut self, ui: &mut Ui, template: Option<&Template>) {
        if let Some(result) = poll(&mut self.preview_task) {
            self.preview_error = result.is_err();
            self.preview = result.unwrap_or_else(|error| error);
        }
        if let Some(changed) = self.changed {
            let wait = PREVIEW_DELAY.saturating_sub(changed.elapsed());
            if !wait.is_zero() {
                ui.ctx().request_repaint_after(wait);
            } else if self.preview_task.is_none() {
                self.changed = None;
                self.preview.clear();
                if let Some(template) = template.cloned() {
                    let source = self.source.clone();
                    self.preview_task = Some(Task::new(ui.ctx(), move || {
                        let mut out = Vec::new();
                        let progress = Progress::default();
                        let selection = source.selection();
                        export::write(
                            &selection,
                            &template,
                            PREVIEW_ELEMENTS,
                            &progress,
                            &mut out,
                        )?;
                        Ok(String::from_utf8_lossy(&out).into_owned())
                    }));
                }
            }
        }
        if template.is_none() {
            return;
        }
        ui.label("Preview (first elements only)");
        egui::ScrollArea::both().max_height(220.0).auto_shrink(false).show(ui, |ui| {
            if self.preview_error {
                ui.colored_label(ui.visuals().error_fg_color, &self.preview);
            } else {
                let mut text = self.preview.as_str();
                ui.add(TextEdit::multiline(&mut text).code_editor().desired_width(f32::INFINITY));
            }
        });
    }

    fn export(&mut self, ui: &mut Ui, template: Option<&Template>) {
        if let Some(Some(path)) = poll(&mut self.save_dialog) {
            self.message.clear();
            self.job = Some(Job::new(ui.ctx(), self.source.clone(), template.cloned(), path));
        }
        if let Some(job) = &mut self.job {
            if let Some(result) = job.poll() {
                self.message = match result {
                    _ if job.progress.cancelled.load(Ordering::Relaxed) => "Cancelled".into(),
                    Ok(path) => format!("Saved {}", path.display()),
                    Err(error) => error,
                };
                self.job = None;
            } else {
                ui.spinner();
                let elements = job.progress.elements.load(Ordering::Relaxed);
                ui.label(format!("{} elements", count(elements)));
                if ui.button("Cancel").clicked() {
                    job.progress.cancelled.store(true, Ordering::Relaxed);
                }
                ui.ctx().request_repaint_after(Duration::from_millis(100));
                return;
            }
        }
        let button = egui::Button::new("Export...");
        if ui.add_enabled(self.save_dialog.is_none(), button).clicked() {
            let name = template.map_or(format!("scan.{}", snapshot::EXTENSION), |template| {
                template.file_name.clone()
            });
            let save = move || rfd::FileDialog::new().set_file_name(name).save_file();
            self.save_dialog = Some(Task::new(ui.ctx(), save));
        }
        ui.label(&self.message);
    }
}

fn new_template() -> Template {
    Template {
        name: "New configuration".into(),
        file_name: "report.txt".into(),
        block_sort: BlockSort::None,
        fine_sort: FineSort::DiskSize,
        descending: true,
        header: String::new(),
        detail: "<%pathfile%>\n".into(),
        footer: String::new(),
    }
}

fn general(ui: &mut Ui, template: &mut Template) {
    egui::Grid::new("general").num_columns(2).show(ui, |ui| {
        ui.label("Name");
        ui.text_edit_singleline(&mut template.name);
        ui.end_row();
        ui.label("File name");
        ui.text_edit_singleline(&mut template.file_name);
        ui.end_row();
        ui.label("In each folder");
        ui.horizontal(|ui| {
            for (value, name) in [
                (BlockSort::None, "mixed"),
                (BlockSort::FoldersFirst, "folders first"),
                (BlockSort::FilesFirst, "files first"),
            ] {
                ui.selectable_value(&mut template.block_sort, value, name);
            }
        });
        ui.end_row();
        ui.label("Sorted by");
        ui.horizontal_wrapped(|ui| {
            for (value, name) in [
                (FineSort::None, "nothing"),
                (FineSort::Name, "name"),
                (FineSort::DiskSize, "size on disk"),
                (FineSort::LogicalSize, "logical size"),
                (FineSort::Created, "created"),
                (FineSort::Modified, "modified"),
                (FineSort::Accessed, "accessed"),
            ] {
                ui.selectable_value(&mut template.fine_sort, value, name);
            }
            ui.checkbox(&mut template.descending, "descending");
        });
        ui.end_row();
    });
}
