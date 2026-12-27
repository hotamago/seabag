//! gzip with several threads, the way pigz does it: blocks are compressed independently, each with the end of the
//! block before it as its dictionary, and make up one ordinary gzip file.

use std::{
    io::{self, Write},
    sync::Arc,
};

use crate::{
    deflate::{BLOCK, Block, compress},
    parallel::Ordered,
};

pub struct ParallelGzip {
    buffer: Vec<u8>,
    previous: Option<Arc<Vec<u8>>>,
    level: u32,
    blocks: Ordered<Block, State>,
}

struct State {
    output: Box<dyn Write + Send>,
    checksum: crc32fast::Hasher,
    length: u32,
    started: bool,
}

impl ParallelGzip {
    pub fn new(output: Box<dyn Write + Send>, level: u32, threads: usize) -> ParallelGzip {
        let state = State { output, checksum: crc32fast::Hasher::new(), length: 0, started: false };
        let blocks = Ordered::new(threads, state, |state: &mut State, block: Block| {
            if !std::mem::replace(&mut state.started, true) {
                // No name, no time: the same input always gives the same file.
                state.output.write_all(&[0x1F, 0x8B, 8, 0, 0, 0, 0, 0, 0, 3])?;
            }
            state.checksum.combine(&block.checksum);
            state.length = state.length.wrapping_add(block.length as u32);
            state.output.write_all(&block.compressed)
        });
        ParallelGzip { buffer: Vec::with_capacity(BLOCK), previous: None, level, blocks }
    }

    fn submit(&mut self, last: bool) -> io::Result<()> {
        let data = Arc::new(std::mem::replace(&mut self.buffer, Vec::with_capacity(BLOCK)));
        let before = self.previous.replace(data.clone());
        let level = self.level;
        self.blocks.submit(move || compress(&data, before.as_ref().map(|before| &before[..]), last, level))
    }

    pub fn finish(mut self) -> io::Result<()> {
        let submitted = self.submit(true);
        let mut state = self.blocks.finish()?;
        submitted?;
        state.output.write_all(&state.checksum.finalize().to_le_bytes())?;
        state.output.write_all(&state.length.to_le_bytes())?;
        state.output.flush()
    }
}

impl Write for ParallelGzip {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let count = data.len().min(BLOCK - self.buffer.len());
        self.buffer.extend_from_slice(&data[..count]);
        if self.buffer.len() == BLOCK {
            self.submit(false)?;
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Read,
        sync::{Mutex, mpsc},
    };

    use super::*;

    struct Collect(mpsc::Sender<Vec<u8>>);

    impl Write for Collect {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.send(data.to_vec()).map_err(io::Error::other)?;
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn round_trip(data: &[u8], level: u32) -> usize {
        let (sender, receiver) = mpsc::channel();
        let mut gzip = ParallelGzip::new(Box::new(Collect(sender)), level, 4);
        gzip.write_all(data).unwrap();
        gzip.finish().unwrap();
        let file: Vec<u8> = receiver.iter().flatten().collect();
        let mut out = Vec::new();
        // One member: a reader that stops after the first one sees everything.
        flate2::read::GzDecoder::new(&file[..]).read_to_end(&mut out).unwrap();
        assert!(out == data);
        file.len()
    }

    #[test]
    fn makes_one_ordinary_member() {
        let text: Vec<u8> =
            (0..400_000_u32).flat_map(|number| format!("{} ", number % 997).into_bytes()).collect();
        for data in [&text[..], &text[..BLOCK], &text[..BLOCK * 2], b"x", b""] {
            for level in [1, 6, 9] {
                round_trip(data, level);
            }
        }
        assert!(round_trip(&text, 6) < text.len() / 3);
    }

    #[test]
    fn write_errors_come_back() {
        struct Full(Mutex<u32>);
        impl Write for Full {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                let mut calls = self.0.lock().unwrap();
                *calls += 1;
                if *calls > 2 { Err(io::ErrorKind::StorageFull.into()) } else { Ok(data.len()) }
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut gzip = ParallelGzip::new(Box::new(Full(Mutex::new(0))), 1, 2);
        let _ = gzip.write_all(&vec![1; BLOCK * 40]);
        assert_eq!(gzip.finish().unwrap_err().kind(), io::ErrorKind::StorageFull);
    }
}
