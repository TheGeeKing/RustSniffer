use std::fs;
#[cfg(windows)]
use std::os::windows::io::OwnedHandle;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

use std::time::{Duration, Instant};

#[cfg(windows)]
use rustsniffer::elevated::{self, Launch};
use rustsniffer::scan::{Options, Pass, Scan};
use rustsniffer::tree::{NodeId, ROOT, SizeMode, Tree, flags};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rustsniffer-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scan(path: &Path) -> Scan {
    let scan = Scan::start(path, Options { watch: false, ..Default::default() }).unwrap();
    scan.wait();
    scan
}

fn find(tree: &Tree, name: &str) -> NodeId {
    (0..tree.len() as NodeId)
        .find(|&id| tree.name(id) == name)
        .unwrap_or_else(|| panic!("{name} not found"))
}

#[test]
fn totals_roll_up_to_every_ancestor() {
    let dir = TempDir::new("totals");
    fs::create_dir_all(dir.0.join("a/b")).unwrap();
    fs::create_dir(dir.0.join("empty")).unwrap();
    fs::write(dir.0.join("top.bin"), vec![1; 1000]).unwrap();
    fs::write(dir.0.join("a/mid.bin"), vec![1; 20_000]).unwrap();
    fs::write(dir.0.join("a/b/été.bin"), vec![1; 300_000]).unwrap();

    let scan = scan(&dir.0);
    let tree = scan.tree();
    let logical = |id| tree.node(id).size(SizeMode::Logical);
    assert_eq!(tree.len(), 7);
    assert_eq!(logical(ROOT), 321_000);
    assert_eq!(tree.node(ROOT).files, 3);
    assert_eq!(logical(find(&tree, "a")), 320_000);
    assert_eq!(logical(find(&tree, "b")), 300_000);
    assert_eq!(logical(find(&tree, "empty")), 0);
    assert!(tree.node(ROOT).size(SizeMode::OnDisk) >= 320_000);
    assert_eq!(
        PathBuf::from(tree.path(find(&tree, "été.bin"))),
        dir.0.join("a").join("b").join("été.bin")
    );
}

#[test]
fn reads_directories_larger_than_one_buffer() {
    let dir = TempDir::new("large");
    for i in 0..2000 {
        fs::write(dir.0.join(format!("file-with-a-fairly-long-name-{i:05}")), b"x").unwrap();
    }
    let scan = scan(&dir.0);
    let tree = scan.tree();
    assert_eq!(tree.node(ROOT).files, 2000);
    assert_eq!(tree.node(ROOT).size(SizeMode::Logical), 2000);
}

#[cfg(windows)]
#[test]
fn reads_paths_longer_than_max_path() {
    let dir = TempDir::new("long");
    let mut path = PathBuf::from(format!(r"\\?\{}", dir.0.display()));
    for _ in 0..8 {
        path.push("d".repeat(60));
    }
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("deep.bin"), vec![1; 500]).unwrap();
    let scan = scan(&dir.0);
    assert_eq!(scan.tree().node(ROOT).size(SizeMode::Logical), 500);
    assert_eq!(scan.unreadable(), 0);
    drop(scan);
    fs::remove_dir_all(format!(r"\\?\{}", dir.0.display())).unwrap();
}

#[test]
fn hard_links_count_once() {
    let dir = TempDir::new("hardlink");
    fs::write(dir.0.join("one"), vec![1; 50_000]).unwrap();
    fs::hard_link(dir.0.join("one"), dir.0.join("two")).unwrap();
    let scan = scan(&dir.0);
    let tree = scan.tree();
    assert_eq!(tree.node(ROOT).files, 2);
    assert_eq!(tree.node(ROOT).size(SizeMode::Logical), 50_000);
}

#[cfg(windows)]
#[test]
fn junctions_are_listed_but_not_followed() {
    let dir = TempDir::new("junction");
    fs::create_dir(dir.0.join("real")).unwrap();
    fs::write(dir.0.join("real/data"), vec![1; 7000]).unwrap();
    // A junction to the parent would loop forever if it were followed.
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(dir.0.join("loop"))
        .arg(&dir.0)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");

    let scan = scan(&dir.0);
    let tree = scan.tree();
    let link = tree.node(find(&tree, "loop"));
    assert_ne!(link.flags & flags::LINK, 0);
    assert_eq!(tree.children(find(&tree, "loop")).count(), 0);
    assert_eq!(tree.node(ROOT).size(SizeMode::Logical), 7000);
}

#[test]
fn missing_root_is_an_error() {
    assert!(Scan::start(Path::new(r"C:\rustsniffer-does-not-exist"), Options::default()).is_err());
}

fn size(scan: &Scan, path: &str) -> Option<u64> {
    let tree = scan.tree();
    tree.find(path).map(|id| tree.node(id).size(SizeMode::Logical))
}

/// Waits for a condition that depends on change notifications.
fn eventually(what: &str, condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn rescans_pick_up_changes_and_keep_hard_links_right() {
    let dir = TempDir::new("rescan");
    fs::create_dir(dir.0.join("sub")).unwrap();
    fs::write(dir.0.join("sub/one"), vec![1; 50_000]).unwrap();
    fs::hard_link(dir.0.join("sub/one"), dir.0.join("sub/two")).unwrap();
    fs::write(dir.0.join("sub/old"), vec![1; 10]).unwrap();
    let scan = scan(&dir.0);
    assert_eq!(size(&scan, ""), Some(50_010));

    fs::remove_file(dir.0.join("sub/old")).unwrap();
    fs::write(dir.0.join("sub/new"), vec![1; 300]).unwrap();
    let sub = scan.tree().find("sub").unwrap();
    scan.rescan_folder(sub);
    eventually("folder rescan", || !scan.is_running(Pass::Folder));
    assert_eq!(size(&scan, ""), Some(50_300));
    assert_eq!(size(&scan, &format!("sub{MAIN_SEPARATOR}old")), None);

    scan.rescan();
    scan.wait();
    assert_eq!(size(&scan, ""), Some(50_300));
    assert_eq!(scan.tree().find("sub"), Some(sub));
}

#[test]
fn live_changes_show_up() {
    let dir = TempDir::new("live");
    fs::write(dir.0.join("a"), vec![1; 100]).unwrap();
    let scan = Scan::start(&dir.0, Options::default()).unwrap();
    scan.wait();
    assert!(scan.is_watching());

    fs::write(dir.0.join("a"), vec![1; 250]).unwrap();
    eventually("modify", || size(&scan, "a") == Some(250));

    // A folder moved in reports only itself, not what it contains.
    let outside = TempDir::new("live-outside");
    fs::create_dir_all(outside.0.join("moved/deep")).unwrap();
    fs::write(outside.0.join("moved/deep/b"), vec![1; 1000]).unwrap();
    fs::rename(outside.0.join("moved"), dir.0.join("moved")).unwrap();
    eventually("move in", || size(&scan, "moved") == Some(1000));

    fs::rename(dir.0.join("a"), dir.0.join("renamed")).unwrap();
    eventually("rename", || size(&scan, "a").is_none() && size(&scan, "renamed") == Some(250));

    fs::remove_dir_all(dir.0.join("moved")).unwrap();
    eventually("delete", || size(&scan, "") == Some(250));
    assert_eq!(scan.tree().node(ROOT).files, 1);
}

#[test]
fn live_updates_outlast_the_thread_that_started_them() {
    let dir = TempDir::new("live-thread");
    fs::write(dir.0.join("a"), vec![1; 100]).unwrap();
    let path = dir.0.clone();
    let start = move || Scan::start(&path, Options::default()).unwrap();
    let scan = std::thread::spawn(start).join().unwrap();
    scan.wait();
    // Windows ends requests of a finished thread a moment later.
    std::thread::sleep(Duration::from_millis(200));
    assert!(scan.is_watching());
    fs::write(dir.0.join("b"), vec![1; 250]).unwrap();
    eventually("create", || size(&scan, "b") == Some(250));
}

/// Takes the right to list a folder away from everyone, or gives it back.
#[cfg(windows)]
fn set_closed(folder: &Path, closed: bool) {
    let mut command = Command::new("icacls");
    command.arg(folder);
    match closed {
        true => command.args(["/deny", "*S-1-1-0:(RD)"]),
        false => command.args(["/remove:d", "*S-1-1-0"]),
    };
    assert!(command.output().unwrap().status.success());
}

/// Starts the helper without asking for administrator rights.
#[cfg(windows)]
fn launch_helper(pipe: &str) -> std::io::Result<OwnedHandle> {
    let program = env!("CARGO_BIN_EXE_rustsniffer");
    Ok(Command::new(program).args([elevated::COMMAND, pipe, elevated::VERSION]).spawn()?.into())
}

#[cfg(windows)]
#[test]
fn closed_folders_are_added_without_a_new_scan() {
    let dir = TempDir::new("closed");
    let closed = dir.0.join("closed");
    fs::create_dir_all(closed.join("deep/er")).unwrap();
    fs::write(dir.0.join("open"), vec![1; 100]).unwrap();
    fs::write(closed.join("a"), vec![1; 1000]).unwrap();
    fs::write(closed.join("deep/er/\u{e9}t\u{e9}"), vec![1; 5000]).unwrap();
    fs::hard_link(dir.0.join("open"), closed.join("link")).unwrap();

    set_closed(&closed, true);
    let scan = scan(&dir.0);
    if scan.unreadable() == 0 {
        // Administrators read everything, so there is nothing to test.
        set_closed(&closed, false);
        return;
    }
    assert_eq!((scan.unreadable(), size(&scan, "")), (1, Some(100)));
    let read = |launch: Launch| {
        scan.read_closed(launch);
        eventually("closed folders", || !scan.is_running(Pass::Closed));
    };

    // Refused, failed and still closed: nothing changes.
    read(Box::new(|_| Err(std::io::Error::from_raw_os_error(1223))));
    assert_eq!((scan.unreadable(), scan.log_total()), (1, 1));
    read(Box::new(|_| Ok(Command::new("whoami").spawn()?.into())));
    assert_eq!((scan.unreadable(), scan.log_total()), (1, 2));
    // Run by an administrator, the helper may read everything right away.
    if !elevated::is_admin() {
        read(Box::new(launch_helper));
        assert_eq!((scan.unreadable(), size(&scan, "")), (1, Some(100)));
    }

    // The helper has rights that the scan did not have.
    set_closed(&closed, false);
    read(Box::new(launch_helper));
    assert_eq!((scan.unreadable(), size(&scan, "")), (0, Some(6100)));
    assert_eq!(size(&scan, r"closed\deep\er"), Some(5000));
    assert_eq!(size(&scan, r"closed\link"), Some(0));

    // A new scan keeps what is known, and offers to read it again.
    set_closed(&closed, true);
    scan.rescan();
    scan.wait();
    assert_eq!((scan.unreadable(), size(&scan, "")), (1, Some(6100)));
    set_closed(&closed, false);
}

#[cfg(windows)]
#[test]
fn stopping_keeps_unread_folders_closed() {
    let dir = TempDir::new("closed-stop");
    let folders: Vec<_> = (0..3).map(|i| dir.0.join(format!("closed{i}"))).collect();
    for folder in &folders {
        fs::create_dir(folder).unwrap();
        set_closed(folder, true);
    }
    let scan = scan(&dir.0);
    let expected = scan.unreadable();
    let (allow, prompt) = std::sync::mpsc::channel::<()>();
    scan.read_closed(Box::new(move |pipe| {
        let _ = prompt.recv();
        launch_helper(pipe)
    }));
    if expected > 0 {
        assert!(scan.is_running(Pass::Closed));
    }
    scan.stop(Pass::Closed);
    folders.iter().for_each(|folder| set_closed(folder, false));
    drop(allow);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!scan.is_running(Pass::Closed));
    assert_eq!(scan.unreadable(), expected);
}

#[cfg(windows)]
#[test]
fn streams_are_listed_when_asked() {
    let dir = TempDir::new("streams");
    fs::write(dir.0.join("file"), vec![1; 10]).unwrap();
    fs::write(dir.0.join("file:hidden"), vec![1; 5000]).unwrap();
    assert_eq!(size(&scan(&dir.0), ""), Some(10));

    let scan = Scan::start(&dir.0, Options { streams: true, ..Default::default() }).unwrap();
    scan.wait();
    assert_eq!(size(&scan, "file:hidden"), Some(5000));
    fs::remove_file(dir.0.join("file")).unwrap();
    eventually("stream removal", || size(&scan, "") == Some(0));
}

#[test]
fn stopping_ends_the_pass() {
    let folder = Path::new(if cfg!(windows) { r"C:\Windows" } else { "/usr" });
    let scan = Scan::start(folder, Options { watch: false, ..Default::default() }).unwrap();
    scan.stop(Pass::Full);
    scan.wait();
    assert!(!scan.is_running(Pass::Full));
    std::thread::sleep(Duration::from_millis(100));
    let revision = scan.tree().revision;
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(scan.tree().revision, revision);
}

#[cfg(unix)]
#[test]
fn links_are_listed_but_not_followed() {
    let dir = TempDir::new("symlink");
    fs::create_dir(dir.0.join("real")).unwrap();
    fs::write(dir.0.join("real/data"), vec![1; 7000]).unwrap();
    std::os::unix::fs::symlink(&dir.0, dir.0.join("loop")).unwrap();

    let scan = scan(&dir.0);
    let tree = scan.tree();
    let link = find(&tree, "loop");
    assert_ne!(tree.node(link).flags & flags::LINK, 0);
    assert_eq!(tree.children(link).count(), 0);
    assert_eq!(tree.node(find(&tree, "real")).size(SizeMode::Logical), 7000);
}

#[cfg(unix)]
#[test]
fn other_volumes_are_not_followed() {
    let scan = scan(Path::new("/dev"));
    let tree = scan.tree();
    // A volume of its own on Linux, and a folder of the same one on macOS.
    let expected = if cfg!(target_os = "linux") { 0 } else { tree.children(ROOT).count() };
    if let Some(volume) = tree.find("pts") {
        assert!(tree.children(volume).count() <= expected);
    }
}

#[cfg(unix)]
#[test]
fn a_folder_that_was_replaced_is_read_again() {
    let dir = TempDir::new("live-replace");
    fs::create_dir_all(dir.0.join("folder/old")).unwrap();
    let scan = Scan::start(&dir.0, Options::default()).unwrap();
    scan.wait();

    // Within the time that changes are grouped.
    fs::remove_dir_all(dir.0.join("folder")).unwrap();
    fs::create_dir_all(dir.0.join("folder/new")).unwrap();
    fs::write(dir.0.join("folder/new/a"), vec![1; 100]).unwrap();
    eventually("replace", || size(&scan, "folder/new/a") == Some(100));
    eventually("old contents", || size(&scan, "folder/old").is_none());

    // The new folder reports its own changes.
    fs::write(dir.0.join("folder/new/b"), vec![1; 50]).unwrap();
    eventually("change inside", || size(&scan, "") == Some(150));
}

#[cfg(target_os = "linux")]
#[test]
fn names_only_differing_in_case_are_different_files() {
    let dir = TempDir::new("case");
    fs::write(dir.0.join("Makefile"), vec![1; 100]).unwrap();
    let scan = Scan::start(&dir.0, Options::default()).unwrap();
    scan.wait();
    fs::write(dir.0.join("makefile"), vec![1; 20]).unwrap();
    eventually("second file", || size(&scan, "") == Some(120));
    assert_eq!(size(&scan, "Makefile"), Some(100));
}

#[cfg(unix)]
#[test]
fn closed_folders_are_counted() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("closed-unix");
    let closed = dir.0.join("closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    // The superuser can read it anyway.
    let expected = fs::read_dir(&closed).is_err() as u64;
    let scan = scan(&dir.0);
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(scan.unreadable(), expected);
    assert!(!scan.can_read_closed());
}
