//! Drive discovery.

use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path};
use std::ptr;

use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetLogicalDrives, GetVolumeInformationW,
};

#[derive(Clone, Debug)]
pub struct Drive {
    /// Root path such as `C:\`.
    pub root: String,
    pub label: String,
    pub total: u64,
    pub free: u64,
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
            let path = wide(Path::new(&root));
            let (mut total, mut free) = (0, 0);
            // SAFETY: the path is NUL-terminated and both outputs are valid.
            let ok = unsafe {
                GetDiskFreeSpaceExW(path.as_ptr(), ptr::null_mut(), &mut total, &mut free)
            };
            (ok != 0 && total > 0).then(|| Drive {
                label: volume(&path).map(|v| v.label).unwrap_or_default(),
                root,
                total,
                free,
            })
        })
        .collect()
}

/// Whether an absolute path is on a drive formatted as NTFS.
pub fn is_ntfs(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let mut root = prefix.as_os_str().to_owned();
    root.push("\\");
    volume(&wide(Path::new(&root))).is_some_and(|v| v.file_system == "NTFS")
}

struct Volume {
    label: String,
    file_system: String,
}

fn volume(root: &[u16]) -> Option<Volume> {
    let mut label = [0u16; 261];
    let mut file_system = [0u16; 261];
    // SAFETY: the path is NUL-terminated and buffer lengths match the arrays.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            file_system.as_mut_ptr(),
            file_system.len() as u32,
        )
    };
    (ok != 0).then(|| Volume {
        label: until_nul(&label),
        file_system: until_nul(&file_system),
    })
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn until_nul(text: &[u16]) -> String {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}
