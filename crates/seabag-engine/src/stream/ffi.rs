//! The part of the C interface of libarchive that is used here.

use std::ffi::{c_char, c_int, c_long, c_uint, c_void};

#[repr(C)]
pub struct RawArchive {
    private: [u8; 0],
}

#[repr(C)]
pub struct RawEntry {
    private: [u8; 0],
}

pub const EOF: c_int = 1;
pub const OK: c_int = 0;
/// The operation worked, but something is odd.
pub const WARN: c_int = -20;

pub type ReadCallback = unsafe extern "C" fn(*mut RawArchive, *mut c_void, *mut *const c_void) -> isize;
pub type WriteCallback = unsafe extern "C" fn(*mut RawArchive, *mut c_void, *const c_void, usize) -> isize;
pub type CloseCallback = unsafe extern "C" fn(*mut RawArchive, *mut c_void) -> c_int;

unsafe extern "C" {
    pub fn archive_error_string(archive: *mut RawArchive) -> *const c_char;
    pub fn archive_set_error(archive: *mut RawArchive, code: c_int, format: *const c_char, ...);
    pub fn archive_format_name(archive: *mut RawArchive) -> *const c_char;

    pub fn archive_read_new() -> *mut RawArchive;
    pub fn archive_read_support_filter_all(archive: *mut RawArchive) -> c_int;
    pub fn archive_read_support_format_all(archive: *mut RawArchive) -> c_int;
    pub fn archive_read_support_format_tar(archive: *mut RawArchive) -> c_int;
    pub fn archive_read_support_format_cpio(archive: *mut RawArchive) -> c_int;
    pub fn archive_read_support_format_raw(archive: *mut RawArchive) -> c_int;
    pub fn archive_read_support_format_empty(archive: *mut RawArchive) -> c_int;
    pub fn archive_read_open(
        archive: *mut RawArchive,
        data: *mut c_void,
        open: Option<CloseCallback>,
        read: Option<ReadCallback>,
        close: Option<CloseCallback>,
    ) -> c_int;
    pub fn archive_read_next_header(archive: *mut RawArchive, entry: *mut *mut RawEntry) -> c_int;
    pub fn archive_read_data_block(
        archive: *mut RawArchive,
        buffer: *mut *const c_void,
        size: *mut usize,
        offset: *mut i64,
    ) -> c_int;
    pub fn archive_read_free(archive: *mut RawArchive) -> c_int;

    pub fn archive_write_new() -> *mut RawArchive;
    pub fn archive_write_set_format_pax_restricted(archive: *mut RawArchive) -> c_int;
    pub fn archive_write_add_filter_by_name(archive: *mut RawArchive, name: *const c_char) -> c_int;
    pub fn archive_write_set_filter_option(
        archive: *mut RawArchive,
        module: *const c_char,
        option: *const c_char,
        value: *const c_char,
    ) -> c_int;
    pub fn archive_write_set_bytes_per_block(archive: *mut RawArchive, bytes: c_int) -> c_int;
    pub fn archive_write_set_bytes_in_last_block(archive: *mut RawArchive, bytes: c_int) -> c_int;
    pub fn archive_write_open(
        archive: *mut RawArchive,
        data: *mut c_void,
        open: Option<CloseCallback>,
        write: Option<WriteCallback>,
        close: Option<CloseCallback>,
    ) -> c_int;
    pub fn archive_write_header(archive: *mut RawArchive, entry: *mut RawEntry) -> c_int;
    pub fn archive_write_data(archive: *mut RawArchive, data: *const c_void, size: usize) -> isize;
    pub fn archive_write_close(archive: *mut RawArchive) -> c_int;
    pub fn archive_write_free(archive: *mut RawArchive) -> c_int;

    pub fn archive_entry_new() -> *mut RawEntry;
    pub fn archive_entry_free(entry: *mut RawEntry);
    pub fn archive_entry_pathname(entry: *mut RawEntry) -> *const c_char;
    pub fn archive_entry_symlink(entry: *mut RawEntry) -> *const c_char;
    pub fn archive_entry_hardlink(entry: *mut RawEntry) -> *const c_char;
    pub fn archive_entry_filetype(entry: *mut RawEntry) -> c_uint;
    pub fn archive_entry_mode(entry: *mut RawEntry) -> c_uint;
    pub fn archive_entry_size(entry: *mut RawEntry) -> i64;
    pub fn archive_entry_size_is_set(entry: *mut RawEntry) -> c_int;
    pub fn archive_entry_mtime(entry: *mut RawEntry) -> i64;
    pub fn archive_entry_mtime_nsec(entry: *mut RawEntry) -> c_long;
    pub fn archive_entry_mtime_is_set(entry: *mut RawEntry) -> c_int;
    pub fn archive_entry_is_encrypted(entry: *mut RawEntry) -> c_int;
    pub fn archive_entry_set_pathname(entry: *mut RawEntry, name: *const c_char);
    pub fn archive_entry_set_symlink(entry: *mut RawEntry, target: *const c_char);
    pub fn archive_entry_set_hardlink(entry: *mut RawEntry, target: *const c_char);
    pub fn archive_entry_set_filetype(entry: *mut RawEntry, kind: c_uint);
    pub fn archive_entry_set_perm(entry: *mut RawEntry, mode: c_uint);
    pub fn archive_entry_set_size(entry: *mut RawEntry, size: i64);
    pub fn archive_entry_set_mtime(entry: *mut RawEntry, seconds: i64, nanos: c_long);
}
