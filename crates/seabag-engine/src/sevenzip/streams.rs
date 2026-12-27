//! Files and buffers as streams that 7-Zip reads and writes.

use std::{
    ffi::c_void,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use super::com::*;

/// Files read one after the other as if they were one: the parts of a split archive, or just one file.
pub struct Parts {
    parts: Vec<(u64, File)>,
    length: u64,
}

impl Parts {
    pub fn new(files: Vec<File>) -> io::Result<Parts> {
        let mut parts = Vec::with_capacity(files.len());
        let mut length = 0;
        for file in files {
            let size = file.metadata()?.len();
            parts.push((length, file));
            length += size;
        }
        Ok(Parts { parts, length })
    }

    pub fn len(&self) -> u64 {
        self.length
    }

    /// Number of files.
    pub fn count(&self) -> usize {
        self.parts.len()
    }

    pub fn read_at(&self, buffer: &mut [u8], position: u64) -> io::Result<usize> {
        if position >= self.length {
            return Ok(0);
        }
        let index = self.parts.partition_point(|(start, _)| *start <= position) - 1;
        let (start, file) = &self.parts[index];
        let end = self.parts.get(index + 1).map_or(self.length, |(next, _)| *next);
        let wanted = buffer.len().min(usize::try_from(end - position).unwrap_or(usize::MAX));
        loop {
            match file.read_at(&mut buffer[..wanted], position - start) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

/// Turn an I/O error into the number that 7-Zip hands back to us.
pub fn error_code(error: &io::Error) -> Hresult {
    // The way 7-Zip wraps errno values, see HRESULT_FROM_WIN32 in MyWindows.h.
    error.raw_os_error().map_or(E_FAIL, |code| 0x8800_0000_u32 as i32 | (code & 0xFFFF))
}

/// The errno value inside a status, if it has one.
pub fn os_error(status: Hresult) -> Option<io::Error> {
    ((status as u32) >> 16 == 0x8800).then(|| io::Error::from_raw_os_error(status & 0xFFFF))
}

// ---------- input ----------

/// `IInStream` and `IStreamGetSize` over [`Parts`].
pub struct InStream {
    parts: Arc<Parts>,
    position: AtomicU64,
}

impl InStream {
    pub fn create(parts: Arc<Parts>) -> OwnedObject<InStream> {
        ComObject::create(InStream { parts, position: AtomicU64::new(0) })
    }
}

#[repr(C)]
struct InStreamVtbl {
    unknown: UnknownVtbl,
    read: unsafe extern "C" fn(*mut c_void, *mut u8, u32, *mut u32) -> Hresult,
    seek: unsafe extern "C" fn(*mut c_void, i64, u32, *mut u64) -> Hresult,
}

#[repr(C)]
struct GetSizeVtbl {
    unknown: UnknownVtbl,
    size: unsafe extern "C" fn(*mut c_void, *mut u64) -> Hresult,
}

unsafe extern "C" fn in_read(this: *mut c_void, data: *mut u8, size: u32, done: *mut u32) -> Hresult {
    unsafe {
        let stream = ComObject::<InStream>::data::<0>(this);
        store(done, 0);
        if size == 0 {
            return S_OK;
        }
        let buffer = std::slice::from_raw_parts_mut(data, size as usize);
        let position = stream.position.load(Ordering::Relaxed);
        match stream.parts.read_at(buffer, position) {
            Ok(count) => {
                stream.position.store(position + count as u64, Ordering::Relaxed);
                store(done, count as u32);
                S_OK
            }
            Err(error) => error_code(&error),
        }
    }
}

unsafe extern "C" fn in_seek(this: *mut c_void, offset: i64, origin: u32, out: *mut u64) -> Hresult {
    unsafe {
        let stream = ComObject::<InStream>::data::<0>(this);
        let position = stream.position.load(Ordering::Relaxed);
        match target(position, stream.parts.len(), offset, origin) {
            Some(position) => {
                stream.position.store(position, Ordering::Relaxed);
                store(out, position);
                S_OK
            }
            None => E_INVALIDARG,
        }
    }
}

unsafe extern "C" fn in_size(this: *mut c_void, out: *mut u64) -> Hresult {
    unsafe {
        store(out, ComObject::<InStream>::data::<1>(this).parts.len());
        S_OK
    }
}

/// New position for a seek from the start (0), the current position (1) or the end (2).
fn target(position: u64, length: u64, offset: i64, origin: u32) -> Option<u64> {
    let base = match origin {
        0 => 0,
        1 => position,
        2 => length,
        _ => return None,
    };
    base.checked_add_signed(offset)
}

/// 7-Zip may pass null for results it does not need.
unsafe fn store<T>(out: *mut T, value: T) {
    if !out.is_null() {
        unsafe { out.write(value) }
    }
}

// SAFETY: IInStream and IStreamGetSize in IStream.h.
unsafe impl ComClass for InStream {
    const INTERFACES: &'static [(Guid, usize)] =
        &[(IID_IN_STREAM, 0), (IID_SEQ_IN_STREAM, 0), (IID_STREAM_GET_SIZE, 1)];
    const TABLES: [*const c_void; 4] = [
        (&const { InStreamVtbl { unknown: unknown::<InStream, 0>(), read: in_read, seek: in_seek } }
            as *const InStreamVtbl)
            .cast(),
        (&const { GetSizeVtbl { unknown: unknown::<InStream, 1>(), size: in_size } } as *const GetSizeVtbl)
            .cast(),
        ptr::null(),
        ptr::null(),
    ];
}

/// `ISequentialInStream` and `IStreamGetSize` over something that is only read once, for files that are added.
pub struct Reader {
    inner: Mutex<Box<dyn Read + Send>>,
    size: u64,
}

impl Reader {
    pub fn create(inner: Box<dyn Read + Send>, size: u64) -> OwnedObject<Reader> {
        ComObject::create(Reader { inner: Mutex::new(inner), size })
    }
}

#[repr(C)]
struct SeqInStreamVtbl {
    unknown: UnknownVtbl,
    read: unsafe extern "C" fn(*mut c_void, *mut u8, u32, *mut u32) -> Hresult,
}

unsafe extern "C" fn reader_read(this: *mut c_void, data: *mut u8, size: u32, done: *mut u32) -> Hresult {
    unsafe {
        store(done, 0);
        if size == 0 {
            return S_OK;
        }
        let buffer = std::slice::from_raw_parts_mut(data, size as usize);
        let mut reader = lock(&ComObject::<Reader>::data::<0>(this).inner);
        loop {
            match reader.read(buffer) {
                Ok(count) => {
                    store(done, count as u32);
                    return S_OK;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return error_code(&error),
            }
        }
    }
}

unsafe extern "C" fn reader_size(this: *mut c_void, out: *mut u64) -> Hresult {
    unsafe {
        store(out, ComObject::<Reader>::data::<1>(this).size);
        S_OK
    }
}

// SAFETY: ISequentialInStream and IStreamGetSize in IStream.h.
unsafe impl ComClass for Reader {
    const INTERFACES: &'static [(Guid, usize)] = &[(IID_SEQ_IN_STREAM, 0), (IID_STREAM_GET_SIZE, 1)];
    const TABLES: [*const c_void; 4] = [
        (&const { SeqInStreamVtbl { unknown: unknown::<Reader, 0>(), read: reader_read } }
            as *const SeqInStreamVtbl)
            .cast(),
        (&const { GetSizeVtbl { unknown: unknown::<Reader, 1>(), size: reader_size } } as *const GetSizeVtbl)
            .cast(),
        ptr::null(),
        ptr::null(),
    ];
}

// ---------- output ----------

/// Where a finished archive goes.
pub trait Output: Write + Seek + Send {
    fn set_len(&mut self, length: u64) -> io::Result<()>;
}

/// `IOutStream` over an [`Output`].
pub struct OutStream {
    inner: Arc<Mutex<dyn Output>>,
}

impl OutStream {
    pub fn create(inner: Arc<Mutex<dyn Output>>) -> OwnedObject<OutStream> {
        ComObject::create(OutStream { inner })
    }
}

#[repr(C)]
struct OutStreamVtbl {
    unknown: UnknownVtbl,
    write: unsafe extern "C" fn(*mut c_void, *const u8, u32, *mut u32) -> Hresult,
    seek: unsafe extern "C" fn(*mut c_void, i64, u32, *mut u64) -> Hresult,
    set_size: unsafe extern "C" fn(*mut c_void, u64) -> Hresult,
}

unsafe extern "C" fn out_write(this: *mut c_void, data: *const u8, size: u32, done: *mut u32) -> Hresult {
    unsafe {
        store(done, 0);
        if size == 0 {
            return S_OK;
        }
        let buffer = std::slice::from_raw_parts(data, size as usize);
        match lock(&ComObject::<OutStream>::data::<0>(this).inner).write_all(buffer) {
            Ok(()) => {
                store(done, size);
                S_OK
            }
            Err(error) => error_code(&error),
        }
    }
}

unsafe extern "C" fn out_seek(this: *mut c_void, offset: i64, origin: u32, out: *mut u64) -> Hresult {
    let from = match origin {
        0 => match u64::try_from(offset) {
            Ok(offset) => SeekFrom::Start(offset),
            Err(_) => return E_INVALIDARG,
        },
        1 => SeekFrom::Current(offset),
        2 => SeekFrom::End(offset),
        _ => return E_INVALIDARG,
    };
    unsafe {
        match lock(&ComObject::<OutStream>::data::<0>(this).inner).seek(from) {
            Ok(position) => {
                store(out, position);
                S_OK
            }
            Err(error) => error_code(&error),
        }
    }
}

unsafe extern "C" fn out_set_size(this: *mut c_void, size: u64) -> Hresult {
    match lock(&unsafe { ComObject::<OutStream>::data::<0>(this) }.inner).set_len(size) {
        Ok(()) => S_OK,
        Err(error) => error_code(&error),
    }
}

// SAFETY: IOutStream in IStream.h.
unsafe impl ComClass for OutStream {
    const INTERFACES: &'static [(Guid, usize)] = &[(IID_OUT_STREAM, 0), (IID_SEQ_OUT_STREAM, 0)];
    const TABLES: [*const c_void; 4] = [
        (&const {
            OutStreamVtbl {
                unknown: unknown::<OutStream, 0>(),
                write: out_write,
                seek: out_seek,
                set_size: out_set_size,
            }
        } as *const OutStreamVtbl)
            .cast(),
        ptr::null(),
        ptr::null(),
        ptr::null(),
    ];
}

/// A thread that panicked leaves nothing behind that the others could trip over.
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_across_parts() {
        let files = ["abc", "", "defg"].map(|text| {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(text.as_bytes()).unwrap();
            file
        });
        let parts = Parts::new(files.into()).unwrap();
        assert_eq!(parts.len(), 7);
        let mut out = Vec::new();
        let mut buffer = [0; 5];
        while let Ok(count @ 1..) = parts.read_at(&mut buffer, out.len() as u64) {
            out.extend_from_slice(&buffer[..count]);
        }
        assert_eq!(out, b"abcdefg");
    }

    #[test]
    fn errors_keep_their_number() {
        let error = io::Error::from_raw_os_error(libc::ENOSPC);
        assert_eq!(os_error(error_code(&error)).unwrap().raw_os_error(), Some(libc::ENOSPC));
        assert!(os_error(E_ABORT).is_none());
    }
}
