//! Changes from FSEvents, which covers everything in a folder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use notify::event::{CreateKind, EventKind, ModifyKind};
use notify::{Event, FsEventWatcher, RecursiveMode, Watcher};

use super::{Changes, Signal};
use crate::scan::Shared;

/// Where the files of the user are on the main drive. Changes may be reported
/// with or without this prefix.
const DATA: &str = "/System/Volumes/Data";

enum Message {
    Stop,
    Event(notify::Result<Event>),
}

/// Ends the wait of a reader.
pub struct Stop(Sender<Message>);

impl Stop {
    pub fn signal(&self) {
        let _ = self.0.send(Message::Stop);
    }
}

pub struct Reader {
    watcher: FsEventWatcher,
    /// Without links, as in the reported paths.
    root: PathBuf,
    messages: Receiver<Message>,
    /// Event that ended the last wait.
    next: Option<notify::Result<Event>>,
    is_watching: bool,
}

impl Reader {
    pub fn open(shared: &Shared) -> io::Result<(Self, Stop)> {
        let root = fs::canonicalize(&shared.root)?;
        let (sender, messages) = mpsc::channel();
        let events = sender.clone();
        let send = move |event| drop(events.send(Message::Event(event)));
        let watcher = FsEventWatcher::new(send, notify::Config::default()).map_err(other)?;
        let reader = Self { watcher, root, messages, next: None, is_watching: false };
        Ok((reader, Stop(sender)))
    }

    /// Changes keep coming after the first request.
    pub fn request(&mut self) -> io::Result<()> {
        if !self.is_watching {
            self.watcher.watch(&self.root, RecursiveMode::Recursive).map_err(other)?;
            self.is_watching = true;
        }
        Ok(())
    }

    pub fn wait(&mut self, timeout: Option<Duration>) -> Signal {
        let message = match timeout {
            Some(timeout) => self.messages.recv_timeout(timeout),
            None => self.messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match message {
            Ok(Message::Event(event)) => {
                self.next = Some(event);
                Signal::Changes
            }
            Err(RecvTimeoutError::Timeout) => Signal::Timeout,
            Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => Signal::Stop,
        }
    }

    /// Reads one event. Returns false if changes were lost.
    pub fn collect(&mut self, changed: &mut Changes) -> io::Result<bool> {
        let Some(event) = self.next.take() else {
            return Ok(true);
        };
        let event = event.map_err(other)?;
        if event.need_rescan() {
            return Ok(false);
        }
        // Only used for folders. The two ends of a move look the same.
        let is_new = matches!(
            event.kind,
            EventKind::Create(CreateKind::Folder) | EventKind::Modify(ModifyKind::Name(_))
        );
        for path in &event.paths {
            if let Some(relative) = self.relative(path) {
                *changed.entry(relative.to_owned()).or_default() |= is_new;
            }
        }
        Ok(true)
    }

    fn relative<'a>(&self, path: &'a Path) -> Option<&'a str> {
        let inside = path.strip_prefix(&self.root).ok()?;
        let inside = if self.root == Path::new("/") {
            path.strip_prefix(DATA).unwrap_or(inside)
        } else {
            inside
        };
        inside.to_str().filter(|path| !path.is_empty())
    }
}

fn other(error: notify::Error) -> io::Error {
    io::Error::other(error)
}
