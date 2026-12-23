//! Compact in-memory file tree.
//!
//! Nodes live in one flat array and names in one shared string. Children form
//! a linked list, so files can come and go without moving other nodes. Ids are
//! never reused, and a parent always has a lower id than its children.
//!
//! A drive has millions of files, so every byte per file counts. What only
//! folders and huge files need is kept apart, and common names are shared.

use std::collections::HashMap;
use std::ops::{Index, IndexMut};
use std::path::MAIN_SEPARATOR;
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

/// A file or folder, as read from the tree.
#[derive(Clone, Copy, Debug)]
pub struct Node {
    logical: u64,
    on_disk: u64,
    pub created: u32,
    pub modified: u32,
    pub accessed: u32,
    parent: NodeId,
    /// Number of files at or below this node.
    pub files: u32,
    pub attributes: u16,
    pub flags: u8,
    /// 0 for none, or 1 to 4.
    pub tag: u8,
}

impl Node {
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

/// How a node is stored.
#[derive(Clone, Copy)]
struct Slot {
    parent: NodeId,
    next_sibling: NodeId,
    name_start: u32,
    created: u32,
    modified: u32,
    accessed: u32,
    /// Size of a file, or position in `Tree::wide` if `is_wide` is set.
    logical: u32,
    on_disk: u32,
    name_len: u16,
    attributes: u16,
    flags: u8,
    tag: u8,
    is_wide: bool,
}

impl Slot {
    fn is_dir(&self) -> bool {
        self.flags & flags::DIR != 0
    }

    fn is_removed(&self) -> bool {
        self.flags & flags::REMOVED != 0
    }
}

/// The rest of a folder, or of a file too big for its slot.
#[derive(Clone, Copy)]
struct Wide {
    logical: u64,
    on_disk: u64,
    first_child: NodeId,
    files: u32,
}

/// Array that grows without moving what it holds, which for a whole drive would
/// take twice the memory for a moment.
#[derive(Default)]
struct Slots(Vec<Vec<Slot>>);

impl Slots {
    const CHUNK: usize = 1 << 16;

    fn len(&self) -> usize {
        self.0.last().map_or(0, |last| (self.0.len() - 1) * Self::CHUNK + last.len())
    }

    fn push(&mut self, slot: Slot) {
        match self.0.last_mut() {
            Some(last) if last.len() < Self::CHUNK => last.push(slot),
            _ => self.0.push(vec![slot]),
        }
    }
}

impl Index<NodeId> for Slots {
    type Output = Slot;

    fn index(&self, id: NodeId) -> &Slot {
        &self.0[id as usize / Self::CHUNK][id as usize % Self::CHUNK]
    }
}

impl IndexMut<NodeId> for Slots {
    fn index_mut(&mut self, id: NodeId) -> &mut Slot {
        &mut self.0[id as usize / Self::CHUNK][id as usize % Self::CHUNK]
    }
}

/// Names seen lately, so that the next file with the same one can share it.
/// Forgets old ones instead of growing.
#[derive(Default)]
struct RecentNames(Vec<RecentName>);

#[derive(Clone, Copy, Default)]
struct RecentName {
    hash: u32,
    start: u32,
    len: u16,
}

impl RecentNames {
    const SIZE: usize = 1 << 18;

    /// Position of a name in `names`, adding it if needed.
    fn place(&mut self, names: &mut String, name: &str) -> usize {
        if self.0.is_empty() {
            self.0 = vec![RecentName::default(); Self::SIZE];
        }
        let mut hash = 0u64;
        for part in name.as_bytes().chunks(8) {
            let mut bytes = [0; 8];
            bytes[..part.len()].copy_from_slice(part);
            hash = (hash.rotate_left(5) ^ u64::from_le_bytes(bytes))
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        let recent = &mut self.0[(hash >> 32) as usize % Self::SIZE];
        let (hash, len) = (hash as u32, name.len() as u16);
        let start = recent.start as usize;
        if (recent.hash, recent.len) == (hash, len)
            && names.as_bytes()[start..start + name.len()] == *name.as_bytes()
        {
            return start;
        }
        let start = push_name(names, name);
        *recent = RecentName { hash, start: start as u32, len };
        start
    }
}

/// Adds a name at the end, in smaller steps than doubling.
fn push_name(names: &mut String, name: &str) -> usize {
    let start = names.len();
    if names.capacity() - start < name.len() {
        names.reserve_exact(name.len().max(start / 4).max(1024));
    }
    names.push_str(name);
    start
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
    slots: Slots,
    wide: Vec<Wide>,
    names: String,
    recent_names: RecentNames,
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
            slots: Slots::default(),
            wide: Vec::new(),
            names: String::new(),
            recent_names: RecentNames::default(),
            unreadable: 0,
            revision: 0,
            epoch: 0,
            changes: Vec::new(),
            blinks: HashMap::new(),
        };
        let entry = Entry { flags: flags::DIR, ..Default::default() };
        tree.push_node(root_name, &entry, NONE, false);
        tree
    }

    /// Number of node slots, including removed nodes.
    #[allow(clippy::len_without_is_empty)] // The root always exists.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn node(&self, id: NodeId) -> Node {
        let slot = &self.slots[id];
        let (logical, on_disk, files) = match self.wide(slot) {
            Some(wide) => (wide.logical, wide.on_disk, wide.files),
            None => (slot.logical as u64, slot.on_disk as u64, 1),
        };
        Node {
            logical,
            on_disk,
            created: slot.created,
            modified: slot.modified,
            accessed: slot.accessed,
            parent: slot.parent,
            files,
            attributes: slot.attributes,
            flags: slot.flags,
            tag: slot.tag,
        }
    }

    fn wide(&self, slot: &Slot) -> Option<&Wide> {
        slot.is_wide.then(|| &self.wide[slot.logical as usize])
    }

    fn first_child(&self, id: NodeId) -> NodeId {
        self.wide(&self.slots[id]).map_or(NONE, |wide| wide.first_child)
    }

    fn set_first_child(&mut self, dir: NodeId, child: NodeId) {
        let slot = &self.slots[dir];
        debug_assert!(slot.is_wide);
        self.wide[slot.logical as usize].first_child = child;
    }

    pub fn name(&self, id: NodeId) -> &str {
        let slot = &self.slots[id];
        let start = slot.name_start as usize;
        &self.names[start..start + slot.name_len as usize]
    }

    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut next = self.first_child(id);
        std::iter::from_fn(move || {
            let id = (next != NONE).then_some(next)?;
            next = self.slots[id].next_sibling;
            Some(id)
        })
    }

    /// Finds a child by name, preferring an exact match over a different case.
    pub fn find_child(&self, dir: NodeId, name: &str) -> Option<NodeId> {
        let exact = self.children(dir).find(|&id| self.name(id) == name);
        if exact.is_some() || CASE_MATTERS && self.separator() == '/' {
            return exact;
        }
        self.children(dir).find(|&id| same_name(self.name(id), name))
    }

    /// What stands between the names in a path. A snapshot may come from
    /// another system, so the root decides.
    pub fn separator(&self) -> char {
        let root = self.name(ROOT);
        if root.starts_with('/') {
            '/'
        } else if root.contains('\\') || root.ends_with(':') {
            '\\'
        } else {
            MAIN_SEPARATOR
        }
    }

    /// Adds a node without linking it to its parent. `share` looks for its name
    /// among recent ones, which pays off when there are many.
    fn push_node(&mut self, name: &str, entry: &Entry, parent: NodeId, share: bool) -> NodeId {
        let id = NodeId::try_from(self.slots.len()).expect("too many files");
        let name_len = u16::try_from(name.len()).expect("name too long");
        let start = if share {
            self.recent_names.place(&mut self.names, name)
        } else {
            push_name(&mut self.names, name)
        };
        let name_start = u32::try_from(start).expect("name pool full");
        u32::try_from(self.names.len()).expect("name pool full");
        let is_dir = entry.flags & flags::DIR != 0;
        let mut logical = 0;
        if is_dir {
            logical = self.wide.len() as u32;
            self.wide.push(Wide { logical: 0, on_disk: 0, first_child: NONE, files: 0 });
        }
        self.slots.push(Slot {
            parent,
            next_sibling: NONE,
            name_start,
            created: 0,
            modified: 0,
            accessed: 0,
            logical,
            on_disk: 0,
            name_len,
            attributes: 0,
            flags: 0,
            tag: 0,
            is_wide: is_dir,
        });
        self.set(id, entry);
        self.unreadable += (entry.flags & flags::UNREADABLE != 0) as u32;
        id
    }

    /// Applies an entry. Folder sizes are totals, so they are left alone.
    fn set(&mut self, id: NodeId, entry: &Entry) {
        let slot = &mut self.slots[id];
        slot.created = entry.created;
        slot.modified = entry.modified;
        slot.accessed = entry.accessed;
        slot.attributes = entry.attributes;
        slot.flags = entry.flags;
        if slot.is_dir() {
            return;
        }
        let counted = entry.flags & flags::HARD_LINK_DUPLICATE == 0;
        let (logical, on_disk) = if counted { (entry.logical, entry.on_disk) } else { (0, 0) };
        if slot.is_wide {
            let wide = &mut self.wide[slot.logical as usize];
            (wide.logical, wide.on_disk) = (logical, on_disk);
        } else if let (Ok(logical), Ok(on_disk)) = (logical.try_into(), on_disk.try_into()) {
            (slot.logical, slot.on_disk) = (logical, on_disk);
        } else {
            slot.is_wide = true;
            slot.logical = self.wide.len() as u32;
            self.wide.push(Wide { logical, on_disk, first_child: NONE, files: 1 });
        }
    }

    /// Adds signed differences to a folder and everything above it.
    fn add_totals(&mut self, mut id: NodeId, logical: i64, on_disk: i64, files: i32) {
        if (logical, on_disk, files) == (0, 0, 0) {
            return;
        }
        while id != NONE {
            let slot = &self.slots[id];
            debug_assert!(slot.is_wide);
            let wide = &mut self.wide[slot.logical as usize];
            wide.logical = wide.logical.wrapping_add_signed(logical);
            wide.on_disk = wide.on_disk.wrapping_add_signed(on_disk);
            wide.files = wide.files.wrapping_add_signed(files);
            id = slot.parent;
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
        let id = self.push_node(name, entry, dir, false);
        self.slots[id].next_sibling = self.first_child(dir);
        self.set_first_child(dir, id);
        let node = self.node(id);
        self.add_totals(dir, node.logical as i64, node.on_disk as i64, node.files as i32);
        self.revision += 1;
        id
    }

    /// Updates a node in place. The kind (file or folder) must stay the same.
    pub fn update(&mut self, id: NodeId, entry: &Entry) {
        let old = self.node(id);
        debug_assert_eq!(old.is_dir(), entry.flags & flags::DIR != 0);
        self.set(id, entry);
        let new = self.node(id);
        if old.is_dir() {
            // Seeing a folder in its parent does not make it readable.
            self.slots[id].flags |= old.flags & flags::UNREADABLE;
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
        let node = self.node(id);
        if node.is_removed() || node.parent == NONE {
            return;
        }
        let next = self.slots[id].next_sibling;
        if self.first_child(node.parent) == id {
            self.set_first_child(node.parent, next);
        } else {
            let previous = self
                .children(node.parent)
                .find(|&sibling| self.slots[sibling].next_sibling == id)
                .expect("node is listed in its parent");
            self.slots[previous].next_sibling = next;
        }
        self.add_totals(
            node.parent,
            (node.logical as i64).wrapping_neg(),
            (node.on_disk as i64).wrapping_neg(),
            -(node.files as i32),
        );
        for id in self.subtree(id) {
            let slot = &mut self.slots[id];
            slot.flags |= flags::REMOVED;
            self.unreadable -= (slot.flags & flags::UNREADABLE != 0) as u32;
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
        if self.slots[dir].is_removed() {
            return;
        }
        if self.first_child(dir) == NONE {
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
        let first = self.slots.len() as NodeId;
        let (mut logical, mut on_disk, mut files) = (0, 0, 0);
        for (name, entry) in listing.iter() {
            let id = self.push_node(name, entry, dir, true);
            self.slots[id].next_sibling = id + 1;
            let node = self.node(id);
            logical += node.logical;
            on_disk += node.on_disk;
            files += node.files;
            ids.push(id);
        }
        if let Some(&last) = ids.last() {
            self.slots[last].next_sibling = NONE;
            self.set_first_child(dir, first);
        }
        self.add_totals(dir, logical as i64, on_disk as i64, files as i32);
        self.revision += 1;
    }

    pub fn set_unreadable(&mut self, dir: NodeId, unreadable: bool) {
        let slot = &mut self.slots[dir];
        if !slot.is_removed() && (slot.flags & flags::UNREADABLE != 0) != unreadable {
            slot.flags ^= flags::UNREADABLE;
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
        (0..self.slots.len() as NodeId).filter(outermost).collect()
    }

    pub fn set_tag(&mut self, id: NodeId, tag: u8) {
        self.slots[id].tag = tag;
        if self.slots[id].is_dir() {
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
            self.slots[id].tag = 0;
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

    /// Gives back memory that was only needed while the tree grew.
    pub fn shrink_to_fit(&mut self) {
        if let Some(last) = self.slots.0.last_mut() {
            last.shrink_to_fit();
        }
        self.wide.shrink_to_fit();
        self.names.shrink_to_fit();
        self.recent_names = RecentNames::default();
    }

    /// Whether `id` is `ancestor` or somewhere below it.
    pub fn is_within(&self, mut id: NodeId, ancestor: NodeId) -> bool {
        while id > ancestor {
            id = self.slots[id].parent;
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
        let separator = self.separator();
        let mut path = String::new();
        for id in self.ancestry(id) {
            if !path.is_empty() && !path.ends_with(separator) {
                path.push(separator);
            }
            path.push_str(self.name(id));
        }
        path
    }

    /// Finds a node from a path relative to the root.
    pub fn find(&self, relative: &str) -> Option<NodeId> {
        relative
            .split(self.separator())
            .filter(|part| !part.is_empty())
            .try_fold(ROOT, |dir, name| self.find_child(dir, name))
    }

    /// Bytes of heap memory held by the tree.
    pub fn memory(&self) -> usize {
        let slots: usize = self.slots.0.iter().map(Vec::capacity).sum();
        slots * size_of::<Slot>() + self.wide.capacity() * size_of::<Wide>() + self.names.capacity()
    }
}

/// Whether names that only differ in case are different files on this system.
pub const CASE_MATTERS: bool = cfg!(target_os = "linux");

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

    #[test]
    fn paths_follow_the_system_of_the_root() {
        for (root, expected) in [("/", "/a/b\\c"), ("/home", "/home/a/b\\c")] {
            let mut tree = Tree::new(root);
            let a = tree.insert(ROOT, "a", &dir());
            let file = tree.insert(a, "b\\c", &file(1));
            assert_eq!(tree.path(file), expected);
            assert_eq!(tree.find("a/b\\c"), Some(file));
            assert_eq!(tree.find("A").is_none(), CASE_MATTERS);
        }
    }

    #[test]
    fn files_of_any_size_add_up() {
        const HUGE: u64 = 5 << 30;
        let mut tree = Tree::new("C:");
        let sub = tree.insert(ROOT, "sub", &dir());
        let limit = u32::MAX as u64;
        let sizes = [limit - 1, limit, limit + 1, HUGE];
        let ids = sizes.map(|size| tree.insert(sub, &size.to_string(), &file(size)));
        for (id, size) in ids.into_iter().zip(sizes) {
            assert_eq!(tree.node(id).size(SizeMode::OnDisk), size);
            assert_eq!((tree.node(id).files, tree.children(id).count()), (1, 0));
        }
        assert_eq!(tree.node(ROOT).size(SizeMode::Logical), sizes.iter().sum());
        // Growing past the limit, and shrinking again.
        tree.update(ids[0], &file(HUGE));
        tree.update(ids[3], &file(7));
        tree.remove(ids[1]);
        let expected = HUGE + limit + 1 + 7;
        assert_eq!(tree.node(ROOT).size(SizeMode::OnDisk), expected);
        assert_eq!(tree.node(ROOT).files, 3);
    }

    #[test]
    fn equal_names_are_stored_once() {
        let mut tree = Tree::new("C:");
        let mut ids = Vec::new();
        let long = "a long name with accents éà.json";
        for i in 0..100 {
            let sub = tree.insert(ROOT, &format!("{i}"), &dir());
            let own = format!("only {i}");
            let items = [(long, file(1)), ("index.js", file(2)), (own.as_str(), file(3))];
            tree.merge(sub, &listing(&items), true, false, &mut ids);
            assert_eq!(ids.iter().map(|&id| tree.name(id)).collect::<Vec<_>>(), items.map(|i| i.0));
        }
        assert!(tree.names.matches(long).count() == 1 && tree.names.matches("index").count() == 1);
        tree.shrink_to_fit();
        assert_eq!(tree.name(tree.find(r"99\index.js").unwrap()), "index.js");
        assert_eq!(tree.node(ROOT).files, 300);
    }

    #[test]
    fn ids_continue_across_chunks() {
        let mut tree = Tree::new("C:");
        let count = Slots::CHUNK as u64 + 10;
        let names: Vec<String> = (0..count).map(|i| i.to_string()).collect();
        let items: Vec<_> = names.iter().map(|name| (name.as_str(), file(1))).collect();
        let mut ids = Vec::new();
        tree.merge(ROOT, &listing(&items), true, false, &mut ids);
        assert_eq!(tree.len() as u64, count + 1);
        assert_eq!(tree.name(ids[Slots::CHUNK]), Slots::CHUNK.to_string());
        assert_eq!(tree.children(ROOT).count() as u64, count);
    }
}
