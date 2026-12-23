use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

use super::{Drive, Space, Volume};

/// Lists mounted drives, without the many mounts that hold no files of the user.
/// Can block for a while on a disconnected network drive.
#[cfg(target_os = "linux")]
pub fn list() -> Vec<Drive> {
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut drives: Vec<Drive> = Vec::new();
    for mount in mounts.lines().filter_map(parse_mount).filter(Mount::is_drive) {
        let Some(space) = space(Path::new(&mount.root)) else {
            continue;
        };
        // A later mount on the same folder hides the earlier one.
        drives.retain(|drive| drive.root != mount.root);
        drives.push(Drive { root: mount.root, label: mount.source, space });
    }
    drives.sort_by(|a, b| a.root.cmp(&b.root));
    drives
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq)]
struct Mount {
    /// Part of the file system that is shown, such as `/` for all of it.
    part: String,
    root: String,
    kind: String,
    source: String,
}

#[cfg(target_os = "linux")]
impl Mount {
    fn is_drive(&self) -> bool {
        const NETWORK: [&str; 7] = ["nfs", "nfs4", "cifs", "smb3", "fuse.sshfs", "9p", "virtiofs"];
        // Installed snaps and other images, which are always full.
        const IMAGES: [&str; 3] = ["squashfs", "erofs", "iso9660"];
        let kind = self.kind.as_str();
        // Anything else than all of a file system is a second view of a folder,
        // except on Btrfs, where volumes are folders.
        let is_whole = self.part == "/" || kind == "btrfs";
        let on_device = self.source.starts_with("/dev/") && is_whole && !IMAGES.contains(&kind);
        let is_drive = self.root == "/" || on_device || kind == "zfs" || NETWORK.contains(&kind);
        is_drive && Path::new(&self.root).is_dir()
    }
}

/// Reads a line such as `36 35 98:0 / /mnt rw shared:1 - ext4 /dev/sda1 rw`.
#[cfg(target_os = "linux")]
fn parse_mount(line: &str) -> Option<Mount> {
    let (place, device) = line.split_once(" - ")?;
    let (mut place, mut device) = (place.split(' ').skip(3), device.split(' '));
    let mut next = || place.next().map(unescape);
    let (part, root) = (next()?, next()?);
    let mut next = || device.next().map(unescape);
    Some(Mount { part, root, kind: next()?, source: next()? })
}

/// Turns `\040` back into a space, and likewise for other characters.
#[cfg(target_os = "linux")]
fn unescape(text: &str) -> String {
    let mut parts = text.split('\\');
    let mut bytes = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        match part.get(..3).and_then(|code| u8::from_str_radix(code, 8).ok()) {
            Some(byte) => {
                bytes.push(byte);
                bytes.extend(&part.as_bytes()[3..]);
            }
            None => bytes.extend([b"\\", part.as_bytes()].concat()),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Lists the main drive and everything in `/Volumes`.
/// Can block for a while on a disconnected network drive.
#[cfg(target_os = "macos")]
pub fn list() -> Vec<Drive> {
    let volumes = fs::read_dir("/Volumes").into_iter().flatten().flatten();
    // The main drive is in there too, as a link.
    let volumes = volumes.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    let mut drives: Vec<Drive> = volumes
        .map(|entry| entry.path())
        .chain([PathBuf::from("/")])
        .filter(|path| is_root(path))
        .filter_map(|path| {
            Some(Drive {
                space: space(&path)?,
                label: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                root: path.to_string_lossy().into_owned(),
            })
        })
        .collect();
    drives.sort_by(|a, b| a.root.cmp(&b.root));
    drives
}

/// Size and free space of the drive holding `path`.
pub fn space(path: &Path) -> Option<Space> {
    #[cfg(target_os = "linux")]
    let (total, free) = {
        let found = rustix::fs::statvfs(path).ok()?;
        (found.f_blocks * found.f_frsize, found.f_bavail * found.f_frsize)
    };
    #[cfg(target_os = "macos")]
    let (total, free) = {
        let found = rustix::fs::statfs(path).ok()?;
        (found.f_blocks * found.f_bsize as u64, found.f_bavail * found.f_bsize as u64)
    };
    (total > 0).then_some(Space { total, free })
}

/// Whether the path is where a drive is mounted, rather than a folder in it.
#[cfg(target_os = "linux")]
pub fn is_root(path: &Path) -> bool {
    let (Ok(here), Ok(above)) = (fs::metadata(path), fs::metadata(path.join(".."))) else {
        return false;
    };
    here.is_dir() && (here.dev() != above.dev() || here.ino() == above.ino())
}

/// Whether the path is where a drive is mounted, rather than a folder in it.
#[cfg(target_os = "macos")]
pub fn is_root(path: &Path) -> bool {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    mounted_on(&path).is_some_and(|root| root == path)
}

/// Where the drive holding `path` is mounted.
#[cfg(target_os = "macos")]
pub fn mounted_on(path: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let found = rustix::fs::statfs(path).ok()?;
    let name = found.f_mntonname.iter().map(|&c| c as u8).take_while(|&c| c != 0).collect();
    Some(std::ffi::OsString::from_vec(name).into())
}

pub fn is_remote(path: &Path) -> bool {
    let Ok(found) = rustix::fs::statfs(path) else {
        return true;
    };
    #[cfg(target_os = "linux")]
    {
        // NFS, SMB 1 to 3, and folders shared with a virtual machine.
        const NETWORK: [u32; 5] = [0x6969, 0x517b, 0xff53_4d42, 0xfe53_4d42, 0x0102_1997];
        NETWORK.contains(&(found.f_type as u32))
    }
    #[cfg(target_os = "macos")]
    {
        const MNT_LOCAL: u32 = 0x1000;
        found.f_flags & MNT_LOCAL == 0
    }
}

/// Describes the volume holding an absolute path.
pub fn volume(path: &Path) -> Option<Volume> {
    let cluster = fs::metadata(path).ok()?.blksize().max(1);
    Some(Volume { label: String::new(), has_file_ids: true, has_streams: false, cluster })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_drive_roots() {
        assert!(is_root(Path::new("/")));
        assert!(!is_root(Path::new("/usr/bin")));
        assert!(!is_root(Path::new("/does not exist")));
    }

    #[test]
    fn lists_the_main_drive() {
        assert!(list().iter().any(|drive| drive.root == "/" && drive.space.total > 0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_mounts() {
        let line = r"36 35 98:0 /@home /mnt/my\040disk rw,noatime shared:1 - btrfs /dev/sda1 rw";
        let expected = Mount {
            part: "/@home".into(),
            root: "/mnt/my disk".into(),
            kind: "btrfs".into(),
            source: "/dev/sda1".into(),
        };
        assert_eq!(parse_mount(line), Some(expected));
        assert_eq!(parse_mount("nonsense"), None);
        assert_eq!(unescape(r"a\b\134"), r"a\b\");
    }
}
