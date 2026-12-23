//! Live updates through `ReadDirectoryChangesW`.

use std::collections::HashSet;
use std::io;
use std::mem::{offset_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
    FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION,
    ReadDirectoryChangesW,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects,
};

use crate::scan::{Pass, Shared};
use crate::win;

/// Largest buffer that also works over a network.
const BUFFER_BYTES: usize = 64 * 1024;
/// Changes are grouped for this long, since one save causes several.
const GROUP: Duration = Duration::from_millis(250);

/// Watches a folder until dropped.
pub struct Watcher {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    pub(crate) fn start(shared: &Arc<Shared>) -> io::Result<Self> {
        let dir = win::open(&shared.root, FILE_LIST_DIRECTORY, FILE_FLAG_OVERLAPPED)?;
        let mut reader = Reader::new(dir)?;
        let stop = Arc::new(event()?);
        let thread = {
            let (stop, shared) = (Arc::clone(&stop), Arc::downgrade(shared));
            let (started, result) = mpsc::channel();
            let thread = thread::Builder::new().name("watch".into()).spawn(move || {
                // Windows cancels requests when the thread that made them ends,
                // so all of them have to come from this one.
                let request = reader.request();
                let is_watching = request.is_ok();
                let _ = started.send(request);
                if is_watching {
                    watch(reader, &stop, &shared);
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
        // SAFETY: the event handle is open.
        unsafe { SetEvent(self.stop.as_raw_handle()) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn watch(mut reader: Reader, stop: &OwnedHandle, shared: &Weak<Shared>) {
    let mut changed: HashSet<String> = HashSet::new();
    let mut first_change = Instant::now();
    // A folder may be listed just before a change and stored just after it, so
    // changes seen during a full pass are applied once more at its end.
    let mut replay: HashSet<String> = HashSet::new();

    loop {
        let timeout = if !changed.is_empty() {
            Some(GROUP.saturating_sub(first_change.elapsed()))
        } else if !replay.is_empty() {
            Some(GROUP)
        } else {
            None
        };
        let signal = reader.wait(stop, timeout);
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
            for path in changed.drain() {
                shared.refresh_path(&path);
                if scanning {
                    replay.insert(path);
                }
            }
        }
        if !replay.is_empty() && !shared.is_running(Pass::Full) {
            for path in replay.drain() {
                shared.refresh_path(&path);
            }
        }
    }
}

enum Signal {
    Stop,
    Changes,
    Timeout,
}

/// One outstanding directory change request.
struct Reader {
    dir: OwnedHandle,
    ready: OwnedHandle,
    // Boxed: the kernel writes to both while a request is pending.
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u32]>,
    pending: bool,
}

// SAFETY: the raw handle inside `overlapped` is owned by `ready`.
unsafe impl Send for Reader {}

impl Reader {
    fn new(dir: OwnedHandle) -> io::Result<Self> {
        let ready = event()?;
        // SAFETY: all-zero is a valid OVERLAPPED.
        let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { zeroed() });
        overlapped.hEvent = ready.as_raw_handle();
        let buffer = vec![0u32; BUFFER_BYTES / 4].into_boxed_slice();
        Ok(Self { dir, ready, overlapped, buffer, pending: false })
    }

    fn request(&mut self) -> io::Result<()> {
        // SAFETY: the buffer and OVERLAPPED are boxed and outlive the request,
        // because `drop` waits for it to end.
        let ok = unsafe {
            ReadDirectoryChangesW(
                self.dir.as_raw_handle(),
                self.buffer.as_mut_ptr().cast(),
                BUFFER_BYTES as u32,
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_ATTRIBUTES
                    | FILE_NOTIFY_CHANGE_SIZE
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_CREATION,
                ptr::null_mut(),
                &mut *self.overlapped,
                None,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        self.pending = true;
        Ok(())
    }

    fn wait(&self, stop: &OwnedHandle, timeout: Option<Duration>) -> Signal {
        let handles = [stop.as_raw_handle(), self.ready.as_raw_handle()];
        let millis = timeout.map_or(INFINITE, |t| t.as_millis() as u32);
        // SAFETY: both handles are open.
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, millis) } {
            WAIT_TIMEOUT => Signal::Timeout,
            signal if signal == WAIT_OBJECT_0 + 1 => Signal::Changes,
            _ => Signal::Stop,
        }
    }

    /// Reads the finished request. Returns false if changes were lost.
    fn collect(&mut self, changed: &mut HashSet<String>) -> io::Result<bool> {
        self.pending = false;
        let mut bytes = 0;
        // SAFETY: the request was made with these handles.
        let ok = unsafe {
            GetOverlappedResult(self.dir.as_raw_handle(), &*self.overlapped, &mut bytes, 0)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if bytes == 0 {
            return Ok(false);
        }
        let mut offset = 0;
        loop {
            // SAFETY: the kernel filled the buffer with a chain of 4-byte aligned
            // records, and `offset` always comes from that chain.
            let (next, name) = unsafe {
                let record =
                    self.buffer.as_ptr().byte_add(offset).cast::<FILE_NOTIFY_INFORMATION>();
                let name =
                    record.byte_add(offset_of!(FILE_NOTIFY_INFORMATION, FileName)).cast::<u16>();
                let len = (*record).FileNameLength as usize / 2;
                ((*record).NextEntryOffset as usize, std::slice::from_raw_parts(name, len))
            };
            changed.insert(String::from_utf16_lossy(name));
            if next == 0 {
                return Ok(true);
            }
            offset += next;
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        if self.pending {
            let mut bytes = 0;
            // SAFETY: waits until the kernel no longer uses the buffers.
            unsafe {
                CancelIoEx(self.dir.as_raw_handle(), &*self.overlapped);
                GetOverlappedResult(self.dir.as_raw_handle(), &*self.overlapped, &mut bytes, 1);
            }
        }
    }
}

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: no name or attributes. The handle is owned from here on.
    unsafe {
        let handle = CreateEventW(ptr::null(), 0, 0, ptr::null());
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}
