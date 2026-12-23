//! Changes from inotify, which has to be asked for every folder on its own.
//! The scanner does that right before it reads one, so nothing is missed.

use std::collections::HashMap;
use std::io::{self, PipeReader, PipeWriter};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;

use super::{Changes, Signal};
use crate::scan::Shared;

const BUFFER_BYTES: usize = 64 * 1024;

/// The folders being watched. Does nothing until there is a reader.
#[derive(Default)]
pub(crate) struct Folders(OnceLock<Arc<Watched>>);

struct Watched {
    inotify: OwnedFd,
    /// Path relative to the root, for each number given by inotify.
    paths: Mutex<HashMap<i32, Box<str>>>,
    limit_reached: AtomicBool,
}

impl Folders {
    pub fn about_to_read(&self, shared: &Shared, path: &Path) {
        // Names that are not valid text could not be found again in the tree.
        let relative = path.strip_prefix(&shared.root).ok().and_then(Path::to_str);
        let (Some(watched), Some(relative)) = (self.0.get(), relative) else {
            return;
        };
        let wanted = WatchFlags::CREATE
            | WatchFlags::DELETE
            | WatchFlags::MOVED_FROM
            | WatchFlags::MOVED_TO
            | WatchFlags::MODIFY
            | WatchFlags::ATTRIB
            | WatchFlags::ONLYDIR
            | WatchFlags::EXCL_UNLINK;
        // Locked first, so that the reader knows the number of every change.
        let mut paths = watched.paths.lock().unwrap();
        match inotify::add_watch(&watched.inotify, path, wanted) {
            // A folder that was moved keeps its number, and gets its new path.
            Ok(number) => drop(paths.insert(number, relative.into())),
            Err(Errno::NOSPC) if !watched.limit_reached.swap(true, Ordering::Relaxed) => {
                shared.log(
                    "Live updates only cover some folders: the system limit is reached \
                     (fs.inotify.max_user_watches)"
                        .into(),
                );
            }
            // Gone, or closed to this user. Reading it will tell.
            Err(_) => {}
        }
    }
}

/// Ends the wait of a reader.
pub struct Stop(Mutex<Option<PipeWriter>>);

impl Stop {
    pub fn signal(&self) {
        // The other end notices that this one is closed.
        self.0.lock().unwrap().take();
    }
}

pub struct Reader {
    watched: Arc<Watched>,
    stop: PipeReader,
    buffer: Box<[MaybeUninit<u8>]>,
}

impl Reader {
    pub fn open(shared: &Shared) -> io::Result<(Self, Stop)> {
        let inotify = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        let watched = Arc::new(Watched {
            inotify,
            paths: Mutex::default(),
            limit_reached: AtomicBool::new(false),
        });
        let _ = shared.folders.0.set(Arc::clone(&watched));
        let (stop, end) = io::pipe()?;
        let buffer = vec![MaybeUninit::uninit(); BUFFER_BYTES].into_boxed_slice();
        Ok((Self { watched, stop, buffer }, Stop(Mutex::new(Some(end)))))
    }

    /// Changes keep coming without asking again.
    pub fn request(&mut self) -> io::Result<()> {
        Ok(())
    }

    pub fn wait(&self, timeout: Option<Duration>) -> Signal {
        let timeout = timeout.map(|time| Timespec {
            tv_sec: time.as_secs() as _,
            tv_nsec: time.subsec_nanos() as _,
        });
        let mut sources = [
            PollFd::new(&self.stop, PollFlags::IN),
            PollFd::new(&self.watched.inotify, PollFlags::IN),
        ];
        match poll(&mut sources, timeout.as_ref()) {
            Ok(0) | Err(Errno::INTR) => Signal::Timeout,
            Ok(_) if sources[0].revents().is_empty() => Signal::Changes,
            _ => Signal::Stop,
        }
    }

    /// Reads what there is. Returns false if changes were lost.
    pub fn collect(&mut self, changed: &mut Changes) -> io::Result<bool> {
        let mut complete = true;
        let mut events = inotify::Reader::new(&self.watched.inotify, &mut self.buffer);
        loop {
            let event = match events.next() {
                Ok(event) => event,
                Err(Errno::AGAIN) => return Ok(complete),
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            };
            let what = event.events();
            let mut paths = self.watched.paths.lock().unwrap();
            if what.contains(ReadFlags::QUEUE_OVERFLOW) {
                complete = false;
            } else if what.contains(ReadFlags::IGNORED) {
                paths.remove(&event.wd());
            } else if let Some(folder) = paths.get(&event.wd())
                && let Some(Ok(name)) = event.file_name().map(|name| name.to_str())
            {
                let path = match &**folder {
                    "" => name.to_owned(),
                    folder => format!("{folder}/{name}"),
                };
                let is_new = what.contains(ReadFlags::ISDIR)
                    && what.intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO);
                *changed.entry(path).or_default() |= is_new;
            }
        }
    }
}
