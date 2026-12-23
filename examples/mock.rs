//! Writes a snapshot of a made-up drive, for screenshots without real files.
//!
//! `cargo run --release --example mock -- mock.rsnif`

use std::path::Path;

use rustsniffer::drives::Space;
use rustsniffer::export::{Progress, Selection};
use rustsniffer::scan::Scan;
use rustsniffer::snapshot;
use rustsniffer::tree::{Entry, NodeId, ROOT, Tree, flags};

const GB: f64 = (1u64 << 30) as f64;
/// 1 December 2026, in seconds since 1970.
const NOW: u32 = 1_796_083_200;
const DAY: u32 = 86_400;

/// Folder, size in GB, number of files, and extensions of its files.
const FOLDERS: &[(&str, f64, u32, &str)] = &[
    (r"Games\Starfall Odyssey\Content", 58.0, 420, "pak pak pak bin dll"),
    (r"Games\Starfall Odyssey\Movies", 9.0, 24, "webm"),
    (r"Games\Kart Legends\Data", 21.0, 260, "assets assets bundle dll"),
    (r"Games\Pixel Farm", 3.2, 180, "png ogg pak dll exe"),
    (r"Program Files\Photo Studio", 6.5, 900, "dll dll exe dat xml"),
    (r"Program Files\Code Forge", 3.8, 1600, "js dll json exe node"),
    (r"Program Files\Office Suite", 5.1, 1100, "dll exe xml dat"),
    (r"ProgramData\Package Cache", 7.4, 160, "msi cab exe"),
    (r"Users\Alex\Videos\Holidays", 46.0, 85, "mp4 mp4 mov"),
    (r"Users\Alex\Videos\Screen recordings", 14.0, 40, "mkv mp4"),
    (r"Users\Alex\Pictures\2024", 17.0, 1900, "jpg jpg jpg cr2"),
    (r"Users\Alex\Pictures\2025", 23.0, 2400, "jpg jpg heic cr2"),
    (r"Users\Alex\Pictures\2026", 12.0, 1300, "jpg heic"),
    (r"Users\Alex\Music", 18.0, 1700, "flac flac mp3 m4a"),
    (r"Users\Alex\Documents", 3.6, 900, "pdf docx xlsx pptx txt"),
    (r"Users\Alex\Downloads", 24.0, 130, "zip iso exe pdf 7z"),
    (r"Users\Alex\Projects\engine\target", 15.0, 3200, "rlib o pdb rmeta exe"),
    (r"Users\Alex\Projects\engine\src", 0.2, 900, "rs toml md"),
    (r"Users\Alex\Projects\website\node_modules", 2.4, 4200, "js js ts map json"),
    (r"Users\Alex\AppData\Local\Browser\Cache", 4.6, 1500, "dat tmp db bin"),
    (r"Virtual Machines\Linux", 38.0, 4, "vhdx"),
    (r"Virtual Machines\Images", 11.0, 5, "iso"),
    (r"Windows\System32", 14.0, 3600, "dll dll dll exe sys dat"),
    (r"Windows\WinSxS", 9.5, 4200, "dll dll exe mui"),
    (r"Windows\Installer", 4.2, 210, "msi msp"),
];
const WORDS: &[&str] = &[
    "amber", "atlas", "beacon", "cedar", "cobalt", "comet", "delta", "ember", "forest", "glacier",
    "harbor", "indigo", "jasper", "lagoon", "meadow", "nova", "onyx", "prairie", "quartz", "river",
    "sierra", "tundra", "velvet", "willow",
];
/// Folders with more files than this are divided.
const FULL: u32 = 90;

struct Mock {
    tree: Tree,
    random: u64,
}

impl Mock {
    /// The same numbers on every run, so that pictures only change with the app.
    fn next(&mut self) -> f64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        (self.random >> 11) as f64 / (1u64 << 53) as f64
    }

    fn pick<'a>(&mut self, words: &[&'a str]) -> &'a str {
        words[(self.next() * words.len() as f64) as usize]
    }

    fn entry(&mut self, size: f64, flags: u8) -> Entry {
        let size = (size as u64).max(1);
        // Recent files are more common than old ones.
        let age = (self.next().powi(3) * 1400.0) as u32 * DAY;
        let time = NOW - age;
        let on_disk = if flags == 0 { size.next_multiple_of(4096) } else { 0 };
        let logical = if flags == 0 { size } else { 0 };
        Entry {
            logical,
            on_disk,
            created: time,
            modified: time,
            accessed: time,
            flags,
            ..Default::default()
        }
    }

    fn folder(&mut self, parent: NodeId, name: &str) -> NodeId {
        if let Some(id) = self.tree.find_child(parent, name) {
            return id;
        }
        let entry = self.entry(0.0, flags::DIR);
        self.tree.insert(parent, name, &entry)
    }

    /// Shares out `size` bytes, a few files taking most of it.
    fn fill(&mut self, folder: NodeId, size: f64, files: u32, extensions: &[&str]) {
        let parts = if files > FULL { 3 + (self.next() * 5.0) as u32 } else { files };
        let power = if files > FULL { 1.0 } else { 3.0 };
        let shares: Vec<f64> = (0..parts).map(|_| self.next().powf(power) + 0.02).collect();
        let whole: f64 = shares.iter().sum();
        for (i, share) in (1..).zip(shares) {
            let word = self.pick(WORDS);
            let size = size * share / whole;
            if files > FULL {
                let id = self.folder(folder, &format!("{word}-{i}"));
                self.fill(id, size, files / parts, extensions);
            } else {
                let name = format!("{word}_{i:03}.{}", self.pick(extensions));
                let entry = self.entry(size, 0);
                self.tree.insert(folder, &name, &entry);
            }
        }
    }
}

fn main() -> std::io::Result<()> {
    let file = std::env::args().nth(1).unwrap_or_else(|| "mock.rsnif".into());
    let mut mock = Mock { tree: Tree::new(r"C:\"), random: 0x5eed_1234_5678_9abc };
    for (name, gb) in [("hiberfil.sys", 12.8), ("pagefile.sys", 8.0)] {
        let entry = mock.entry(gb * GB, 0);
        mock.tree.insert(ROOT, name, &entry);
    }
    for &(path, gb, files, extensions) in FOLDERS {
        let folder = path.split('\\').fold(ROOT, |parent, name| mock.folder(parent, name));
        let extensions: Vec<&str> = extensions.split(' ').collect();
        mock.fill(folder, gb * GB, files, &extensions);
    }
    let used = mock.tree.node(ROOT).size(rustsniffer::tree::SizeMode::OnDisk);
    let space = Space { total: used + (96.0 * GB) as u64, free: (91.0 * GB) as u64 };
    let scan = Scan::from_snapshot(mock.tree, file.clone().into(), Some(space));
    let selection = Selection { scan: &scan, root: ROOT, filter: None };
    snapshot::save(&selection, Path::new(&file), &Progress::default())
}
