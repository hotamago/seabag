//! The COM-like binary interface of `7z.so`, as 7-Zip defines it for Linux since version 23.
//!
//! An interface is a pointer to a pointer to a table of functions. The first three are always `QueryInterface`,
//! `AddRef` and `Release`. Strings are `BSTR`: zero-terminated UTF-32 with the length in bytes in the 32 bits before
//! the first character, allocated with `malloc`.

use std::{
    ffi::c_void,
    marker::PhantomData,
    ptr::{self, NonNull},
    sync::atomic::{AtomicU32, Ordering},
};

pub type Hresult = i32;
pub const S_OK: Hresult = 0;
pub const S_FALSE: Hresult = 1;
pub const E_NOTIMPL: Hresult = 0x8000_4001_u32 as i32;
pub const E_NOINTERFACE: Hresult = 0x8000_4002_u32 as i32;
pub const E_ABORT: Hresult = 0x8000_4004_u32 as i32;
pub const E_FAIL: Hresult = 0x8000_4005_u32 as i32;
pub const E_OUTOFMEMORY: Hresult = 0x8007_000E_u32 as i32;
pub const E_INVALIDARG: Hresult = 0x8007_0057_u32 as i32;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

/// Identifier of an interface of 7-Zip: `group` as in its `IDecl.h` users (3 streams, 4 coders, 5 password,
/// 6 archives, 0 progress).
pub const fn iid(group: u8, id: u8) -> Guid {
    Guid { data1: 0x2317_0F69, data2: 0x40C1, data3: 0x278A, data4: [0, 0, 0, group, 0, id, 0, 0] }
}

/// Class identifier of an archive handler. The byte after `0x10` is the number of the format.
pub const fn handler_clsid(format: u8) -> Guid {
    Guid { data1: 0x2317_0F69, data2: 0x40C1, data3: 0x278A, data4: [0x10, 0, 0, 1, 0x10, format, 0, 0] }
}

pub const IID_IUNKNOWN: Guid = Guid { data1: 0, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
pub const IID_PROGRESS: Guid = iid(0, 5);
pub const IID_SEQ_IN_STREAM: Guid = iid(3, 0x01);
pub const IID_SEQ_OUT_STREAM: Guid = iid(3, 0x02);
pub const IID_IN_STREAM: Guid = iid(3, 0x03);
pub const IID_OUT_STREAM: Guid = iid(3, 0x04);
pub const IID_STREAM_GET_SIZE: Guid = iid(3, 0x06);
pub const IID_COMPRESS_CODECS_INFO: Guid = iid(4, 0x60);
pub const IID_CRYPTO_GET_TEXT_PASSWORD: Guid = iid(5, 0x10);
pub const IID_CRYPTO_GET_TEXT_PASSWORD2: Guid = iid(5, 0x11);
pub const IID_SET_PROPERTIES: Guid = iid(6, 0x03);
pub const IID_ARCHIVE_OPEN_CALLBACK: Guid = iid(6, 0x10);
pub const IID_ARCHIVE_EXTRACT_CALLBACK: Guid = iid(6, 0x20);
pub const IID_ARCHIVE_OPEN_VOLUME_CALLBACK: Guid = iid(6, 0x30);
pub const IID_IN_ARCHIVE: Guid = iid(6, 0x60);
pub const IID_ARCHIVE_UPDATE_CALLBACK: Guid = iid(6, 0x80);
pub const IID_ARCHIVE_UPDATE_CALLBACK2: Guid = iid(6, 0x82);
pub const IID_OUT_ARCHIVE: Guid = iid(6, 0xA0);

// ---------- strings and values ----------

/// An owned `BSTR`.
pub struct Bstr(*mut u32);

impl Bstr {
    pub fn new(text: &str) -> Bstr {
        Bstr::from_chars(text.chars().map(u32::from))
    }

    pub fn from_chars(chars: impl Iterator<Item = u32>) -> Bstr {
        let chars: Vec<u32> = chars.collect();
        let bytes = chars.len() * 4;
        // SAFETY: the block holds the length, the characters and the terminating zero.
        unsafe {
            let block = libc::malloc(4 + bytes + 4).cast::<u32>();
            assert!(!block.is_null(), "out of memory");
            block.write(bytes as u32);
            ptr::copy_nonoverlapping(chars.as_ptr(), block.add(1), chars.len());
            block.add(1 + chars.len()).write(0);
            Bstr(block.add(1))
        }
    }

    /// Give the string to 7-Zip, which frees it.
    pub fn into_raw(self) -> *mut u32 {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

impl Drop for Bstr {
    fn drop(&mut self) {
        // SAFETY: allocated in `from_chars` or by 7-Zip with the same layout.
        unsafe { free_bstr(self.0) }
    }
}

unsafe fn free_bstr(raw: *mut u32) {
    if !raw.is_null() {
        unsafe { libc::free(raw.sub(1).cast()) }
    }
}

/// Bytes of a BSTR, which 7-Zip also uses for binary values.
unsafe fn bstr_bytes<'a>(raw: *const u32) -> &'a [u8] {
    if raw.is_null() {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(raw.cast(), raw.sub(1).read() as usize) }
}

const VT_EMPTY: u16 = 0;
const VT_BSTR: u16 = 8;
const VT_BOOL: u16 = 11;
const VT_UI1: u16 = 17;
const VT_UI2: u16 = 18;
const VT_UI4: u16 = 19;
const VT_I8: u16 = 20;
const VT_UI8: u16 = 21;
const VT_FILETIME: u16 = 64;

/// `PROPVARIANT`. The value is kept as its 64 bits; `kind` tells how to read them.
#[repr(C)]
pub struct Variant {
    kind: u16,
    reserved: [u16; 3],
    bits: u64,
}

impl Default for Variant {
    fn default() -> Self {
        Variant::raw(VT_EMPTY, 0)
    }
}

impl Drop for Variant {
    fn drop(&mut self) {
        if self.kind == VT_BSTR {
            // SAFETY: a BSTR in a variant is owned by the variant.
            unsafe { free_bstr(self.bits as *mut u32) }
        }
    }
}

impl From<bool> for Variant {
    fn from(value: bool) -> Self {
        Variant::raw(VT_BOOL, if value { 0xFFFF } else { 0 })
    }
}

impl From<u32> for Variant {
    fn from(value: u32) -> Self {
        Variant::raw(VT_UI4, value.into())
    }
}

impl From<u64> for Variant {
    fn from(value: u64) -> Self {
        Variant::raw(VT_UI8, value)
    }
}

impl From<&str> for Variant {
    fn from(value: &str) -> Self {
        Bstr::new(value).into()
    }
}

impl From<Bstr> for Variant {
    fn from(value: Bstr) -> Self {
        Variant::raw(VT_BSTR, value.into_raw() as u64)
    }
}

/// 100-nanosecond steps from 1601 to 1970.
const EPOCH_DIFFERENCE: i128 = 116_444_736_000_000_000;

impl Variant {
    fn raw(kind: u16, bits: u64) -> Variant {
        Variant { kind, reserved: [0; 3], bits }
    }

    /// A time with 100 ns precision, given as nanoseconds since 1970.
    pub fn time(nanos: i128) -> Variant {
        let steps = (nanos.div_euclid(100) + EPOCH_DIFFERENCE).clamp(0, i128::from(u64::MAX)) as u64;
        // The reserved words hold the precision: 100 ns, see kpidTimeType in 7-Zip.
        Variant { kind: VT_FILETIME, reserved: [16 + 7, 0, 0], bits: steps }
    }

    pub fn as_bool(&self) -> Option<bool> {
        (self.kind == VT_BOOL).then_some(self.bits as u16 != 0)
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self.kind {
            VT_UI1 => Some(self.bits & 0xFF),
            VT_UI2 => Some(self.bits & 0xFFFF),
            VT_UI4 => Some(self.bits & 0xFFFF_FFFF),
            VT_UI8 | VT_I8 => Some(self.bits),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        self.as_u64().and_then(|value| value.try_into().ok())
    }

    /// Nanoseconds since 1970.
    pub fn as_time(&self) -> Option<i128> {
        if self.kind != VT_FILETIME || self.bits == 0 {
            return None;
        }
        let extra = if (1..100).contains(&self.reserved[1]) { i128::from(self.reserved[1]) } else { 0 };
        Some((i128::from(self.bits) - EPOCH_DIFFERENCE) * 100 + extra)
    }

    /// A binary value.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        // SAFETY: a BSTR in a variant lives as long as the variant.
        (self.kind == VT_BSTR).then(|| unsafe { bstr_bytes(self.bits as *const u32) })
    }

    /// A string as the bytes it had in the archive. 7-Zip stores each byte that is not valid UTF-8 as a character in
    /// the range U+EF80 to U+EFFF; this turns them back.
    pub fn as_raw_string(&self) -> Option<Vec<u8>> {
        let bytes = self.as_bytes()?;
        let mut out = Vec::with_capacity(bytes.len() / 4);
        for char in bytes.as_chunks::<4>().0 {
            match u32::from_ne_bytes(*char) {
                0 => break,
                code @ 0xEF80..=0xEFFF => out.push(code as u8),
                code => {
                    let char = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
                    out.extend_from_slice(char.encode_utf8(&mut [0; 4]).as_bytes());
                }
            }
        }
        Some(out)
    }

    pub fn as_string(&self) -> Option<String> {
        self.as_raw_string().map(|raw| String::from_utf8_lossy(&raw).into_owned())
    }

    /// Write into a value of the caller. 7-Zip passes an empty one.
    ///
    /// # Safety
    /// `out` points to a valid `PROPVARIANT`.
    pub unsafe fn store(self, out: *mut Variant) {
        unsafe { ptr::write(out, self) }
    }
}

// ---------- calling 7-Zip ----------

#[repr(C)]
pub struct UnknownVtbl {
    pub query_interface: unsafe extern "C" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hresult,
    pub add_ref: unsafe extern "C" fn(*mut c_void) -> u32,
    pub release: unsafe extern "C" fn(*mut c_void) -> u32,
}

/// Table of functions of an interface that 7-Zip implements.
///
/// # Safety
/// The type is `repr(C)`, starts with [`UnknownVtbl`] and matches the interface `IID`.
pub unsafe trait Interface {
    const IID: Guid;
}

#[repr(C)]
pub struct InArchiveVtbl {
    pub unknown: UnknownVtbl,
    pub open: unsafe extern "C" fn(*mut c_void, *mut c_void, *const u64, *mut c_void) -> Hresult,
    pub close: unsafe extern "C" fn(*mut c_void) -> Hresult,
    pub number_of_items: unsafe extern "C" fn(*mut c_void, *mut u32) -> Hresult,
    pub property: unsafe extern "C" fn(*mut c_void, u32, u32, *mut Variant) -> Hresult,
    pub extract: unsafe extern "C" fn(*mut c_void, *const u32, u32, i32, *mut c_void) -> Hresult,
    pub archive_property: unsafe extern "C" fn(*mut c_void, u32, *mut Variant) -> Hresult,
}
// SAFETY: IInArchive in IArchive.h; the four functions after GetArchiveProperty are not used.
unsafe impl Interface for InArchiveVtbl {
    const IID: Guid = IID_IN_ARCHIVE;
}

#[repr(C)]
pub struct OutArchiveVtbl {
    pub unknown: UnknownVtbl,
    pub update_items: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void) -> Hresult,
    pub file_time_type: unsafe extern "C" fn(*mut c_void, *mut u32) -> Hresult,
}
// SAFETY: IOutArchive in IArchive.h.
unsafe impl Interface for OutArchiveVtbl {
    const IID: Guid = IID_OUT_ARCHIVE;
}

#[repr(C)]
pub struct SetPropertiesVtbl {
    pub unknown: UnknownVtbl,
    pub set_properties: unsafe extern "C" fn(*mut c_void, *const *const u32, *const Variant, u32) -> Hresult,
}
// SAFETY: ISetProperties in IArchive.h.
unsafe impl Interface for SetPropertiesVtbl {
    const IID: Guid = IID_SET_PROPERTIES;
}

/// A counted reference to an object of 7-Zip.
pub struct ComPtr<V> {
    raw: NonNull<*const V>,
    marker: PhantomData<V>,
}

impl<V> ComPtr<V> {
    /// # Safety
    /// `raw` is a reference with table `V` that the caller owns, or null.
    pub unsafe fn from_raw(raw: *mut c_void) -> Option<ComPtr<V>> {
        Some(ComPtr { raw: NonNull::new(raw.cast())?, marker: PhantomData })
    }

    pub fn table(&self) -> &V {
        // SAFETY: the table outlives the object.
        unsafe { &**self.raw.as_ptr() }
    }

    pub fn as_raw(&self) -> *mut c_void {
        self.raw.as_ptr().cast()
    }

    pub fn query<W: Interface>(&self) -> Option<ComPtr<W>> {
        let mut out = ptr::null_mut();
        // SAFETY: every table starts with the functions of IUnknown.
        unsafe {
            let unknown = &*(self.table() as *const V).cast::<UnknownVtbl>();
            match (unknown.query_interface)(self.as_raw(), &W::IID, &mut out) {
                S_OK => ComPtr::from_raw(out),
                _ => None,
            }
        }
    }
}

impl<V> Drop for ComPtr<V> {
    fn drop(&mut self) {
        // SAFETY: see `query`.
        unsafe {
            let unknown = &*(self.table() as *const V).cast::<UnknownVtbl>();
            (unknown.release)(self.as_raw());
        }
    }
}

// ---------- objects that 7-Zip calls ----------

/// Most interfaces one of our objects has.
const SLOTS: usize = 4;

/// Data behind a [`ComObject`].
///
/// # Safety
/// `TABLES[k]` is the function table of the interface `INTERFACES[k].0`, with [`unknown`] of slot `k` at the start. Every
/// function reaches the data through [`ComObject::data`] with the same slot number.
pub unsafe trait ComClass: Sized {
    /// Interface and the slot that serves it. Several interfaces may share a slot when one extends the other.
    const INTERFACES: &'static [(Guid, usize)];
    const TABLES: [*const c_void; SLOTS];
}

/// A reference-counted object that offers the interfaces of `T`. The pointer of interface `k` is the address of
/// `tables[k]`, the way C++ lays out a class with several bases.
#[repr(C)]
pub struct ComObject<T> {
    tables: [*const c_void; SLOTS],
    references: AtomicU32,
    data: T,
}

impl<T: ComClass> ComObject<T> {
    /// The object, owned by one reference, as the interface in slot 0.
    pub fn create(data: T) -> OwnedObject<T> {
        let object = Box::new(ComObject { tables: T::TABLES, references: AtomicU32::new(1), data });
        OwnedObject(NonNull::from(Box::leak(object)))
    }

    /// # Safety
    /// `this` is the pointer of slot `SLOT` of a live object of this type.
    pub unsafe fn data<'a, const SLOT: usize>(this: *mut c_void) -> &'a T {
        unsafe { &(*Self::base::<SLOT>(this)).data }
    }

    unsafe fn base<const SLOT: usize>(this: *mut c_void) -> *mut ComObject<T> {
        unsafe { this.cast::<*const c_void>().sub(SLOT).cast() }
    }

    unsafe extern "C" fn query_interface<const SLOT: usize>(
        this: *mut c_void,
        iid: *const Guid,
        out: *mut *mut c_void,
    ) -> Hresult {
        unsafe {
            let base = Self::base::<SLOT>(this);
            let slot = if *iid == IID_IUNKNOWN {
                Some(0)
            } else {
                T::INTERFACES.iter().find(|(id, _)| *id == *iid).map(|(_, slot)| *slot)
            };
            let Some(slot) = slot else {
                *out = ptr::null_mut();
                return E_NOINTERFACE;
            };
            (*base).references.fetch_add(1, Ordering::Relaxed);
            *out = base.cast::<*const c_void>().add(slot).cast();
            S_OK
        }
    }

    unsafe extern "C" fn add_ref<const SLOT: usize>(this: *mut c_void) -> u32 {
        unsafe { (*Self::base::<SLOT>(this)).references.fetch_add(1, Ordering::Relaxed) + 1 }
    }

    unsafe extern "C" fn release<const SLOT: usize>(this: *mut c_void) -> u32 {
        unsafe {
            let base = Self::base::<SLOT>(this);
            let before = (*base).references.fetch_sub(1, Ordering::AcqRel);
            if before == 1 {
                drop(Box::from_raw(base));
            }
            before - 1
        }
    }
}

/// The first three functions of the table in `SLOT`.
pub const fn unknown<T: ComClass, const SLOT: usize>() -> UnknownVtbl {
    UnknownVtbl {
        query_interface: ComObject::<T>::query_interface::<SLOT>,
        add_ref: ComObject::<T>::add_ref::<SLOT>,
        release: ComObject::<T>::release::<SLOT>,
    }
}

/// Our own reference to a [`ComObject`].
pub struct OwnedObject<T: ComClass>(NonNull<ComObject<T>>);

impl<T: ComClass> OwnedObject<T> {
    /// Pointer of the interface in slot 0, borrowed.
    pub fn as_raw(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }

    /// Hand the reference to 7-Zip as the interface in slot 0.
    pub fn into_raw(self) -> *mut c_void {
        let raw = self.as_raw();
        std::mem::forget(self);
        raw
    }

    pub fn data(&self) -> &T {
        // SAFETY: we hold a reference.
        unsafe { &self.0.as_ref().data }
    }
}

impl<T: ComClass> Drop for OwnedObject<T> {
    fn drop(&mut self) {
        // SAFETY: we hold a reference and slot 0 is at the start of the object.
        unsafe { ComObject::<T>::release::<0>(self.as_raw()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_has_the_size_of_propvariant() {
        assert_eq!(size_of::<Variant>(), 16);
        assert_eq!(size_of::<Guid>(), 16);
    }

    #[test]
    fn strings_survive_the_round_trip() {
        assert_eq!(Variant::from("Tiếng Việt 日本 🎒").as_string().unwrap(), "Tiếng Việt 日本 🎒");
        let escaped = Bstr::from_chars([0x61, 0xEF82, 0xEFA0, 0x62].into_iter());
        assert_eq!(Variant::from(escaped).as_raw_string().unwrap(), b"a\x82\xa0b");
    }

    #[test]
    fn times_survive_the_round_trip() {
        for nanos in [0_i128, 1_700_000_000_123_456_700, -86_400_000_000_000] {
            assert_eq!(Variant::time(nanos).as_time(), Some(nanos));
        }
    }
}
