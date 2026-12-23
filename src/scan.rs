//! Parallel directory scanner.
//!
//! Worker threads share stacks of directories and merge each listing into the
//! tree. Directory listings already carry sizes, times and attributes, so files
//! are only opened for rare cases (hard links during a refresh, streams).

use std::collections::{HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_LIST_DIRECTORY,
};

use crate::drives::{self, Space};
use crate::elevated::{self, Helper, Launch};
use crate::tree::{Entry, Listing, NodeId, ROOT, Tree, flags, same_name};
use crate::watch::Watcher;
use crate::win::{self, DirBuffer, FileInfo};

const MAX_THREADS: usize = 16;
const MAX_LOG: usize = 5000;
/// Set in reparse tags that point somewhere else (junctions, symlinks), as
/// opposed to tags on real content such as OneDrive folders.
const NAME_SURROGATE: u32 = 0x2000_0000;

/// Why a directory is being read. Lower values are served first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    /// Refresh of one folder the user is looking at.
    Folder = 0,
    /// Folders that appeared on disk.
    Live = 1,
    /// The whole root.
    Full = 2,
    /// Folders that need administrator rights, read by a helper process.
    Closed = 3,
}

const PASSES: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub threads: Option<usize>,
    pub streams: bool,
    pub watch: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { threads: None, streams: false, watch: true }
    }
}

pub struct LogEntry {
    pub time: SystemTime,
    pub text: String,
}

type Notify = Box<dyn Fn() + Send>;

struct Job {
    node: NodeId,
    path: Vec<u16>,
    pass: Pass,
    generation: u64,
}

#[derive(Default)]
struct Queue {
    jobs: [Vec<Job>; PASSES],
    /// Directories queued or being read, per pass. A pass ends at zero.
    pending: [usize; PASSES],
    /// Bumped when a pass is stopped, so running jobs know to give up.
    generation: [u64; PASSES],
    shutdown: bool,
}

pub(crate) struct Shared {
    pub(crate) tree: Mutex<Tree>,
    pub(crate) root: Vec<u16>,
    queue: Mutex<Queue>,
    wake: Condvar,
    /// Hard links seen so far. `None` where file ids are not reliable.
    seen_files: Option<SeenFiles>,
    /// Directories read by another pass during the current full pass.
    refreshed: Mutex<HashSet<NodeId>>,
    /// Cluster size, when streams have to be scanned.
    stream_cluster: Option<u64>,
    log: Mutex<VecDeque<LogEntry>>,
    log_total: AtomicU64,
    timing: Mutex<(Instant, Option<Duration>)>,
    /// Called after live changes and at the end of a pass.
    notify: Mutex<Option<Notify>>,
    /// Set by the watcher when Windows dropped change notifications.
    pub(crate) missed_changes: AtomicBool,
}

/// A scanned folder that can be refreshed and kept up to date. Dropping it
/// stops all work.
pub struct Scan {
    shared: Arc<Shared>,
    /// Folder on disk, or snapshot file.
    pub path: PathBuf,
    pub is_snapshot: bool,
    /// Present when the root is a whole drive.
    space: Mutex<Option<Space>>,
    remote: bool,
    watcher: Option<Watcher>,
}

impl Scan {
    pub fn start(root: &Path, options: Options) -> io::Result<Self> {
        let root = std::path::absolute(root)?;
        let path = win::extended_path(&root);
        // Report a bad root to the caller instead of showing an empty tree.
        win::open(&path, FILE_LIST_DIRECTORY, 0)?;

        let volume = drives::volume(&root);
        let cluster =
            volume.as_ref().filter(|v| options.streams && v.has_streams).map(|v| v.cluster);
        let ntfs = volume.is_some_and(|v| v.is_ntfs);
        let shared = Arc::new(Shared::new(Tree::new(&root.to_string_lossy()), path, ntfs, cluster));

        let threads = options.threads.unwrap_or_else(|| {
            thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, MAX_THREADS)
        });
        for _ in 0..threads.max(1) {
            let shared = Arc::clone(&shared);
            thread::Builder::new().name("scan".into()).spawn(move || worker(&shared))?;
        }
        // Watch first, so that nothing changes unseen between both steps.
        let watcher = if options.watch {
            Watcher::start(&shared)
                .inspect_err(|e| shared.log(format!("Live updates are not available: {e}")))
                .ok()
        } else {
            None
        };
        let scan = Self {
            shared,
            space: Mutex::new(drives::is_root(&root).then(|| drives::space(&root)).flatten()),
            remote: drives::is_remote(&root),
            path: root,
            is_snapshot: false,
            watcher,
        };
        scan.rescan();
        Ok(scan)
    }

    /// Wraps a tree loaded from a file.
    pub fn from_snapshot(tree: Tree, path: PathBuf, space: Option<Space>) -> Self {
        let shared = Shared::new(tree, vec![0], false, None);
        shared.timing.lock().unwrap().1 = Some(Duration::ZERO);
        Self {
            shared: Arc::new(shared),
            path,
            is_snapshot: true,
            space: Mutex::new(space),
            remote: true,
            watcher: None,
        }
    }

    /// Sets a function to call when there is something new to show. It may be
    /// called with internal locks held, so it must not use the scan.
    pub fn on_change(&self, notify: impl Fn() + Send + 'static) {
        *self.shared.notify.lock().unwrap() = Some(Box::new(notify));
    }

    pub fn tree(&self) -> MutexGuard<'_, Tree> {
        self.shared.tree.lock().unwrap()
    }

    /// Reads everything again, keeping tags. Does nothing for a snapshot.
    pub fn rescan(&self) {
        if self.is_snapshot {
            return;
        }
        self.stop(Pass::Closed);
        self.stop(Pass::Full);
        if let Some(seen) = &self.shared.seen_files {
            seen.clear();
        }
        self.shared.refreshed.lock().unwrap().clear();
        self.shared.missed_changes.store(false, Ordering::Relaxed);
        *self.shared.timing.lock().unwrap() = (Instant::now(), None);
        self.shared.push(ROOT, self.shared.root.clone(), Pass::Full);
    }

    /// Reads one folder again, ahead of any other work.
    pub fn rescan_folder(&self, id: NodeId) {
        if self.is_snapshot {
            return;
        }
        self.stop(Pass::Folder);
        let path = win::extended_path(Path::new(&self.tree().path(id)));
        self.shared.push(id, path, Pass::Folder);
    }

    pub fn stop(&self, pass: Pass) {
        let generation = self.shared.queue.lock().unwrap().generation[pass as usize];
        self.shared.stop(pass, generation);
    }

    pub fn is_running(&self, pass: Pass) -> bool {
        self.shared.is_running(pass)
    }

    pub fn is_watching(&self) -> bool {
        self.watcher.as_ref().is_some_and(Watcher::is_running)
    }

    /// Changes were lost, so only a new scan can bring the view up to date.
    pub fn missed_changes(&self) -> bool {
        self.shared.missed_changes.load(Ordering::Relaxed)
    }

    /// Duration of the current or last full pass.
    pub fn elapsed(&self) -> Duration {
        let (started, finished) = *self.shared.timing.lock().unwrap();
        finished.unwrap_or_else(|| started.elapsed())
    }

    /// Number of folders that could not be read, usually for lack of rights.
    pub fn unreadable(&self) -> u64 {
        self.tree().unreadable() as u64
    }

    /// Whether a helper with more rights could read what is missing.
    pub fn can_read_closed(&self) -> bool {
        // Over a network, administrator rights on this computer do not help.
        !self.is_snapshot && !self.remote && self.unreadable() > 0
    }

    /// Reads the folders that could not be read, and everything in them, through
    /// a helper process. Does nothing during a full pass.
    pub fn read_closed(&self, launch: Launch) {
        if !self.can_read_closed() || self.is_running(Pass::Full) || self.is_running(Pass::Closed) {
            return;
        }
        let folders: Vec<(NodeId, Vec<u16>)> = {
            let tree = self.tree();
            let path = |id| win::extended_path(Path::new(&tree.path(id)));
            tree.unreadable_folders().into_iter().map(|id| (id, path(id))).collect()
        };
        let generation = self.shared.queue.lock().unwrap().generation[Pass::Closed as usize];
        for (id, path) in folders {
            self.shared.push(id, path, Pass::Closed);
        }
        let shared = Arc::clone(&self.shared);
        let thread = thread::Builder::new()
            .name("closed folders".into())
            .spawn(move || read_closed(&shared, launch, generation));
        if let Err(error) = thread {
            self.shared.log(format!("Cannot read closed folders: {error}"));
            self.stop(Pass::Closed);
        }
    }

    pub fn space(&self) -> Option<Space> {
        *self.space.lock().unwrap()
    }

    /// Updates the free space of a local drive. Network drives could block.
    pub fn refresh_space(&self) {
        if !self.remote
            && self.space().is_some()
            && let Some(space) = drives::space(&self.path)
        {
            *self.space.lock().unwrap() = Some(space);
        }
    }

    pub fn log(&self) -> MutexGuard<'_, VecDeque<LogEntry>> {
        self.shared.log.lock().unwrap()
    }

    /// Number of entries ever logged.
    pub fn log_total(&self) -> u64 {
        self.shared.log_total.load(Ordering::Relaxed)
    }

    /// Waits for the full pass to end.
    pub fn wait(&self) {
        let mut queue = self.shared.queue.lock().unwrap();
        while queue.pending[Pass::Full as usize] > 0 {
            queue = self.shared.wake.wait(queue).unwrap();
        }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.watcher = None;
        // Taken under the lock so a worker about to wait cannot miss it.
        self.shared.queue.lock().unwrap().shutdown = true;
        self.shared.wake.notify_all();
    }
}

impl Shared {
    fn new(tree: Tree, root: Vec<u16>, hard_links: bool, stream_cluster: Option<u64>) -> Self {
        Self {
            tree: Mutex::new(tree),
            root,
            queue: Mutex::default(),
            wake: Condvar::new(),
            seen_files: hard_links.then(SeenFiles::default),
            refreshed: Mutex::default(),
            stream_cluster,
            log: Mutex::default(),
            log_total: AtomicU64::new(0),
            timing: Mutex::new((Instant::now(), None)),
            missed_changes: AtomicBool::new(false),
            notify: Mutex::default(),
        }
    }

    pub(crate) fn log(&self, text: String) {
        let mut log = self.log.lock().unwrap();
        if log.len() == MAX_LOG {
            log.pop_front();
        }
        log.push_back(LogEntry { time: SystemTime::now(), text });
        self.log_total.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn is_running(&self, pass: Pass) -> bool {
        self.queue.lock().unwrap().pending[pass as usize] > 0
    }

    pub(crate) fn push(&self, node: NodeId, path: Vec<u16>, pass: Pass) {
        let mut queue = self.queue.lock().unwrap();
        let generation = queue.generation[pass as usize];
        queue.pending[pass as usize] += 1;
        queue.jobs[pass as usize].push(Job { node, path, pass, generation });
        self.wake.notify_all();
    }

    /// Ends a pass, unless that already happened.
    fn stop(&self, pass: Pass, generation: u64) {
        let mut queue = self.queue.lock().unwrap();
        let i = pass as usize;
        if queue.pending[i] > 0 && queue.generation[i] == generation {
            let left = std::mem::take(&mut queue.jobs[i]);
            if pass == Pass::Closed {
                self.keep_closed(left.iter().map(|job| job.node));
            }
            queue.pending[i] = 0;
            queue.generation[i] += 1;
            self.finish(&queue, pass);
        }
    }

    /// Marks folders that the helper did not get to, so they can be read later.
    fn keep_closed(&self, folders: impl Iterator<Item = NodeId>) {
        let mut tree = self.tree.lock().unwrap();
        folders.for_each(|id| tree.set_unreadable(id, true));
    }

    /// Next folder for the helper. `None` once the pass is over.
    fn next_closed(&self, generation: u64) -> Option<Job> {
        let mut queue = self.queue.lock().unwrap();
        let i = Pass::Closed as usize;
        let is_current = !queue.shutdown && queue.generation[i] == generation;
        is_current.then(|| queue.jobs[i].pop()).flatten()
    }

    fn next_job(&self) -> Option<Job> {
        let mut queue = self.queue.lock().unwrap();
        loop {
            if queue.shutdown {
                return None;
            }
            // The threads here cannot read closed folders.
            let readable = &mut queue.jobs[..Pass::Closed as usize];
            if let Some(job) = readable.iter_mut().find_map(Vec::pop) {
                return Some(job);
            }
            queue = self.wake.wait(queue).unwrap();
        }
    }

    fn is_current(&self, job: &Job) -> bool {
        let queue = self.queue.lock().unwrap();
        !queue.shutdown && queue.generation[job.pass as usize] == job.generation
    }

    /// Queues the subfolders of a finished job.
    fn complete(&self, job: &Job, subdirs: impl ExactSizeIterator<Item = (NodeId, Vec<u16>)>) {
        let mut queue = self.queue.lock().unwrap();
        let i = job.pass as usize;
        if queue.generation[i] != job.generation {
            if job.pass == Pass::Closed {
                self.keep_closed(subdirs.map(|(node, _)| node));
            }
            return;
        }
        let added = subdirs.len();
        queue.pending[i] += added;
        queue.pending[i] -= 1;
        let (pass, generation) = (job.pass, job.generation);
        queue.jobs[i].extend(subdirs.map(|(node, path)| Job { node, path, pass, generation }));
        if queue.pending[i] == 0 {
            self.finish(&queue, pass);
        } else {
            drop(queue);
            // This thread takes one of the new jobs itself.
            for _ in 1..added.min(MAX_THREADS) {
                self.wake.notify_one();
            }
        }
    }

    /// Called with the queue locked. Other locks may be taken after it, never before.
    fn finish(&self, _queue: &Queue, pass: Pass) {
        if pass == Pass::Full {
            self.tree.lock().unwrap().shrink_to_fit();
            let mut timing = self.timing.lock().unwrap();
            timing.1 = Some(timing.0.elapsed());
        }
        self.wake.notify_all();
        self.changed();
    }

    fn changed(&self) {
        if let Some(notify) = &*self.notify.lock().unwrap() {
            notify();
        }
    }

    /// Whether a file's data is already counted through another hard link.
    fn is_duplicate(&self, info: &FileInfo, pass: Pass, path: impl FnOnce() -> Vec<u16>) -> bool {
        let Some(seen) = &self.seen_files else {
            return false;
        };
        if seen.insert(info.file_id) {
            return false;
        }
        // Later on, the file itself may be the one already seen. Closed folders
        // are read for the first time, and `stat` would fail on their files.
        matches!(pass, Pass::Full | Pass::Closed)
            || matches!(win::stat(&path()), Ok(Some((_, links))) if links > 1)
    }

    /// Builds the entry for a listed or changed item. Also returns whether its
    /// contents should be read.
    fn entry(&self, info: &FileInfo) -> (Entry, bool) {
        let is_dir = info.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        let is_link = info.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            && info.reparse_tag & NAME_SURROGATE != 0;
        // Listing a cloud-only folder would make the provider download it.
        let cloud_only = info.attributes & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0;
        let mut entry = Entry {
            created: info.created,
            modified: info.modified,
            accessed: info.accessed,
            attributes: info.attributes as u16,
            ..Default::default()
        };
        if is_link {
            entry.flags |= flags::LINK;
        }
        if is_dir {
            entry.flags |= flags::DIR;
        } else {
            entry.logical = info.logical;
            entry.on_disk = info.on_disk;
        }
        (entry, is_dir && !is_link && !cloud_only)
    }

    fn list_streams(
        &self,
        path: &[u16],
        name: &str,
        info: &FileInfo,
        mut each: impl FnMut(String, Entry),
    ) {
        const ELSEWHERE: u32 = FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        let Some(cluster) = self.stream_cluster else {
            return;
        };
        if info.attributes & ELSEWHERE != 0 {
            return;
        }
        for (stream, size) in win::streams(path) {
            let entry = Entry {
                logical: size,
                on_disk: size.next_multiple_of(cluster),
                created: info.created,
                modified: info.modified,
                accessed: info.accessed,
                attributes: info.attributes as u16,
                flags: flags::STREAM,
            };
            each(format!("{name}:{stream}"), entry);
        }
    }

    /// Brings one path up to date after a change notification.
    pub(crate) fn refresh_path(&self, relative: &str) {
        let path = win::join(&self.root, &relative.encode_utf16().collect::<Vec<_>>());
        let Ok(found) = win::stat(&path) else {
            // Locked by the system. A later change will report it again.
            return;
        };
        let Some((info, links)) = found else {
            let mut tree = self.tree.lock().unwrap();
            if let Some(id) = tree.find(relative) {
                if let Some(parent) = tree.node(id).parent() {
                    tree.blink(parent);
                }
                remove_streams(&mut tree, id);
                tree.remove(id);
                drop(tree);
                self.changed();
            }
            return;
        };

        let (entry, descend) = self.entry(&info);
        let (dir, name) = relative.rsplit_once('\\').unwrap_or(("", relative));
        let mut streams = Vec::new();
        if entry.flags & flags::DIR == 0 {
            self.list_streams(&path, name, &info, |name, entry| streams.push((name, entry)));
        }

        let mut tree = self.tree.lock().unwrap();
        let parent = find_or_create(&mut tree, dir);
        let is_dir = entry.flags & flags::DIR != 0;
        let known = tree.find_child(parent, name);
        let id = match known {
            Some(id) if tree.node(id).is_dir() == is_dir => {
                if is_dir {
                    // Its contents report their own changes.
                    return;
                }
                let mut entry = entry;
                if links > 1 {
                    entry.flags |= tree.node(id).flags & flags::HARD_LINK_DUPLICATE;
                }
                let before = tree.revision;
                tree.update(id, &entry);
                if tree.revision == before && streams.is_empty() {
                    return;
                }
                id
            }
            _ => {
                if let Some(id) = known {
                    tree.remove(id);
                }
                let mut entry = entry;
                if !is_dir
                    && let Some(seen) = &self.seen_files
                    && !seen.insert(info.file_id)
                    && links > 1
                {
                    entry.flags |= flags::HARD_LINK_DUPLICATE;
                }
                tree.insert(parent, name, &entry)
            }
        };
        for (name, entry) in streams {
            match tree.find_child(parent, &name) {
                Some(id) => tree.update(id, &entry),
                None => drop(tree.insert(parent, &name, &entry)),
            }
        }
        tree.blink(id);
        drop(tree);
        self.changed();
        if descend {
            self.push(id, path, Pass::Live);
        }
    }
}

/// Finds a folder by relative path, adding any part not scanned yet.
fn find_or_create(tree: &mut Tree, relative: &str) -> NodeId {
    let mut dir = ROOT;
    for name in relative.split('\\').filter(|part| !part.is_empty()) {
        dir = match tree.find_child(dir, name) {
            Some(id) => id,
            None => {
                let entry = Entry { flags: flags::DIR, ..Default::default() };
                tree.insert(dir, name, &entry)
            }
        };
    }
    dir
}

fn remove_streams(tree: &mut Tree, file: NodeId) {
    let Some(parent) = tree.node(file).parent() else {
        return;
    };
    let name = tree.name(file);
    let streams: Vec<_> = tree
        .children(parent)
        .filter(|&id| tree.node(id).flags & flags::STREAM != 0)
        .filter(|&id| tree.name(id).split(':').next().is_some_and(|n| same_name(n, name)))
        .collect();
    for id in streams {
        tree.remove(id);
    }
}

fn worker(shared: &Shared) {
    let mut buffer = DirBuffer::default();
    let mut listing = Listing::default();
    let mut subdirs: Vec<(usize, Vec<u16>)> = Vec::new();
    let mut ids = Vec::new();

    while let Some(job) = shared.next_job() {
        if job.pass != Pass::Full {
            shared.refreshed.lock().unwrap().insert(job.node);
        } else if shared.refreshed.lock().unwrap().contains(&job.node) {
            // Just read by another pass, so only its subfolders are left.
            let children = known_subdirs(&shared.tree.lock().unwrap(), &job);
            shared.complete(&job, children.into_iter());
            continue;
        }

        listing.clear();
        subdirs.clear();
        let mut count = 0u32;
        let mut stopped = false;
        let result = win::read_dir(&job.path, &mut buffer, |name, info| {
            count += 1;
            if count.is_multiple_of(1024) && !shared.is_current(&job) {
                stopped = true;
                return false;
            }
            add_entry(shared, &job, name, info, &mut listing, &mut subdirs);
            true
        });

        store(shared, &job, result, stopped, &listing, &mut subdirs, &mut ids);
    }
}

/// Puts what was read of a folder in the tree, and queues its subfolders.
fn store(
    shared: &Shared,
    job: &Job,
    result: io::Result<()>,
    stopped: bool,
    listing: &Listing,
    subdirs: &mut Vec<(usize, Vec<u16>)>,
    ids: &mut Vec<NodeId>,
) {
    {
        let mut tree = shared.tree.lock().unwrap();
        // A directory can fail halfway through; keep whatever was read.
        let complete = result.is_ok() && !stopped;
        tree.merge(job.node, listing, complete, job.pass != Pass::Full, ids);
        tree.set_unreadable(job.node, result.is_err());
    }
    if let Err(error) = result {
        shared.log(format!("Cannot read {}: {error}", display(&job.path)));
    }
    if ids.is_empty() {
        // Empty, or the folder was removed meanwhile.
        subdirs.clear();
    }
    shared.complete(job, subdirs.drain(..).map(|(i, path)| (ids[i], path)));
}

/// Serves the closed folders from one helper process.
fn read_closed(shared: &Shared, launch: Launch, generation: u64) {
    if let Err(error) = try_read_closed(shared, launch, generation) {
        // The user knows about a prompt they refused.
        if !elevated::is_refusal(&error) {
            shared.log(format!("Reading closed folders as administrator failed: {error}"));
        }
        shared.stop(Pass::Closed, generation);
    }
}

fn try_read_closed(shared: &Shared, launch: Launch, generation: u64) -> io::Result<()> {
    let mut helper = Helper::start(launch)?;
    let mut listing = Listing::default();
    let mut subdirs = Vec::new();
    let mut ids = Vec::new();
    while let Some(job) = shared.next_closed(generation) {
        listing.clear();
        subdirs.clear();
        let result = helper.read_dir(&job.path, |name, info| {
            add_entry(shared, &job, name, info, &mut listing, &mut subdirs);
        })?;
        if shared.is_current(&job) {
            store(shared, &job, result, false, &listing, &mut subdirs, &mut ids);
        }
    }
    Ok(())
}

fn add_entry(
    shared: &Shared,
    job: &Job,
    name: &[u16],
    info: &FileInfo,
    listing: &mut Listing,
    subdirs: &mut Vec<(usize, Vec<u16>)>,
) {
    let path = || win::join(&job.path, name);
    let (mut entry, descend) = shared.entry(info);
    if descend {
        subdirs.push((listing.len(), path()));
    }
    let is_file = entry.flags & flags::DIR == 0;
    if is_file && shared.is_duplicate(info, job.pass, path) {
        entry.flags |= flags::HARD_LINK_DUPLICATE;
    }
    listing.push(decode(name), entry);
    if is_file && shared.stream_cluster.is_some() {
        let text: String = decode(name).collect();
        shared.list_streams(&path(), &text, info, |name, entry| listing.push(name.chars(), entry));
    }
}

fn known_subdirs(tree: &Tree, job: &Job) -> Vec<(NodeId, Vec<u16>)> {
    tree.children(job.node)
        .filter(|&id| tree.node(id).flags & (flags::DIR | flags::LINK) == flags::DIR)
        .map(|id| {
            let name: Vec<u16> = tree.name(id).encode_utf16().collect();
            (id, win::join(&job.path, &name))
        })
        .collect()
}

fn decode(name: &[u16]) -> impl Iterator<Item = char> + '_ {
    char::decode_utf16(name.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
}

fn display(path: &[u16]) -> String {
    let path = win::until_nul(path);
    match path.strip_prefix(r"\\?\") {
        Some(rest) => rest.strip_prefix(r"UNC\").map_or(rest.to_owned(), |r| format!(r"\\{r}")),
        None => path,
    }
}

/// Files seen so far. An id is a position in the file table of the volume and a
/// number that changes whenever that position gets a new file. Positions are
/// used without big gaps, so a plain table is far smaller than a set.
struct SeenFiles {
    pages: Vec<OnceLock<Box<[AtomicU16]>>>,
    /// Ids that do not fit in the table. None are known to exist.
    others: Mutex<HashSet<u64>>,
}

impl Default for SeenFiles {
    fn default() -> Self {
        let pages = (0..Self::PAGES).map(|_| OnceLock::new()).collect();
        Self { pages, others: Mutex::default() }
    }
}

impl SeenFiles {
    const PAGE: usize = 1 << 16;
    /// Enough for the 2^32 files that NTFS allows.
    const PAGES: usize = 1 << 16;

    /// Returns false if the file was already there.
    fn insert(&self, id: u64) -> bool {
        let position = (id & 0xFFFF_FFFF_FFFF) as usize;
        let number = (id >> 48) as u16;
        // Zero stands for a position not seen yet.
        let page = self.pages.get(position / Self::PAGE).filter(|_| number != 0);
        let Some(page) = page else {
            return self.others.lock().unwrap().insert(id);
        };
        let page = page.get_or_init(|| (0..Self::PAGE).map(|_| AtomicU16::new(0)).collect());
        page[position % Self::PAGE].swap(number, Ordering::Relaxed) != number
    }

    fn clear(&self) {
        for number in self.pages.iter().filter_map(OnceLock::get).flatten() {
            number.store(0, Ordering::Relaxed);
        }
        self.others.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_seen_once() {
        let seen = SeenFiles::default();
        let id = |number: u64, position: u64| number << 48 | position;
        // The last two do not fit in the table.
        for id in [id(1, 0), id(3, 70_000), id(9, u32::MAX as u64), id(0, 5), id(2, 1 << 40)] {
            assert!(seen.insert(id));
            assert!(!seen.insert(id));
        }
        // Another file took the place of a deleted one.
        assert!(seen.insert(id(4, 70_000)));
        seen.clear();
        assert!(seen.insert(id(1, 0)) && seen.insert(id(0, 5)));
    }
}
