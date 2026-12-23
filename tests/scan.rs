use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rustsniffer::scan::Scan;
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
    let scan = Scan::start(path).unwrap();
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
        fs::write(
            dir.0.join(format!("file-with-a-fairly-long-name-{i:05}")),
            b"x",
        )
        .unwrap();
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
    assert!(link.children().is_empty());
    assert_eq!(tree.node(ROOT).size(SizeMode::Logical), 7000);
}

#[test]
fn missing_root_is_an_error() {
    assert!(Scan::start(Path::new(r"C:\rustsniffer-does-not-exist")).is_err());
}
