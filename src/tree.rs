//! Compact in-memory file tree.
//!
//! Nodes live in one flat array and names in one shared string. Children form
//! a linked list, so files can come and go without moving other nodes. Ids are
//! never reused, and a parent always has a lower id than its children.

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub type NodeId = u32;
pub const ROOT: NodeId = 0;
const NONE: NodeId = NodeId::MAX;

/// Past this many logged changes, views start over instead of catching up.
const MAX_CHANGES: usize = 500_000;
/// How long a live change stays visible as a blink.
pub const BLINK: Duration = Duration::from_millis(1500);

pub mod flags {
    pub const DIR: u8 = 1;
    /// Junction, symlink or mount point. Listed but never followed.
    pub const LINK: u8 = 1 << 1;
    /// The directory could not be read, so its size is unknown.
    pub const UNREADABLE: u8 = 1 << 2;
    /// Another hard link to the same data was already counted.
    pub const HARD_LINK_DUPLICATE: u8 = 1 << 3;
    /// NTFS alternate data stream, named `file:stream`.
    pub const STREAM: u8 = 1 << 4;
    pub const REMOVED: u8 = 1 << 5;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SizeMode {
    /// Space actually allocated on disk.
    OnDisk,
    /// File length as reported by the file system.
    Logical,
}

/// Everything known about a file or folder except its name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub logical: u64,
    pub on_disk: u64,
    /// Times are in seconds since 1970, or 0 when unknown.
    pub created: u32,
    pub modified: u32,
    pub accessed: u32,
    /// Low 16 bits of the Windows file attributes.
    pub attributes: u16,
    pub flags: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    logical: u64,
    on_disk: u64,
    pub created: u32,
    pub modified: u32,
    pub accessed: u32,
    name_start: u32,
    parent: NodeId,
    first_child: NodeId,
    next_sibling: NodeId,
    /// Number of files at or below this node.
    pub files: u32,
    name_len: u16,
    pub attributes: u16,
    pub flags: u8,
    /// 0 for none, or 1 to 4.
    pub tag: u8,
}

impl Node {
    fn new(entry: &Entry, name_start: u32, name_len: u16, parent: NodeId) -> Self {
        let mut node = Self {
            logical: 0,
            on_disk: 0,
            created: 0,
            modified: 0,
            accessed: 0,
            name_start,
            parent,
            first_child: NONE,
            next_sibling: NONE,
            files: (entry.flags & flags::DIR == 0) as u32,
            name_len,
            attributes: 0,
            flags: 0,
            tag: 0,
        };
        node.set(entry);
        node
    }

    /// Applies an entry. Folder sizes are totals, so they are left alone.
    fn set(&mut self, entry: &Entry) {
        self.created = entry.created;
        self.modified = entry.modified;
        self.accessed = entry.accessed;
        self.attributes = entry.attributes;
        self.flags = entry.flags;
        if !self.is_dir() {
            let counted = entry.flags & flags::HARD_LINK_DUPLICATE == 0;
            self.logical = if counted { entry.logical } else { 0 };
            self.on_disk = if counted { entry.on_disk } else { 0 };
        }
    }

    pub fn is_dir(&self) -> bool {
        self.flags & flags::DIR != 0
    }

    pub fn is_removed(&self) -> bool {
        self.flags & flags::REMOVED != 0
    }

    pub fn size(&self, mode: SizeMode) -> u64 {
        match mode {
            SizeMode::OnDisk => self.on_disk,
            SizeMode::Logical => self.logical,
        }
    }

    pub fn parent(&self) -> Option<NodeId> {
        (self.parent != NONE).then_some(self.parent)
    }
}

/// The contents of one directory, built without holding the tree lock.
#[derive(Default)]
pub struct Listing {
    names: String,
    entries: Vec<(Entry, u16)>,
}

impl Listing {
    pub fn clear(&mut self) {
        self.names.clear();
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, name: impl Iterator<Item = char>, entry: Entry) {
        let start = self.names.len();
        self.names.extend(name);
        let len = u16::try_from(self.names.len() - start).expect("file name too long");
        self.entries.push((entry, len));
    }

    pub fn entries_mut(&mut self) -> impl Iterator<Item = &mut Entry> {
        self.entries.iter_mut().map(|(entry, _)| entry)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Entry)> {
        let mut start = 0;
        self.entries.iter().map(move |(entry, len)| {
            let end = start + *len as usize;
            let name = &self.names[start..end];
            start = end;
            (name, entry)
        })
    }
}

pub struct Tree {
    nodes: Vec<Node>,
    names: String,
    /// Number of folders marked as unreadable.
    unreadable: u32,
    /// Bumped on every change, so views know when to lay out again.
    pub revision: u64,
    /// Bumped when `changes` alone cannot bring a filtered view up to date.
    pub epoch: u64,
    /// Existing nodes that changed, oldest first. New nodes are not listed.
    pub changes: Vec<NodeId>,
    /// Recent changes reported by the file system.
    pub blinks: HashMap<NodeId, Instant>,
}

impl Tree {
    pub fn new(root_name: &str) -> Self {
        let mut tree = Self {
            nodes: Vec::new(),
            names: String::new(),
            unreadable: 0,
            revision: 0,
            epoch: 0,
            changes: Vec::new(),
            blinks: HashMap::new(),
        };
        let entry = Entry { flags: flags::DIR, ..Default::default() };
        tree.push_node(root_name, &entry, NONE);
        tree
    }

    /// Number of node slots, including removed nodes.
    #[allow(clippy::len_without_is_empty)] // The root always exists.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn name(&self, id: NodeId) -> &str {
        let node = self.node(id);
        let start = node.name_start as usize;
        &self.names[start..start + node.name_len as usize]
    }

    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut next = self.node(id).first_child;
        std::iter::from_fn(move || {
            let id = (next != NONE).then_some(next)?;
            next = self.node(id).next_sibling;
            Some(id)
        })
    }

    /// Finds a child by name, preferring an exact match over a different case.
    pub fn find_child(&self, dir: NodeId, name: &str) -> Option<NodeId> {
        self.children(dir)
            .find(|&id| self.name(id) == name)
            .or_else(|| self.children(dir).find(|&id| same_name(self.name(id), name)))
    }

    fn push_node(&mut self, name: &str, entry: &Entry, parent: NodeId) -> NodeId {
        let id = NodeId::try_from(self.nodes.len()).expect("too many files");
        let start = u32::try_from(self.names.len()).expect("name pool full");
        self.names.push_str(name);
        u32::try_from(self.names.len()).expect("name pool full");
        let len = u16::try_from(name.len()).expect("name too long");
        self.nodes.push(Node::new(entry, start, len, parent));
        self.unreadable += (entry.flags & flags::UNREADABLE != 0) as u32;
        id
    }

    /// Adds signed differences to a node and everything above it.
    fn add_totals(&mut self, mut id: NodeId, logical: i64, on_disk: i64, files: i32) {
        if (logical, on_disk, files) == (0, 0, 0) {
            return;
        }
        while id != NONE {
            let node = &mut self.nodes[id as usize];
            node.logical = node.logical.wrapping_add_signed(logical);
            node.on_disk = node.on_disk.wrapping_add_signed(on_disk);
            node.files = node.files.wrapping_add_signed(files);
            id = node.parent;
        }
    }

    fn log_change(&mut self, id: NodeId) {
        if self.changes.len() >= MAX_CHANGES {
            self.restart_views();
        } else {
            self.changes.push(id);
        }
    }

    fn restart_views(&mut self) {
        self.changes.clear();
        self.epoch += 1;
    }

    /// Adds one file or folder to a directory.
    pub fn insert(&mut self, dir: NodeId, name: &str, entry: &Entry) -> NodeId {
        let id = self.push_node(name, entry, dir);
        self.nodes[id as usize].next_sibling = self.nodes[dir as usize].first_child;
        self.nodes[dir as usize].first_child = id;
        let node = self.nodes[id as usize];
        self.add_totals(dir, node.logical as i64, node.on_disk as i64, node.files as i32);
        self.revision += 1;
        id
    }

    /// Updates a node in place. The kind (file or folder) must stay the same.
    pub fn update(&mut self, id: NodeId, entry: &Entry) {
        let old = self.nodes[id as usize];
        debug_assert_eq!(old.is_dir(), entry.flags & flags::DIR != 0);
        let node = &mut self.nodes[id as usize];
        node.set(entry);
        let new = *node;
        if old.is_dir() {
            // Seeing a folder in its parent does not make it readable.
            self.nodes[id as usize].flags |= old.flags & flags::UNREADABLE;
            // Folder dates and attributes are not used by filters.
            return;
        }
        let changed = (old.logical, old.on_disk, old.attributes, old.flags)
            != (new.logical, new.on_disk, new.attributes, new.flags)
            || (old.created, old.modified, old.accessed)
                != (new.created, new.modified, new.accessed);
        if changed {
            self.add_totals(
                new.parent,
                new.logical.wrapping_sub(old.logical) as i64,
                new.on_disk.wrapping_sub(old.on_disk) as i64,
                0,
            );
            self.log_change(id);
            self.revision += 1;
        }
    }

    /// Removes a node and everything below it.
    pub fn remove(&mut self, id: NodeId) {
        let node = self.nodes[id as usize];
        if node.is_removed() || node.parent == NONE {
            return;
        }
        let parent = node.parent as usize;
        if self.nodes[parent].first_child == id {
            self.nodes[parent].first_child = node.next_sibling;
        } else {
            let previous = self
                .children(node.parent)
                .find(|&sibling| self.node(sibling).next_sibling == id)
                .expect("node is listed in its parent");
            self.nodes[previous as usize].next_sibling = node.next_sibling;
        }
        self.add_totals(
            node.parent,
            (node.logical as i64).wrapping_neg(),
            (node.on_disk as i64).wrapping_neg(),
            -(node.files as i32),
        );
        for id in self.subtree(id) {
            let node = &mut self.nodes[id as usize];
            node.flags |= flags::REMOVED;
            self.unreadable -= (node.flags & flags::UNREADABLE != 0) as u32;
            self.log_change(id);
        }
        self.revision += 1;
    }

    /// Makes a directory match a fresh listing, and writes the node id of each
    /// listed entry to `ids`. Known entries keep their id, tag and contents.
    ///
    /// With `complete` unset, entries missing from the listing are kept. With
    /// `keep_counted` set, a hard link that is counted now stays counted.
    pub fn merge(
        &mut self,
        dir: NodeId,
        listing: &Listing,
        complete: bool,
        keep_counted: bool,
        ids: &mut Vec<NodeId>,
    ) {
        ids.clear();
        if self.nodes[dir as usize].is_removed() {
            return;
        }
        if self.nodes[dir as usize].first_child == NONE {
            self.append_all(dir, listing, ids);
            return;
        }

        let (matches, missing) = {
            let mut known: HashMap<&str, NodeId> =
                self.children(dir).map(|id| (self.name(id), id)).collect();
            let matches: Vec<_> = listing.iter().map(|(name, _)| known.remove(name)).collect();
            (matches, known.into_values().collect::<Vec<_>>())
        };
        if complete {
            for id in missing {
                self.remove(id);
            }
        }
        for ((name, entry), known) in listing.iter().zip(matches) {
            let id = match known {
                Some(id) if self.node(id).is_dir() == (entry.flags & flags::DIR != 0) => {
                    let mut entry = *entry;
                    let counted = self.node(id).flags & flags::HARD_LINK_DUPLICATE == 0;
                    if keep_counted && counted {
                        entry.flags &= !flags::HARD_LINK_DUPLICATE;
                    }
                    self.update(id, &entry);
                    id
                }
                Some(id) => {
                    self.remove(id);
                    self.insert(dir, name, entry)
                }
                None => self.insert(dir, name, entry),
            };
            ids.push(id);
        }
    }

    /// Fast path for a directory seen for the first time.
    fn append_all(&mut self, dir: NodeId, listing: &Listing, ids: &mut Vec<NodeId>) {
        let first = self.nodes.len() as NodeId;
        let (mut logical, mut on_disk, mut files) = (0, 0, 0);
        self.nodes.reserve(listing.len());
        for (name, entry) in listing.iter() {
            let id = self.push_node(name, entry, dir);
            let node = &mut self.nodes[id as usize];
            node.next_sibling = id + 1;
            logical += node.logical;
            on_disk += node.on_disk;
            files += node.files;
            ids.push(id);
        }
        if let Some(&last) = ids.last() {
            self.nodes[last as usize].next_sibling = NONE;
            self.nodes[dir as usize].first_child = first;
        }
        self.add_totals(dir, logical as i64, on_disk as i64, files as i32);
        self.revision += 1;
    }

    pub fn set_unreadable(&mut self, dir: NodeId, unreadable: bool) {
        let node = &mut self.nodes[dir as usize];
        if !node.is_removed() && (node.flags & flags::UNREADABLE != 0) != unreadable {
            node.flags ^= flags::UNREADABLE;
            if unreadable {
                self.unreadable += 1;
            } else {
                self.unreadable -= 1;
            }
            self.revision += 1;
        }
    }

    /// Number of folders whose contents could not be read.
    pub fn unreadable(&self) -> u32 {
        self.unreadable
    }

    /// Folders that could not be read, without those inside another one.
    pub fn unreadable_folders(&self) -> Vec<NodeId> {
        let closed = |id: NodeId| {
            self.node(id).flags & (flags::UNREADABLE | flags::REMOVED) == flags::UNREADABLE
        };
        let outermost = |&id: &NodeId| {
            let above = std::iter::successors(self.node(id).parent(), |&id| self.node(id).parent());
            closed(id) && !above.into_iter().any(closed)
        };
        (0..self.nodes.len() as NodeId).filter(outermost).collect()
    }

    pub fn set_tag(&mut self, id: NodeId, tag: u8) {
        self.nodes[id as usize].tag = tag;
        if self.nodes[id as usize].is_dir() {
            // Everything below inherits the tag.
            self.restart_views();
        } else {
            self.log_change(id);
        }
        self.revision += 1;
    }

    /// Clears the tags of a node and everything below it.
    pub fn clear_tags(&mut self, id: NodeId) {
        for id in self.subtree(id) {
            self.nodes[id as usize].tag = 0;
        }
        self.restart_views();
        self.revision += 1;
    }

    /// Marks a node as just changed on disk.
    pub fn blink(&mut self, id: NodeId) {
        let now = Instant::now();
        if self.blinks.len() > 1000 {
            self.blinks.retain(|_, at| now.duration_since(*at) < BLINK);
        }
        self.blinks.insert(id, now);
        self.revision += 1;
    }

    /// Ids of a node and everything below it, parents first.
    pub fn subtree(&self, id: NodeId) -> Vec<NodeId> {
        let mut ids = vec![id];
        let mut next = 0;
        while next < ids.len() {
            ids.extend(self.children(ids[next]));
            next += 1;
        }
        ids
    }

    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
    }

    /// Whether `id` is `ancestor` or somewhere below it.
    pub fn is_within(&self, mut id: NodeId, ancestor: NodeId) -> bool {
        while id > ancestor {
            id = self.node(id).parent;
        }
        id == ancestor
    }

    /// Ids from the root down to `id`, both included.
    pub fn ancestry(&self, id: NodeId) -> Vec<NodeId> {
        let mut chain = vec![id];
        while let Some(parent) = self.node(chain[chain.len() - 1]).parent() {
            chain.push(parent);
        }
        chain.reverse();
        chain
    }

    /// Full path of a node, starting with the scanned root.
    pub fn path(&self, id: NodeId) -> String {
        let mut path = String::new();
        for id in self.ancestry(id) {
            if !path.is_empty() && !path.ends_with('\\') {
                path.push('\\');
            }
            path.push_str(self.name(id));
        }
        path
    }

    /// Finds a node from a path relative to the root.
    pub fn find(&self, relative: &str) -> Option<NodeId> {
        relative
            .split('\\')
            .filter(|part| !part.is_empty())
            .try_fold(ROOT, |dir, name| self.find_child(dir, name))
    }

    /// Bytes of heap memory held by the tree.
    pub fn memory(&self) -> usize {
        self.nodes.capacity() * size_of::<Node>() + self.names.capacity()
    }
}

/// Compares names the way Windows does, ignoring case.
pub fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
        || (!(a.is_ascii() && b.is_ascii()) && a.to_lowercase() == b.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(size: u64) -> Entry {
        Entry { logical: size, on_disk: size, ..Default::default() }
    }

    fn dir() -> Entry {
        Entry { flags: flags::DIR, ..Default::default() }
    }

    fn listing(items: &[(&str, Entry)]) -> Listing {
        let mut listing = Listing::default();
        for (name, entry) in items {
            listing.push(name.chars(), *entry);
        }
        listing
    }

    fn size(tree: &Tree, path: &str) -> u64 {
        tree.node(tree.find(path).unwrap()).size(SizeMode::Logical)
    }

    /// root { sub { a: 10, b: 20 }, c: 5 }
    fn sample() -> Tree {
        let mut tree = Tree::new(r"C:\");
        let mut ids = Vec::new();
        tree.merge(ROOT, &listing(&[("sub", dir()), ("c", file(5))]), true, false, &mut ids);
        let sub = ids[0];
        tree.merge(sub, &listing(&[("a", file(10)), ("b", file(20))]), true, false, &mut ids);
        tree
    }

    #[test]
    fn insert_update_and_remove_keep_totals() {
        let mut tree = sample();
        assert_eq!(size(&tree, ""), 35);
        let sub = tree.find("sub").unwrap();
        tree.insert(sub, "new", &file(100));
        assert_eq!((size(&tree, "sub"), size(&tree, "")), (130, 135));
        tree.update(tree.find(r"sub\a").unwrap(), &file(1));
        assert_eq!((size(&tree, "sub"), size(&tree, "")), (121, 126));
        // Middle, then whole folder.
        tree.remove(tree.find(r"sub\a").unwrap());
        assert_eq!(tree.children(sub).count(), 2);
        assert_eq!(tree.node(ROOT).files, 3);
        tree.remove(sub);
        assert_eq!((size(&tree, ""), tree.node(ROOT).files), (5, 1));
        assert!(tree.find("sub").is_none());
    }

    #[test]
    fn merge_keeps_ids_and_tags() {
        let mut tree = sample();
        let (sub, a) = (tree.find("sub").unwrap(), tree.find(r"sub\a").unwrap());
        tree.set_tag(a, 2);
        let mut ids = Vec::new();
        let fresh = listing(&[("a", file(11)), ("z", file(3))]);
        tree.merge(sub, &fresh, true, false, &mut ids);
        assert_eq!(ids[0], a);
        assert_eq!(tree.node(a).tag, 2);
        assert_eq!((size(&tree, "sub"), size(&tree, "")), (14, 19));
        assert!(tree.find(r"sub\b").is_none());

        // A partial listing must not remove anything.
        tree.merge(sub, &listing(&[("z", file(4))]), false, false, &mut ids);
        assert_eq!(size(&tree, "sub"), 15);
    }

    #[test]
    fn merge_replaces_a_file_that_became_a_folder() {
        let mut tree = sample();
        let mut ids = Vec::new();
        tree.merge(ROOT, &listing(&[("sub", dir()), ("c", dir())]), true, false, &mut ids);
        assert!(tree.node(tree.find("c").unwrap()).is_dir());
        assert_eq!((size(&tree, ""), tree.node(ROOT).files), (30, 2));
    }

    #[test]
    fn finds_names_in_any_case() {
        let mut tree = sample();
        tree.insert(ROOT, "Été", &file(1));
        assert_eq!(tree.find("SUB\\A"), tree.find("sub\\a"));
        assert!(tree.find("été").is_some());
        assert!(tree.is_within(tree.find("sub\\a").unwrap(), tree.find("sub").unwrap()));
        assert!(!tree.is_within(tree.find("c").unwrap(), tree.find("sub").unwrap()));
    }
}
