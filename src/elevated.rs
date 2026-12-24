//! Reads folders that need administrator rights, through a helper process.
//!
//! The helper is this same program, started with a Windows prompt. It connects
//! to a pipe, answers "list this folder" until the pipe closes, and never
//! writes anything else. Both ends run the same build, so the format is free to
//! change: numbers are little-endian and names are UTF-16.

use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::mem::zeroed;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_NOWAIT,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, SetNamedPipeHandleState,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessId, OpenProcessToken, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::win::{self, DirBuffer, FileInfo};

/// First argument of the helper process. Then follow the name of the pipe and
/// the version of the program.
pub const COMMAND: &str = "read-closed-folders";
/// The helper is started from a file that an update may have replaced since.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const PIPE_PREFIX: &str = r"\\.\pipe\RustSniffer-";
/// Longest path that Windows supports, with some room for the prefix.
const MAX_PATH: usize = 33_000;
/// Time for the helper to connect, once the user has allowed it.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const BUFFER_BYTES: u32 = 64 * 1024;

/// Starts a helper process that connects to the named pipe.
pub type Launch = Box<dyn FnOnce(&str) -> io::Result<OwnedHandle> + Send>;

/// Connection to a running helper. It exits when this is dropped.
pub struct Helper {
    requests: BufWriter<File>,
    replies: BufReader<File>,
}

impl Helper {
    pub fn start(launch: Launch) -> io::Result<Self> {
        let random = RandomState::new().hash_one(Instant::now());
        let name = format!("{PIPE_PREFIX}{}-{random:016x}", std::process::id());
        let pipe = create_pipe(&name)?;
        let process = launch(&name)?;
        connect(&pipe, &process)?;
        let pipe = File::from(pipe);
        Ok(Self { requests: BufWriter::new(pipe.try_clone()?), replies: BufReader::new(pipe) })
    }

    /// Like `win::read_dir`. The outer error means that the helper is gone.
    pub fn read_dir(
        &mut self,
        path: &[u16],
        mut each: impl FnMut(&[u16], &FileInfo),
    ) -> io::Result<io::Result<()>> {
        self.requests.write_all(&(path.len() as u32).to_le_bytes())?;
        write_text(&mut self.requests, path)?;
        self.requests.flush()?;
        loop {
            let len = u32::from_le_bytes(read_array(&mut self.replies)?) as usize;
            if len == 0 {
                let code = i32::from_le_bytes(read_array(&mut self.replies)?);
                return Ok(if code == 0 {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(code))
                });
            }
            let name = read_text(&mut self.replies, len)?;
            let info = read_info(&mut self.replies)?;
            each(&name, &info);
        }
    }
}

/// Main function of the helper process.
pub fn serve(arguments: &[String]) -> io::Result<()> {
    let [pipe, version] = arguments else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    if version != VERSION || !pipe.starts_with(PIPE_PREFIX) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    // The other end must not be able to act with the rights of this process.
    let pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(pipe)?;
    win::enable_backup_privilege();
    answer(BufReader::new(pipe.try_clone()?), BufWriter::new(pipe))
}

fn answer(mut requests: impl Read, mut replies: impl Write) -> io::Result<()> {
    let mut buffer = DirBuffer::default();
    loop {
        let len = match read_array(&mut requests) {
            Ok(bytes) => u32::from_le_bytes(bytes) as usize,
            // The program has everything it wanted, or was closed.
            Err(_) => return Ok(()),
        };
        let path = read_text(&mut requests, len)?;
        let mut written = Ok(());
        let result = if is_local(&path) {
            win::read_dir(&path, &mut buffer, |name, info| {
                written = write_entry(&mut replies, name, info);
                written.is_ok()
            })
        } else {
            Err(io::Error::from(io::ErrorKind::InvalidInput))
        };
        written?;
        let code = match result {
            Ok(()) => 0,
            Err(error) => error.raw_os_error().filter(|&code| code != 0).unwrap_or(-1),
        };
        replies.write_all(&0u32.to_le_bytes())?;
        replies.write_all(&code.to_le_bytes())?;
        replies.flush()?;
    }
}

/// Accepts only `\\?\C:\...`. A network path would send the administrator's
/// credentials to another computer.
fn is_local(path: &[u16]) -> bool {
    let start: Vec<u16> = r"\\?\".encode_utf16().collect();
    let Some([letter, colon, slash, rest @ ..]) = path.strip_prefix(&start[..]) else {
        return false;
    };
    u8::try_from(*letter).is_ok_and(|c| c.is_ascii_alphabetic())
        && [*colon, *slash] == [b':' as u16, b'\\' as u16]
        && rest.iter().position(|&c| c == 0) == Some(rest.len().wrapping_sub(1))
}

fn write_entry(out: &mut impl Write, name: &[u16], info: &FileInfo) -> io::Result<()> {
    out.write_all(&(name.len() as u32).to_le_bytes())?;
    write_text(out, name)?;
    for value in [info.logical, info.on_disk, info.file_id] {
        out.write_all(&value.to_le_bytes())?;
    }
    for value in [info.created, info.modified, info.accessed, info.attributes, info.reparse_tag] {
        out.write_all(&value.to_le_bytes())?;
    }
    Ok(())
}

fn read_info(input: &mut impl Read) -> io::Result<FileInfo> {
    let mut long = || read_array(input).map(u64::from_le_bytes);
    let (logical, on_disk, file_id) = (long()?, long()?, long()?);
    let mut int = || read_array(input).map(u32::from_le_bytes);
    Ok(FileInfo {
        logical,
        on_disk,
        file_id,
        created: int()?,
        modified: int()?,
        accessed: int()?,
        attributes: int()?,
        reparse_tag: int()?,
    })
}

fn write_text(out: &mut impl Write, text: &[u16]) -> io::Result<()> {
    text.iter().try_for_each(|c| out.write_all(&c.to_le_bytes()))
}

fn read_text(input: &mut impl Read, len: usize) -> io::Result<Vec<u16>> {
    if len > MAX_PATH {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut bytes = vec![0; len * 2];
    input.read_exact(&mut bytes)?;
    Ok(bytes.as_chunks().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect())
}

fn read_array<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn create_pipe(name: &str) -> io::Result<OwnedHandle> {
    let name = wide(name);
    // SAFETY: the name is NUL-terminated, and the handle is owned from here on.
    unsafe {
        let pipe = CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS | PIPE_NOWAIT,
            1,
            BUFFER_BYTES,
            BUFFER_BYTES,
            0,
            ptr::null(),
        );
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(pipe))
    }
}

/// Waits until the helper, and nobody else, is at the other end of the pipe.
fn connect(pipe: &OwnedHandle, process: &OwnedHandle) -> io::Result<()> {
    let start = Instant::now();
    // SAFETY: both handles are open, and outputs are valid for each call.
    unsafe {
        while ConnectNamedPipe(pipe.as_raw_handle(), ptr::null_mut()) == 0 {
            if io::Error::last_os_error().raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) {
                break;
            }
            if WaitForSingleObject(process.as_raw_handle(), 0) != WAIT_TIMEOUT {
                return Err(io::Error::other("it closed too early"));
            }
            if start.elapsed() > CONNECT_TIMEOUT {
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            thread::sleep(Duration::from_millis(20));
        }
        let mut client = 0;
        if GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut client) == 0 {
            return Err(io::Error::last_os_error());
        }
        if client != GetProcessId(process.as_raw_handle()) {
            return Err(io::Error::other("another program answered"));
        }
        let mode = PIPE_WAIT;
        if SetNamedPipeHandleState(pipe.as_raw_handle(), &mode, ptr::null(), ptr::null()) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Starts this program as administrator. Windows asks the user first.
pub fn launch_as_admin(pipe: &str) -> io::Result<OwnedHandle> {
    let program = wide(&std::env::current_exe()?.to_string_lossy());
    let (verb, parameters) = (wide("runas"), wide(&format!("{COMMAND} {pipe} {VERSION}")));
    // SAFETY: all strings are NUL-terminated and outlive the call, and the
    // process handle is owned from here on. COM is only left if it was entered.
    unsafe {
        let com = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: verb.as_ptr(),
            lpFile: program.as_ptr(),
            lpParameters: parameters.as_ptr(),
            nShow: SW_HIDE,
            ..zeroed()
        };
        let result = match ShellExecuteExW(&mut info) {
            0 => Err(io::Error::last_os_error()),
            _ if info.hProcess.is_null() => Err(io::Error::other("Windows did not start it")),
            _ => Ok(OwnedHandle::from_raw_handle(info.hProcess)),
        };
        if com >= 0 {
            CoUninitialize();
        }
        result
    }
}

/// Whether an error means that the user said no to the Windows prompt.
pub fn is_refusal(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_CANCELLED as i32)
}

/// Whether this process already runs as administrator.
pub fn is_admin() -> bool {
    // SAFETY: outputs are valid, and the token handle is owned after success.
    unsafe {
        let mut token = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut elevation: TOKEN_ELEVATION = zeroed();
        let mut size = 0;
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of_val(&elevation) as u32,
            &mut size,
        ) != 0
            && elevation.TokenIsElevated != 0
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_paths_are_read() {
        let accepts = |path: &str| is_local(&wide(path));
        assert!(accepts(r"\\?\C:\"));
        assert!(accepts(r"\\?\C:\Program Files\WindowsApps"));
        assert!(!accepts(r"\\?\UNC\server\share"));
        assert!(!accepts(r"\\server\share"));
        assert!(!accepts(r"\\?\GLOBALROOT\Device\Mup\server\share"));
        assert!(!accepts(r"C:\Windows"));
        // Nothing may follow the end of the path, and the end must be there.
        assert!(!is_local(&wide("\\\\?\\C:\\a\0b")));
        assert!(!is_local(&r"\\?\C:\a".encode_utf16().collect::<Vec<_>>()));
        assert!(!is_local(&r"\\?\C:\".encode_utf16().collect::<Vec<_>>()));
    }

    #[test]
    fn helper_opens_nothing_but_its_pipe() {
        let serve = |pipe: &str| serve(&[pipe.into(), VERSION.into()]);
        assert!(serve(r"C:\Windows\win.ini").is_err());
        assert!(serve(r"\\.\pipe\other").is_err());
    }
}
