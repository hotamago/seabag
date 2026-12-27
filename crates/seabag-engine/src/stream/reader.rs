//! libarchive as a reader of tar and its relatives.

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    io,
    marker::PhantomData,
    ptr,
};

use super::{decode::Chunks, ffi::*};
use crate::proto::EntryKind;

pub struct ArchiveReader {
    raw: *mut RawArchive,
    source: Box<Source>,
}

// SAFETY: libarchive objects have no ties to a thread.
unsafe impl Send for ArchiveReader {}

struct Source {
    chunks: Box<dyn Chunks>,
    error: Option<io::Error>,
}

/// An entry as it is stored, before anything is checked.
#[derive(Clone, Debug)]
pub struct Header {
    pub path: Vec<u8>,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub mode: u32,
    /// Nanoseconds since 1970.
    pub modified: Option<i128>,
    pub link: Option<Vec<u8>>,
    pub encrypted: bool,
}

/// A piece of the content. Pieces may leave gaps, which are zeros.
pub struct Block<'a> {
    pub data: &'a [u8],
    pub offset: u64,
    marker: PhantomData<&'a ArchiveReader>,
}

unsafe extern "C" fn read(archive: *mut RawArchive, source: *mut c_void, out: *mut *const c_void) -> isize {
    unsafe {
        let source = &mut *source.cast::<Source>();
        match source.chunks.next() {
            Ok(chunk) => {
                *out = chunk.as_ptr().cast();
                chunk.len() as isize
            }
            Err(error) => {
                archive_set_error(archive, libc::EIO, c"read error".as_ptr());
                source.error = Some(error);
                -1
            }
        }
    }
}

/// What libarchive may see in the data. It would find an ISO image behind the zeros of an empty tar.
#[derive(Clone, Copy)]
pub enum Formats {
    Tar,
    Cpio,
    /// Everything, compressed or not.
    All,
}

impl ArchiveReader {
    pub fn new(chunks: Box<dyn Chunks>, formats: Formats) -> io::Result<ArchiveReader> {
        // SAFETY: a new object.
        Self::open(chunks, |raw| unsafe {
            match formats {
                Formats::Tar => {
                    archive_read_support_format_tar(raw);
                }
                Formats::Cpio => {
                    archive_read_support_format_cpio(raw);
                }
                Formats::All => {
                    archive_read_support_filter_all(raw);
                    archive_read_support_format_all(raw);
                }
            }
            archive_read_support_format_empty(raw);
        })
    }

    /// Only undo the compression: one entry with the whole content.
    pub fn raw(chunks: Box<dyn Chunks>) -> io::Result<ArchiveReader> {
        // SAFETY: a new object.
        Self::open(chunks, |raw| unsafe {
            archive_read_support_filter_all(raw);
            archive_read_support_format_raw(raw);
        })
    }

    fn open(chunks: Box<dyn Chunks>, setup: impl Fn(*mut RawArchive)) -> io::Result<ArchiveReader> {
        // SAFETY: `source` is boxed, so its address stays the same as long as the reader lives.
        unsafe {
            let raw = archive_read_new();
            if raw.is_null() {
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            let mut reader = ArchiveReader { raw, source: Box::new(Source { chunks, error: None }) };
            setup(raw);
            let source = ptr::from_mut(&mut *reader.source).cast();
            match archive_read_open(raw, source, None, Some(read), None) {
                OK | WARN => Ok(reader),
                _ => Err(reader.error()),
            }
        }
    }

    fn error(&mut self) -> io::Error {
        if let Some(error) = self.source.error.take() {
            return error;
        }
        // SAFETY: valid object, the text is copied.
        let text = unsafe { copy(archive_error_string(self.raw)) };
        let text = text.map(|text| String::from_utf8_lossy(&text).into_owned());
        io::Error::new(io::ErrorKind::InvalidData, text.unwrap_or_else(|| "damaged archive".into()))
    }

    /// Name of the container format, known after the first header.
    pub fn format_name(&self) -> String {
        // SAFETY: valid object, the text is copied.
        let name = unsafe { copy(archive_format_name(self.raw)) }.unwrap_or_default();
        String::from_utf8_lossy(&name).into_owned()
    }

    /// The next entry, or `None` at the end.
    pub fn next(&mut self) -> io::Result<Option<Header>> {
        // SAFETY: valid object. The entry belongs to the reader until the next call and is copied right away.
        unsafe {
            let mut entry = ptr::null_mut();
            match archive_read_next_header(self.raw, &mut entry) {
                EOF => return Ok(None),
                OK | WARN => {}
                _ => return Err(self.error()),
            }
            let hard = copy(archive_entry_hardlink(entry));
            let kind = match archive_entry_filetype(entry) & 0o170_000 {
                _ if hard.is_some() => EntryKind::Hardlink,
                0o040_000 => EntryKind::Folder,
                0o120_000 => EntryKind::Symlink,
                0o100_000 | 0 => EntryKind::File,
                _ => EntryKind::Special,
            };
            let seconds = i128::from(archive_entry_mtime(entry));
            Ok(Some(Header {
                path: copy(archive_entry_pathname(entry)).unwrap_or_default(),
                kind,
                size: (archive_entry_size_is_set(entry) != 0)
                    .then(|| archive_entry_size(entry).try_into().ok())
                    .flatten(),
                mode: archive_entry_mode(entry),
                modified: (archive_entry_mtime_is_set(entry) != 0)
                    .then(|| seconds * 1_000_000_000 + i128::from(archive_entry_mtime_nsec(entry))),
                link: hard.or_else(|| copy(archive_entry_symlink(entry))),
                encrypted: archive_entry_is_encrypted(entry) > 0,
            }))
        }
    }

    /// The next piece of the content of the current entry.
    pub fn data(&mut self) -> io::Result<Option<Block<'_>>> {
        let (mut data, mut size, mut offset) = (ptr::null(), 0, 0);
        // SAFETY: valid object. The buffer lives until the next call, which the borrow of `self` prevents.
        unsafe {
            loop {
                let status: c_int = archive_read_data_block(self.raw, &mut data, &mut size, &mut offset);
                return match status {
                    EOF => Ok(None),
                    OK | WARN if size == 0 => continue,
                    OK | WARN => Ok(Some(Block {
                        data: std::slice::from_raw_parts(data.cast(), size),
                        offset: offset.try_into().unwrap_or(0),
                        marker: PhantomData,
                    })),
                    _ => Err(self.error()),
                };
            }
        }
    }
}

impl Drop for ArchiveReader {
    fn drop(&mut self) {
        // SAFETY: valid object, not used afterwards.
        unsafe { archive_read_free(self.raw) };
    }
}

unsafe fn copy(text: *const c_char) -> Option<Vec<u8>> {
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_bytes().to_vec())
}
