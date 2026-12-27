//! Archives that are read once from start to end: tar with any compression, and single compressed files.

mod bzip2;
pub mod decode;
mod ffi;
mod gzip;
pub mod reader;
pub mod writer;

use std::{
    collections::HashSet,
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use decode::{Chunks, FileChunks, Filter, Input, Peeked};
use reader::{ArchiveReader, Formats, Header};

use crate::{
    names::{Clean, NameDecoder, archive_stem, clean},
    proto::{ArchiveInfo, Entry, EntryKind, ErrorKind, WarningKind},
    select::Selector,
    session::{JobError, JobResult, Session},
    sevenzip::{Archive, Library, Location, Start, prop},
    sink::{Meta, Pool, SMALL_FILE, Sink},
};

/// Threads that write small files next to the one that reads the archive.
const WRITERS: usize = 4;
/// See `indexed.rs`; here the size is only known once it has been read.
const SUSPICIOUS_SIZE: u64 = 1 << 30;
const SUSPICIOUS_RATIO: u64 = 500;

pub struct Stream {
    pub location: Location,
    filter: Option<Filter>,
    content: Content,
    encoding: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Content {
    Tar,
    Cpio,
    /// One file without a container around it.
    Single,
    /// Anything libarchive recognises, with its own decompression.
    Unknown,
}

impl Stream {
    /// `None` when the file is something else.
    pub fn detect(location: &Location, encoding: Option<&str>) -> JobResult<Option<Stream>> {
        let mut head = [0; 512];
        let count = location.parts.read_at(&mut head, 0).map_err(JobError::at(&location.path))?;
        let head = &head[..count];
        let stream = |filter, content| {
            let encoding = encoding.map(str::to_owned);
            Ok(Some(Stream { location: location.clone(), filter, content, encoding }))
        };
        let name = file_name(location).to_ascii_lowercase();
        let name = name.trim_end_matches(".001");
        if let Some(filter) = Filter::detect(head, name) {
            let peeked = Peeked::new(filter.decode(location, Arc::default())?);
            let content = peeked.ok().and_then(|peeked| container(peeked.head(), name));
            return stream(Some(filter), content.unwrap_or(Content::Single));
        }
        if let Some(content) = container(head, name) {
            return stream(None, content);
        }
        // An rpm is a compressed cpio behind its own header, which libarchive skips.
        if head.starts_with(&[0xED, 0xAB, 0xEE, 0xDB]) {
            return stream(None, Content::Unknown);
        }
        Ok(None)
    }

    /// The last resort for files that 7-Zip does not open. Fails when libarchive does not know them either.
    pub fn fallback(location: &Location, encoding: Option<&str>) -> JobResult<Stream> {
        let stream = Stream {
            location: location.clone(),
            filter: None,
            content: Content::Unknown,
            encoding: encoding.map(str::to_owned),
        };
        match stream.reader(Arc::default()).map(|mut reader| reader.next()) {
            Ok(Ok(Some(_))) => Ok(stream),
            _ => Err(JobError::new(
                ErrorKind::Unsupported,
                "not an archive, or a format that is not supported",
            )),
        }
    }

    pub fn is_tar(&self) -> bool {
        self.content == Content::Tar
    }

    pub fn filter(&self) -> Option<Filter> {
        self.filter
    }

    fn chunks(&self, consumed: Arc<AtomicU64>) -> JobResult<Box<dyn Chunks>> {
        Ok(match self.filter {
            Some(filter) => filter.decode(&self.location, consumed)?,
            None => Box::new(FileChunks::new(Input::new(self.location.parts.clone(), consumed))),
        })
    }

    pub fn reader(&self, consumed: Arc<AtomicU64>) -> JobResult<ArchiveReader> {
        let formats = match self.content {
            Content::Tar => Formats::Tar,
            Content::Cpio => Formats::Cpio,
            Content::Single | Content::Unknown => Formats::All,
        };
        Ok(ArchiveReader::new(self.chunks(consumed)?, formats)?)
    }

    /// The name for the content of a single compressed file: `notes.txt` for `notes.txt.gz`.
    fn single_name(&self) -> String {
        let name = file_name(&self.location);
        let stem = archive_stem(&name);
        if is_tar_name(&name.to_ascii_lowercase()) {
            // Not a tar inside after all, or a damaged one.
            return format!("{stem}.tar");
        }
        match clean(stem, true) {
            Clean::Path { path, .. } if path != name => path,
            _ => format!("{name}.out"),
        }
    }

    fn format(&self, container: &str) -> String {
        let base = match self.content {
            Content::Tar => "tar",
            Content::Cpio => "cpio",
            Content::Single | Content::Unknown => "",
        };
        match (base, self.filter) {
            ("", Some(filter)) => filter.extension().into(),
            ("", None) => container.into(),
            (base, Some(filter)) => format!("{base}.{}", filter.extension()),
            (base, None) => base.into(),
        }
    }

    fn info(&self, container: &str) -> ArchiveInfo {
        ArchiveInfo {
            format: self.format(container),
            method: None,
            packed: self.location.parts.len(),
            unpacked: None,
            volumes: self.location.parts.count() as u32,
            editable: self.is_tar() && self.location.parts.count() == 1,
            encoding: self.encoding.clone(),
            ..ArchiveInfo::default()
        }
    }

    /// Size of the content of a single file, when its format stores it.
    fn single_size(&self) -> Option<u64> {
        let handler = match self.filter? {
            Filter::Xz => "xz",
            Filter::Zstd => "zstd",
            Filter::Lzma => "lzma",
            _ => return None,
        };
        let library = Library::get().ok()?;
        let archive =
            Archive::open(library, library.format(handler)?, &self.location, None, Start::Beginning).ok()?;
        archive.property(0, prop::SIZE).as_u64()
    }

    /// Send the entries while they are read. Tar has no table of contents, so this reads the whole archive.
    pub fn list(
        &self,
        session: &Session,
        opened: &mut dyn FnMut(ArchiveInfo),
        entries: &mut dyn FnMut(Entry),
    ) -> JobResult<ArchiveInfo> {
        let consumed = Arc::new(AtomicU64::new(0));
        session.set_total(Some(self.location.parts.len()));
        if self.content == Content::Single {
            let info = ArchiveInfo { unpacked: self.single_size(), ..self.info("") };
            opened(info.clone());
            entries(Entry {
                path: self.single_name(),
                size: info.unpacked,
                packed: Some(info.packed),
                ..Entry::default()
            });
            return Ok(info);
        }
        let mut reader = self.reader(consumed.clone())?;
        let mut names = NameDecoder::new(self.encoding.as_deref());
        let mut info = None;
        let mut unpacked = 0_u64;
        loop {
            let header = match reader.next() {
                Ok(Some(header)) => header,
                Ok(None) => break,
                // The entries before the damage are still useful.
                Err(error) if info.is_some() => {
                    session.check()?;
                    session.warn(WarningKind::Damaged, &file_name(&self.location), error);
                    break;
                }
                Err(error) => return Err(error.into()),
            };
            if info.is_none() {
                opened(info.insert(self.info(&reader.format_name())).clone());
            }
            if let Some(entry) = describe(&header, &mut names) {
                unpacked = unpacked.saturating_add(entry.size.unwrap_or(0));
                entries(entry);
            }
            if !session.progress(consumed.load(Ordering::Relaxed)) {
                return Err(JobError::cancelled());
            }
        }
        let info = match info {
            Some(info) => info,
            None => {
                let info = self.info(&reader.format_name());
                opened(info.clone());
                info
            }
        };
        Ok(ArchiveInfo {
            unpacked: Some(unpacked),
            encoding: names.label().or(info.encoding.clone()),
            ..info
        })
    }

    pub fn extract(&self, session: &Session, selector: &Selector, sink: &Sink) -> JobResult<()> {
        let consumed = Arc::new(AtomicU64::new(0));
        session.set_total(Some(self.location.parts.len()));
        let mut writer = Writer {
            session,
            sink: Some(sink),
            consumed: consumed.clone(),
            packed: self.location.parts.len(),
            confirmed: AtomicBool::new(false),
            written: 0,
        };
        if self.content == Content::Single {
            return self.extract_single(&mut writer, selector);
        }
        let mut reader = self.reader(consumed)?;
        let mut names = NameDecoder::new(self.encoding.as_deref());
        // Remember errors of the job separately: the pool only knows I/O errors.
        let mut failure = None;
        let result = sink.with_pool(WRITERS, |pool| {
            let result = self.extract_entries(&mut reader, &mut writer, &mut names, selector, pool);
            result.map_err(|error| {
                failure = Some(error);
                io::ErrorKind::Other.into()
            })
        });
        match failure {
            Some(error) => Err(error),
            None => Ok(result?),
        }
    }

    fn extract_entries(
        &self,
        reader: &mut ArchiveReader,
        writer: &mut Writer,
        names: &mut NameDecoder,
        selector: &Selector,
        pool: &Pool,
    ) -> JobResult<()> {
        let session = writer.session;
        let mut seen: HashSet<String> = HashSet::new();
        let mut any = false;
        loop {
            let header = match reader.next() {
                Ok(Some(header)) => header,
                Ok(None) => return Ok(()),
                Err(error) => return self.damaged(session, any, error),
            };
            any = true;
            session.check()?;
            let name = names.decode(&header.path);
            let (path, changed) = match clean(&name, false) {
                Clean::Path { path, changed } => (path, changed),
                Clean::Nothing => continue,
                Clean::Unsafe => {
                    session.warn(WarningKind::UnsafePath, &name, "the path leads out of the destination");
                    continue;
                }
            };
            let Some(target) = selector.map(&path) else { continue };
            if changed {
                session.warn(WarningKind::Renamed, target, "the stored name is not valid here");
            }
            session.set_current(target);
            if !seen.insert(target.to_owned()) {
                // Tar appends newer versions of a file; the last one counts.
                pool.flush();
            }
            if let Err(error) = writer.entry(reader, &header, names, selector, target.to_owned(), pool) {
                return self.damaged(session, true, error);
            }
        }
    }

    /// The reader cannot go on. What was extracted so far is kept unless there is nothing.
    fn damaged(&self, session: &Session, any: bool, error: io::Error) -> JobResult<()> {
        session.check()?;
        let fatal = !matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof);
        if fatal || !any {
            return Err(error.into());
        }
        session.warn(WarningKind::Damaged, &file_name(&self.location), error);
        Ok(())
    }

    fn extract_single(&self, writer: &mut Writer, selector: &Selector) -> JobResult<()> {
        let name = self.single_name();
        let Some(path) = selector.map(&name) else { return Ok(()) };
        let session = writer.session;
        session.set_current(path);
        let modified = self.location.path.metadata().and_then(|data| data.modified()).ok();
        let modified = modified.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
        let meta = Meta { mode: None, modified: modified.map(|time| time.as_nanos() as i128) };
        let mut file = match writer.sink {
            Some(sink) => Some(sink.file(path, meta, self.single_size())?),
            None => None,
        };
        let mut chunks = self.chunks(writer.consumed.clone())?;
        let mut length = 0;
        loop {
            match chunks.next() {
                Ok([]) => break,
                Ok(chunk) => {
                    writer.count(chunk.len())?;
                    length += chunk.len() as u64;
                    if let Some(file) = &mut file {
                        file.write_all(chunk)?;
                    }
                }
                Err(error) => {
                    self.damaged(session, length > 0, error)?;
                    break;
                }
            }
        }
        match (writer.sink, &file) {
            (Some(sink), Some(file)) => {
                sink.trim(file, length);
                sink.finish_file(file, meta, length)?;
            }
            _ => {
                session.files.fetch_add(1, Ordering::Relaxed);
                session.bytes.fetch_add(length, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// Read everything. The checksums are those of the compression; tar itself has none for the content.
    pub fn test(&self, session: &Session) -> JobResult<()> {
        let consumed = Arc::new(AtomicU64::new(0));
        session.set_total(Some(self.location.parts.len()));
        let mut writer = Writer {
            session,
            sink: None,
            consumed: consumed.clone(),
            packed: self.location.parts.len(),
            confirmed: AtomicBool::new(true),
            written: 0,
        };
        if self.content == Content::Single {
            return self.extract_single(&mut writer, &Selector::new(None));
        }
        let mut reader = self.reader(consumed)?;
        let mut any = false;
        loop {
            match reader.next() {
                Ok(None) => return Ok(()),
                Ok(Some(header)) => {
                    any = true;
                    session.set_current(&String::from_utf8_lossy(&header.path));
                    loop {
                        match reader.data() {
                            Ok(Some(block)) => writer.count(block.data.len())?,
                            Ok(None) => break,
                            Err(error) => return self.damaged(session, true, error),
                        }
                    }
                    if header.kind != EntryKind::Folder {
                        session.files.fetch_add(1, Ordering::Relaxed);
                        session.bytes.fetch_add(header.size.unwrap_or(0), Ordering::Relaxed);
                    }
                }
                Err(error) => return self.damaged(session, any, error),
            }
        }
    }
}

pub fn file_name(location: &Location) -> String {
    location.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// The entry for a list, or `None` for one that stands for the folder itself.
fn describe(header: &Header, names: &mut NameDecoder) -> Option<Entry> {
    let name = names.decode(&header.path);
    let path = match clean(&name, false) {
        Clean::Path { path, .. } => path,
        Clean::Unsafe => name,
        Clean::Nothing => return None,
    };
    Some(Entry {
        path,
        kind: header.kind,
        size: header.size.filter(|_| header.kind == EntryKind::File),
        packed: None,
        modified: header.modified.map(|nanos| nanos.div_euclid(1_000_000_000) as i64),
        mode: Some(header.mode),
        crc: None,
        method: None,
        encrypted: header.encrypted,
        link: header.link.as_deref().map(|target| names.decode(target)),
    })
}

/// What the first bytes of the (decompressed) data and the name of the file tell.
fn container(head: &[u8], name: &str) -> Option<Content> {
    if head.starts_with(b"07070") {
        return Some(Content::Cpio);
    }
    is_tar(head, name).then_some(Content::Tar)
}

/// `a.tar`, `a.tar.gz` and `a.tgz`, in lower case.
fn is_tar_name(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else { return false };
    matches!(extension, "tar" | "tgz" | "tbz" | "tbz2" | "txz" | "tzst" | "tlz" | "tlz4")
        || stem.ends_with(".tar")
}

fn is_tar(head: &[u8], name: &str) -> bool {
    let Some(block) = head.get(..512) else { return false };
    // An empty tar is only zeros, but disk images begin with zeros as well.
    if block.iter().all(|byte| *byte == 0) {
        return is_tar_name(name);
    }
    let stored = block[148..156].iter().filter(|byte| (b'0'..=b'7').contains(*byte));
    let stored = stored.fold(0_u64, |sum, digit| sum * 8 + u64::from(digit - b'0'));
    let sum: u64 = block
        .iter()
        .enumerate()
        .map(|(at, byte)| if (148..156).contains(&at) { 32 } else { u64::from(*byte) })
        .sum();
    stored == sum
}

struct Writer<'a> {
    session: &'a Session,
    /// `None` only reads.
    sink: Option<&'a Sink<'a>>,
    consumed: Arc<AtomicU64>,
    packed: u64,
    /// The user was asked about the size, or does not need to be.
    confirmed: AtomicBool,
    written: u64,
}

impl Writer<'_> {
    /// Account for content that was read. Stops a cancelled job, and one that looks like a bomb.
    fn count(&mut self, bytes: usize) -> io::Result<()> {
        self.written += bytes as u64;
        let consumed = self.consumed.load(Ordering::Relaxed);
        if !self.session.progress(consumed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.written >= SUSPICIOUS_SIZE
            && self.written / consumed.max(1) >= SUSPICIOUS_RATIO
            && !self.confirmed.swap(true, Ordering::Relaxed)
        {
            self.session.ask_proceed(self.packed, self.written).map_err(|_| io::ErrorKind::Interrupted)?;
        }
        Ok(())
    }

    fn entry(
        &mut self,
        reader: &mut ArchiveReader,
        header: &Header,
        names: &mut NameDecoder,
        selector: &Selector,
        path: String,
        pool: &Pool,
    ) -> io::Result<()> {
        let Some(sink) = self.sink else { return Ok(()) };
        let meta = Meta { mode: Some(header.mode), modified: header.modified };
        match (header.kind, &header.link) {
            (EntryKind::Folder, _) => {
                let result = sink.folder(&path, meta);
                sink.tolerate(&path, result)
            }
            (EntryKind::Special, _) => {
                self.session.warn(WarningKind::SpecialFile, &path, "devices and pipes are not extracted");
                Ok(())
            }
            (EntryKind::Symlink, Some(target)) => {
                sink.symbolic_link(path, names.decode(target).into_bytes());
                Ok(())
            }
            (EntryKind::Hardlink, Some(target)) => {
                let target = names.decode(target);
                let first = match clean(&target, false) {
                    Clean::Path { path: first, .. } => selector.map(&first).map(str::to_owned),
                    _ => None,
                };
                if header.size.unwrap_or(0) == 0 {
                    match first {
                        Some(first) => sink.hard_link(path, first),
                        None => self.session.warn(WarningKind::UnsafeLink, &path, target),
                    }
                    return Ok(());
                }
                // cpio stores the content with the last name of a file; the first one is empty until then.
                let content = Header { kind: EntryKind::File, link: None, ..header.clone() };
                let place = match first {
                    Some(first) => {
                        pool.flush();
                        sink.hard_link(path, first.clone());
                        first
                    }
                    None => path,
                };
                self.entry(reader, &content, names, selector, place, pool)
            }
            _ if header.size.is_some_and(|size| size <= SMALL_FILE as u64) => {
                let mut data = Vec::with_capacity(header.size.unwrap_or(0) as usize);
                while let Some(block) = reader.data()? {
                    let end = block.offset as usize + block.data.len();
                    // libarchive does not hand out more than the header says; this keeps memory bounded if it did.
                    if end > SMALL_FILE {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    self.count(block.data.len())?;
                    data.resize(block.offset as usize, 0);
                    data.extend_from_slice(block.data);
                }
                data.resize(header.size.unwrap_or(0) as usize, 0);
                pool.write(path, meta, data);
                Ok(())
            }
            _ => match sink.file(&path, meta, header.size) {
                Ok(file) => self.large(reader, file, meta, header.size, sink),
                Err(error) => sink.tolerate(&path, Err(error)),
            },
        }
    }

    fn large(
        &mut self,
        reader: &mut ArchiveReader,
        mut file: File,
        meta: Meta,
        size: Option<u64>,
        sink: &Sink,
    ) -> io::Result<()> {
        let mut position = 0;
        let mut result = Ok(());
        loop {
            match reader.data() {
                Ok(Some(block)) => {
                    self.count(block.data.len())?;
                    if block.offset != position {
                        file.seek(SeekFrom::Start(block.offset))?;
                    }
                    file.write_all(block.data)?;
                    position = block.offset + block.data.len() as u64;
                }
                Ok(None) => break,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        // A sparse file may end with a hole.
        let length = if result.is_ok() { size.unwrap_or(position).max(position) } else { position };
        sink.trim(&file, length);
        sink.finish_file(&file, meta, position)?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_tar() {
        for (name, empty) in
            [("a.tar", true), ("a.tar.gz", true), ("a.tgz", true), ("disk.img", false), ("cd.iso.xz", false)]
        {
            assert_eq!(is_tar(&[0; 512], name), empty, "{name}");
        }
        assert!(!is_tar(&[b'a'; 512], "a.tar"));
        assert!(!is_tar(b"short", "a.tar"));
        let mut block = [0; 512];
        block[..5].copy_from_slice(b"a.txt");
        block[156] = b'0';
        let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum::<u32>() + 8 * 32;
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        assert!(is_tar(&block, "a"));
        block[0] = b'b';
        assert!(!is_tar(&block, "a"));
    }
}
