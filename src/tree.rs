//! Compact in-memory file tree.
//!
//! Nodes live in one flat array and names in one shared string. A directory's
//! children are always stored next to each other, so a parent only needs the
//! index of the first child and a count.

use std::ops::Range;

pub type NodeId = u32;
pub const ROOT: NodeId = 0;
const NO_PARENT: NodeId = NodeId::MAX;

pub mod flags {
    pub const DIR: u8 = 1;
    /// Junction, symlink or mount point. Listed but never followed.
    pub const LINK: u8 = 1 << 1;
    /// The directory could not be read, so its size is unknown.
    pub const UNREADABLE: u8 = 1 << 2;
    /// Another hard link to the same data was already counted.
    pub const HARD_LINK_DUPLICATE: u8 = 1 << 3;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeMode {
    /// Space actually allocated on disk.
    OnDisk,
    /// File length as reported by the file system.
    Logical,
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    logical: u64,
    on_disk: u64,
    name_start: u32,
    parent: NodeId,
    first_child: u32,
    child_count: u32,
    /// Number of files at or below this node.
    pub files: u32,
    name_len: u16,
    pub flags: u8,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.flags & flags::DIR != 0
    }

    pub fn size(&self, mode: SizeMode) -> u64 {
        match mode {
            SizeMode::OnDisk => self.on_disk,
            SizeMode::Logical => self.logical,
        }
    }

    pub fn parent(&self) -> Option<NodeId> {
        (self.parent != NO_PARENT).then_some(self.parent)
    }

    pub fn children(&self) -> Range<NodeId> {
        self.first_child..self.first_child + self.child_count
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub logical: u64,
    pub on_disk: u64,
    pub name_len: u16,
    pub flags: u8,
}

/// The contents of one directory, built without holding the tree lock.
#[derive(Default)]
pub struct Listing {
    pub names: String,
    pub entries: Vec<Entry>,
}

impl Listing {
    pub fn clear(&mut self) {
        self.names.clear();
        self.entries.clear();
    }
}

pub struct Tree {
    nodes: Vec<Node>,
    names: String,
    /// Bumped on every change, so views know when to lay out again.
    pub revision: u64,
}

impl Tree {
    pub fn new(root_name: &str) -> Self {
        let root = Node {
            logical: 0,
            on_disk: 0,
            name_start: 0,
            parent: NO_PARENT,
            first_child: 0,
            child_count: 0,
            files: 0,
            name_len: root_name.len().try_into().expect("root path too long"),
            flags: flags::DIR,
        };
        Self {
            nodes: vec![root],
            names: root_name.to_owned(),
            revision: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn name(&self, id: NodeId) -> &str {
        let node = self.node(id);
        let start = node.name_start as usize;
        &self.names[start..start + node.name_len as usize]
    }

    /// Appends the contents of `dir` and adds its totals to every ancestor.
    /// Returns the id of the first new node; the rest follow in order.
    pub fn add_children(&mut self, dir: NodeId, listing: &Listing) -> NodeId {
        let first = NodeId::try_from(self.nodes.len()).expect("too many files");
        let mut name_start = u32::try_from(self.names.len()).expect("name pool full");
        u32::try_from(self.names.len() + listing.names.len()).expect("name pool full");
        self.names.push_str(&listing.names);

        let (mut logical, mut on_disk, mut files) = (0, 0, 0);
        self.nodes.reserve(listing.entries.len());
        for entry in &listing.entries {
            let is_file = entry.flags & flags::DIR == 0;
            self.nodes.push(Node {
                logical: entry.logical,
                on_disk: entry.on_disk,
                name_start,
                parent: dir,
                first_child: 0,
                child_count: 0,
                files: is_file as u32,
                name_len: entry.name_len,
                flags: entry.flags,
            });
            name_start += entry.name_len as u32;
            logical += entry.logical;
            on_disk += entry.on_disk;
            files += is_file as u32;
        }

        let node = &mut self.nodes[dir as usize];
        node.first_child = first;
        node.child_count = listing.entries.len() as u32;

        if files > 0 {
            let mut current = dir;
            while current != NO_PARENT {
                let node = &mut self.nodes[current as usize];
                node.logical += logical;
                node.on_disk += on_disk;
                node.files += files;
                current = node.parent;
            }
        }
        self.revision += 1;
        first
    }

    pub fn mark_unreadable(&mut self, dir: NodeId) {
        self.nodes[dir as usize].flags |= flags::UNREADABLE;
        self.revision += 1;
    }

    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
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

    /// Bytes of heap memory held by the tree.
    pub fn memory(&self) -> usize {
        self.nodes.capacity() * size_of::<Node>() + self.names.capacity()
    }
}
