//! Drive discovery.

use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows_sys::Win32::System::SystemServices::FILE_NAMED_STREAMS;
use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;

use crate::win::until_nul;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub total: u64,
    pub free: u64,
}

#[derive(Clone, Debug)]
pub struct Drive {
    /// Root path such as `C:\`.
    pub root: String,
    pub label: String,
    pub space: Space,
}

/// Lists mounted drives, skipping empty card readers and optical drives.
/// Can block for a while on a disconnected network drive.
pub fn list() -> Vec<Drive> {
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", (b'A' + i) as char);
            let path = Path::new(&root);
            Some(Drive {
                space: space(path)?,
                label: volume(path).map(|v| v.label).unwrap_or_default(),
                root,
            })
        })
        .collect()
}

/// Size and free space of the drive holding `path`.
pub fn space(path: &Path) -> Option<Space> {
    let path = wide(path);
    let (mut total, mut free) = (0, 0);
    // SAFETY: the path is NUL-terminated and both outputs are valid.
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), ptr::null_mut(), &mut total, &mut free) };
    (ok != 0 && total > 0).then_some(Space { total, free })
}

/// Whether the path is the root of a drive or share, rather than a folder in it.
pub fn is_root(path: &Path) -> bool {
    root_of(path).is_some_and(|root| root.components().eq(path.components()))
}

pub fn is_remote(path: &Path) -> bool {
    // SAFETY: the path is NUL-terminated.
    root_of(path).is_none_or(|root| unsafe { GetDriveTypeW(wide(&root).as_ptr()) == DRIVE_REMOTE })
}

pub struct Volume {
    pub label: String,
    pub is_ntfs: bool,
    pub has_streams: bool,
    pub cluster: u64,
}

/// Describes the volume holding an absolute path.
pub fn volume(path: &Path) -> Option<Volume> {
    let root = wide(&root_of(path)?);
    let mut label = [0u16; 261];
    let mut file_system = [0u16; 261];
    let mut flags = 0;
    let (mut sectors, mut bytes, mut free, mut total) = (0, 0, 0, 0);
    // SAFETY: the path is NUL-terminated and buffer lengths match the arrays.
    unsafe {
        let ok = GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
            file_system.as_mut_ptr(),
            file_system.len() as u32,
        );
        if ok == 0 {
            return None;
        }
        GetDiskFreeSpaceW(root.as_ptr(), &mut sectors, &mut bytes, &mut free, &mut total);
    }
    Some(Volume {
        label: until_nul(&label),
        is_ntfs: until_nul(&file_system) == "NTFS",
        has_streams: flags & FILE_NAMED_STREAMS != 0,
        cluster: (sectors as u64 * bytes as u64).max(1),
    })
}

fn root_of(path: &Path) -> Option<PathBuf> {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    let mut root = prefix.as_os_str().to_owned();
    root.push("\\");
    Some(root.into())
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_drive_roots() {
        assert!(is_root(Path::new(r"C:\")));
        assert!(is_root(Path::new(r"\\nas\share\")));
        assert!(!is_root(Path::new(r"C:\Windows")));
        assert!(!is_root(Path::new(r"\\nas\share\folder")));
    }
}
