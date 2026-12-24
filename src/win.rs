//! Thin safe wrappers over the Windows file APIs used by the scanner.

use std::ffi::c_void;
use std::io;
use std::mem::{offset_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND, FILETIME, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FileAttributeTagInfo,
    FileIdBothDirectoryInfo, FileStandardInfo, FindClose, FindFirstStreamW, FindNextStreamW,
    FindStreamInfoStandard, GetFileInformationByHandle, GetFileInformationByHandleEx,
    OPEN_EXISTING, WIN32_FIND_STREAM_DATA,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Network redirectors reject larger directory buffers.
const BUFFER_BYTES: usize = 64 * 1024;
/// Set in reparse tags that point somewhere else (junctions, symlinks), as
/// opposed to tags on real content such as OneDrive folders.
pub const NAME_SURROGATE: u32 = 0x2000_0000;

/// NUL-terminated path in the form given by `raw_path`.
pub type RawPath = Vec<u16>;
pub type RawName = [u16];

/// A file as described by a directory listing or an open handle.
pub struct FileInfo {
    pub logical: u64,
    pub on_disk: u64,
    pub created: u32,
    pub modified: u32,
    pub accessed: u32,
    pub attributes: u32,
    pub reparse_tag: u32,
    pub file_id: u64,
}

impl FileInfo {
    pub fn is_dir(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
    }

    /// Whether this only points to something else.
    pub fn is_link(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            && self.reparse_tag & NAME_SURROGATE != 0
    }

    /// Whether listing this folder would make a cloud provider download it.
    pub fn is_elsewhere(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0
    }

    /// Whether streams can be listed without downloading the file.
    pub fn has_local_streams(&self) -> bool {
        const ELSEWHERE: u32 = FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        self.attributes & ELSEWHERE == 0
    }

    /// False if the file is known to have only one name. Listings do not tell.
    pub fn may_have_links(&self) -> bool {
        true
    }
}

pub struct DirBuffer(Vec<u64>);

impl Default for DirBuffer {
    fn default() -> Self {
        Self(vec![0; BUFFER_BYTES / size_of::<u64>()])
    }
}

/// Calls `each` for every entry of a directory. Stops early if it returns false.
pub fn read_dir(
    path: &[u16],
    buffer: &mut DirBuffer,
    mut each: impl FnMut(&[u16], &FileInfo) -> bool,
) -> io::Result<()> {
    let buffer = &mut buffer.0;
    let dir = open(path, FILE_LIST_DIRECTORY, 0)?;
    loop {
        // SAFETY: the handle is open and the buffer is writable for the given size.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                FileIdBothDirectoryInfo,
                buffer.as_mut_ptr().cast::<c_void>(),
                size_of_val(&buffer[..]) as u32,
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
            // records, and `offset` always comes from that chain. Fields are read
            // one by one through the pointer, because the last record may end
            // before the full size of the struct, and names extend past it.
            let (next, info, name) = unsafe {
                let record = buffer.as_ptr().byte_add(offset).cast::<FILE_ID_BOTH_DIR_INFO>();
                let name =
                    record.byte_add(offset_of!(FILE_ID_BOTH_DIR_INFO, FileName)).cast::<u16>();
                let info = FileInfo {
                    logical: (*record).EndOfFile.max(0) as u64,
                    on_disk: (*record).AllocationSize.max(0) as u64,
                    created: unix_time((*record).CreationTime),
                    modified: unix_time((*record).LastWriteTime),
                    accessed: unix_time((*record).LastAccessTime),
                    attributes: (*record).FileAttributes,
                    // For reparse points this field holds the tag instead.
                    reparse_tag: (*record).EaSize,
                    file_id: (*record).FileId as u64,
                };
                let len = (*record).FileNameLength as usize / 2;
                let name = std::slice::from_raw_parts(name, len);
                ((*record).NextEntryOffset as usize, info, name)
            };
            let special = name == [b'.' as u16] || name == [b'.' as u16; 2];
            if !special && !each(name, &info) {
                return Ok(());
            }
            if next == 0 {
                break;
            }
            offset += next;
        }
    }
}

/// Reads one file or folder and its hard link count. `None` if it is gone.
pub fn stat(path: &[u16]) -> io::Result<Option<(FileInfo, u32)>> {
    let handle = match open(path, FILE_READ_ATTRIBUTES, FILE_FLAG_OPEN_REPARSE_POINT) {
        Ok(handle) => handle,
        Err(error) => {
            let code = error.raw_os_error().unwrap_or(0) as u32;
            return if code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND {
                Ok(None)
            } else {
                Err(error)
            };
        }
    };
    // SAFETY: all-zero is valid for these plain structs, and each call gets the
    // size of the struct it fills.
    unsafe {
        let mut basic: BY_HANDLE_FILE_INFORMATION = zeroed();
        let mut standard: FILE_STANDARD_INFO = zeroed();
        let mut tag: FILE_ATTRIBUTE_TAG_INFO = zeroed();
        if GetFileInformationByHandle(handle.as_raw_handle(), &mut basic) == 0
            || GetFileInformationByHandleEx(
                handle.as_raw_handle(),
                FileStandardInfo,
                (&raw mut standard).cast(),
                size_of_val(&standard) as u32,
            ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        // Optional: not every file system supports it.
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut tag).cast(),
            size_of_val(&tag) as u32,
        );
        let info = FileInfo {
            logical: standard.EndOfFile.max(0) as u64,
            on_disk: standard.AllocationSize.max(0) as u64,
            created: unix_time(ticks(basic.ftCreationTime)),
            modified: unix_time(ticks(basic.ftLastWriteTime)),
            accessed: unix_time(ticks(basic.ftLastAccessTime)),
            attributes: basic.dwFileAttributes,
            reparse_tag: tag.ReparseTag,
            file_id: (basic.nFileIndexHigh as u64) << 32 | basic.nFileIndexLow as u64,
        };
        Ok(Some((info, standard.NumberOfLinks)))
    }
}

/// Lists the alternate data streams of a file as (name, size).
pub fn streams(path: &[u16]) -> Vec<(String, u64)> {
    debug_assert_eq!(path.last(), Some(&0));
    let mut found = Vec::new();
    // SAFETY: the path is NUL-terminated, the output struct matches the
    // requested level, and the handle is closed once.
    unsafe {
        let mut data: WIN32_FIND_STREAM_DATA = zeroed();
        let find =
            FindFirstStreamW(path.as_ptr(), FindStreamInfoStandard, (&raw mut data).cast(), 0);
        if find == INVALID_HANDLE_VALUE {
            return found;
        }
        loop {
            // Looks like ":name:$DATA". The main content is "::$DATA".
            let name = until_nul(&data.cStreamName);
            if let Some(name) = name.strip_prefix(':').and_then(|n| n.split(':').next())
                && !name.is_empty()
            {
                found.push((name.to_owned(), data.StreamSize.max(0) as u64));
            }
            if FindNextStreamW(find, (&raw mut data).cast()) == 0 {
                break;
            }
        }
        FindClose(find);
    }
    found
}

pub fn open(path: &[u16], access: u32, extra_flags: u32) -> io::Result<OwnedHandle> {
    debug_assert_eq!(path.last(), Some(&0));
    // SAFETY: `path` is NUL-terminated and the handle is owned from here on.
    unsafe {
        let handle = CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | extra_flags,
            ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}

/// Lets an elevated process list folders its user has no rights on. Does
/// nothing without the matching user right.
pub fn enable_backup_privilege() {
    let name: Vec<u16> = "SeBackupPrivilege\0".encode_utf16().collect();
    // SAFETY: outputs are valid, and the token handle is owned after success.
    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) == 0 {
            return;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Attributes: SE_PRIVILEGE_ENABLED, ..zeroed() }],
        };
        let luid = &mut privileges.Privileges[0].Luid;
        if LookupPrivilegeValueW(ptr::null(), name.as_ptr(), luid) != 0 {
            AdjustTokenPrivileges(
                token.as_raw_handle(),
                0,
                &privileges,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            );
        }
    }
}

/// Converts an absolute path to its `\\?\` form, which has no length limit and
/// also allows names that Win32 would normally rewrite (trailing dots, `NUL`).
pub fn raw_path(path: &Path) -> Vec<u16> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let text = path.as_os_str().to_string_lossy();
    let (prefix, skip) = if text.starts_with(r"\\?\") || text.starts_with(r"\\.\") {
        ("", 0)
    } else if text.starts_with(r"\\") {
        (r"\\?\UNC\", 2)
    } else {
        (r"\\?\", 0)
    };
    prefix.encode_utf16().chain(wide[skip..].iter().copied()).chain([0]).collect()
}

/// Turns the root of a drive, `\\?\C:\`, into the volume itself, `\\?\C:`.
pub fn volume_path(root: &[u16]) -> Vec<u16> {
    let end = root.iter().rposition(|&c| c != 0 && c != b'\\' as u16).map_or(0, |i| i + 1);
    root[..end].iter().copied().chain([0]).collect()
}

/// Fails if a folder cannot be listed.
pub fn check_dir(path: &[u16]) -> io::Result<()> {
    open(path, FILE_LIST_DIRECTORY, 0).map(drop)
}

/// Joins a NUL-terminated directory path and a name, NUL-terminated again.
pub fn join(parent: &[u16], name: &[u16]) -> Vec<u16> {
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

/// Like `join`, for a name or relative path from the tree.
pub fn join_text(parent: &[u16], relative: &str) -> Vec<u16> {
    join(parent, &relative.encode_utf16().collect::<Vec<_>>())
}

pub fn decode(name: &[u16]) -> impl Iterator<Item = char> + '_ {
    char::decode_utf16(name.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
}

pub fn display(path: &[u16]) -> String {
    let path = until_nul(path);
    match path.strip_prefix(r"\\?\") {
        Some(rest) => rest.strip_prefix(r"UNC\").map_or(rest.to_owned(), |r| format!(r"\\{r}")),
        None => path,
    }
}

pub fn until_nul(text: &[u16]) -> String {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

fn ticks(time: FILETIME) -> i64 {
    ((time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64) as i64
}

/// Converts 100 ns ticks since 1601 to seconds since 1970.
pub fn unix_time(ticks: i64) -> u32 {
    (ticks / 10_000_000 - 11_644_473_600).clamp(0, u32::MAX as i64) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extended(path: &str) -> String {
        until_nul(&raw_path(Path::new(path)))
    }

    #[test]
    fn extends_paths() {
        assert_eq!(extended(r"C:\a"), r"\\?\C:\a");
        assert_eq!(extended(r"\\nas\share\a"), r"\\?\UNC\nas\share\a");
        assert_eq!(extended(r"\\?\C:\a"), r"\\?\C:\a");
    }

    #[test]
    fn converts_times() {
        assert_eq!(unix_time(116_444_736_000_000_000), 0);
        assert_eq!(unix_time(0), 0);
        assert_eq!(unix_time(133_485_408_000_000_000), 1_704_067_200);
    }
}
