//! File access used by the scanner on Linux and macOS. Has the same functions
//! as `win`, which `sys` stands for on Windows.

use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Path as the system takes it.
pub type RawPath = PathBuf;
pub type RawName = OsStr;

/// Attribute bits that Windows uses, so that filters and snapshots mean the
/// same everywhere.
const READ_ONLY: u32 = 0x1;
const HIDDEN: u32 = 0x2;

/// A file as described by the system.
pub struct FileInfo {
    pub logical: u64,
    pub on_disk: u64,
    pub created: u32,
    pub modified: u32,
    pub accessed: u32,
    pub attributes: u32,
    pub file_id: u64,
    links: u64,
    is_dir: bool,
    is_link: bool,
    is_elsewhere: bool,
}

impl FileInfo {
    fn new(name: &OsStr, data: &Metadata) -> Self {
        let mut attributes = 0;
        if name.as_bytes().starts_with(b".") {
            attributes |= HIDDEN;
        }
        if !data.is_symlink() && data.permissions().mode() & 0o222 == 0 {
            attributes |= READ_ONLY;
        }
        let created = data.created().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        Self {
            logical: data.len(),
            // Always in units of 512 bytes, whatever the file system uses.
            on_disk: data.blocks() * 512,
            created: unix_time(created.map_or(0, |time| time.as_secs() as i64)),
            modified: unix_time(data.mtime()),
            accessed: unix_time(data.atime()),
            attributes,
            // A scan on macOS can span two volumes with the same numbers. The
            // upper 16 bits have a meaning on Windows only.
            file_id: (data.ino() ^ (data.dev() & 0xff) << 40) & 0xFFFF_FFFF_FFFF,
            links: data.nlink(),
            is_dir: data.is_dir(),
            is_link: data.is_symlink(),
            is_elsewhere: is_dataless(data),
        }
    }

    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    /// Whether this only points to something else.
    pub fn is_link(&self) -> bool {
        self.is_link
    }

    /// Whether listing this folder would go somewhere else: to another volume,
    /// or to a cloud provider that would download it.
    pub fn is_elsewhere(&self) -> bool {
        self.is_elsewhere
    }

    pub fn has_local_streams(&self) -> bool {
        false
    }

    /// False if the file is known to have only one name.
    pub fn may_have_links(&self) -> bool {
        self.links > 1
    }
}

/// Only Windows needs a buffer.
#[derive(Default)]
pub struct DirBuffer(());

/// Calls `each` for every entry of a directory. Stops early if it returns false.
pub fn read_dir(
    path: &Path,
    _: &mut DirBuffer,
    mut each: impl FnMut(&OsStr, &FileInfo) -> bool,
) -> io::Result<()> {
    let entries = fs::read_dir(path)?;
    let device = fs::metadata(path)?.dev();
    let mut result = Ok(());
    for entry in entries {
        let entry = entry?;
        let data = match entry.metadata() {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            // Without the right to look inside, only names are known.
            Err(error) => {
                result = Err(error);
                continue;
            }
        };
        let name = entry.file_name();
        let mut info = FileInfo::new(&name, &data);
        if info.is_dir && data.dev() != device {
            info.is_elsewhere |= is_mount_point(&entry.path());
        }
        if !each(&name, &info) {
            return Ok(());
        }
    }
    result
}

/// Reads one file or folder and its hard link count. `None` if it is gone.
pub fn stat(path: &Path) -> io::Result<Option<(FileInfo, u32)>> {
    let data = match fs::symlink_metadata(path) {
        Ok(data) => data,
        Err(error) => {
            return match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Ok(None),
                _ => Err(error),
            };
        }
    };
    let mut info = FileInfo::new(path.file_name().unwrap_or_default(), &data);
    let parent = path.parent().and_then(|parent| fs::metadata(parent).ok());
    if info.is_dir && parent.is_some_and(|parent| parent.dev() != data.dev()) {
        info.is_elsewhere |= is_mount_point(path);
    }
    let links = info.links.min(u32::MAX as u64) as u32;
    Ok(Some((info, links)))
}

/// Alternate data streams only exist on Windows.
pub fn streams(_: &Path) -> Vec<(String, u64)> {
    Vec::new()
}

/// Fails if a folder cannot be listed.
pub fn check_dir(path: &Path) -> io::Result<()> {
    fs::read_dir(path).map(drop)
}

pub fn raw_path(path: &Path) -> RawPath {
    path.to_owned()
}

pub fn join(parent: &Path, name: &OsStr) -> RawPath {
    parent.join(name)
}

/// Like `join`, for a name or relative path from the tree.
pub fn join_text(parent: &Path, relative: &str) -> RawPath {
    parent.join(relative)
}

pub fn decode(name: &OsStr) -> impl Iterator<Item = char> + '_ {
    name.as_bytes().utf8_chunks().flat_map(|chunk| {
        let rest = (!chunk.invalid().is_empty()).then_some(char::REPLACEMENT_CHARACTER);
        chunk.valid().chars().chain(rest)
    })
}

pub fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Whether a folder on another device than its parent is a volume of its own.
#[cfg(not(target_os = "macos"))]
fn is_mount_point(_: &Path) -> bool {
    true
}

/// Whether a folder on another device than its parent is a volume of its own.
/// Folders such as /Users are on a second volume, but belong to the first one.
#[cfg(target_os = "macos")]
fn is_mount_point(path: &Path) -> bool {
    crate::drives::mounted_on(path).is_none_or(|root| root == path)
}

#[cfg(not(target_os = "macos"))]
fn is_dataless(_: &Metadata) -> bool {
    false
}

/// Whether the contents are only in the cloud.
#[cfg(target_os = "macos")]
fn is_dataless(data: &Metadata) -> bool {
    const SF_DATALESS: u32 = 0x4000_0000;
    std::os::macos::fs::MetadataExt::st_flags(data) & SF_DATALESS != 0
}

fn unix_time(seconds: i64) -> u32 {
    seconds.clamp(0, u32::MAX as i64) as u32
}
