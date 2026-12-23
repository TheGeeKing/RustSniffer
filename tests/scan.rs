use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use std::time::{Duration, Instant};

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
    assert_eq!(size(&scan, "sub/old".replace('/', "\\").as_str()), None);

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
    let scan =
        Scan::start(Path::new(r"C:\Windows"), Options { watch: false, ..Default::default() })
            .unwrap();
    scan.stop(Pass::Full);
    scan.wait();
    assert!(!scan.is_running(Pass::Full));
    std::thread::sleep(Duration::from_millis(100));
    let revision = scan.tree().revision;
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(scan.tree().revision, revision);
}
