//! Write tar archives with libarchive.

use std::{
    ffi::{CStr, CString, c_int, c_long, c_void},
    io::{self, Read, Write},
    ptr,
};

use super::{
    bzip2::ParallelBzip2,
    decode::Filter,
    ffi::*,
    gzip::ParallelGzip,
    reader::{ArchiveReader, Header},
};
use crate::{
    deflate,
    indexed::{available_memory, cores},
    proto::{EntryKind, Level},
};

const BUFFER: usize = 1024 * 1024;

pub struct TarWriter {
    raw: *mut RawArchive,
    entry: *mut RawEntry,
    target: Box<Target>,
    buffer: Vec<u8>,
}

struct Target {
    /// `None` once everything was written.
    output: Option<Compressor>,
    error: Option<io::Error>,
}

enum Compressor {
    /// libarchive compresses.
    Plain(Box<dyn Write + Send>),
    Gzip(ParallelGzip),
    Bzip2(ParallelBzip2),
}

unsafe extern "C" fn write(
    archive: *mut RawArchive,
    target: *mut c_void,
    data: *const c_void,
    size: usize,
) -> isize {
    unsafe {
        let target = &mut *target.cast::<Target>();
        let data = std::slice::from_raw_parts(data.cast(), size);
        let result = match &mut target.output {
            Some(Compressor::Plain(output)) => output.write_all(data),
            Some(Compressor::Gzip(output)) => output.write_all(data),
            Some(Compressor::Bzip2(output)) => output.write_all(data),
            None => Err(io::ErrorKind::BrokenPipe.into()),
        };
        match result {
            Ok(()) => size as isize,
            Err(error) => {
                archive_set_error(archive, libc::EIO, c"write error".as_ptr());
                target.error = Some(error);
                -1
            }
        }
    }
}

impl TarWriter {
    pub fn new(
        output: Box<dyn Write + Send>,
        filter: Option<Filter>,
        level: Level,
        threads: u32,
    ) -> io::Result<TarWriter> {
        let threads = if threads == 0 { cores() } else { threads as usize };
        let output = match filter {
            Some(Filter::Gzip) => {
                Compressor::Gzip(ParallelGzip::new(output, deflate::level(level).max(1), threads))
            }
            Some(Filter::Bzip2) => {
                let level = if matches!(level, Level::Store | Level::Fast) { 1 } else { 9 };
                Compressor::Bzip2(ParallelBzip2::new(output, level, threads))
            }
            _ => Compressor::Plain(output),
        };
        // SAFETY: a new object; `target` is boxed, so its address stays the same as long as the writer lives.
        unsafe {
            let raw = archive_write_new();
            let entry = archive_entry_new();
            if raw.is_null() || entry.is_null() {
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            let mut writer = TarWriter {
                raw,
                entry,
                target: Box::new(Target { output: Some(output), error: None }),
                buffer: vec![0; BUFFER],
            };
            // Plain ustar where it is enough, pax headers for long names and exact times.
            writer.check(archive_write_set_format_pax_restricted(raw))?;
            if let Some((name, options)) = filter.and_then(|filter| settings(filter, level, threads)) {
                writer.check(archive_write_add_filter_by_name(raw, name.as_ptr()))?;
                for (option, value) in options {
                    let value = CString::new(value).unwrap_or_default();
                    // An older libarchive may not know `threads`; the result is the same without it.
                    archive_write_set_filter_option(raw, name.as_ptr(), option.as_ptr(), value.as_ptr());
                }
            }
            archive_write_set_bytes_per_block(raw, 256 * 1024);
            archive_write_set_bytes_in_last_block(raw, 1);
            let target = ptr::from_mut(&mut *writer.target).cast();
            writer.check(archive_write_open(raw, target, None, Some(write), None))?;
            Ok(writer)
        }
    }

    fn check(&mut self, status: c_int) -> io::Result<()> {
        if status == OK || status == WARN {
            return Ok(());
        }
        if let Some(error) = self.target.error.take() {
            return Err(error);
        }
        // SAFETY: valid object, the text is copied.
        let text = unsafe {
            let text = archive_error_string(self.raw);
            if text.is_null() {
                "cannot write".into()
            } else {
                CStr::from_ptr(text).to_string_lossy().into_owned()
            }
        };
        Err(io::Error::other(text))
    }

    /// Start an entry. The content follows with [`Self::content`].
    pub fn header(&mut self, header: &Header) -> io::Result<()> {
        let invalid = |_| io::Error::from(io::ErrorKind::InvalidInput);
        let mut path = header.path.clone();
        if header.kind == EntryKind::Folder && !path.ends_with(b"/") {
            path.push(b'/');
        }
        let path = CString::new(path).map_err(invalid)?;
        let link = header.link.clone().map(CString::new).transpose().map_err(invalid)?;
        // SAFETY: valid objects; libarchive copies the strings.
        let status = unsafe {
            archive_entry_free(self.entry);
            self.entry = archive_entry_new();
            let entry = self.entry;
            archive_entry_set_pathname(entry, path.as_ptr());
            let kind = match header.kind {
                EntryKind::Folder => 0o040_000,
                EntryKind::Symlink => 0o120_000,
                _ => 0o100_000,
            };
            archive_entry_set_filetype(entry, kind);
            archive_entry_set_perm(entry, header.mode & 0o7777);
            archive_entry_set_size(entry, header.size.unwrap_or(0) as i64);
            if let Some(nanos) = header.modified {
                let seconds = nanos.div_euclid(1_000_000_000) as i64;
                archive_entry_set_mtime(entry, seconds, nanos.rem_euclid(1_000_000_000) as c_long);
            }
            match (header.kind, &link) {
                (EntryKind::Symlink, Some(link)) => archive_entry_set_symlink(entry, link.as_ptr()),
                (EntryKind::Hardlink, Some(link)) => archive_entry_set_hardlink(entry, link.as_ptr()),
                _ => {}
            }
            archive_write_header(self.raw, entry)
        };
        self.check(status)
    }

    pub fn data(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            // SAFETY: valid object and buffer.
            let count = unsafe { archive_write_data(self.raw, data.as_ptr().cast(), data.len()) };
            if count < 0 {
                self.check(count as c_int)?;
            }
            // Zero means that the entry already has the size its header promised.
            if count <= 0 {
                break;
            }
            data = &data[count as usize..];
        }
        Ok(())
    }

    /// Copy exactly `size` bytes: a file that shrinks while it is read is filled with zeros, one that grows is cut.
    pub fn content(
        &mut self,
        input: &mut dyn Read,
        size: u64,
        progress: &mut dyn FnMut(u64) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut left = size;
        let result = loop {
            if left == 0 {
                break Ok(());
            }
            let wanted = usize::try_from(left).unwrap_or(BUFFER).min(BUFFER);
            let count = match input.read(&mut buffer[..wanted]) {
                Ok(0) => {
                    buffer[..wanted].fill(0);
                    wanted
                }
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => break Err(error),
            };
            if let Err(error) = self.data(&buffer[..count]).and_then(|()| progress(count as u64)) {
                break Err(error);
            }
            left -= count as u64;
        };
        self.buffer = buffer;
        result
    }

    /// Copy the content of the current entry of `reader`, holes included.
    pub fn copy(&mut self, reader: &mut ArchiveReader, size: u64) -> io::Result<()> {
        let mut position = 0;
        while let Some(block) = reader.data()? {
            self.zeros(block.offset.saturating_sub(position))?;
            self.data(block.data)?;
            position = block.offset + block.data.len() as u64;
        }
        self.zeros(size.saturating_sub(position))
    }

    fn zeros(&mut self, mut count: u64) -> io::Result<()> {
        const ZEROS: [u8; 4096] = [0; 4096];
        while count > 0 {
            let piece = count.min(ZEROS.len() as u64);
            self.data(&ZEROS[..piece as usize])?;
            count -= piece;
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        // SAFETY: valid object.
        let status = unsafe { archive_write_close(self.raw) };
        self.check(status)?;
        match self.target.output.take() {
            Some(Compressor::Plain(mut output)) => output.flush(),
            Some(Compressor::Gzip(output)) => output.finish(),
            Some(Compressor::Bzip2(output)) => output.finish(),
            None => Ok(()),
        }
    }
}

impl Drop for TarWriter {
    fn drop(&mut self) {
        // SAFETY: valid objects, not used afterwards.
        unsafe {
            archive_entry_free(self.entry);
            archive_write_free(self.raw);
        }
    }
}

type FilterSettings = (&'static CStr, Vec<(&'static CStr, String)>);

/// Name of the filter in libarchive with its options.
fn settings(filter: Filter, level: Level, threads: usize) -> Option<FilterSettings> {
    let pick = |levels: [u32; 4]| match level {
        Level::Store | Level::Fast => levels[0],
        Level::Normal => levels[1],
        Level::High => levels[2],
        Level::Maximum => levels[3],
    };
    let (name, number, threads) = match filter {
        Filter::Zstd => (c"zstd", pick([1, 3, 12, 19]), threads),
        Filter::Xz => {
            let number = pick([1, 6, 7, 9]);
            // A thread holds a block of three dictionaries and the tables for it, see xz(1).
            let megabytes = match number {
                1 => 20,
                6 => 170,
                7 => 330,
                _ => 1300,
            };
            let memory = available_memory().unwrap_or(4 << 30) / 2 / (megabytes << 20);
            (c"xz", number, threads.min(memory.max(1) as usize))
        }
        Filter::Lz4 => (c"lz4", pick([1, 1, 6, 9]), 1),
        _ => return None,
    };
    let mut options = vec![(c"compression-level", number.to_string())];
    if threads > 1 {
        options.push((c"threads", threads.to_string()));
    }
    Some((name, options))
}
