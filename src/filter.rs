//! Filters such as `*.jpg;>1mb;<3months;|:yellow`.
//!
//! Name masks, classes and tags are alternatives. Everything else, including
//! any part negated with `|`, must hold as well.

use std::collections::HashSet;

use crate::config::{FileClass, extension};
use crate::format;
use crate::tree::{Node, NodeId, SizeMode, Tree, flags};

pub const TAG_NAMES: [&str; 4] = ["red", "yellow", "green", "blue"];

/// Attribute filter names. The bit of streams is not a real attribute.
const STREAM_BIT: u16 = 1 << 3;
const ATTRIBUTES: &[(u16, &str)] = &[
    (0x20, "archive archi arch arc ar a"),
    (0x4, "system sys s"),
    (0x1, "readonly rdonly ronly rdo ro r"),
    (0x2, "hidden hidn hid h"),
    (0x800, "compressed comprsd compr cpr c"),
    (0x4000, "encrypted encrptd encptd enc e crypted crypt cptd"),
    (0x1000, "offline off ol o"),
    (0x100, "temporary temp tmp t"),
    (0x2000, "notindexed notindx notidx noidx nidx ni"),
    (0x200, "sparse sp"),
    (STREAM_BIT, "alternatedatastream alternate altern alt ads"),
];

const SIZE_UNITS: &[(f64, &str)] = &[
    (1.0, "b byte bytes"),
    (1024.0, "kb k"),
    (1048576.0, "mb m"),
    (1073741824.0, "gb g"),
    (1099511627776.0, "tb t"),
];

const AGE_UNITS: &[(f64, &str)] = &[
    (1.0, "seconds second secs sec s"),
    (60.0, "minutes minute mins min m"),
    (3600.0, "hours hour h"),
    (86400.0, "days day d"),
    (604800.0, "weeks week w"),
    (2629746.0, "months month mo"),
    (31556952.0, "years year y"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Date {
    Created,
    Modified,
    Accessed,
}

#[derive(Clone, Debug)]
enum Test {
    Mask(Mask),
    Extensions(HashSet<String>),
    Tags {
        any: u8,
        none: u8,
    },
    Attributes {
        any: u16,
        none: u16,
    },
    Size {
        mode: SizeMode,
        more: bool,
        bytes: f64,
    },
    /// `limit` is a point in time, fixed when the filter is entered.
    Date {
        date: Date,
        before: bool,
        limit: u32,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Filter {
    /// At least one has to match, if there are any.
    any: Vec<Test>,
    /// All have to give the expected result.
    all: Vec<(Test, bool)>,
    folders: Vec<Mask>,
    not_folders: Vec<Mask>,
}

/// Bits a node passes on to everything below it. The low four are tags.
mod state {
    pub const IN_FOLDER: u8 = 1 << 4;
    pub const EXCLUDED: u8 = 1 << 5;
}

impl Filter {
    /// Parses a filter. `None` if the text is empty.
    pub fn parse(text: &str, classes: &[FileClass]) -> Result<Option<Self>, String> {
        let mut filter = Self::default();
        let mut empty = true;
        for part in text.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            empty = false;
            let (part, negated) = match part.strip_prefix('|') {
                Some(rest) => (rest.trim(), true),
                None => (part, false),
            };
            if part.is_empty() {
                return Err("Nothing after |".into());
            }
            if let Some(mask) = part.strip_prefix(['\\', '/']) {
                let list = if negated { &mut filter.not_folders } else { &mut filter.folders };
                list.push(Mask::new(mask.trim_end_matches(['\\', '/'])));
                continue;
            }
            let test = parse_test(part, classes)?;
            let alternative =
                matches!(test, Test::Mask(_) | Test::Extensions(_) | Test::Tags { .. });
            if alternative && !negated {
                filter.any.push(test);
            } else {
                filter.all.push((test, !negated));
            }
        }
        Ok((!empty).then_some(filter))
    }

    /// Whether a folder is the reason its contents are included.
    pub fn highlights(&self, folder: &str) -> bool {
        self.folders.iter().any(|mask| mask.matches(folder))
    }

    /// State of a node, given the one of its parent.
    fn state(&self, name: &str, node: &Node, parent: u8) -> u8 {
        let mut state = parent;
        if node.tag > 0 {
            state |= 1 << (node.tag - 1);
        }
        if node.is_dir() && !(self.folders.is_empty() && self.not_folders.is_empty()) {
            if self.highlights(name) {
                state |= state::IN_FOLDER;
            }
            if self.not_folders.iter().any(|mask| mask.matches(name)) {
                state |= state::EXCLUDED;
            }
        }
        state
    }

    fn matches(&self, name: &str, node: &Node, state: u8) -> bool {
        (self.folders.is_empty() || state & state::IN_FOLDER != 0)
            && state & state::EXCLUDED == 0
            && self.all.iter().all(|(test, expected)| test.matches(name, node, state) == *expected)
            && (self.any.is_empty() || self.any.iter().any(|t| t.matches(name, node, state)))
    }
}

impl Test {
    fn matches(&self, name: &str, node: &Node, state: u8) -> bool {
        match self {
            Self::Mask(mask) => mask.matches(name),
            Self::Extensions(known) => extension(name).is_some_and(|e| known.contains(&e)),
            Self::Tags { any, none } => (*any == 0 || state & any != 0) && state & none == 0,
            Self::Attributes { any, none } => {
                let stream = node.flags & flags::STREAM != 0;
                let attributes =
                    node.attributes & !STREAM_BIT | if stream { STREAM_BIT } else { 0 };
                (*any == 0 || attributes & any != 0) && attributes & none == 0
            }
            Self::Size { mode, more, bytes } => {
                let size = node.size(*mode) as f64;
                if *more { size > *bytes } else { size < *bytes }
            }
            Self::Date { date, before, limit } => {
                let time = match date {
                    Date::Created => node.created,
                    Date::Modified => node.modified,
                    Date::Accessed => node.accessed,
                };
                time > 0 && if *before { time < *limit } else { time > *limit }
            }
        }
    }
}

fn parse_test(part: &str, classes: &[FileClass]) -> Result<Test, String> {
    if let Some(rest) = part.strip_prefix(':') {
        let (kind, value) = rest.split_once(':').unwrap_or(("tag", rest));
        return match kind.trim().to_lowercase().as_str() {
            "tag" | "tags" => {
                let (any, none) = parse_set(value, "tag", |word| match word {
                    "a" | "all" => Some(0b1111),
                    "1" | "r" | "red" => Some(1),
                    "2" | "y" | "yellow" => Some(1 << 1),
                    "3" | "g" | "green" => Some(1 << 2),
                    "4" | "b" | "blu" | "blue" => Some(1 << 3),
                    _ => None,
                })?;
                Ok(Test::Tags { any: any as u8, none: none as u8 })
            }
            "attr" | "attrs" => {
                let (any, none) = parse_set(value, "attribute", |word| {
                    ATTRIBUTES
                        .iter()
                        .find(|(_, names)| names.split(' ').any(|name| name == word))
                        .map(|(bit, _)| *bit)
                })?;
                Ok(Test::Attributes { any, none })
            }
            "class" | "classes" => classes
                .iter()
                .find(|class| class.name.to_lowercase() == value.trim().to_lowercase())
                .map(|class| Test::Extensions(class.extensions().collect()))
                .ok_or_else(|| format!("There is no file class named {:?}", value.trim())),
            other => Err(format!("Unknown filter :{other}:")),
        };
    }
    if let Some(at) = part.find(['<', '>']) {
        return parse_comparison(&part[..at], &part[at..at + 1] == ">", &part[at + 1..], part);
    }
    Ok(Test::Mask(Mask::new(part)))
}

/// Parses lists like `red+green-blue` into (any of these, none of these).
fn parse_set(
    text: &str,
    what: &str,
    lookup: impl Fn(&str) -> Option<u16>,
) -> Result<(u16, u16), String> {
    let text = text.to_lowercase();
    let (mut any, mut none) = (0, 0);
    let mut excluded = false;
    for piece in text.split_inclusive(['+', '-', ',']) {
        let word = piece.trim_end_matches(['+', '-', ',']).trim();
        if !word.is_empty() {
            let bits = lookup(word).ok_or_else(|| format!("Unknown {what} {word:?}"))?;
            *(if excluded { &mut none } else { &mut any }) |= bits;
            excluded = false;
        }
        if piece.ends_with('-') {
            excluded = true;
        } else if piece.ends_with('+') {
            excluded = false;
        }
    }
    if (any, none) == (0, 0) {
        return Err(format!("Missing {what}"));
    }
    Ok((any, none))
}

fn parse_comparison(keyword: &str, more: bool, value: &str, part: &str) -> Result<Test, String> {
    let value = value.trim().to_lowercase();
    let split = value.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    let number: f64 = number.parse().map_err(|_| format!("No number in {part:?}"))?;
    let unit = unit.trim();
    let keyword = keyword.trim().to_lowercase();
    let find = |units: &[(f64, &str)]| {
        units.iter().find(|(_, names)| names.split(' ').any(|n| n == unit)).map(|(size, _)| *size)
    };

    // `m` alone is minutes, like in the file age examples, unless a size was named.
    let size_keyword =
        fuzzy(&keyword, &["disksize", "clustersize", "filesize", "logicalsize", "size"]);
    let date_keyword =
        fuzzy(&keyword, &["creation", "created", "modification", "modify", "access", "accessed"]);
    if let Some(seconds) = find(AGE_UNITS)
        && (keyword.is_empty() || date_keyword.is_some())
    {
        let date = match date_keyword {
            Some(0 | 1) => Date::Created,
            Some(4 | 5) => Date::Accessed,
            _ => Date::Modified,
        };
        let age = (number * seconds) as u32;
        // Older than a year means changed before the date one year ago.
        return Ok(Test::Date { date, before: more, limit: format::now().saturating_sub(age) });
    }
    let bytes = if unit.is_empty() { Some(1.0) } else { find(SIZE_UNITS) };
    if let Some(factor) = bytes
        && (keyword.is_empty() || size_keyword.is_some())
    {
        let mode = match size_keyword {
            None | Some(0 | 1) => SizeMode::OnDisk,
            Some(_) => SizeMode::Logical,
        };
        return Ok(Test::Size { mode, more, bytes: number * factor });
    }
    Err(format!("Cannot understand {part:?}"))
}

/// Finds the keyword that an abbreviation such as `dsksz` stands for: it must
/// start the same way and contain the letters in order.
fn fuzzy(text: &str, keywords: &[&str]) -> Option<usize> {
    if text.is_empty() {
        return None;
    }
    keywords.iter().position(|keyword| {
        let mut letters = keyword.chars();
        keyword.starts_with(&text[..text.chars().next().unwrap().len_utf8()])
            && text.chars().all(|c| letters.any(|k| k == c))
    })
}

/// File name pattern with `*` and `?`, ignoring case.
#[derive(Clone, Debug)]
struct Mask(Vec<char>);

impl Mask {
    fn new(pattern: &str) -> Self {
        Self(pattern.to_lowercase().chars().collect())
    }

    fn matches(&self, name: &str) -> bool {
        let pattern = &self.0;
        let mut chars = name.chars().flat_map(char::to_lowercase);
        let mut p = 0;
        // Where to resume when a `*` has to swallow one more character.
        let mut retry: Option<(usize, _)> = None;
        loop {
            if pattern.get(p) == Some(&'*') {
                p += 1;
                retry = Some((p, chars.clone()));
                continue;
            }
            match (chars.next(), pattern.get(p)) {
                (None, None) => return true,
                (Some(c), Some(&k)) if k == '?' || k == c => p += 1,
                (None, Some(_)) => return false,
                (Some(_), _) => {
                    let Some((start, rest)) = &mut retry else {
                        return false;
                    };
                    if rest.next().is_none() {
                        return false;
                    }
                    p = *start;
                    chars = rest.clone();
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub on_disk: u64,
    pub logical: u64,
    pub files: u32,
}

impl Totals {
    pub fn size(&self, mode: SizeMode) -> u64 {
        match mode {
            SizeMode::OnDisk => self.on_disk,
            SizeMode::Logical => self.logical,
        }
    }
}

/// Folder totals counting only the files that pass a filter. Follows a tree as
/// it changes, a limited number of nodes at a time.
pub struct Filtered {
    pub filter: Filter,
    epoch: u64,
    /// Position in the change log of the tree.
    changes_seen: usize,
    /// Position of each node in `totals`. Most filters leave out nearly all
    /// files, and those share the first one, which is empty.
    places: Vec<u32>,
    totals: Vec<Totals>,
    states: Vec<u8>,
}

impl Filtered {
    pub fn new(filter: Filter, tree: &Tree) -> Self {
        Self {
            filter,
            epoch: tree.epoch,
            changes_seen: tree.changes.len(),
            places: Vec::new(),
            totals: vec![Totals::default()],
            states: Vec::new(),
        }
    }

    /// Whether the tree changed in a way that requires starting over.
    pub fn is_stale(&self, tree: &Tree) -> bool {
        self.epoch != tree.epoch
    }

    /// Fraction of the tree looked at so far.
    pub fn progress(&self, tree: &Tree) -> f32 {
        self.places.len() as f32 / tree.len() as f32
    }

    pub fn get(&self, id: NodeId) -> Totals {
        self.places.get(id as usize).map_or_else(Totals::default, |&at| self.totals[at as usize])
    }

    /// Looks at up to `budget` more nodes. Returns true once caught up.
    pub fn advance(&mut self, tree: &Tree, mut budget: usize) -> bool {
        if self.is_stale(tree) {
            return true;
        }
        while budget > 0 && self.changes_seen < tree.changes.len() {
            let id = tree.changes[self.changes_seen];
            self.changes_seen += 1;
            budget -= 1;
            // Nodes not reached yet will be read in their current form.
            if (id as usize) < self.places.len() && !tree.node(id).is_dir() {
                let old = self.get(id);
                self.set(tree, id, old);
            }
        }
        while budget > 0 && self.places.len() < tree.len() {
            let id = self.places.len() as NodeId;
            self.places.push(0);
            self.states.push(0);
            self.set(tree, id, Totals::default());
            budget -= 1;
        }
        self.changes_seen == tree.changes.len() && self.places.len() == tree.len()
    }

    /// Evaluates a node and passes the difference on to its parents.
    fn set(&mut self, tree: &Tree, id: NodeId, old: Totals) {
        let node = tree.node(id);
        let inherited = node.parent().map_or(0, |parent| self.states[parent as usize]);
        let name = tree.name(id);
        // The root is a whole path, but only its last part is a folder name.
        let name =
            if id == 0 { name.rsplit(tree.separator()).next().unwrap_or(name) } else { name };
        let state = self.filter.state(name, &node, inherited);
        self.states[id as usize] = state;
        if node.is_dir() {
            return;
        }
        let new = if !node.is_removed() && self.filter.matches(name, &node, state) {
            Totals {
                on_disk: node.size(SizeMode::OnDisk),
                logical: node.size(SizeMode::Logical),
                files: 1,
            }
        } else {
            Totals::default()
        };
        if new == old {
            return;
        }
        let mut current = Some(id);
        while let Some(id) = current {
            let place = &mut self.places[id as usize];
            if *place == 0 {
                *place = self.totals.len() as u32;
                self.totals.push(Totals::default());
            }
            let totals = &mut self.totals[*place as usize];
            totals.on_disk = totals.on_disk.wrapping_sub(old.on_disk).wrapping_add(new.on_disk);
            totals.logical = totals.logical.wrapping_sub(old.logical).wrapping_add(new.logical);
            totals.files = totals.files.wrapping_sub(old.files).wrapping_add(new.files);
            current = tree.node(id).parent();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::tree::{Entry, ROOT};

    const DAY: u32 = 86400;

    fn parse(text: &str) -> Result<Option<Filter>, String> {
        Filter::parse(text, &Config::default().classes)
    }

    /// Files are (path, size, age in days, attributes).
    fn tree() -> Tree {
        let mut tree = Tree::new(r"C:\");
        for (path, size, days, attributes) in [
            (r"photos\a.jpg", 5000, 10, 0x20),
            (r"photos\b.JPG", 200, 800, 0),
            (r"photos\temp\c.png", 3000, 400, 0x2),
            (r"music\d.mp3", 9000, 5, 0),
            (r"temp\e.log", 100, 1, 0x4),
        ] {
            let mut dir = ROOT;
            let (folders, name) = path.rsplit_once('\\').unwrap();
            for folder in folders.split('\\') {
                dir = tree.find_child(dir, folder).unwrap_or_else(|| {
                    tree.insert(dir, folder, &Entry { flags: flags::DIR, ..Default::default() })
                });
            }
            let time = format::now() - days * DAY;
            let entry = Entry {
                logical: size,
                on_disk: size.next_multiple_of(4096),
                created: time,
                modified: time,
                accessed: time,
                attributes,
                flags: 0,
            };
            tree.insert(dir, name, &entry);
        }
        tree
    }

    fn apply(tree: &Tree, text: &str) -> Filtered {
        let mut filtered = Filtered::new(parse(text).unwrap().unwrap(), tree);
        while !filtered.advance(tree, 3) {}
        filtered
    }

    /// First letters of the matching files.
    fn found(tree: &Tree, text: &str) -> String {
        let filtered = apply(tree, text);
        (0..tree.len() as NodeId)
            .filter(|&id| !tree.node(id).is_dir() && filtered.get(id).files > 0)
            .map(|id| &tree.name(id)[..1])
            .collect()
    }

    #[test]
    fn masks() {
        let tree = tree();
        assert_eq!(found(&tree, "*.jpg"), "ab");
        assert_eq!(found(&tree, "|*.jpg"), "cde");
        assert_eq!(found(&tree, "*.jpg;*.mp3"), "abd");
        assert_eq!(found(&tree, "?.png"), "c");
        assert_eq!(found(&tree, "*.jpg;|a*"), "b");
        assert_eq!(found(&tree, "*"), "abcde");
    }

    #[test]
    fn mask_backtracking() {
        for (pattern, name, expected) in [
            ("*ab", "aab", true),
            ("a*b*c", "a1b2b3c", true),
            ("a*b*c", "a1b2b3", false),
            ("*", "", true),
            ("?", "", false),
            ("ÉT*", "été", true),
            ("abc", "abcd", false),
        ] {
            assert_eq!(Mask::new(pattern).matches(name), expected, "{pattern} on {name}");
        }
    }

    #[test]
    fn folders() {
        let tree = tree();
        assert_eq!(found(&tree, r"\temp"), "ce");
        assert_eq!(found(&tree, r"|\temp"), "abd");
        assert_eq!(found(&tree, r"\temp;*.png"), "c");
        assert_eq!(found(&tree, r"\photos;|\temp"), "ab");
    }

    #[test]
    fn sizes_and_ages() {
        let tree = tree();
        assert_eq!(found(&tree, ">4kb"), "ad");
        assert_eq!(found(&tree, "size>4kb;<8.5kb"), "a");
        assert_eq!(found(&tree, "logical<1kb"), "be");
        assert_eq!(found(&tree, "dsksz<1kb"), "");
        assert_eq!(found(&tree, ">1year"), "bc");
        assert_eq!(found(&tree, "a<3weeks"), "ade");
        assert_eq!(found(&tree, "creation>2years"), "b");
        assert_eq!(found(&tree, "*.jpg;*.png;>1kb;>6months"), "bc");
    }

    #[test]
    fn attributes_and_classes() {
        let tree = tree();
        assert_eq!(found(&tree, ":attr:hidden+sys"), "ce");
        assert_eq!(found(&tree, ":attr:-h"), "abde");
        assert_eq!(found(&tree, "|:attrs:archive"), "bcde");
        assert_eq!(found(&tree, ":class:audio/music"), "d");
        assert_eq!(found(&tree, "|:class:Images"), "de");
    }

    #[test]
    fn tags_are_inherited() {
        let mut tree = tree();
        tree.set_tag(tree.find("photos").unwrap(), 1);
        tree.set_tag(tree.find(r"photos\a.jpg").unwrap(), 4);
        assert_eq!(found(&tree, ":red"), "abc");
        assert_eq!(found(&tree, ":tag:red-blue"), "bc");
        assert_eq!(found(&tree, "|:1"), "de");
        assert_eq!(found(&tree, ":all"), "abc");
        // Tags and masks are alternatives.
        assert_eq!(found(&tree, ":b;*.mp3"), "ad");
    }

    #[test]
    fn follows_changes() {
        let mut tree = tree();
        let mut filtered = apply(&tree, "*.jpg");
        assert_eq!(filtered.get(ROOT).logical, 5200);
        let photos = tree.find("photos").unwrap();
        tree.insert(photos, "new.jpg", &Entry { logical: 50, ..Default::default() });
        tree.update(
            tree.find(r"photos\a.jpg").unwrap(),
            &Entry { logical: 1000, ..Default::default() },
        );
        assert!(filtered.advance(&tree, 100));
        assert_eq!(filtered.get(photos), Totals { logical: 1250, on_disk: 4096, files: 3 });
        tree.remove(photos);
        assert!(filtered.advance(&tree, 100));
        assert_eq!(filtered.get(ROOT), Totals::default());
        tree.clear_tags(ROOT);
        assert!(filtered.is_stale(&tree));
    }

    #[test]
    fn reports_mistakes() {
        assert!(parse("").unwrap().is_none());
        assert!(parse(" ; ").unwrap().is_none());
        for bad in ["|", ">big", ">5parsecs", ":tag:pink", ":attr:", ":class:Nope", "xyz>5kb"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
