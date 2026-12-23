//! Parallel directory scanner.
//!
//! Worker threads share a stack of directories. Each one reads a directory in
//! large batches with `GetFileInformationByHandleEx`, which returns names,
//! sizes and attributes together, so files themselves are never opened.

use std::collections::HashSet;
use std::ffi::c_void;
use std::hash::{BuildHasherDefault, Hasher};
use std::io;
use std::mem::offset_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_BOTH_DIR_INFO,
    FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileIdBothDirectoryInfo, GetFileInformationByHandleEx, OPEN_EXISTING,
};

use crate::drives;
use crate::tree::{Entry, Listing, NodeId, ROOT, Tree, flags};

/// Network redirectors reject larger directory buffers.
const BUFFER_BYTES: usize = 64 * 1024;
const MAX_THREADS: usize = 16;
/// Set in reparse tags that point somewhere else (junctions, symlinks), as
/// opposed to tags on real content such as OneDrive folders.
const NAME_SURROGATE: u32 = 0x2000_0000;

struct Job {
    node: NodeId,
    path: Vec<u16>,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    /// Directories queued or being read. The scan ends when this hits zero.
    pending: usize,
}

struct Shared {
    tree: Mutex<Tree>,
    queue: Mutex<Queue>,
    wake: Condvar,
    cancelled: AtomicBool,
    done: AtomicBool,
    unreadable: AtomicU64,
    /// `None` where file ids are not reliable enough to spot hard links.
    seen_files: Option<SeenFiles>,
    started: Instant,
    elapsed: Mutex<Option<Duration>>,
}

/// A running or finished scan. Dropping it stops the workers.
pub struct Scan {
    shared: Arc<Shared>,
}

impl Scan {
    pub fn start(root: &Path) -> io::Result<Self> {
        let threads = thread::available_parallelism()
            .map_or(4, |n| n.get())
            .clamp(2, MAX_THREADS);
        Self::with_threads(root, threads)
    }

    pub fn with_threads(root: &Path, threads: usize) -> io::Result<Self> {
        let root = std::path::absolute(root)?;
        let display = root.to_string_lossy().into_owned();
        let path = extended_path(&root);
        // Report a bad root to the caller instead of showing an empty tree.
        open_dir(&path)?;

        let shared = Arc::new(Shared {
            tree: Mutex::new(Tree::new(&display)),
            queue: Mutex::new(Queue {
                jobs: vec![Job { node: ROOT, path }],
                pending: 1,
            }),
            wake: Condvar::new(),
            cancelled: AtomicBool::new(false),
            done: AtomicBool::new(false),
            unreadable: AtomicU64::new(0),
            seen_files: drives::is_ntfs(&root).then(SeenFiles::default),
            started: Instant::now(),
            elapsed: Mutex::new(None),
        });

        for _ in 0..threads.max(1) {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("scan".into())
                .spawn(move || worker(&shared))?;
        }
        Ok(Self { shared })
    }

    pub fn tree(&self) -> MutexGuard<'_, Tree> {
        self.shared.tree.lock().unwrap()
    }

    pub fn is_done(&self) -> bool {
        self.shared.done.load(Ordering::Acquire)
    }

    pub fn elapsed(&self) -> Duration {
        let finished = *self.shared.elapsed.lock().unwrap();
        finished.unwrap_or_else(|| self.shared.started.elapsed())
    }

    /// Number of directories that could not be read, usually for lack of rights.
    pub fn unreadable(&self) -> u64 {
        self.shared.unreadable.load(Ordering::Relaxed)
    }

    pub fn wait(&self) {
        let mut queue = self.shared.queue.lock().unwrap();
        while !self.is_done() {
            queue = self.shared.wake.wait(queue).unwrap();
        }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        // Taken under the lock so a worker about to wait cannot miss it.
        let _queue = self.shared.queue.lock().unwrap();
        self.shared.cancelled.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}

fn worker(shared: &Shared) {
    let mut buffer = vec![0u64; BUFFER_BYTES / size_of::<u64>()];
    let mut listing = Listing::default();
    let mut subdirs: Vec<(u32, Vec<u16>)> = Vec::new();

    while let Some(job) = next_job(shared) {
        listing.clear();
        subdirs.clear();
        let result = read_dir(shared, &job.path, &mut buffer, &mut listing, &mut subdirs);

        // A directory can fail halfway through; keep whatever was read.
        let first = {
            let mut tree = shared.tree.lock().unwrap();
            if result.is_err() {
                tree.mark_unreadable(job.node);
            }
            tree.add_children(job.node, &listing)
        };
        if result.is_err() {
            shared.unreadable.fetch_add(1, Ordering::Relaxed);
        }

        let mut queue = shared.queue.lock().unwrap();
        queue.pending += subdirs.len();
        queue.pending -= 1;
        let added = subdirs.len();
        queue
            .jobs
            .extend(subdirs.drain(..).map(|(index, path)| Job {
                node: first + index,
                path,
            }));
        if queue.pending == 0 {
            // Lock order is always queue then tree.
            shared.tree.lock().unwrap().shrink_to_fit();
            *shared.elapsed.lock().unwrap() = Some(shared.started.elapsed());
            shared.done.store(true, Ordering::Release);
            shared.wake.notify_all();
        } else {
            drop(queue);
            // This thread takes one of the new jobs itself.
            for _ in 1..added.min(MAX_THREADS) {
                shared.wake.notify_one();
            }
        }
    }
}

fn next_job(shared: &Shared) -> Option<Job> {
    let mut queue = shared.queue.lock().unwrap();
    loop {
        if shared.cancelled.load(Ordering::Relaxed) || queue.pending == 0 {
            return None;
        }
        if let Some(job) = queue.jobs.pop() {
            return Some(job);
        }
        queue = shared.wake.wait(queue).unwrap();
    }
}

fn read_dir(
    shared: &Shared,
    path: &[u16],
    buffer: &mut [u64],
    listing: &mut Listing,
    subdirs: &mut Vec<(u32, Vec<u16>)>,
) -> io::Result<()> {
    let dir = open_dir(path)?;
    loop {
        // SAFETY: the handle is open and the buffer is writable for the given size.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                FileIdBothDirectoryInfo,
                buffer.as_mut_ptr().cast::<c_void>(),
                size_of_val(buffer) as u32,
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(())
            } else {
                Err(error)
            };
        }

        let mut offset = 0;
        loop {
            // SAFETY: the kernel filled the buffer with a chain of 8-byte aligned
            // records, and `offset` always comes from that chain. The name is read
            // through the record pointer since it extends past the struct.
            let (info, name) = unsafe {
                let record = buffer
                    .as_ptr()
                    .byte_add(offset)
                    .cast::<FILE_ID_BOTH_DIR_INFO>();
                let name = record
                    .byte_add(offset_of!(FILE_ID_BOTH_DIR_INFO, FileName))
                    .cast::<u16>();
                let len = (*record).FileNameLength as usize / 2;
                (record_header(record), std::slice::from_raw_parts(name, len))
            };
            if name != [b'.' as u16] && name != [b'.' as u16; 2] {
                add_entry(shared, path, &info, name, listing, subdirs);
            }
            if info.next == 0 {
                break;
            }
            offset += info.next;
        }

        if shared.cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
    }
}

struct Header {
    next: usize,
    logical: u64,
    on_disk: u64,
    attributes: u32,
    reparse_tag: u32,
    file_id: u64,
}

/// # Safety
/// `record` must point to a valid directory record. Only fixed fields are read,
/// because the last record may end before `size_of::<FILE_ID_BOTH_DIR_INFO>()`.
unsafe fn record_header(record: *const FILE_ID_BOTH_DIR_INFO) -> Header {
    unsafe {
        Header {
            next: (*record).NextEntryOffset as usize,
            logical: (*record).EndOfFile.max(0) as u64,
            on_disk: (*record).AllocationSize.max(0) as u64,
            attributes: (*record).FileAttributes,
            // For reparse points this field holds the tag instead.
            reparse_tag: (*record).EaSize,
            file_id: (*record).FileId as u64,
        }
    }
}

fn add_entry(
    shared: &Shared,
    parent: &[u16],
    info: &Header,
    name: &[u16],
    listing: &mut Listing,
    subdirs: &mut Vec<(u32, Vec<u16>)>,
) {
    let is_dir = info.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    let is_link = info.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        && info.reparse_tag & NAME_SURROGATE != 0;

    let mut entry = Entry {
        logical: 0,
        on_disk: 0,
        name_len: 0,
        flags: 0,
    };
    if is_link {
        entry.flags |= flags::LINK;
    }
    if is_dir {
        entry.flags |= flags::DIR;
        // Listing a cloud-only folder would make the provider download it.
        let cloud_only = info.attributes & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0;
        if !is_link && !cloud_only {
            subdirs.push((listing.entries.len() as u32, join(parent, name)));
        }
    } else if shared
        .seen_files
        .as_ref()
        .is_some_and(|seen| !seen.insert(info.file_id))
    {
        entry.flags |= flags::HARD_LINK_DUPLICATE;
    } else {
        entry.logical = info.logical;
        entry.on_disk = info.on_disk;
    }

    let start = listing.names.len();
    listing.names.extend(
        char::decode_utf16(name.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)),
    );
    // At most 255 UTF-16 units, so 765 bytes.
    entry.name_len = (listing.names.len() - start) as u16;
    listing.entries.push(entry);
}

fn open_dir(path: &[u16]) -> io::Result<OwnedHandle> {
    debug_assert_eq!(path.last(), Some(&0));
    // SAFETY: `path` is NUL-terminated and the handle is owned from here on.
    unsafe {
        let handle = CreateFileW(
            path.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}

/// Joins a NUL-terminated directory path and a name, NUL-terminated again.
fn join(parent: &[u16], name: &[u16]) -> Vec<u16> {
    const SEPARATOR: u16 = b'\\' as u16;
    let parent = &parent[..parent.len() - 1];
    let mut path = Vec::with_capacity(parent.len() + name.len() + 2);
    path.extend_from_slice(parent);
    if path.last() != Some(&SEPARATOR) {
        path.push(SEPARATOR);
    }
    path.extend_from_slice(name);
    path.push(0);
    path
}

/// Converts an absolute path to its `\\?\` form, which has no length limit and
/// also allows names that Win32 would normally rewrite (trailing dots, `NUL`).
fn extended_path(path: &Path) -> Vec<u16> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let text = path.as_os_str().to_string_lossy();
    let (prefix, skip) = if text.starts_with(r"\\?\") || text.starts_with(r"\\.\") {
        ("", 0)
    } else if text.starts_with(r"\\") {
        (r"\\?\UNC\", 2)
    } else {
        (r"\\?\", 0)
    };
    prefix
        .encode_utf16()
        .chain(wide[skip..].iter().copied())
        .chain([0])
        .collect()
}

/// Set of file ids split into shards, so workers rarely wait for each other.
struct SeenFiles {
    shards: [Mutex<HashSet<u64, BuildHasherDefault<IdHasher>>>; 64],
}

impl Default for SeenFiles {
    fn default() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::default()),
        }
    }
}

impl SeenFiles {
    /// Returns false if the file was already there.
    fn insert(&self, id: u64) -> bool {
        self.shards[id as usize % 64].lock().unwrap().insert(id)
    }
}

/// File ids are mostly sequential record numbers; one multiply spreads them well.
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("only used for u64 keys");
    }

    fn write_u64(&mut self, id: u64) {
        self.0 = id.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extended(path: &str) -> String {
        let wide = extended_path(Path::new(path));
        String::from_utf16(&wide[..wide.len() - 1]).unwrap()
    }

    #[test]
    fn extends_paths() {
        assert_eq!(extended(r"C:\a"), r"\\?\C:\a");
        assert_eq!(extended(r"\\nas\share\a"), r"\\?\UNC\nas\share\a");
        assert_eq!(extended(r"\\?\C:\a"), r"\\?\C:\a");
    }
}
