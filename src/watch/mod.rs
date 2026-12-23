//! Live updates, from what the system reports about changed files.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::collections::HashMap;
use std::io;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
pub(crate) use linux::Folders;
#[cfg(target_os = "linux")]
use linux::{Reader, Stop};
#[cfg(target_os = "macos")]
use macos::{Reader, Stop};
#[cfg(windows)]
use windows::{Reader, Stop};

use crate::scan::{Pass, Shared};

/// Here one request covers everything in a folder.
#[cfg(not(target_os = "linux"))]
#[derive(Default)]
pub(crate) struct Folders(());

#[cfg(not(target_os = "linux"))]
impl Folders {
    pub fn about_to_read(&self, _: &Shared, _: &crate::sys::RawPath) {}
}

/// Paths relative to the root, and whether a folder was just put there.
type Changes = HashMap<String, bool>;

/// Changes are grouped for this long, since one save causes several.
const GROUP: Duration = Duration::from_millis(250);

/// Watches a folder until dropped.
pub struct Watcher {
    stop: Stop,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    pub(crate) fn start(shared: &Arc<Shared>) -> io::Result<Self> {
        let (mut reader, stop) = Reader::open(shared)?;
        let thread = {
            let shared = Arc::downgrade(shared);
            let (started, result) = mpsc::channel();
            let thread = thread::Builder::new().name("watch".into()).spawn(move || {
                // Windows cancels requests when the thread that made them ends,
                // so all of them have to come from this one.
                let request = reader.request();
                let is_watching = request.is_ok();
                let _ = started.send(request);
                if is_watching {
                    watch(reader, &shared);
                }
            })?;
            // Changes are recorded from here on.
            result.recv().map_err(io::Error::other)??;
            thread
        };
        Ok(Self { stop, thread: Some(thread) })
    }

    /// False once watching ended because of an error.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|thread| !thread.is_finished())
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.signal();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn watch(mut reader: Reader, shared: &Weak<Shared>) {
    let mut changed = Changes::new();
    let mut first_change = Instant::now();
    // A folder may be listed just before a change and stored just after it, so
    // changes seen during a full pass are applied once more at its end.
    let mut replay = Changes::new();

    loop {
        let timeout = if !changed.is_empty() {
            Some(GROUP.saturating_sub(first_change.elapsed()))
        } else if !replay.is_empty() {
            Some(GROUP)
        } else {
            None
        };
        let signal = reader.wait(timeout);
        let Some(shared) = shared.upgrade() else {
            return;
        };
        match signal {
            Signal::Stop => return,
            Signal::Changes => {
                if changed.is_empty() {
                    first_change = Instant::now();
                }
                let result = reader.collect(&mut changed).and_then(|complete| {
                    if !complete {
                        shared.missed_changes.store(true, Ordering::Relaxed);
                        shared.log("Too many changes at once, some were missed".into());
                    }
                    reader.request()
                });
                if let Err(error) = result {
                    shared.log(format!("Live updates stopped: {error}"));
                    return;
                }
            }
            Signal::Timeout => {}
        }
        if !changed.is_empty() && first_change.elapsed() >= GROUP {
            let scanning = shared.is_running(Pass::Full);
            for (path, is_new) in changed.drain() {
                shared.refresh_path(&path, is_new);
                if scanning {
                    *replay.entry(path).or_default() |= is_new;
                }
            }
        }
        if !replay.is_empty() && !shared.is_running(Pass::Full) {
            for (path, is_new) in replay.drain() {
                shared.refresh_path(&path, is_new);
            }
        }
    }
}

enum Signal {
    Stop,
    Changes,
    Timeout,
}
