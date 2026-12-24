//! Reads the file table (MFT) of an NTFS volume, which describes every file in
//! one place. Far less work than listing each folder, but it bypasses all access
//! rights, so Windows only allows it to administrators.
//!
//! Only ever reads. The layout is not documented by Microsoft, but has not
//! changed since Windows XP. Anything unexpected is an error, after which the
//! caller lists the folders instead.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::mem::zeroed;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::ptr;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use windows_sys::Wdk::Storage::FileSystem::NtFlushBuffersFileEx;
use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER};

use crate::win::{self, FileInfo, NAME_SURROGATE};

/// Position of the root folder in the table.
pub const ROOT: u32 = 5;
/// Files before this one belong to the file system, and listings hide them.
const FIRST_FILE: u32 = 16;
const NONE: u32 = u32::MAX;

/// From `ntifs.h`: writes without waiting for the disk to store it for good.
const FLUSH_FLAGS_NO_SYNC: u32 = 2;

/// More threads than this made one SSD three times slower.
const MAX_THREADS: usize = 4;
/// Read at once by each thread.
const PART_BYTES: usize = 1 << 20;
/// How often to read a part with a damaged record, and the time between.
const TRIES: u32 = 5;
const PAUSE: Duration = Duration::from_millis(20);
/// Reads that bypass the cache need this alignment, on all known disks.
const PAGE: usize = 4096;
/// Unit of the check values that guard against half-written records.
const SECTOR: usize = 512;

const STANDARD_INFORMATION: u32 = 0x10;
const ATTRIBUTE_LIST: u32 = 0x20;
const FILE_NAME: u32 = 0x30;
const DATA: u32 = 0x80;
const REPARSE_POINT: u32 = 0xC0;
const END: u32 = u32::MAX;

const DIRECTORY: u16 = 0x10;
const NORMAL: u16 = 0x80;

/// What the table says about one file, apart from its names. Kept small, since all
/// of them are in memory at once, next to the tree.
#[derive(Clone, Copy)]
struct Record {
    /// Size of a file, unless `is_big` is set. For a folder, the first name in it.
    logical: u32,
    on_disk: u32,
    created: u32,
    modified: u32,
    accessed: u32,
    attributes: u16,
    /// Changes when the record gets a new file.
    sequence: u16,
    in_use: bool,
    is_dir: bool,
    is_link: bool,
    /// The sizes are in `FileTable::big`.
    is_big: bool,
}

const UNUSED: Record = Record {
    logical: 0,
    on_disk: 0,
    created: 0,
    modified: 0,
    accessed: 0,
    attributes: 0,
    sequence: 0,
    in_use: false,
    is_dir: false,
    is_link: false,
    is_big: false,
};

/// One name of a file. Hard links have several.
struct Name {
    record: u32,
    start: u32,
    /// Folder it is in, and once all are known, the next name in that folder.
    parent: u32,
    parent_sequence: u16,
    len: u16,
}

/// What does not fit in a `Record`, or was in another record of the table than the
/// main one of the file.
enum Extra {
    Size { logical: u64, on_disk: u64 },
    Link,
}

/// What one thread found in one part of the table.
#[derive(Default)]
struct Part {
    text: String,
    names: Vec<Name>,
    extras: Vec<(u32, Extra)>,
}

/// Names from all parts, numbered one after the other. They stay where they were
/// read, because a copy would need twice the memory for a moment.
struct Names {
    /// Number of the first name of each part.
    starts: Vec<u32>,
    parts: Vec<PartNames>,
}

struct PartNames {
    text: String,
    names: Vec<Name>,
    /// Names in a folder that did not give its contents yet.
    left: u32,
}

impl Names {
    fn part(&self, i: u32) -> usize {
        self.starts.partition_point(|&start| start <= i) - 1
    }
}

/// All files of a volume.
pub struct FileTable {
    records: Vec<Record>,
    /// Sizes of the few files that need more than 32 bits.
    big: HashMap<u32, (u64, u64)>,
    names: Names,
}

impl FileTable {
    /// Reads the table of a volume, given as a path like `\\?\C:`. Gives up with
    /// `Interrupted` once `go_on` returns false.
    pub fn read(
        volume: &[u16],
        threads: usize,
        go_on: impl Fn() -> bool + Sync,
    ) -> io::Result<Self> {
        write_pending(volume);
        // Reads through one handle wait for each other, so every thread has its own.
        let open = || win::open(volume, GENERIC_READ, FILE_FLAG_NO_BUFFERING).map(File::from);
        let disk = open()?;
        let layout = Layout::read(&disk)?;
        let mut records = vec![UNUSED; layout.records];
        let jobs = layout.split(&mut records);
        let count = jobs.len();
        let jobs = Mutex::new(jobs.into_iter().enumerate());
        let parts = Mutex::new(Vec::with_capacity(count));
        thread::scope(|scope| {
            let work = || -> io::Result<()> {
                let disk = open()?;
                let mut buffer = Buffer::new(PART_BYTES);
                loop {
                    let Some((i, job)) = jobs.lock().unwrap().next() else {
                        return Ok(());
                    };
                    if !go_on() {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    // A record can be half written just now, but not for long.
                    let mut tries = 0;
                    let part = loop {
                        let len = job.records.len() * layout.record;
                        let bytes = buffer.fill(&disk, job.offset, len)?;
                        if let Some(part) = read_part(bytes, layout.record, job.first, job.records)
                        {
                            break part;
                        }
                        tries += 1;
                        if tries == TRIES {
                            return Err(invalid("a record is damaged"));
                        }
                        thread::sleep(PAUSE);
                    };
                    parts.lock().unwrap().push((i, part));
                }
            };
            let threads: Vec<_> =
                (0..threads.clamp(1, MAX_THREADS)).map(|_| scope.spawn(work)).collect();
            threads.into_iter().try_for_each(|thread| thread.join().unwrap())
        })?;
        let mut parts = parts.into_inner().unwrap();
        parts.sort_unstable_by_key(|(i, _)| *i);
        Self::join(records, parts.into_iter().map(|(_, part)| part).collect())
    }

    /// Puts the parts together, and lists each name in its folder.
    fn join(mut records: Vec<Record>, parts: Vec<Part>) -> io::Result<Self> {
        let mut big = HashMap::new();
        let mut names = Names { starts: Vec::new(), parts: Vec::with_capacity(parts.len()) };
        let mut count = 0u32;
        for part in parts {
            // Without empty parts, every start is different.
            if !part.names.is_empty() {
                names.starts.push(count);
                count = u32::try_from(part.names.len())
                    .ok()
                    .and_then(|len| count.checked_add(len))
                    .filter(|&count| count < NONE)
                    .ok_or_else(|| invalid("too many files"))?;
                names.parts.push(PartNames { text: part.text, names: part.names, left: 0 });
            }
            for (i, extra) in part.extras {
                let Some(record) = records.get_mut(i as usize) else {
                    continue;
                };
                match extra {
                    Extra::Link => record.is_link = true,
                    Extra::Size { .. } if record.is_dir => {}
                    Extra::Size { logical, on_disk } => {
                        record.is_big = !record.set_size(logical, on_disk);
                        if record.is_big {
                            big.insert(i, (logical, on_disk));
                        }
                    }
                }
            }
        }
        // Last to first, so that each folder has its names in the order of the table.
        for (&start, part) in names.starts.iter().zip(&mut names.parts).rev() {
            for (at, name) in part.names.iter_mut().enumerate().rev() {
                let i = start + at as u32;
                let parent = std::mem::replace(&mut name.parent, NONE);
                let in_use = records.get(name.record as usize).is_some_and(|record| record.in_use);
                if !in_use || name.record < FIRST_FILE {
                    continue;
                }
                // Names of deleted folders can be left over.
                if let Some(folder) = records.get_mut(parent as usize)
                    && folder.in_use
                    && folder.is_dir
                    && folder.sequence == name.parent_sequence
                {
                    name.parent = std::mem::replace(&mut folder.logical, i);
                    part.left += 1;
                }
            }
        }
        if !records.get(ROOT as usize).is_some_and(|root| root.in_use && root.is_dir) {
            return Err(invalid("no root folder"));
        }
        Ok(Self { records, big, names })
    }

    /// Calls `each` with the name, details and record of everything in a folder.
    /// A folder only gives its contents once, so a damaged table has no loops.
    pub fn take_children(&mut self, folder: u32, mut each: impl FnMut(&str, &FileInfo, u32)) {
        let folder = &mut self.records[folder as usize];
        debug_assert!(folder.is_dir);
        let mut next = std::mem::replace(&mut folder.logical, NONE);
        while next != NONE {
            let part = self.names.part(next);
            let PartNames { text, names, .. } = &self.names.parts[part];
            let name = &names[(next - self.names.starts[part]) as usize];
            next = name.parent;
            let text = &text[name.start as usize..][..name.len as usize];
            each(text, &self.info(name.record), name.record);
            // Makes room for the tree, which grows meanwhile.
            let part = &mut self.names.parts[part];
            part.left -= 1;
            if part.left == 0 {
                (part.text, part.names) = Default::default();
            }
        }
    }

    fn info(&self, i: u32) -> FileInfo {
        let record = &self.records[i as usize];
        let (logical, on_disk) = match self.big.get(&i).filter(|_| record.is_big) {
            Some(&sizes) => sizes,
            None if record.is_dir => (0, 0),
            None => (record.logical as u64, record.on_disk as u64),
        };
        let mut attributes = record.attributes & !(DIRECTORY | NORMAL);
        if record.is_dir {
            attributes |= DIRECTORY;
        } else if attributes == 0 {
            attributes = NORMAL;
        }
        FileInfo {
            logical,
            on_disk,
            created: record.created,
            modified: record.modified,
            accessed: record.accessed,
            attributes: attributes as u32,
            // Only this bit of the tag matters.
            reparse_tag: if record.is_link { NAME_SURROGATE } else { 0 },
            file_id: (record.sequence as u64) << 48 | i as u64,
        }
    }
}

impl Record {
    /// Returns false if the sizes do not fit.
    fn set_size(&mut self, logical: u64, on_disk: u64) -> bool {
        let (Ok(logical), Ok(on_disk)) = (logical.try_into(), on_disk.try_into()) else {
            return false;
        };
        (self.logical, self.on_disk) = (logical, on_disk);
        true
    }
}

/// Where the table is on the disk.
struct Layout {
    /// Bytes of one record.
    record: usize,
    /// Number of records.
    records: usize,
    /// Position on the disk and length of each piece, in bytes.
    pieces: Vec<(u64, u64)>,
}

/// Records to read, and where they go.
struct Job<'a> {
    offset: u64,
    first: u32,
    records: &'a mut [Record],
}

impl Layout {
    /// Windows can be asked for the pieces of a file, but refuses for the table on
    /// some system drives. The first record of the table describes the table itself.
    fn read(disk: &File) -> io::Result<Self> {
        let volume = volume_data(disk)?;
        let cluster = volume.BytesPerCluster as u64;
        let record = volume.BytesPerFileRecordSegment as usize;
        let start = volume.MftStartLcn as u64 * cluster;
        if record < SECTOR
            || !record.is_multiple_of(SECTOR)
            || !cluster.is_multiple_of(record as u64)
        {
            return Err(invalid("unusual size of records"));
        }
        let mut layout =
            Self { record, records: 0, pieces: vec![(start, cluster.max(PAGE as u64))] };
        let mut own = layout.read_record(disk, 0)?;
        fix(&mut own).ok_or_else(|| invalid("damaged first record"))?;
        layout.pieces.clear();
        let mut others = Vec::new();
        for attribute in Attributes::new(&own) {
            if attribute.kind() == DATA && attribute.is_unnamed() {
                layout.add_pieces(&attribute, cluster)?;
            } else if attribute.kind() == ATTRIBUTE_LIST {
                others = attribute_list(disk, &attribute, cluster)?;
            }
        }
        // A table in many pieces needs more records to describe it. Each of them
        // is in a piece that is known by then.
        for other in others {
            let mut bytes = layout.read_record(disk, other)?;
            fix(&mut bytes).ok_or_else(|| invalid("damaged record of the table"))?;
            for attribute in Attributes::new(&bytes) {
                if attribute.kind() == DATA && attribute.is_unnamed() {
                    layout.add_pieces(&attribute, cluster)?;
                }
            }
        }
        layout.records = volume.MftValidDataLength as usize / record;
        let known: u64 = layout.pieces.iter().map(|(_, len)| len).sum();
        if known < layout.records as u64 * record as u64 || layout.records >= NONE as usize {
            return Err(invalid("incomplete table"));
        }
        Ok(layout)
    }

    fn add_pieces(&mut self, data: &Attribute, cluster: u64) -> io::Result<()> {
        let known: u64 = self.pieces.iter().map(|(_, len)| len).sum();
        if data.u64(0x10) != Some(known / cluster) {
            return Err(invalid("gap in the table"));
        }
        self.pieces.extend(pieces(data, cluster).ok_or_else(|| invalid("damaged table"))?);
        Ok(())
    }

    fn read_record(&self, disk: &File, record: u64) -> io::Result<Vec<u8>> {
        let mut position = record * self.record as u64;
        for &(offset, len) in &self.pieces {
            if position < len {
                let (offset, within) = (offset + position, (offset + position) as usize % PAGE);
                let mut buffer = Buffer::new(within + self.record);
                let bytes = buffer.fill(disk, offset - within as u64, within + self.record)?;
                return Ok(bytes[within..].to_vec());
            }
            position -= len;
        }
        Err(invalid("record outside the table"))
    }

    fn split<'a>(&self, mut records: &'a mut [Record]) -> Vec<Job<'a>> {
        let mut jobs = Vec::new();
        let mut first = 0;
        for &(mut offset, len) in &self.pieces {
            let mut left = len as usize / self.record;
            while left > 0 && !records.is_empty() {
                let count = left.min(PART_BYTES / self.record).min(records.len());
                let (these, rest) = records.split_at_mut(count);
                jobs.push(Job { offset, first, records: these });
                records = rest;
                left -= count;
                first += count as u32;
                offset += (count * self.record) as u64;
            }
        }
        jobs
    }
}

/// Has the system write changes it only keeps in memory, so that the table on disk
/// is up to date. Without waiting for the disk to store them for good, which
/// takes long and makes no difference to reads.
fn write_pending(volume: &[u16]) {
    let Ok(volume) = win::open(volume, GENERIC_READ | GENERIC_WRITE, 0) else {
        return;
    };
    // SAFETY: the handle is open, there are no parameters, and all-zero is valid
    // for the plain struct of the result.
    unsafe {
        let mut status: IO_STATUS_BLOCK = zeroed();
        let handle = volume.as_raw_handle();
        NtFlushBuffersFileEx(handle, FLUSH_FLAGS_NO_SYNC, ptr::null(), 0, &mut status);
    }
}

fn volume_data(disk: &File) -> io::Result<NTFS_VOLUME_DATA_BUFFER> {
    // SAFETY: all-zero is valid for this plain struct, which the call gets the
    // size of.
    unsafe {
        let mut data: NTFS_VOLUME_DATA_BUFFER = zeroed();
        let mut bytes = 0;
        let ok = DeviceIoControl(
            disk.as_raw_handle(),
            FSCTL_GET_NTFS_VOLUME_DATA,
            ptr::null(),
            0,
            (&raw mut data).cast(),
            size_of_val(&data) as u32,
            &mut bytes,
            ptr::null_mut(),
        );
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(data) }
    }
}

/// Other records with a part of the data, in order.
fn attribute_list(disk: &File, list: &Attribute, cluster: u64) -> io::Result<Vec<u64>> {
    let damaged = || invalid("damaged list of records");
    let mut bytes = Vec::new();
    if let Some(value) = list.value() {
        bytes.extend_from_slice(value);
    } else {
        let len = list.u64(0x30).filter(|&len| len < 1 << 20).ok_or_else(damaged)?;
        for (offset, piece) in pieces(list, cluster).ok_or_else(damaged)? {
            let piece = piece.min(len.next_multiple_of(PAGE as u64) - bytes.len() as u64) as usize;
            bytes.extend_from_slice(Buffer::new(piece).fill(disk, offset, piece)?);
        }
        bytes.truncate(len as usize);
    }
    let mut records = Vec::new();
    let mut rest = &bytes[..];
    while let (Some(kind), Some(len)) = (u32_at(rest, 0), u16_at(rest, 4)) {
        let record = u64_at(rest, 0x10).ok_or_else(damaged)? & 0xFFFF_FFFF_FFFF;
        if kind == DATA && record != 0 && !records.contains(&record) {
            records.push(record);
        }
        rest = rest.get(len as usize..).filter(|_| len > 0).ok_or_else(damaged)?;
    }
    Ok(records)
}

/// Position and length in bytes of the pieces of an attribute kept elsewhere.
fn pieces(attribute: &Attribute, cluster: u64) -> Option<Vec<(u64, u64)>> {
    let mut runs = attribute.0.get(attribute.u16(0x20)? as usize..)?;
    let mut position = 0i64;
    let mut pieces = Vec::new();
    loop {
        // The first byte holds the number of bytes of both numbers after it.
        let sizes = *runs.first()? as usize;
        if sizes == 0 {
            return Some(pieces);
        }
        let (len_bytes, offset_bytes) = (sizes & 15, sizes >> 4);
        let len = signed(runs.get(1..1 + len_bytes)?)?;
        let offset = signed(runs.get(1 + len_bytes..1 + len_bytes + offset_bytes)?)?;
        // Without a position it would be a hole, which the table has none of.
        if offset_bytes == 0 || len <= 0 {
            return None;
        }
        position = position.checked_add(offset)?;
        let start = u64::try_from(position).ok()?.checked_mul(cluster)?;
        pieces.push((start, (len as u64).checked_mul(cluster)?));
        runs = &runs[1 + len_bytes + offset_bytes..];
    }
}

fn signed(bytes: &[u8]) -> Option<i64> {
    let negative = bytes.last().is_some_and(|&last| last >= 0x80);
    let mut all = [if negative { 0xFF } else { 0 }; 8];
    all.get_mut(..bytes.len())?.copy_from_slice(bytes);
    Some(i64::from_le_bytes(all))
}

/// Returns `None` if a file in use is damaged, since a folder could go missing with it.
fn read_part(bytes: &mut [u8], size: usize, first: u32, records: &mut [Record]) -> Option<Part> {
    let mut part = Part::default();
    for ((bytes, record), i) in bytes.chunks_exact_mut(size).zip(records).zip(first..) {
        *record = UNUSED;
        let is_used = u16_at(bytes, 0x16)? & 1 != 0;
        // The system marks records it found to be damaged. Others were never used.
        if bytes.starts_with(b"BAAD") || (bytes.starts_with(b"FILE") && is_used) {
            fix(bytes)?;
            read_record(bytes, i, record, &mut part)?;
        }
    }
    part.text.shrink_to_fit();
    part.names.shrink_to_fit();
    Some(part)
}

/// Checks a record, and puts back the bytes that check values took the place of.
fn fix(bytes: &mut [u8]) -> Option<()> {
    if bytes.get(..4)? != b"FILE" {
        return None;
    }
    let (start, count) = (u16_at(bytes, 4)? as usize, u16_at(bytes, 6)? as usize);
    if count != bytes.len() / SECTOR + 1 || start + 2 * count > SECTOR - 2 {
        return None;
    }
    for i in 1..count {
        let end = i * SECTOR - 2;
        if bytes[end..end + 2] != bytes[start..start + 2] {
            return None;
        }
        bytes.copy_within(start + 2 * i..start + 2 * i + 2, end);
    }
    Some(())
}

fn read_record(bytes: &[u8], i: u32, record: &mut Record, part: &mut Part) -> Option<()> {
    let flags = u16_at(bytes, 0x16)?;
    // Set if this holds what did not fit in another record.
    let base = u64_at(bytes, 0x20)? & 0xFFFF_FFFF_FFFF;
    let owner = if base == 0 { i } else { u32::try_from(base).ok()? };
    if base == 0 {
        record.in_use = true;
        record.is_dir = flags & 2 != 0;
        if record.is_dir {
            record.logical = NONE;
        }
        record.sequence = u16_at(bytes, 0x10)?;
    }
    for attribute in Attributes::new(bytes) {
        match attribute.kind() {
            STANDARD_INFORMATION if base == 0 => {
                let value = attribute.value()?;
                let time = |at| Some(win::unix_time(u64_at(value, at)? as i64));
                record.created = time(0)?;
                record.modified = time(8)?;
                record.accessed = time(24)?;
                record.attributes = u32_at(value, 32)? as u16;
            }
            FILE_NAME => {
                let value = attribute.value()?;
                let (len, kind) = (*value.get(0x40)? as usize, *value.get(0x41)?);
                // The short name of a file that also has a long one.
                if kind == 2 {
                    continue;
                }
                let parent = u64_at(value, 0)?;
                let name = value.get(0x42..0x42 + 2 * len)?;
                let units = name.as_chunks().0.iter().map(|&unit| u16::from_le_bytes(unit));
                let start = part.text.len();
                part.text.extend(
                    char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)),
                );
                part.names.push(Name {
                    record: owner,
                    start: start as u32,
                    parent: u32::try_from(parent & 0xFFFF_FFFF_FFFF).ok()?,
                    parent_sequence: (parent >> 48) as u16,
                    len: (part.text.len() - start) as u16,
                });
            }
            DATA if attribute.is_unnamed() => {
                let Some((logical, on_disk)) = attribute.size() else {
                    continue;
                };
                let is_done = base == 0 && (record.is_dir || record.set_size(logical, on_disk));
                if !is_done {
                    part.extras.push((owner, Extra::Size { logical, on_disk }));
                }
            }
            REPARSE_POINT => {
                let tag = attribute.value().and_then(|value| u32_at(value, 0));
                if tag.is_some_and(|tag| tag & NAME_SURROGATE != 0) {
                    if base == 0 {
                        record.is_link = true;
                    } else {
                        part.extras.push((owner, Extra::Link));
                    }
                }
            }
            _ => {}
        }
    }
    Some(())
}

/// One property of a file, such as a name or its contents.
struct Attribute<'a>(&'a [u8]);

impl<'a> Attribute<'a> {
    fn kind(&self) -> u32 {
        u32_at(self.0, 0).unwrap_or(END)
    }

    fn u16(&self, at: usize) -> Option<u16> {
        u16_at(self.0, at)
    }

    fn u64(&self, at: usize) -> Option<u64> {
        u64_at(self.0, at)
    }

    fn is_unnamed(&self) -> bool {
        self.0.get(9) == Some(&0)
    }

    /// The value, if it is in the record itself.
    fn value(&self) -> Option<&'a [u8]> {
        if *self.0.get(8)? != 0 {
            return None;
        }
        let start = self.u16(0x14)? as usize;
        self.0.get(start..start.checked_add(u32_at(self.0, 0x10)? as usize)?)
    }

    /// Length and space on disk. `None` for the later parts of a long list of pieces.
    fn size(&self) -> Option<(u64, u64)> {
        if let Some(value) = self.value() {
            // Listings show space for these too, though it is inside the table.
            let len = value.len() as u64;
            return Some((len, len.next_multiple_of(8)));
        }
        if self.u64(0x10)? != 0 {
            return None;
        }
        // Compressed and sparse files take less than what is set aside for them.
        let is_partial = self.u16(0x0C)? & 0x80FF != 0 && self.u16(0x22)? != 0;
        Some((self.u64(0x30)?, self.u64(if is_partial { 0x40 } else { 0x28 })?))
    }
}

struct Attributes<'a>(&'a [u8]);

impl<'a> Attributes<'a> {
    fn new(record: &'a [u8]) -> Self {
        let start = u16_at(record, 0x14).unwrap_or(0) as usize;
        Self(record.get(start..).filter(|_| start > 0).unwrap_or(&[]))
    }
}

impl<'a> Iterator for Attributes<'a> {
    type Item = Attribute<'a>;

    fn next(&mut self) -> Option<Attribute<'a>> {
        if u32_at(self.0, 0)? == END {
            return None;
        }
        let len = u32_at(self.0, 4)? as usize;
        if len < 0x18 || len > self.0.len() {
            return None;
        }
        let (attribute, rest) = self.0.split_at(len);
        self.0 = rest;
        Some(Attribute(attribute))
    }
}

/// Memory aligned for reads that bypass the cache.
struct Buffer(Vec<Page>);

#[derive(Clone)]
#[repr(C, align(4096))]
struct Page([u8; PAGE]);

impl Buffer {
    fn new(len: usize) -> Self {
        Self(vec![Page([0; PAGE]); len.div_ceil(PAGE)])
    }

    /// Reads `len` bytes from a position that is a multiple of `PAGE`.
    fn fill(&mut self, disk: &File, offset: u64, len: usize) -> io::Result<&mut [u8]> {
        // SAFETY: pages are plain bytes without padding, one after the other.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast::<u8>(), self.0.len() * PAGE)
        };
        let whole = len.next_multiple_of(PAGE);
        let mut done = 0;
        while done < whole {
            match disk.seek_read(&mut bytes[done..whole], offset + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                read => done += read,
            }
        }
        Ok(&mut bytes[..len])
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECORD: usize = 1024;

    fn resident(kind: u32, value: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; (0x18 + value.len()).next_multiple_of(8)];
        let len = bytes.len() as u32;
        bytes[..4].copy_from_slice(&kind.to_le_bytes());
        bytes[4..8].copy_from_slice(&len.to_le_bytes());
        bytes[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        bytes[0x14] = 0x18;
        bytes[0x18..0x18 + value.len()].copy_from_slice(value);
        bytes
    }

    fn elsewhere(flags: u16, first: u64, sizes: [u64; 3], runs: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; (0x48 + runs.len()).next_multiple_of(8)];
        let len = bytes.len() as u32;
        bytes[..4].copy_from_slice(&DATA.to_le_bytes());
        bytes[4..8].copy_from_slice(&len.to_le_bytes());
        bytes[8] = 1;
        bytes[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
        bytes[0x10..0x18].copy_from_slice(&first.to_le_bytes());
        bytes[0x20] = 0x48;
        bytes[0x22] = if flags == 0 { 0 } else { 4 };
        for (at, size) in [0x28, 0x30, 0x40].into_iter().zip(sizes) {
            bytes[at..at + 8].copy_from_slice(&size.to_le_bytes());
        }
        bytes[0x48..0x48 + runs.len()].copy_from_slice(runs);
        bytes
    }

    fn name(parent: u64, kind: u8, text: &str) -> Vec<u8> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut value = vec![0; 0x42];
        value[..8].copy_from_slice(&(1 << 48 | parent).to_le_bytes());
        value[0x40] = units.len() as u8;
        value[0x41] = kind;
        value.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
        resident(FILE_NAME, &value)
    }

    /// A record as it is on disk, with its check values.
    fn record(flags: u16, base: u64, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![0; RECORD];
        bytes[..4].copy_from_slice(b"FILE");
        bytes[4] = 0x30;
        bytes[6] = 3;
        bytes[0x10] = 1;
        bytes[0x14] = 0x38;
        bytes[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        bytes[0x20..0x28].copy_from_slice(&base.to_le_bytes());
        let mut at = 0x38;
        for attribute in attributes {
            bytes[at..at + attribute.len()].copy_from_slice(attribute);
            at += attribute.len();
        }
        bytes[at..at + 4].copy_from_slice(&END.to_le_bytes());
        let ends = [SECTOR - 2, RECORD - 2];
        bytes[0x30..0x32].copy_from_slice(&[7, 7]);
        for (i, end) in ends.into_iter().enumerate() {
            bytes.copy_within(end..end + 2, 0x32 + 2 * i);
            bytes[end..end + 2].copy_from_slice(&[7, 7]);
        }
        bytes
    }

    fn table(files: Vec<(usize, Vec<u8>)>) -> FileTable {
        let count = files.iter().map(|(i, _)| i + 1).max().unwrap();
        let mut bytes = vec![0; count * RECORD];
        for (i, file) in files {
            bytes[i * RECORD..][..RECORD].copy_from_slice(&file);
        }
        let mut records = vec![UNUSED; count];
        let part = read_part(&mut bytes, RECORD, 0, &mut records).unwrap();
        FileTable::join(records, vec![part]).unwrap()
    }

    fn list(table: &mut FileTable, folder: u32) -> Vec<(String, u64, u64)> {
        let mut found = Vec::new();
        table.take_children(folder, |name, info, _| {
            found.push((name.to_owned(), info.logical, info.on_disk));
        });
        found
    }

    #[test]
    fn lists_folders_from_records() {
        let small = resident(DATA, &[1; 5]);
        let huge = elsewhere(0, 0, [5 << 32, 5 << 32, 0], &[]);
        let big = elsewhere(0, 0, [8192, 5000, 0], &[]);
        let sparse = elsewhere(0x8000, 0, [1 << 20, 1 << 20, 4096], &[]);
        let long = "ü".repeat(200);
        let mut table = table(vec![
            (0, record(1, 0, &[name(5, 3, "$MFT")])),
            (5, record(3, 0, &[name(5, 3, ".")])),
            (20, record(3, 0, &[name(5, 1, "folder name"), name(5, 2, "FOLDER~1")])),
            (21, record(1, 0, &[name(20, 3, "small"), name(5, 0, "link"), small])),
            (22, record(1, 0, &[name(20, 1, &long), big])),
            (23, record(1, 0, &[name(20, 3, "sparse")])),
            // The rest of the one before, and a part of its data that has no size.
            (24, record(1, 23, &[sparse, elsewhere(0, 9, [1, 1, 1], &[])])),
            (25, record(0, 0, &[name(5, 3, "deleted")])),
            (26, record(1, 0, &[name(21, 3, "in a file")])),
            (27, record(1, 0, &[name(20, 3, "huge"), huge])),
        ]);
        let entry = |name: &str, logical, on_disk| (name.to_owned(), logical, on_disk);
        assert_eq!(list(&mut table, ROOT), [entry("folder name", 0, 0), entry("link", 5, 8)]);
        let inside = [
            entry("small", 5, 8),
            entry(&long, 5000, 8192),
            entry("sparse", 1 << 20, 4096),
            entry("huge", 5 << 32, 5 << 32),
        ];
        assert_eq!(list(&mut table, 20), inside);
        assert_eq!(list(&mut table, 20), [], "only once");
    }

    #[test]
    fn skips_records_that_are_half_written() {
        let mut bytes = record(1, 0, &[resident(DATA, &[1; 600])]);
        assert!(fix(&mut bytes.clone()).is_some());
        bytes[RECORD - 2] ^= 1;
        assert!(fix(&mut bytes).is_none());
    }

    #[test]
    fn damaged_records_do_not_panic() {
        let whole = record(3, 0, &[name(5, 1, "name"), elsewhere(1, 0, [1, 2, 3], &[0x11, 1, 1])]);
        for at in 0..200 {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut bytes = whole.clone();
                bytes[at] = value;
                let mut records = [UNUSED];
                read_part(&mut bytes, RECORD, 0, &mut records);
                Attributes::new(&bytes).for_each(|attribute| drop(pieces(&attribute, 4096)));
            }
        }
    }

    #[test]
    fn damaged_files_are_not_left_out() {
        let read = |mut bytes: Vec<u8>| read_part(&mut bytes, RECORD, 0, &mut [UNUSED]).is_some();
        let folder = record(3, 0, &[name(5, 5, "folder")]);
        assert!(read(folder.clone()) && read(vec![0; RECORD]));
        let mut half_written = folder.clone();
        half_written[RECORD - 1] ^= 1;
        assert!(!read(half_written.clone()));
        // Deleted, so nothing is missing.
        half_written[0x16] = 2;
        assert!(read(half_written));
        let mut marked = folder;
        marked[..4].copy_from_slice(b"BAAD");
        assert!(!read(marked));
    }

    #[test]
    fn reads_where_the_pieces_are() {
        // 0x1234 clusters at 0x20, then 5 clusters 0x10 before that.
        let runs = [0x12, 0x34, 0x12, 0x20, 0x11, 5, 0xF0, 0];
        let attribute = elsewhere(0, 0, [0; 3], &runs);
        let found = pieces(&Attribute(&attribute), 10).unwrap();
        assert_eq!(found, [(0x200 / 16 * 10, 0x1234 * 10), (0x10 * 10, 50)]);
        let hole = elsewhere(0, 0, [0; 3], &[0x01, 5, 0]);
        assert!(pieces(&Attribute(&hole), 10).is_none());
    }
}
