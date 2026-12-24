//! Looks for new versions, and offers or installs them.

use eframe::egui::{self, Button, Context, RichText, Ui, ViewportCommand, ViewportId};
use rustsniffer::config::{self, Config};
use rustsniffer::update::{self, Staged, Version};

use crate::task::{Task, poll};
use crate::toolbar::GREEN;

type Slot<T> = Option<Task<Result<T, String>>>;

#[derive(Default)]
enum State {
    #[default]
    Unknown,
    Checking(Slot<Option<Version>>),
    Latest,
    Available(Version),
    Downloading(Version, Slot<Staged>),
    Ready(Staged),
    /// With the version that could not be installed, if it got that far.
    Failed(Option<Version>, String),
}

#[derive(Default)]
pub struct Updates {
    state: State,
    /// The user asked for this update, whatever the settings say.
    is_wanted: bool,
    pub open: bool,
}

impl Updates {
    #[cfg(test)]
    pub fn with_available() -> Self {
        let state = State::Available(Version::parse("999.0.0").unwrap());
        Self { state, ..Self::default() }
    }

    /// Tidies up after the last update, and looks for the next one.
    pub fn start(&mut self, ctx: &Context, config: &Config) {
        if !update::is_supported() {
            return;
        }
        if config.updates == config::Updates::Off {
            std::thread::spawn(update::clean_up);
            return;
        }
        let task = Task::new(ctx, || {
            update::clean_up();
            update::check()
        });
        self.state = State::Checking(Some(task));
    }

    fn download(&mut self, ctx: &Context, version: Version) {
        let task = Task::new(ctx, move || update::download(version));
        self.state = State::Downloading(version, Some(task));
    }

    /// Moves on when something has finished. Returns an error for the log.
    pub fn poll(&mut self, ctx: &Context, config: &Config) -> Option<String> {
        match &mut self.state {
            State::Checking(task) => match poll(task)? {
                Ok(None) => self.state = State::Latest,
                Ok(Some(version))
                    if config.updates == config::Updates::Install && update::is_supported() =>
                {
                    self.download(ctx, version);
                }
                Ok(Some(version)) => self.state = State::Available(version),
                // Not worth a line in the log: there may just be no network.
                Err(error) => self.state = State::Failed(None, error),
            },
            State::Downloading(version, task) => match poll(task)? {
                Ok(staged) => self.state = State::Ready(staged),
                Err(error) => {
                    let message = format!("Update to {version}: {error}");
                    self.state = State::Failed(Some(*version), error);
                    return Some(message);
                }
            },
            _ => {}
        }
        None
    }

    /// Tells about a new version in the menu bar.
    pub fn menu_button(&mut self, ui: &mut Ui) {
        let text = match self.state {
            State::Available(_) | State::Failed(Some(_), _) => "Update available",
            State::Ready(_) => "Update ready",
            _ => return,
        };
        ui.separator();
        self.open |= ui.button(RichText::new(text).color(GREEN)).clicked();
    }

    pub fn window(&mut self, ctx: &Context, config: &Config) {
        let mut open = self.open;
        egui::Window::new("Updates")
            .open(&mut open)
            .default_pos([120.0, 110.0])
            .default_width(380.0)
            .show(ctx, |ui| self.content(ui, config));
        self.open = open;
    }

    fn content(&mut self, ui: &mut Ui, config: &Config) {
        ui.label(format!("This is RustSniffer {}.", Version::current()));
        let mut install = None;
        let mut restart = false;
        match &self.state {
            State::Unknown => {}
            State::Checking(_) => progress(ui, "Looking for a new version..."),
            State::Latest => {
                ui.label("There is no newer version.");
            }
            State::Available(version) => {
                ui.label(format!("Version {version} is available."));
                install = Some(*version);
            }
            State::Downloading(version, _) => {
                progress(ui, &format!("Downloading version {version}..."));
            }
            State::Ready(staged) => {
                ui.label(format!("Version {} is ready.", staged.version));
                if self.installs_at_the_end(config) {
                    ui.label("It will be installed when you close the program.");
                }
                ui.hyperlink_to("What is new", staged.version.page());
                restart = ui
                    .button("Restart now")
                    .on_hover_text("Closes all views. Save a snapshot of those you want to keep.")
                    .clicked();
            }
            State::Failed(version, error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
                install = *version;
            }
        }
        if let Some(version) = install {
            ui.hyperlink_to("What is new, and files to download", version.page());
            if update::is_supported() {
                if ui.button("Download and install").clicked() {
                    self.is_wanted = true;
                    self.download(ui.ctx(), version);
                }
            } else {
                ui.weak("This copy was built from source, so it does not update itself.");
            }
        }
        if restart {
            self.restart(ui.ctx());
        }
        let is_idle = matches!(self.state, State::Unknown | State::Latest | State::Failed(None, _));
        if is_idle && ui.add(Button::new("Check now")).clicked() {
            self.state = State::Checking(Some(Task::new(ui.ctx(), update::check)));
        }
    }

    fn restart(&mut self, ctx: &Context) {
        let State::Ready(staged) = std::mem::take(&mut self.state) else {
            return;
        };
        let version = staged.version;
        let result = staged.install();
        // The new program cleans up what is left of this folder.
        drop(staged);
        if let Err(error) = result {
            let error = format!("Cannot install the update: {error}");
            self.state = State::Failed(Some(version), error);
        } else if let Err(error) = update::restart() {
            let error = format!("Version {version} is installed, but did not start: {error}");
            self.state = State::Failed(None, error);
        } else {
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
        }
    }

    /// The settings may have changed since the download.
    fn installs_at_the_end(&self, config: &Config) -> bool {
        self.is_wanted || config.updates == config::Updates::Install
    }

    /// Installs an update that is ready, as the program closes.
    pub fn finish(&mut self, config: &Config) {
        let State::Ready(staged) = std::mem::take(&mut self.state) else {
            return;
        };
        if !self.installs_at_the_end(config) {
            return;
        }
        if let Err(error) = staged.install() {
            let version = staged.version;
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("RustSniffer")
                .set_description(format!("Version {version} could not be installed: {error}"))
                .show();
        }
    }
}

fn progress(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(text);
    });
}
