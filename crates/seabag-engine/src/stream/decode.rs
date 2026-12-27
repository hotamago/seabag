//! Undo the outer compression of a file: `.gz`, `.xz`, `.zst` and so on.

use std::{
    io::{self, BufRead, BufReader, Read},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use crossbeam_channel::{Receiver, Sender};

use super::reader::ArchiveReader;
use crate::sevenzip::{Archive, EntryHandler, Library, Location, Outcome, Parts, Start};

const CHUNK: usize = 1024 * 1024;
/// Chunks that wait between the thread that decompresses and the one that uses the data.
const QUEUE: usize = 8;

/// Data in pieces. A piece is valid until the next call; an empty one is the end.
pub trait Chunks: Send {
    fn next(&mut self) -> io::Result<&[u8]>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Gzip,
    Bzip2,
    Xz,
    Zstd,
    Lzma,
    Compress,
    Lz4,
    Lzip,
    Lzop,
}

impl Filter {
    /// From the first bytes. `name` decides about LZMA, which has no signature.
    pub fn detect(head: &[u8], name: &str) -> Option<Filter> {
        let skippable = |head: &[u8]| matches!(head, [0x50..=0x5F, 0x2A, 0x4D, 0x18, ..]);
        Some(match head {
            [0x1F, 0x8B, 8, ..] => Filter::Gzip,
            [b'B', b'Z', b'h', b'1'..=b'9', ..] => Filter::Bzip2,
            [0xFD, b'7', b'z', b'X', b'Z', 0, ..] => Filter::Xz,
            [0x28, 0xB5, 0x2F, 0xFD, ..] => Filter::Zstd,
            head if skippable(head) => Filter::Zstd,
            [0x04, 0x22, 0x4D, 0x18, ..] | [0x02, 0x21, 0x4C, 0x18, ..] => Filter::Lz4,
            [b'L', b'Z', b'I', b'P', ..] => Filter::Lzip,
            [0x89, b'L', b'Z', b'O', ..] => Filter::Lzop,
            [0x1F, 0x9D, ..] => Filter::Compress,
            [0x5D, 0, 0, ..] if name.ends_with(".lzma") || name.ends_with(".tlz") => Filter::Lzma,
            _ => return None,
        })
    }

    /// Usual file name extension.
    pub fn extension(self) -> &'static str {
        match self {
            Filter::Gzip => "gz",
            Filter::Bzip2 => "bz2",
            Filter::Xz => "xz",
            Filter::Zstd => "zst",
            Filter::Lzma => "lzma",
            Filter::Compress => "Z",
            Filter::Lz4 => "lz4",
            Filter::Lzip => "lz",
            Filter::Lzop => "lzo",
        }
    }

    /// The handler of 7-Zip, where it is the fastest decoder: xz and bzip2 use several threads.
    fn handler(self) -> Option<&'static str> {
        match self {
            Filter::Bzip2 => Some("bzip2"),
            Filter::Xz => Some("xz"),
            Filter::Zstd => Some("zstd"),
            Filter::Lzma => Some("lzma"),
            Filter::Compress => Some("Z"),
            Filter::Gzip | Filter::Lz4 | Filter::Lzip | Filter::Lzop => None,
        }
    }

    /// Start decompressing in a thread. `consumed` counts the bytes of the file that were read.
    pub fn decode(self, location: &Location, consumed: Arc<AtomicU64>) -> io::Result<Box<dyn Chunks>> {
        match self {
            Filter::Gzip => {
                let input = Input::new(location.parts.clone(), consumed);
                Ok(Pipe::spawn(move |output| gunzip(BufReader::with_capacity(CHUNK, input), output)))
            }
            Filter::Lz4 | Filter::Lzip | Filter::Lzop => {
                let input = Input::new(location.parts.clone(), consumed);
                Ok(Pipe::spawn(move |output| {
                    let mut reader = ArchiveReader::raw(Box::new(FileChunks::new(input)))?;
                    reader.next()?;
                    while let Some(block) = reader.data()? {
                        output.write(block.data)?;
                    }
                    Ok(())
                }))
            }
            _ => {
                let library = Library::get().map_err(io::Error::other)?;
                let handler = self.handler().unwrap_or_default();
                let format = library.format(handler).ok_or(io::ErrorKind::Unsupported)?.clone();
                let location = location.clone();
                Ok(Pipe::spawn(move |output| {
                    let mut archive = Archive::open(library, &format, &location, None, Start::Beginning)
                        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
                    archive.extract(None, false, None, output, &|done| {
                        consumed.store(done, Ordering::Relaxed);
                        true
                    })
                }))
            }
        }
    }
}

/// Reads the archive from start to end and counts.
pub struct Input {
    parts: Arc<Parts>,
    position: u64,
    consumed: Arc<AtomicU64>,
}

impl Input {
    pub fn new(parts: Arc<Parts>, consumed: Arc<AtomicU64>) -> Input {
        Input { parts, position: 0, consumed }
    }
}

impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.parts.read_at(buffer, self.position)?;
        self.position += count as u64;
        self.consumed.store(self.position, Ordering::Relaxed);
        Ok(count)
    }
}

/// The file as it is.
pub struct FileChunks {
    input: Input,
    buffer: Vec<u8>,
}

impl FileChunks {
    pub fn new(input: Input) -> FileChunks {
        FileChunks { input, buffer: vec![0; CHUNK] }
    }
}

impl Chunks for FileChunks {
    fn next(&mut self) -> io::Result<&[u8]> {
        let count = self.input.read(&mut self.buffer)?;
        Ok(&self.buffer[..count])
    }
}

/// Several gzip members in a row are one file. Zeros or garbage behind the last one are ignored, as gzip does.
fn gunzip(mut input: BufReader<Input>, output: &mut PipeWriter) -> io::Result<()> {
    let mut first = true;
    loop {
        let more = input.fill_buf()?.starts_with(&[0x1F]);
        if !more && !first {
            return Ok(());
        }
        first = false;
        let mut decoder = flate2::bufread::GzDecoder::new(&mut input);
        loop {
            let count = decoder.read(output.space())?;
            if count == 0 {
                break;
            }
            output.advance(count)?;
        }
    }
}

/// The receiving end of a thread that produces data.
struct Pipe {
    chunks: Receiver<io::Result<Vec<u8>>>,
    /// Empty buffers go back to the thread.
    used: Sender<Vec<u8>>,
    current: Vec<u8>,
}

pub struct PipeWriter {
    chunks: Sender<io::Result<Vec<u8>>>,
    used: Receiver<Vec<u8>>,
    /// Always [`CHUNK`] long; `filled` bytes are waiting to be sent.
    buffer: Vec<u8>,
    filled: usize,
}

impl Pipe {
    fn spawn(work: impl FnOnce(&mut PipeWriter) -> io::Result<()> + Send + 'static) -> Box<dyn Chunks> {
        let (sender, chunks) = crossbeam_channel::bounded(QUEUE);
        let (used, spare) = crossbeam_channel::bounded(QUEUE + 2);
        std::thread::spawn(move || {
            let mut writer = PipeWriter { chunks: sender, used: spare, buffer: vec![0; CHUNK], filled: 0 };
            let result = work(&mut writer);
            // Everything up to the damage is still worth having.
            let flushed = writer.flush();
            if let Err(error) = result.and(flushed) {
                let _ = writer.chunks.send(Err(error));
            }
        });
        Box::new(Pipe { chunks, used, current: Vec::new() })
    }
}

impl Chunks for Pipe {
    fn next(&mut self) -> io::Result<&[u8]> {
        if !self.current.is_empty() {
            let _ = self.used.try_send(std::mem::take(&mut self.current));
        }
        // The channel closes when the thread is done.
        if let Ok(chunk) = self.chunks.recv() {
            self.current = chunk?;
        }
        Ok(&self.current)
    }
}

impl PipeWriter {
    fn space(&mut self) -> &mut [u8] {
        &mut self.buffer[self.filled..]
    }

    fn advance(&mut self, count: usize) -> io::Result<()> {
        self.filled += count;
        if self.filled == self.buffer.len() { self.flush() } else { Ok(()) }
    }

    fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let space = self.space();
            let count = space.len().min(data.len());
            space[..count].copy_from_slice(&data[..count]);
            self.advance(count)?;
            data = &data[count..];
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.filled == 0 {
            return Ok(());
        }
        let mut fresh = self.used.try_recv().unwrap_or_default();
        fresh.resize(CHUNK, 0);
        let mut full = std::mem::replace(&mut self.buffer, fresh);
        full.truncate(std::mem::take(&mut self.filled));
        // The other side is gone after a cancelled job.
        self.chunks.send(Ok(full)).map_err(|_| io::ErrorKind::Interrupted.into())
    }
}

impl EntryHandler for PipeWriter {
    fn begin(&mut self, _: u32) -> io::Result<bool> {
        Ok(true)
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        PipeWriter::write(self, data)
    }

    fn end(&mut self, _: u32, outcome: Outcome) -> io::Result<()> {
        match outcome {
            Outcome::Ok | Outcome::TrailingData => Ok(()),
            Outcome::UnsupportedMethod => Err(io::ErrorKind::Unsupported.into()),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

/// Look at the beginning of the data without losing it.
pub struct Peeked {
    head: Vec<u8>,
    given: bool,
    inner: Box<dyn Chunks>,
}

impl Peeked {
    pub fn new(mut inner: Box<dyn Chunks>) -> io::Result<Peeked> {
        // One chunk is enough for a tar header unless the first member is tiny.
        let mut head = Vec::new();
        while head.len() < 512 {
            let chunk = inner.next()?;
            if chunk.is_empty() {
                break;
            }
            head.extend_from_slice(chunk);
        }
        Ok(Peeked { head, given: false, inner })
    }

    pub fn head(&self) -> &[u8] {
        &self.head
    }
}

impl Chunks for Peeked {
    fn next(&mut self) -> io::Result<&[u8]> {
        if self.given || self.head.is_empty() {
            self.head = Vec::new();
            return self.inner.next();
        }
        self.given = true;
        Ok(&self.head)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn location(data: &[u8]) -> Location {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(data).unwrap();
        Location { path: "x".into(), parts: Arc::new(Parts::new(vec![file]).unwrap()) }
    }

    fn collect(mut chunks: Box<dyn Chunks>) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let chunk = chunks.next()?;
            if chunk.is_empty() {
                return Ok(out);
            }
            out.extend_from_slice(chunk);
        }
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn gzip_members_and_trailing_zeros() {
        let long: Vec<u8> = (0..3_000_000_u32).map(|number| (number % 251) as u8).collect();
        let file = [gzip(&long), gzip(b"tail"), vec![0; 600]].concat();
        let consumed = Arc::new(AtomicU64::new(0));
        let out = collect(Filter::Gzip.decode(&location(&file), consumed.clone()).unwrap()).unwrap();
        assert_eq!(out, [long, b"tail".to_vec()].concat());
        assert_eq!(consumed.load(Ordering::Relaxed), file.len() as u64);
    }

    #[test]
    fn damage_is_reported_after_the_good_part() {
        let mut file = gzip(&vec![7; 5_000_000]);
        let middle = file.len() - 20;
        file.truncate(middle);
        let mut chunks = Filter::Gzip.decode(&location(&file), Arc::default()).unwrap();
        assert_eq!(chunks.next().unwrap().len(), CHUNK);
        assert!(collect(chunks).is_err());
    }

    #[test]
    fn peeking_keeps_the_data() {
        let input = Input::new(location(b"short").parts, Arc::default());
        let peeked = Peeked::new(Box::new(FileChunks::new(input))).unwrap();
        assert_eq!(peeked.head(), b"short");
        assert_eq!(collect(Box::new(peeked)).unwrap(), b"short");
    }

    #[test]
    fn detects_filters() {
        assert_eq!(Filter::detect(b"\x1f\x8b\x08\0", "a"), Some(Filter::Gzip));
        assert_eq!(Filter::detect(b"BZh9", "a"), Some(Filter::Bzip2));
        assert_eq!(Filter::detect(b"\x5d\0\0\x80\0", "a.lzma"), Some(Filter::Lzma));
        assert_eq!(Filter::detect(b"\x5d\0\0\x80\0", "a.bin"), None);
        assert_eq!(Filter::detect(b"PK\x03\x04", "a"), None);
        assert_eq!(Filter::detect(b"", "a"), None);
    }
}
