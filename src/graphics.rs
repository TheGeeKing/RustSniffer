//! Opens the window, and opens it again when the graphics card goes away.
//!
//! A driver that restarts or runs out of memory takes everything drawn with it,
//! and nothing can be shown until there is a new connection. The app itself and
//! its scans are not affected, so they move on to the next window.

use std::cell::{Cell, RefCell};
#[cfg(windows)]
use std::env;
use std::panic::{self, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{Context, FullOutput, RawInput, Ui, ViewportBuilder, ViewportEvent, ViewportId};

use eframe::egui_wgpu::WgpuSetup;
use eframe::wgpu::{Backends, DeviceDescriptor, DeviceLostReason, MemoryHints};

use crate::app::App;

/// Losses in a row before giving up, and the time after which they no longer
/// count as in a row.
const ATTEMPTS: u32 = 5;
const STABLE: Duration = Duration::from_secs(60);
/// Time given to a driver to restart.
const PAUSE: Duration = Duration::from_millis(500);

/// Keeps out what other programs add to everything that uses Vulkan, except for
/// what picks the graphics card in laptops with two. Overlays for games, like the
/// ones of OBS or Overwolf, took 20 to 40 MB on one computer.
#[cfg(windows)]
const LAYERS: [(&str, &str); 2] = [
    ("VK_LOADER_LAYERS_DISABLE", "~implicit~"),
    ("VK_LOADER_LAYERS_ALLOW", "*optimus*,*switchable*"),
];

/// Why the connection was lost, if it was.
#[derive(Clone, Default)]
struct Loss(Arc<Mutex<Option<String>>>);

impl Loss {
    fn happened(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }

    fn take(&self) -> Option<String> {
        self.0.lock().unwrap().take()
    }
}

/// Runs the app until the user closes it.
pub fn run(window: ViewportBuilder, create: impl FnOnce(&Context) -> App) -> eframe::Result {
    let loss = Loss::default();
    stop_on_other_panics(loss.clone());
    let ctx = Context::default();
    let app = Rc::new(RefCell::new(None));
    let place = Rc::new(RefCell::new(window));
    let closed = Rc::new(Cell::new(false));
    let mut create = Some(create);
    let mut reason = None;
    let (mut attempts, mut opened) = (0, Instant::now());
    // Each of these loads the drivers of every graphics card, so more than one
    // costs a lot of memory.
    let preferred = if cfg!(target_os = "macos") { Backends::METAL } else { Backends::VULKAN };
    let mut backends = Some(Backends::from_env().unwrap_or(preferred));
    loop {
        let options = options(place.borrow().clone(), backends);
        #[cfg(windows)]
        let own_layers = keep_layers_out();
        let start = |cc: &eframe::CreationContext| {
            // Programs opened from here inherit the variables, and games want their
            // overlays.
            #[cfg(windows)]
            if own_layers {
                let_layers_in();
            }
            watch(cc, &loss);
            let mut app_slot = app.borrow_mut();
            if let Some(create) = create.take() {
                *app_slot = Some(create(&cc.egui_ctx));
            } else if let (Some(app), Some(reason)) = (&mut *app_slot, reason.take()) {
                App::recover(app, &cc.egui_ctx, reason);
            }
            drop(app_slot);
            let (app, place, loss) = (Rc::clone(&app), Rc::clone(&place), loss.clone());
            let closed = Rc::clone(&closed);
            Ok(Box::new(Window { app, place, loss, closed }) as Box<dyn eframe::App>)
        };
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            eframe::run_native_ext("RustSniffer", options, Some(ctx.clone()), Box::new(start))
        }));
        if opened.elapsed() > STABLE {
            attempts = 0;
        }
        match (loss.take(), result) {
            (_, Ok(result)) if closed.get() => return result,
            (Some(_), Err(_)) if closed.get() => return Ok(()),
            (Some(why), _) => reason = Some(why),
            // The window did not open, which can happen while a driver restarts.
            (None, Ok(Err(error))) if reason.is_some() => {
                reason = Some(error.to_string());
            }
            // This computer needs one of the others.
            (None, Ok(Err(_))) if backends.is_some() => {
                backends = None;
                continue;
            }
            (None, Ok(result)) => return result,
            (None, Err(panic)) => panic::resume_unwind(panic),
        }
        attempts += 1;
        backends = None;
        if attempts > ATTEMPTS {
            let reason = reason.unwrap_or_default();
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("RustSniffer")
                .set_description(format!("The graphics card keeps going away: {reason}"))
                .show();
            return Ok(());
        }
        thread::sleep(PAUSE);
        opened = Instant::now();
    }
}

/// Returns false if the user has settings of their own for this.
#[cfg(windows)]
fn keep_layers_out() -> bool {
    let free = LAYERS.iter().all(|(name, value)| env::var_os(name).is_none_or(|v| v == *value));
    if free {
        for (name, value) in LAYERS {
            // SAFETY: always safe on Windows.
            unsafe { env::set_var(name, value) };
        }
    }
    free
}

#[cfg(windows)]
fn let_layers_in() {
    for (name, _) in LAYERS {
        // SAFETY: always safe on Windows.
        unsafe { env::remove_var(name) };
    }
}

/// Settings for a window that uses one of `backends`, or any there is.
fn options(viewport: ViewportBuilder, backends: Option<Backends>) -> eframe::NativeOptions {
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    if let WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        if let Some(backends) = backends {
            setup.instance_descriptor.backends = backends;
        }
        let describe = Arc::clone(&setup.device_descriptor);
        setup.device_descriptor = Arc::new(move |adapter| DeviceDescriptor {
            memory_hints: MemoryHints::MemoryUsage,
            ..describe(adapter)
        });
    }
    options
}

/// Takes note when the connection behind a new window is lost.
fn watch(cc: &eframe::CreationContext, loss: &Loss) {
    let Some(state) = &cc.wgpu_render_state else {
        return;
    };
    let (loss, ctx) = (loss.clone(), cc.egui_ctx.clone());
    state.device.set_device_lost_callback(move |kind, reason| {
        // Closing the window ends the connection too.
        if kind == DeviceLostReason::Destroyed {
            return;
        }
        loss.0.lock().unwrap().get_or_insert(reason);
        ctx.request_repaint_of(ViewportId::ROOT);
    });
}

/// The renderer panics if the connection is lost halfway through a frame,
/// sometimes before it reports the loss. Those are caught, and all others end
/// the program as usual.
fn stop_on_other_panics(loss: Loss) {
    let ui_thread = thread::current().id();
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let in_renderer = info.location().is_some_and(|at| at.file().contains("wgpu"));
        if thread::current().id() != ui_thread || !(in_renderer || loss.happened()) {
            report(info);
            std::process::abort();
        }
        let text = info.payload_as_str().unwrap_or("unknown error");
        loss.0.lock().unwrap().get_or_insert(text.to_owned());
    }));
}

/// One window of the app, which outlives it.
struct Window {
    app: Rc<RefCell<Option<App>>>,
    /// Where to open the next one.
    place: Rc<RefCell<ViewportBuilder>>,
    loss: Loss,
    /// Set once the user closes it.
    closed: Rc<Cell<bool>>,
}

impl Window {
    fn remember_place(&self, ctx: &Context) {
        let mut place = self.place.borrow_mut();
        ctx.input(|i| {
            let info = i.viewport();
            if info.minimized == Some(true) {
                return;
            }
            let maximized = info.maximized == Some(true);
            place.maximized = Some(maximized);
            if let (Some(outer), Some(inner), false) = (info.outer_rect, info.inner_rect, maximized)
            {
                place.position = Some(outer.min);
                place.inner_size = Some(inner.size());
            }
        });
    }
}

impl eframe::App for Window {
    fn raw_input_hook(&mut self, _: &Context, input: &mut RawInput) {
        // A loss can go unnoticed until something happens, such as the user
        // closing the window. It must not come back then.
        let root = input.viewports.get(&ViewportId::ROOT);
        if root.is_some_and(|root| root.close_requested()) {
            self.closed.set(true);
        }
        if self.loss.happened() {
            input.viewports.entry(ViewportId::ROOT).or_default().events.push(ViewportEvent::Close);
        }
    }

    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        if let Some(app) = &mut *self.app.borrow_mut()
            && !self.loss.happened()
        {
            app.background(ctx);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        if let Some(app) = &mut *self.app.borrow_mut()
            && !self.loss.happened()
        {
            self.remember_place(ui.ctx());
            app.show(ui);
        }
    }

    fn on_exit(&mut self) {
        if !self.loss.happened() {
            self.closed.set(true);
        }
        if let Some(app) = &mut *self.app.borrow_mut()
            && self.closed.get()
        {
            app.close();
        }
    }

    fn output_hook(&mut self, _: &Context, output: &mut FullOutput) {
        // Nothing can be drawn anymore, and trying to would panic.
        if self.loss.happened() {
            output.shapes.clear();
        }
    }
}
