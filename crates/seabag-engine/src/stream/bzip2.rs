//! bzip2 with several threads, the way pbzip2 does it: every block is a stream of its own, and programs that read
//! bzip2 read one stream after the other.

use std::{
    io::{self, Write},
    mem,
};

use bzip2::{Compression, write::BzEncoder};

use crate::parallel::Ordered;

pub struct ParallelBzip2 {
    buffer: Vec<u8>,
    /// In units of 100 kB.
    level: u32,
    started: bool,
    blocks: Ordered<io::Result<Vec<u8>>, Box<dyn Write + Send>>,
}

impl ParallelBzip2 {
    pub fn new(output: Box<dyn Write + Send>, level: u32, threads: usize) -> ParallelBzip2 {
        let blocks =
            Ordered::new(threads, output, |output, block: io::Result<Vec<u8>>| output.write_all(&block?));
        ParallelBzip2 { buffer: Vec::new(), level, started: false, blocks }
    }

    fn submit(&mut self) -> io::Result<()> {
        self.started = true;
        let data = mem::take(&mut self.buffer);
        let level = Compression::new(self.level);
        self.blocks.submit(move || {
            let mut encoder = BzEncoder::new(Vec::with_capacity(data.len() / 2), level);
            encoder.write_all(&data)?;
            encoder.finish()
        })
    }

    pub fn finish(mut self) -> io::Result<()> {
        let submitted = if self.started && self.buffer.is_empty() { Ok(()) } else { self.submit() };
        let mut output = self.blocks.finish()?;
        submitted?;
        output.flush()
    }
}

impl Write for ParallelBzip2 {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let size = self.level as usize * 100_000;
        let count = data.len().min(size - self.buffer.len());
        self.buffer.extend_from_slice(&data[..count]);
        if self.buffer.len() == size {
            self.submit()?;
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bz2");
        let text: Vec<u8> = (0..80_000_u32).flat_map(|number| format!("{number} ").into_bytes()).collect();
        for data in [&text[..], &text[..100_000], &text[..200_001], b"x", b""] {
            let mut writer = ParallelBzip2::new(Box::new(std::fs::File::create(&path).unwrap()), 1, 4);
            writer.write_all(data).unwrap();
            writer.finish().unwrap();
            let mut out = Vec::new();
            let file = std::fs::File::open(&path).unwrap();
            bzip2::read::MultiBzDecoder::new(file).read_to_end(&mut out).unwrap();
            assert!(out == data, "{}", data.len());
        }
    }
}
