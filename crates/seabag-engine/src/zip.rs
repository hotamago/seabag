//! Write new zip archives with every core.
//!
//! 7-Zip compresses each file of a zip with one thread and its deflate encoder is slow, so for the usual zip, deflate or
//! stored and without a password, the container is written here and zlib-rs compresses. Large files are cut into blocks
//! like `gzip.rs` does. Everything else about zip stays with 7-Zip.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::Arc,
};

use crate::{
    deflate::{BLOCK, Block, compress},
    parallel::Ordered,
    proto::{EntryKind, WarningKind},
    session::{JobResult, Session},
    sevenzip::update::NewItem,
};

const LOCAL: u32 = 0x0403_4B50;
const CENTRAL: u32 = 0x0201_4B50;
const END: u32 = 0x0605_4B50;
const END64: u32 = 0x0606_4B50;
const END64_LOCATOR: u32 = 0x0706_4B50;

const STORED: u16 = 0;
const DEFLATED: u16 = 8;
/// Names are UTF-8.
const FLAG_UTF8: u16 = 1 << 11;
/// Made by version 6.3 on Unix.
const MADE_BY: u16 = 3 << 8 | 63;
const MAX32: u64 = 0xFFFF_FFFF;
/// Files from this size on get room for 64-bit sizes in the header that is written before their content.
const LARGE: u64 = 4_000_000_000;
const EXTRA_ZIP64: u16 = 1;
const EXTRA_TIME: u16 = 0x5455;
/// A first block that shrinks less than this belongs to a file that is compressed already.
const WORTHWHILE: f64 = 0.97;

/// What the compressing threads hand to the one that writes.
enum Piece {
    /// A whole small file, link or folder.
    Complete {
        entry: Entry,
        data: Vec<u8>,
    },
    Start(Entry),
    Part(Block),
    /// The file that was started is complete.
    End,
    /// The file could not be read and is left out.
    Failed {
        path: String,
        error: io::Error,
    },
}

struct Entry {
    path: String,
    mode: u32,
    modified: i64,
    folder: bool,
    method: u16,
    checksum: u32,
    packed: u64,
    size: u64,
    offset: u64,
    large: bool,
}

impl Entry {
    fn new(item: &NewItem) -> Entry {
        let folder = item.kind == EntryKind::Folder;
        Entry {
            path: if folder { format!("{}/", item.path) } else { item.path.clone() },
            mode: item.mode,
            modified: item.modified.div_euclid(1_000_000_000) as i64,
            folder,
            method: STORED,
            checksum: 0,
            packed: 0,
            size: 0,
            offset: 0,
            large: false,
        }
    }

    fn flags(&self) -> u16 {
        if self.path.is_ascii() { 0 } else { FLAG_UTF8 }
    }

    fn version(&self, zip64: bool) -> u16 {
        if zip64 { 45 } else { 20 }
    }

    /// The fields that both headers share, from the flags to the uncompressed size.
    fn common(&self, out: &mut Vec<u8>, packed: u32, size: u32) {
        let (date, time) = dos_time(self.modified);
        put16(out, self.flags());
        put16(out, self.method);
        put16(out, time);
        put16(out, date);
        put32(out, self.checksum);
        put32(out, packed);
        put32(out, size);
    }

    /// Exact time in UTC; the other fields only know local time in steps of two seconds.
    fn time_extra(&self, out: &mut Vec<u8>) {
        if let Ok(seconds) = i32::try_from(self.modified) {
            put16(out, EXTRA_TIME);
            put16(out, 5);
            out.push(1);
            out.extend_from_slice(&seconds.to_le_bytes());
        }
    }

    fn local(&self) -> Vec<u8> {
        let mut extra = Vec::new();
        if self.large {
            put16(&mut extra, EXTRA_ZIP64);
            put16(&mut extra, 16);
            put64(&mut extra, self.size);
            put64(&mut extra, self.packed);
        }
        self.time_extra(&mut extra);
        let mut out = Vec::with_capacity(30 + self.path.len() + extra.len());
        put32(&mut out, LOCAL);
        put16(&mut out, self.version(self.large));
        let sizes = if self.large { (u32::MAX, u32::MAX) } else { (self.packed as u32, self.size as u32) };
        self.common(&mut out, sizes.0, sizes.1);
        put16(&mut out, self.path.len() as u16);
        put16(&mut out, extra.len() as u16);
        out.extend_from_slice(self.path.as_bytes());
        out.extend_from_slice(&extra);
        out
    }

    fn central(&self, out: &mut Vec<u8>) {
        let mut wide = Vec::new();
        let mut narrow = |value: u64, always: bool| {
            if value >= MAX32 || always {
                put64(&mut wide, value);
                u32::MAX
            } else {
                value as u32
            }
        };
        let size = narrow(self.size, self.large);
        let packed = narrow(self.packed, self.large);
        let offset = narrow(self.offset, false);
        let mut extra = Vec::new();
        if !wide.is_empty() {
            put16(&mut extra, EXTRA_ZIP64);
            put16(&mut extra, wide.len() as u16);
            extra.extend_from_slice(&wide);
        }
        self.time_extra(&mut extra);
        put32(out, CENTRAL);
        put16(out, MADE_BY);
        put16(out, self.version(!wide.is_empty()));
        self.common(out, packed, size);
        put16(out, self.path.len() as u16);
        put16(out, extra.len() as u16);
        // Comment, disk, internal attributes.
        out.extend_from_slice(&[0; 6]);
        put32(out, self.mode << 16 | if self.folder { 0x10 } else { 0 });
        put32(out, offset);
        out.extend_from_slice(self.path.as_bytes());
        out.extend_from_slice(&extra);
    }
}

struct Writer<W> {
    output: W,
    position: u64,
    entries: Vec<Entry>,
    /// The entry whose parts are arriving.
    current: Option<(Entry, crc32fast::Hasher)>,
    failed: Vec<(String, io::Error)>,
}

impl<W: Write + Seek> Writer<W> {
    fn put(&mut self, data: &[u8]) -> io::Result<()> {
        self.output.write_all(data)?;
        self.position += data.len() as u64;
        Ok(())
    }

    fn take(&mut self, piece: Piece) -> io::Result<()> {
        match piece {
            Piece::Complete { mut entry, data } => {
                entry.offset = self.position;
                self.put(&entry.local())?;
                self.put(&data)?;
                self.entries.push(entry);
            }
            Piece::Start(mut entry) => {
                entry.offset = self.position;
                self.put(&entry.local())?;
                self.current = Some((entry, crc32fast::Hasher::new()));
            }
            Piece::Part(block) => {
                self.put(&block.compressed)?;
                if let Some((entry, checksum)) = &mut self.current {
                    entry.packed += block.compressed.len() as u64;
                    entry.size += block.length as u64;
                    checksum.combine(&block.checksum);
                }
            }
            Piece::End => {
                if let Some((mut entry, checksum)) = self.current.take() {
                    entry.checksum = checksum.finalize();
                    if !entry.large && entry.size.max(entry.packed) >= MAX32 {
                        return Err(io::Error::other(format!("{} grew while it was read", entry.path)));
                    }
                    // Now the sizes are known.
                    self.output.seek(SeekFrom::Start(entry.offset))?;
                    self.output.write_all(&entry.local())?;
                    self.output.seek(SeekFrom::Start(self.position))?;
                    self.entries.push(entry);
                }
            }
            Piece::Failed { path, error } => self.failed.push((path, error)),
        }
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        let start = self.position;
        let mut directory = Vec::new();
        for entry in &self.entries {
            entry.central(&mut directory);
        }
        self.put(&directory)?;
        let (count, size) = (self.entries.len() as u64, directory.len() as u64);
        let mut end = Vec::new();
        if count >= 0xFFFF || start >= MAX32 || size >= MAX32 {
            let at = self.position;
            put32(&mut end, END64);
            put64(&mut end, 44);
            put16(&mut end, MADE_BY);
            put16(&mut end, 45);
            put32(&mut end, 0);
            put32(&mut end, 0);
            for value in [count, count, size, start] {
                put64(&mut end, value);
            }
            put32(&mut end, END64_LOCATOR);
            put32(&mut end, 0);
            put64(&mut end, at);
            put32(&mut end, 1);
        }
        put32(&mut end, END);
        put32(&mut end, 0);
        let count = count.min(0xFFFF) as u16;
        put16(&mut end, count);
        put16(&mut end, count);
        put32(&mut end, size.min(MAX32) as u32);
        put32(&mut end, start.min(MAX32) as u32);
        put16(&mut end, 0);
        self.put(&end)?;
        self.output.flush()
    }
}

/// Files that cannot be read are left out with a warning.
pub fn write(
    session: &Session,
    items: &[NewItem],
    output: impl Write + Seek + Send + 'static,
    level: u32,
    threads: usize,
) -> JobResult<()> {
    let writer = Writer { output, position: 0, entries: Vec::new(), current: None, failed: Vec::new() };
    let pieces = Ordered::new(threads, writer, Writer::take);
    let submitted = submit(session, items, &pieces, level);
    let written = pieces.finish();
    // A cancelled job, before an error that is only its consequence.
    session.check()?;
    let mut writer = written?;
    submitted?;
    writer.finish()?;
    for (path, error) in &writer.failed {
        session.warn(WarningKind::Failed, path, error);
    }
    Ok(())
}

fn submit<S: Send + 'static>(
    session: &Session,
    items: &[NewItem],
    pieces: &Ordered<Piece, S>,
    level: u32,
) -> io::Result<()> {
    let mut done = 0;
    for item in items {
        session.set_current(&item.path);
        if !session.progress(done) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if u16::try_from(item.path.len() + 1).is_err() {
            let error = io::Error::other("the path is too long for a zip archive");
            pieces.submit({
                let path = item.path.clone();
                move || Piece::Failed { path, error }
            })?;
            continue;
        }
        let entry = Entry::new(item);
        match item.kind {
            EntryKind::Folder => pieces.submit(move || Piece::Complete { entry, data: Vec::new() })?,
            EntryKind::Symlink => {
                let target = item.link.clone();
                pieces.submit(move || complete(entry, target, 0))?;
            }
            _ if item.size <= BLOCK as u64 => {
                let file = item.file.clone();
                pieces.submit(move || small(entry, file, level))?;
            }
            _ => match File::open(&item.file) {
                Ok(file) => large(session, entry, file, item.size, pieces, level, done)?,
                Err(error) => {
                    let path = item.path.clone();
                    pieces.submit(move || Piece::Failed { path, error })?;
                }
            },
        }
        done += item.size;
    }
    Ok(())
}

fn small(entry: Entry, file: PathBuf, level: u32) -> Piece {
    let mut data = Vec::new();
    match File::open(file).and_then(|mut file| file.read_to_end(&mut data)) {
        Ok(_) if (data.len() as u64) < LARGE => complete(entry, data, level),
        Ok(_) => {
            Piece::Failed { path: entry.path, error: io::Error::other("the file grew while it was read") }
        }
        Err(error) => Piece::Failed { path: entry.path, error },
    }
}

fn complete(mut entry: Entry, data: Vec<u8>, level: u32) -> Piece {
    entry.size = data.len() as u64;
    let block = compress(&data, None, true, level);
    entry.checksum = block.checksum.finalize();
    let smaller = level > 0 && block.compressed.len() < data.len();
    entry.method = if smaller { DEFLATED } else { STORED };
    let data = if smaller { block.compressed } else { data };
    entry.packed = data.len() as u64;
    Piece::Complete { entry, data }
}

fn large<S: Send + 'static>(
    session: &Session,
    mut entry: Entry,
    mut file: File,
    size: u64,
    pieces: &Ordered<Piece, S>,
    level: u32,
    before_file: u64,
) -> io::Result<()> {
    let mut read = 0;
    let mut previous: Option<Arc<Vec<u8>>> = None;
    let mut next = match read_block(&mut file) {
        Ok(block) => block,
        Err(error) => return pieces.submit(move || Piece::Failed { path: entry.path, error }),
    };
    let trial = || compress(&next, None, false, 1).compressed.len() as f64 / next.len().max(1) as f64;
    let deflate = level > 0 && trial() < WORTHWHILE;
    entry.method = if deflate { DEFLATED } else { STORED };
    entry.large = size >= LARGE;
    pieces.submit(move || Piece::Start(entry))?;
    loop {
        let data = Arc::new(next);
        next = read_block(&mut file)?;
        let last = next.is_empty();
        let before = previous.replace(data.clone());
        read += data.len() as u64;
        pieces.submit(move || {
            Piece::Part(if deflate {
                compress(&data, before.as_ref().map(|before| &before[..]), last, level)
            } else {
                let mut checksum = crc32fast::Hasher::new();
                checksum.update(&data);
                let length = data.len();
                drop(before);
                Block { compressed: Arc::unwrap_or_clone(data), checksum, length }
            })
        })?;
        if !session.progress(before_file + read.min(size)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if last {
            return pieces.submit(|| Piece::End);
        }
    }
}

/// A full block unless the file ends.
fn read_block(file: &mut File) -> io::Result<Vec<u8>> {
    let mut block = Vec::with_capacity(BLOCK);
    file.take(BLOCK as u64).read_to_end(&mut block)?;
    Ok(block)
}

/// Date and time in the local time zone, the way MS-DOS stored them.
fn dos_time(seconds: i64) -> (u16, u16) {
    // SAFETY: plain data; `localtime_r` only writes to `time`.
    let time = unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut time).is_null() {
            return (1 << 5 | 1, 0);
        }
        time
    };
    let year = time.tm_year - 80;
    match year {
        ..0 => (1 << 5 | 1, 0),
        128.. => (127 << 9 | 12 << 5 | 31, 23 << 11 | 59 << 5 | 29),
        _ => (
            (year << 9 | (time.tm_mon + 1) << 5 | time.tm_mday) as u16,
            (time.tm_hour << 11 | time.tm_min << 5 | (time.tm_sec.min(59) / 2)) as u16,
        ),
    }
}

fn put16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}
