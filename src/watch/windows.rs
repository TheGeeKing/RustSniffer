//! Changes from `ReadDirectoryChangesW`.

use std::io;
use std::mem::{offset_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::sync::Arc;
use std::time::Duration;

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

use super::{Changes, Signal};
use crate::scan::Shared;
use crate::win;

/// Largest buffer that also works over a network.
const BUFFER_BYTES: usize = 64 * 1024;
/// Ends the wait of a reader.
pub struct Stop(Arc<OwnedHandle>);

impl Stop {
    pub fn signal(&self) {
        // SAFETY: the event handle is open.
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }
}

/// One outstanding directory change request.
pub struct Reader {
    stop: Arc<OwnedHandle>,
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
    pub fn open(shared: &Shared) -> io::Result<(Self, Stop)> {
        let dir = win::open(&shared.root, FILE_LIST_DIRECTORY, FILE_FLAG_OVERLAPPED)?;
        let stop = Arc::new(event()?);
        let ready = event()?;
        // SAFETY: all-zero is a valid OVERLAPPED.
        let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { zeroed() });
        overlapped.hEvent = ready.as_raw_handle();
        let buffer = vec![0u32; BUFFER_BYTES / 4].into_boxed_slice();
        let end = Stop(Arc::clone(&stop));
        Ok((Self { stop, dir, ready, overlapped, buffer, pending: false }, end))
    }

    pub fn request(&mut self) -> io::Result<()> {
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

    pub fn wait(&self, timeout: Option<Duration>) -> Signal {
        let handles = [self.stop.as_raw_handle(), self.ready.as_raw_handle()];
        let millis = timeout.map_or(INFINITE, |t| t.as_millis() as u32);
        // SAFETY: both handles are open.
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, millis) } {
            WAIT_TIMEOUT => Signal::Timeout,
            signal if signal == WAIT_OBJECT_0 + 1 => Signal::Changes,
            _ => Signal::Stop,
        }
    }

    /// Reads the finished request. Returns false if changes were lost.
    pub fn collect(&mut self, changed: &mut Changes) -> io::Result<bool> {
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
            changed.insert(String::from_utf16_lossy(name), false);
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
