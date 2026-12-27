//! Compress independent blocks that make up one deflate stream, for gzip and zip.

use flate2::{Compress, Compression, FlushCompress, Status};

use crate::proto::Level;

pub const BLOCK: usize = 256 * 1024;
/// How far deflate can look back.
const WINDOW: usize = 32 * 1024;

pub struct Block {
    pub compressed: Vec<u8>,
    pub checksum: crc32fast::Hasher,
    pub length: usize,
}

pub fn level(level: Level) -> u32 {
    match level {
        Level::Store => 0,
        Level::Fast => 1,
        Level::Normal => 6,
        Level::High => 8,
        Level::Maximum => 9,
    }
}

/// `before` is the data in front of the block. Only the last block of a stream ends it.
pub fn compress(data: &[u8], before: Option<&[u8]>, last: bool, level: u32) -> Block {
    let mut checksum = crc32fast::Hasher::new();
    checksum.update(data);
    let mut compressor = Compress::new(Compression::new(level), false);
    if let Some(before) = before {
        // Without the dictionary the block only gets a little larger.
        let _ = compressor.set_dictionary(&before[before.len().saturating_sub(WINDOW)..]);
    }
    let flush = if last { FlushCompress::Finish } else { FlushCompress::Sync };
    let mut compressed = Vec::with_capacity(data.len() / 2 + 1024);
    loop {
        let input = &data[compressor.total_in() as usize..];
        compressed.reserve(data.len() / 4 + 1024);
        let status = compressor.compress_vec(input, &mut compressed, flush);
        // Free space that was not needed: everything is out.
        let complete =
            compressor.total_in() as usize == data.len() && compressed.len() < compressed.capacity();
        match status {
            Ok(Status::StreamEnd) => break,
            Ok(_) if complete && !last => break,
            Ok(_) => {}
            // Deflate has no way to fail on valid parameters.
            Err(_) => break,
        }
    }
    Block { compressed, checksum, length: data.len() }
}
