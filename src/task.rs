use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use eframe::egui::Context;

/// Work on its own thread that wakes the UI when it finishes.
pub struct Task<T>(Receiver<T>);

impl<T: Send + 'static> Task<T> {
    pub fn new(ctx: &Context, work: impl FnOnce() -> T + Send + 'static) -> Self {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            // Fails only if the result is no longer wanted.
            let _ = sender.send(work());
            ctx.request_repaint();
        });
        Self(receiver)
    }

    #[cfg(windows)]
    pub fn from_receiver(receiver: Receiver<T>) -> Self {
        Self(receiver)
    }
}

/// Takes the result of a finished task out of its slot.
pub fn poll<T>(slot: &mut Option<Task<T>>) -> Option<T> {
    match slot.as_ref()?.0.try_recv() {
        Ok(value) => {
            *slot = None;
            Some(value)
        }
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => {
            *slot = None;
            None
        }
    }
}
