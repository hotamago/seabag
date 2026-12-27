//! Open an archive with 7-Zip, list it and read its entries.

use std::{
    ffi::{OsString, c_void},
    fs::File,
    io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr,
    sync::{Arc, Mutex},
};

use super::{
    com::*,
    library::{Format, Library},
    streams::{InStream, Parts, error_code, lock, os_error},
};

/// Property numbers of `PropID.h`.
pub mod prop {
    pub const PATH: u32 = 3;
    pub const NAME: u32 = 4;
    pub const IS_DIR: u32 = 6;
    pub const SIZE: u32 = 7;
    pub const PACK_SIZE: u32 = 8;
    pub const ATTRIB: u32 = 9;
    pub const MTIME: u32 = 12;
    pub const SOLID: u32 = 13;
    pub const ENCRYPTED: u32 = 15;
    pub const CRC: u32 = 19;
    pub const IS_ANTI: u32 = 21;
    pub const METHOD: u32 = 22;
    pub const BLOCK: u32 = 27;
    pub const COMMENT: u32 = 28;
    pub const NUM_VOLUMES: u32 = 39;
    pub const POSIX_ATTRIB: u32 = 53;
    pub const SYM_LINK: u32 = 54;
    pub const IS_ALT_STREAM: u32 = 63;
    pub const IS_AUX: u32 = 64;
    pub const ERROR_FLAGS: u32 = 71;
    pub const HARD_LINK: u32 = 90;
}

pub mod error_flag {
    pub const ENCRYPTED_HEADERS: u64 = 1 << 2;
    pub const UNEXPECTED_END: u64 = 1 << 5;
    pub const DATA_AFTER_END: u64 = 1 << 6;
}

#[derive(Debug)]
pub enum OpenError {
    /// No handler accepts the file.
    NotArchive,
    NeedPassword,
    WrongPassword,
    /// File name of a part that is not there.
    MissingVolume(String),
    Io(io::Error),
}

/// The archive as it lies on disk. Opening is cheap, so each thread that extracts opens its own [`Archive`].
#[derive(Clone)]
pub struct Location {
    /// The file the user picked, or the first part.
    pub path: PathBuf,
    /// All parts of a file that was simply cut (`.001`); one element otherwise.
    pub parts: Arc<Parts>,
}

pub struct Archive {
    raw: ComPtr<InArchiveVtbl>,
    pub format: Format,
    pub location: Location,
    /// Size on disk of all files that were opened.
    pub packed: u64,
    pub volumes: u32,
}

// SAFETY: 7-Zip objects may move between threads, they only must not be used by two at the same time, which `&mut self`
// and the missing `Sync` prevent.
unsafe impl Send for Archive {}

/// How far into the file the start of the archive may be.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// Exactly at the beginning.
    Beginning,
    /// Behind something else, such as the program part of a self-extracting archive.
    Search,
}

impl Archive {
    pub fn open(
        library: &Library,
        format: &Format,
        location: &Location,
        password: Option<&str>,
        start: Start,
    ) -> Result<Archive, OpenError> {
        let raw = library.create::<InArchiveVtbl>(format).map_err(|_| OpenError::NotArchive)?;
        let callback = ComObject::create(OpenCallback {
            path: location.path.clone(),
            password: password.map(str::to_owned),
            state: Mutex::default(),
        });
        let stream = InStream::create(location.parts.clone());
        let limit: u64 = match start {
            Start::Beginning => 0,
            Start::Search => 1 << 23,
        };
        // SAFETY: valid objects; the handler takes its own references.
        let status = unsafe { (raw.table().open)(raw.as_raw(), stream.as_raw(), &limit, callback.as_raw()) };
        let mut archive = Archive {
            raw,
            format: format.clone(),
            packed: location.parts.len() + lock(&callback.data().state).bytes,
            volumes: 1,
            location: location.clone(),
        };
        let state = lock(&callback.data().state);
        if status == S_OK {
            if let Some(name) = &state.missing {
                return Err(OpenError::MissingVolume(name.clone()));
            }
            archive.volumes += state.volumes;
            return Ok(archive);
        }
        if state.asked || archive.flags(prop::ERROR_FLAGS) & error_flag::ENCRYPTED_HEADERS != 0 {
            return Err(if password.is_some() { OpenError::WrongPassword } else { OpenError::NeedPassword });
        }
        match (&state.missing, os_error(status)) {
            (Some(name), _) => Err(OpenError::MissingVolume(name.clone())),
            (None, Some(error)) => Err(OpenError::Io(error)),
            (None, None) => Err(OpenError::NotArchive),
        }
    }

    pub fn len(&self) -> u32 {
        let mut count = 0;
        // SAFETY: valid object.
        unsafe { (self.raw.table().number_of_items)(self.raw.as_raw(), &mut count) };
        count
    }

    pub fn property(&self, index: u32, id: u32) -> Variant {
        let mut value = Variant::default();
        // SAFETY: valid object, and an index out of range is an error of the handler.
        unsafe { (self.raw.table().property)(self.raw.as_raw(), index, id, &mut value) };
        value
    }

    pub fn archive_property(&self, id: u32) -> Variant {
        let mut value = Variant::default();
        // SAFETY: valid object.
        unsafe { (self.raw.table().archive_property)(self.raw.as_raw(), id, &mut value) };
        value
    }

    /// Bits of [`error_flag`].
    pub fn flags(&self, id: u32) -> u64 {
        self.archive_property(id).as_u64().unwrap_or(0)
    }

    /// Limit the threads that decompress one block. Handlers without threads ignore it.
    pub fn set_threads(&self, threads: u32) {
        let Some(properties) = self.interface::<SetPropertiesVtbl>() else { return };
        let name: Vec<u32> = "mt\0".chars().map(u32::from).collect();
        // SAFETY: arrays with one element each.
        unsafe {
            (properties.table().set_properties)(
                properties.as_raw(),
                &name.as_ptr(),
                &Variant::from(threads),
                1,
            );
        }
    }

    pub fn interface<V: Interface>(&self) -> Option<ComPtr<V>> {
        self.raw.query()
    }

    /// Read entries in the order of the archive. `indices` is sorted; `None` stands for all.
    pub fn extract(
        &mut self,
        indices: Option<&[u32]>,
        test: bool,
        password: Option<&str>,
        handler: &mut dyn EntryHandler,
        progress: &(dyn Fn(u64) -> bool + Sync),
    ) -> io::Result<()> {
        let shared = Arc::new(Shared { handler: Mutex::new(handler), error: Mutex::new(None) });
        let callback = ComObject::create(ExtractCallback {
            shared: shared.clone(),
            password: password.map(str::to_owned),
            index: Mutex::new(0),
            progress,
        });
        let (pointer, count) = match indices {
            Some([]) => return Ok(()),
            Some(indices) => (indices.as_ptr(), indices.len() as u32),
            None => (ptr::null(), u32::MAX),
        };
        // SAFETY: valid objects that outlive the call.
        let status = unsafe {
            (self.raw.table().extract)(self.raw.as_raw(), pointer, count, test.into(), callback.as_raw())
        };
        drop(callback);
        result(status, lock(&shared.error).take())
    }
}

impl Drop for Archive {
    fn drop(&mut self) {
        // SAFETY: valid object.
        unsafe { (self.raw.table().close)(self.raw.as_raw()) };
    }
}

/// An error of ours explains more than the status 7-Zip made of it.
pub fn result(status: Hresult, error: Option<io::Error>) -> io::Result<()> {
    match (error, status) {
        (Some(error), _) => Err(error),
        (None, S_OK) => Ok(()),
        (None, E_ABORT) => Err(io::ErrorKind::Interrupted.into()),
        (None, E_OUTOFMEMORY) => Err(io::ErrorKind::OutOfMemory.into()),
        (None, E_NOTIMPL) => Err(io::ErrorKind::Unsupported.into()),
        (None, status) => Err(os_error(status).unwrap_or_else(|| io::ErrorKind::InvalidData.into())),
    }
}

// ---------- opening ----------

struct OpenCallback {
    path: PathBuf,
    password: Option<String>,
    state: Mutex<OpenState>,
}

#[derive(Default)]
struct OpenState {
    asked: bool,
    volumes: u32,
    bytes: u64,
    missing: Option<String>,
}

#[repr(C)]
struct OpenCallbackVtbl {
    unknown: UnknownVtbl,
    set_total: unsafe extern "C" fn(*mut c_void, *const u64, *const u64) -> Hresult,
    set_completed: unsafe extern "C" fn(*mut c_void, *const u64, *const u64) -> Hresult,
}

#[repr(C)]
struct VolumeCallbackVtbl {
    unknown: UnknownVtbl,
    property: unsafe extern "C" fn(*mut c_void, u32, *mut Variant) -> Hresult,
    stream: unsafe extern "C" fn(*mut c_void, *const u32, *mut *mut c_void) -> Hresult,
}

#[repr(C)]
struct PasswordVtbl {
    unknown: UnknownVtbl,
    password: unsafe extern "C" fn(*mut c_void, *mut *mut u32) -> Hresult,
}

unsafe extern "C" fn open_progress(_: *mut c_void, _: *const u64, _: *const u64) -> Hresult {
    S_OK
}

unsafe extern "C" fn volume_property(this: *mut c_void, id: u32, out: *mut Variant) -> Hresult {
    let callback = unsafe { ComObject::<OpenCallback>::data::<1>(this) };
    let value = match (id, callback.path.file_name()) {
        (prop::NAME, Some(name)) => encode_name(name.as_bytes()).into(),
        _ => Variant::default(),
    };
    unsafe { value.store(out) };
    S_OK
}

unsafe extern "C" fn volume_stream(this: *mut c_void, name: *const u32, out: *mut *mut c_void) -> Hresult {
    unsafe {
        *out = ptr::null_mut();
        let callback = ComObject::<OpenCallback>::data::<1>(this);
        let name = decode_name(name);
        // The name comes from the archive or is derived from it: only a neighbour of the archive is acceptable.
        let plain = Path::new(&name).file_name().is_some_and(|last| last == name);
        if !plain {
            return S_FALSE;
        }
        let mut state = lock(&callback.state);
        match File::open(callback.path.with_file_name(&name)).and_then(|file| Parts::new(vec![file])) {
            Ok(parts) => {
                state.volumes += 1;
                state.bytes += parts.len();
                *out = InStream::create(Arc::new(parts)).into_raw();
                S_OK
            }
            // Handlers also ask for a part to find out whether there is another one, so this alone is no error.
            Err(error) if error.kind() == io::ErrorKind::NotFound => S_FALSE,
            Err(error) => {
                state.missing = Some(name.to_string_lossy().into_owned());
                error_code(&error)
            }
        }
    }
}

unsafe extern "C" fn open_password(this: *mut c_void, out: *mut *mut u32) -> Hresult {
    unsafe {
        let callback = ComObject::<OpenCallback>::data::<2>(this);
        lock(&callback.state).asked = true;
        give_password(callback.password.as_deref(), out)
    }
}

unsafe fn give_password(password: Option<&str>, out: *mut *mut u32) -> Hresult {
    match password {
        Some(password) => {
            unsafe { *out = Bstr::new(password).into_raw() };
            S_OK
        }
        None => E_ABORT,
    }
}

/// File name for 7-Zip; bytes that are not UTF-8 become its escape characters.
fn encode_name(name: &[u8]) -> Bstr {
    let mut chars = Vec::with_capacity(name.len());
    for chunk in name.utf8_chunks() {
        chars.extend(chunk.valid().chars().map(u32::from));
        chars.extend(chunk.invalid().iter().map(|byte| 0xEF00 + u32::from(*byte)));
    }
    Bstr::from_chars(chars.into_iter())
}

unsafe fn decode_name(name: *const u32) -> OsString {
    let mut bytes = Vec::new();
    let mut at = name;
    unsafe {
        while !at.is_null() && *at != 0 {
            match *at {
                code @ 0xEF80..=0xEFFF => bytes.push(code as u8),
                code => {
                    let char = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
                    bytes.extend_from_slice(char.encode_utf8(&mut [0; 4]).as_bytes());
                }
            }
            at = at.add(1);
        }
    }
    OsString::from_vec(bytes)
}

// SAFETY: IArchiveOpenCallback, IArchiveOpenVolumeCallback and ICryptoGetTextPassword.
unsafe impl ComClass for OpenCallback {
    const INTERFACES: &'static [(Guid, usize)] = &[
        (IID_ARCHIVE_OPEN_CALLBACK, 0),
        (IID_ARCHIVE_OPEN_VOLUME_CALLBACK, 1),
        (IID_CRYPTO_GET_TEXT_PASSWORD, 2),
    ];
    const TABLES: [*const c_void; 4] = [
        (&const {
            OpenCallbackVtbl {
                unknown: unknown::<OpenCallback, 0>(),
                set_total: open_progress,
                set_completed: open_progress,
            }
        } as *const OpenCallbackVtbl)
            .cast(),
        (&const {
            VolumeCallbackVtbl {
                unknown: unknown::<OpenCallback, 1>(),
                property: volume_property,
                stream: volume_stream,
            }
        } as *const VolumeCallbackVtbl)
            .cast(),
        (&const { PasswordVtbl { unknown: unknown::<OpenCallback, 2>(), password: open_password } }
            as *const PasswordVtbl)
            .cast(),
        ptr::null(),
    ];
}

// ---------- extracting ----------

/// What 7-Zip says about an entry after reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    UnsupportedMethod,
    Damaged,
    WrongPassword,
    /// A part of the archive is missing.
    Unavailable,
    /// The entry is complete, but something follows it that does not belong there.
    TrailingData,
}

impl Outcome {
    fn new(code: i32) -> Outcome {
        match code {
            0 => Outcome::Ok,
            1 => Outcome::UnsupportedMethod,
            4 => Outcome::Unavailable,
            6 => Outcome::TrailingData,
            9 => Outcome::WrongPassword,
            _ => Outcome::Damaged,
        }
    }
}

/// Receives the entries that are read. An error stops the extraction.
pub trait EntryHandler: Send {
    /// `false` skips the content of the entry.
    fn begin(&mut self, index: u32) -> io::Result<bool>;
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    fn end(&mut self, index: u32, outcome: Outcome) -> io::Result<()>;
}

struct Shared<'a> {
    handler: Mutex<&'a mut dyn EntryHandler>,
    error: Mutex<Option<io::Error>>,
}

impl Shared<'_> {
    fn fail(&self, error: io::Error) -> Hresult {
        let mut slot = lock(&self.error);
        if slot.is_none() {
            *slot = Some(error);
        }
        E_ABORT
    }
}

struct ExtractCallback<'a> {
    shared: Arc<Shared<'a>>,
    password: Option<String>,
    index: Mutex<u32>,
    progress: &'a (dyn Fn(u64) -> bool + Sync),
}

#[repr(C)]
struct ExtractCallbackVtbl {
    unknown: UnknownVtbl,
    set_total: unsafe extern "C" fn(*mut c_void, u64) -> Hresult,
    set_completed: unsafe extern "C" fn(*mut c_void, *const u64) -> Hresult,
    stream: unsafe extern "C" fn(*mut c_void, u32, *mut *mut c_void, i32) -> Hresult,
    prepare: unsafe extern "C" fn(*mut c_void, i32) -> Hresult,
    set_result: unsafe extern "C" fn(*mut c_void, i32) -> Hresult,
}

unsafe extern "C" fn extract_total(_: *mut c_void, _: u64) -> Hresult {
    S_OK
}

unsafe extern "C" fn extract_completed(this: *mut c_void, done: *const u64) -> Hresult {
    unsafe {
        let callback = ComObject::<ExtractCallback>::data::<0>(this);
        let done = if done.is_null() { 0 } else { *done };
        if (callback.progress)(done) { S_OK } else { E_ABORT }
    }
}

unsafe extern "C" fn extract_stream(this: *mut c_void, index: u32, out: *mut *mut c_void, _: i32) -> Hresult {
    unsafe {
        *out = ptr::null_mut();
        let callback = ComObject::<ExtractCallback>::data::<0>(this);
        *lock(&callback.index) = index;
        match lock(&callback.shared.handler).begin(index) {
            Ok(true) => {
                *out = ComObject::create(EntryStream { shared: callback.shared.clone() }).into_raw();
                S_OK
            }
            Ok(false) => S_OK,
            Err(error) => callback.shared.fail(error),
        }
    }
}

unsafe extern "C" fn extract_prepare(_: *mut c_void, _: i32) -> Hresult {
    S_OK
}

unsafe extern "C" fn extract_result(this: *mut c_void, code: i32) -> Hresult {
    let callback = unsafe { ComObject::<ExtractCallback>::data::<0>(this) };
    let index = *lock(&callback.index);
    match lock(&callback.shared.handler).end(index, Outcome::new(code)) {
        Ok(()) => S_OK,
        Err(error) => callback.shared.fail(error),
    }
}

unsafe extern "C" fn extract_password(this: *mut c_void, out: *mut *mut u32) -> Hresult {
    unsafe { give_password(ComObject::<ExtractCallback>::data::<1>(this).password.as_deref(), out) }
}

// SAFETY: IArchiveExtractCallback (with IProgress as its base) and ICryptoGetTextPassword.
unsafe impl ComClass for ExtractCallback<'_> {
    const INTERFACES: &'static [(Guid, usize)] =
        &[(IID_ARCHIVE_EXTRACT_CALLBACK, 0), (IID_PROGRESS, 0), (IID_CRYPTO_GET_TEXT_PASSWORD, 1)];
    const TABLES: [*const c_void; 4] = [
        (&const {
            ExtractCallbackVtbl {
                unknown: unknown::<Self, 0>(),
                set_total: extract_total,
                set_completed: extract_completed,
                stream: extract_stream,
                prepare: extract_prepare,
                set_result: extract_result,
            }
        } as *const ExtractCallbackVtbl)
            .cast(),
        (&const { PasswordVtbl { unknown: unknown::<Self, 1>(), password: extract_password } }
            as *const PasswordVtbl)
            .cast(),
        ptr::null(),
        ptr::null(),
    ];
}

/// `ISequentialOutStream` that hands the content of an entry to the handler.
struct EntryStream<'a> {
    shared: Arc<Shared<'a>>,
}

#[repr(C)]
struct SeqOutStreamVtbl {
    unknown: UnknownVtbl,
    write: unsafe extern "C" fn(*mut c_void, *const u8, u32, *mut u32) -> Hresult,
}

unsafe extern "C" fn entry_write(this: *mut c_void, data: *const u8, size: u32, done: *mut u32) -> Hresult {
    unsafe {
        let stream = ComObject::<EntryStream>::data::<0>(this);
        if size > 0
            && let Err(error) =
                lock(&stream.shared.handler).write(std::slice::from_raw_parts(data, size as usize))
        {
            return stream.shared.fail(error);
        }
        if !done.is_null() {
            *done = size;
        }
        S_OK
    }
}

// SAFETY: ISequentialOutStream.
unsafe impl ComClass for EntryStream<'_> {
    const INTERFACES: &'static [(Guid, usize)] = &[(IID_SEQ_OUT_STREAM, 0)];
    const TABLES: [*const c_void; 4] = [
        (&const { SeqOutStreamVtbl { unknown: unknown::<Self, 0>(), write: entry_write } }
            as *const SeqOutStreamVtbl)
            .cast(),
        ptr::null(),
        ptr::null(),
        ptr::null(),
    ];
}
