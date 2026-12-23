//! Saved scans.
//!
//! The format is little-endian: a magic string, the drive size, then one record
//! per node with parents before children. Text output of `du` can be read too.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR, Path};
use std::sync::atomic::Ordering;

use crate::drives::Space;
use crate::export::{Progress, Selection};
use crate::scan::Scan;
use crate::tree::{Entry, NodeId, ROOT, SizeMode, Tree, flags};

const MAGIC: &[u8; 8] = b"RSNIFF01";
pub const EXTENSION: &str = "rsnif";
/// Nodes read from the tree each time it is locked.
const CHUNK: usize = 50_000;

/// Saves the selected part of a scan, including tags.
pub fn save(selection: &Selection, path: &Path, progress: &Progress) -> io::Result<()> {
    let mut out = BufWriter::new(File::create(path)?);
    write(selection, &mut out, progress)?;
    out.flush()
}

fn write(selection: &Selection, out: &mut impl Write, progress: &Progress) -> io::Result<()> {
    let filtered = selection.totals();
    out.write_all(MAGIC)?;
    // Free space only makes sense next to the contents of a whole drive.
    let space = selection.scan.space().filter(|_| selection.root == ROOT);
    let space = space.unwrap_or(Space { total: 0, free: 0 });
    out.write_all(&space.total.to_le_bytes())?;
    out.write_all(&space.free.to_le_bytes())?;

    // Position of each saved node in the file, by node id.
    let mut saved: Vec<u32> = Vec::new();
    let mut count = 0u32;
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let done = {
            let tree = selection.scan.tree();
            let end = (saved.len() + CHUNK).min(tree.len());
            for id in saved.len()..end {
                let node = tree.node(id as NodeId);
                let is_root = id == selection.root as usize;
                let parent = node.parent().map_or(u32::MAX, |parent| saved[parent as usize]);
                let wanted = is_root
                    || parent != u32::MAX
                        && !node.is_removed()
                        && filtered.as_ref().is_none_or(|f| f.get(id as NodeId).files > 0);
                if !wanted {
                    saved.push(u32::MAX);
                    continue;
                }
                saved.push(count);
                count += 1;
                let name =
                    if is_root { tree.path(id as NodeId) } else { tree.name(id as NodeId).into() };
                let own = |mode| if node.is_dir() { 0 } else { node.size(mode) };
                buffer.push(1);
                buffer.extend(if is_root { u32::MAX } else { parent }.to_le_bytes());
                buffer.extend(own(SizeMode::Logical).to_le_bytes());
                buffer.extend(own(SizeMode::OnDisk).to_le_bytes());
                buffer.extend(node.created.to_le_bytes());
                buffer.extend(node.modified.to_le_bytes());
                buffer.extend(node.accessed.to_le_bytes());
                buffer.extend(node.attributes.to_le_bytes());
                buffer.extend([node.flags, node.tag]);
                buffer.extend((name.len() as u16).to_le_bytes());
                buffer.extend(name.as_bytes());
            }
            saved.len() == tree.len()
        };
        out.write_all(&buffer)?;
        progress.elements.store(count as u64, Ordering::Relaxed);
        if progress.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        if done {
            return out.write_all(&[0]);
        }
    }
}

/// Opens a snapshot, or a list written by `du`.
pub fn load(path: &Path) -> io::Result<Scan> {
    let mut input = BufReader::new(File::open(path)?);
    let is_snapshot = input.fill_buf()?.starts_with(MAGIC);
    let (tree, space) = if is_snapshot {
        input.consume(MAGIC.len());
        read(&mut input)?
    } else {
        (read_du(input)?, None)
    };
    Ok(Scan::from_snapshot(tree, path.to_owned(), space))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn array<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Reads the part after the magic string. The file may come from anyone, so
/// nothing in it is trusted.
fn read(input: &mut impl Read) -> io::Result<(Tree, Option<Space>)> {
    let total = u64::from_le_bytes(array(input)?);
    let free = u64::from_le_bytes(array(input)?);
    let mut tree: Option<Tree> = None;
    let mut sum = 0u64;
    while array::<1>(input)? != [0] {
        let parent = u32::from_le_bytes(array(input)?);
        let entry = Entry {
            logical: u64::from_le_bytes(array(input)?),
            on_disk: u64::from_le_bytes(array(input)?),
            created: u32::from_le_bytes(array(input)?),
            modified: u32::from_le_bytes(array(input)?),
            accessed: u32::from_le_bytes(array(input)?),
            attributes: u16::from_le_bytes(array(input)?),
            flags: array::<1>(input)?[0] & !flags::REMOVED,
        };
        let tag = array::<1>(input)?[0];
        let mut name = vec![0; u16::from_le_bytes(array(input)?) as usize];
        input.read_exact(&mut name)?;
        let name = String::from_utf8(name).map_err(|_| invalid("a name is not valid text"))?;
        // Totals must fit, or sizes would wrap around.
        sum = entry
            .logical
            .max(entry.on_disk)
            .checked_add(sum)
            .filter(|&sum| sum <= i64::MAX as u64)
            .ok_or_else(|| invalid("sizes are too large"))?;

        let Some(tree) = &mut tree else {
            tree = Some(Tree::new(&name));
            continue;
        };
        if parent as usize >= tree.len() || !tree.node(parent).is_dir() {
            return Err(invalid("an element has no folder"));
        }
        let id = tree.insert(parent, &name, &entry);
        if tag > 4 {
            return Err(invalid("unknown tag"));
        }
        if tag > 0 {
            tree.set_tag(id, tag);
        }
    }
    let tree = tree.ok_or_else(|| invalid("the snapshot is empty"))?;
    let space = (total > 0 && free <= total).then_some(Space { total, free });
    Ok((tree, space))
}

/// Reads lines of `size<tab>path`, with sizes in blocks of 1 KB.
fn read_du(input: impl BufRead) -> io::Result<Tree> {
    let mut sizes: Vec<(String, u64)> = Vec::new();
    for line in input.lines() {
        let line = line.map_err(|_| invalid("not a snapshot or a du list"))?;
        if line.trim().is_empty() {
            continue;
        }
        let (size, path) = line
            .split_once(['\t', ' '])
            .and_then(|(size, path)| Some((size.parse::<u64>().ok()?, path.trim())))
            .ok_or_else(|| invalid("not a snapshot or a du list"))?;
        // Elsewhere, a backslash can be part of a name.
        let path = if cfg!(windows) { path.replace('/', "\\") } else { path.to_owned() };
        let path = path.trim_end_matches(MAIN_SEPARATOR).to_owned();
        let bytes = size.checked_mul(1024).filter(|&b| b <= i64::MAX as u64 / 4096);
        sizes.push((path, bytes.ok_or_else(|| invalid("sizes are too large"))?));
    }
    // The shortest path is the total that du prints last.
    let root = sizes.iter().map(|(path, _)| path).min_by_key(|path| path.len()).cloned();
    let root = root.ok_or_else(|| invalid("the list is empty"))?;
    let known: HashMap<&str, u64> = sizes.iter().map(|(p, s)| (p.as_str(), *s)).collect();

    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for path in known.keys().filter(|path| **path != root) {
        let inside =
            path.strip_prefix(root.as_str()).is_some_and(|r| r.starts_with(MAIN_SEPARATOR));
        let parent = path.rsplit_once(MAIN_SEPARATOR).map(|(parent, _)| parent);
        match parent.filter(|parent| inside && known.contains_key(parent)) {
            Some(parent) => children.entry(parent).or_default().push(path),
            None => return Err(invalid("a path in the list is missing its folder")),
        }
    }

    let mut tree = Tree::new(if root.is_empty() { MAIN_SEPARATOR_STR } else { &root });
    let file = |size| Entry { logical: size, on_disk: size, ..Default::default() };
    let mut stack = vec![(root.as_str(), ROOT)];
    while let Some((path, dir)) = stack.pop() {
        let mut inside = 0;
        for child in children.get(path).into_iter().flatten() {
            let name = &child[path.len() + 1..];
            inside += known[child];
            if name.len() > u16::MAX as usize {
                return Err(invalid("a name is too long"));
            }
            if children.contains_key(child) {
                let entry = Entry { flags: flags::DIR, ..Default::default() };
                stack.push((child, tree.insert(dir, name, &entry)));
            } else {
                tree.insert(dir, name, &file(known[child]));
            }
        }
        // Without `-a`, files only show up in the total of their folder.
        let rest = known[path].saturating_sub(inside);
        if rest > 0 {
            tree.insert(dir, "(files)", &file(rest));
        }
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::Filter;

    fn sample() -> Scan {
        let mut tree = Tree::new(r"C:\");
        let dir = Entry { flags: flags::DIR, ..Default::default() };
        let sub = tree.insert(ROOT, "sub", &dir);
        let entry =
            Entry { logical: 10, on_disk: 4096, modified: 77, attributes: 2, ..Default::default() };
        let a = tree.insert(sub, "é.txt", &entry);
        tree.set_tag(a, 3);
        let gone = tree.insert(sub, "gone", &entry);
        tree.insert(ROOT, "b.jpg", &entry);
        tree.remove(gone);
        Scan::from_snapshot(tree, "x".into(), Some(Space { total: 100, free: 40 }))
    }

    fn round_trip(root: NodeId, filter: &str) -> (Tree, Option<Space>) {
        let scan = sample();
        let filter = Filter::parse(filter, &[]).unwrap();
        let mut bytes = Vec::new();
        write(&Selection { scan: &scan, root, filter }, &mut bytes, &Progress::default()).unwrap();
        read(&mut &bytes[MAGIC.len()..]).unwrap()
    }

    #[test]
    fn keeps_everything() {
        let (tree, space) = round_trip(ROOT, "");
        assert_eq!(space, Some(Space { total: 100, free: 40 }));
        assert_eq!((tree.len(), tree.node(ROOT).size(SizeMode::OnDisk)), (4, 8192));
        let a = tree.node(tree.find("sub\\é.txt").unwrap());
        assert_eq!((a.tag, a.modified, a.attributes), (3, 77, 2));
    }

    #[test]
    fn saves_only_the_selection() {
        let (tree, _) = round_trip(ROOT, "*.jpg");
        assert_eq!(tree.len(), 2);
        let sub = sample().tree().find("sub").unwrap();
        let (tree, space) = round_trip(sub, "");
        assert_eq!((tree.name(ROOT), tree.len(), space), (r"C:\sub", 2, None));
    }

    #[test]
    fn rejects_damaged_files() {
        let scan = sample();
        let mut bytes = Vec::new();
        let selection = Selection { scan: &scan, root: ROOT, filter: None };
        write(&selection, &mut bytes, &Progress::default()).unwrap();
        let bytes = &bytes[MAGIC.len()..];
        for end in 0..bytes.len() {
            assert!(read(&mut &bytes[..end]).is_err(), "cut at {end}");
        }
        // No single wrong byte may cause a panic.
        for i in 0..bytes.len() {
            let mut damaged = bytes.to_vec();
            damaged[i] ^= 0xff;
            let _ = read(&mut &damaged[..]);
        }
    }

    #[test]
    fn reads_du_lists() {
        let tree = read_du(&b"4\t./a/x\n10\t./a\n2\t./b\n12\t.\n"[..]).unwrap();
        let size = |path: &str| tree.node(tree.find(path).unwrap()).size(SizeMode::OnDisk);
        assert_eq!(
            (size(""), size("a"), size(&format!("a{MAIN_SEPARATOR}x"))),
            (12 * 1024, 10 * 1024, 4096)
        );
        assert_eq!(size(&format!("a{MAIN_SEPARATOR}(files)")), 6 * 1024);
        assert!(read_du(&b"hello world\n"[..]).is_err());
        assert!(read_du(&b""[..]).is_err());
    }
}
