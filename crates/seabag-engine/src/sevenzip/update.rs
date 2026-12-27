//! Write archives with 7-Zip: new ones, and changed copies of existing ones.

use std::{
    ffi::c_void,
    fs::File,
    io,
    path::PathBuf,
    ptr,
    sync::{Arc, Mutex},
};

use super::{
    archive::{Archive, prop, result},
    com::*,
    library::{Format, Library},
    streams::{OutStream, Output, Reader, lock},
};
use crate::proto::EntryKind;

/// One entry of the archive that is written.
pub enum Item {
    /// Copy entry `index` of the source archive as it is.
    Keep {
        index: u32,
    },
    /// Copy the data of entry `index` under another name.
    Rename {
        index: u32,
        path: String,
    },
    New(NewItem),
}

#[derive(Clone, Debug)]
pub struct NewItem {
    /// Path inside the archive, `/` separated.
    pub path: String,
    pub kind: EntryKind,
    /// The file to read. Not used for folders and links.
    pub file: PathBuf,
    /// Target of a symbolic link.
    pub link: Vec<u8>,
    pub size: u64,
    /// Type and permission bits as in `st_mode`.
    pub mode: u32,
    /// Nanoseconds since 1970.
    pub modified: i128,
}

/// A setting as `7z -m` takes it.
pub enum Setting {
    Text(String),
    Number(u32),
    Flag(bool),
}

pub struct Settings<'a> {
    pub values: Vec<(&'static str, Setting)>,
    pub password: Option<&'a str>,
}

/// Called while an archive is written, from several threads.
pub trait UpdateHandler: Sync {
    /// Bytes of input that were processed. `false` stops.
    fn progress(&self, done: u64) -> bool;
    fn total(&self, total: u64);
    /// The content of the entry is about to be read.
    fn begin(&self, path: &str);
    /// The file cannot be read and is left out.
    fn unreadable(&self, path: &str, error: &io::Error);
}

/// Write `items` as an archive. With `source` the items may copy entries from it.
pub fn write(
    library: &Library,
    format: &Format,
    source: Option<&Archive>,
    items: &[Item],
    settings: &Settings,
    output: Arc<Mutex<dyn Output>>,
    handler: &dyn UpdateHandler,
) -> anyhow::Result<()> {
    let archive = match source {
        Some(source) => source
            .interface::<OutArchiveVtbl>()
            .ok_or_else(|| anyhow::anyhow!("{} archives cannot be changed", source.format.name))?,
        None => library.create::<OutArchiveVtbl>(format)?,
    };
    apply(&archive, settings)?;
    let callback = ComObject::create(UpdateCallback {
        source,
        items,
        password: settings.password.map(str::to_owned),
        handler,
        error: Mutex::new(None),
    });
    let stream = OutStream::create(output);
    // SAFETY: valid objects that outlive the call.
    let status = unsafe {
        (archive.table().update_items)(
            archive.as_raw(),
            stream.as_raw(),
            items.len() as u32,
            callback.as_raw(),
        )
    };
    let error = lock(&callback.data().error).take();
    Ok(result(status, error)?)
}

fn apply(archive: &ComPtr<OutArchiveVtbl>, settings: &Settings) -> anyhow::Result<()> {
    if settings.values.is_empty() {
        return Ok(());
    }
    let Some(properties) = archive.query::<SetPropertiesVtbl>() else { return Ok(()) };
    let names: Vec<Vec<u32>> =
        settings.values.iter().map(|(name, _)| name.chars().map(u32::from).chain([0]).collect()).collect();
    let pointers: Vec<*const u32> = names.iter().map(|name| name.as_ptr()).collect();
    let values: Vec<Variant> = settings
        .values
        .iter()
        .map(|(_, setting)| match setting {
            Setting::Text(text) => text.as_str().into(),
            Setting::Number(number) => (*number).into(),
            Setting::Flag(flag) => (*flag).into(),
        })
        .collect();
    // SAFETY: both arrays have as many elements as the last argument says.
    let status = unsafe {
        (properties.table().set_properties)(
            properties.as_raw(),
            pointers.as_ptr(),
            values.as_ptr(),
            values.len() as u32,
        )
    };
    match status {
        S_OK => Ok(()),
        _ => anyhow::bail!("7-Zip does not accept these compression settings"),
    }
}

struct UpdateCallback<'a> {
    source: Option<&'a Archive>,
    items: &'a [Item],
    password: Option<String>,
    handler: &'a dyn UpdateHandler,
    error: Mutex<Option<io::Error>>,
}

impl UpdateCallback<'_> {
    fn property(&self, index: u32, id: u32) -> Variant {
        match self.items.get(index as usize) {
            Some(Item::New(item)) => item.property(id),
            Some(Item::Rename { path, .. }) if id == prop::PATH => path.as_str().into(),
            Some(Item::Keep { index } | Item::Rename { index, .. }) => {
                self.source.map(|source| source.property(*index, id)).unwrap_or_default()
            }
            None => Variant::default(),
        }
    }
}

/// Marks the high half of the Windows attributes as a Unix mode.
const UNIX_EXTENSION: u32 = 0x8000;
const ATTRIBUTE_DIRECTORY: u32 = 0x10;
const ATTRIBUTE_ARCHIVE: u32 = 0x20;

impl NewItem {
    fn property(&self, id: u32) -> Variant {
        let folder = self.kind == EntryKind::Folder;
        match id {
            prop::PATH => self.path.as_str().into(),
            prop::IS_DIR => folder.into(),
            prop::SIZE if !folder => self.size.into(),
            prop::MTIME => Variant::time(self.modified),
            prop::ATTRIB => {
                let kind = if folder { ATTRIBUTE_DIRECTORY } else { ATTRIBUTE_ARCHIVE };
                (kind | UNIX_EXTENSION | (self.mode << 16)).into()
            }
            prop::POSIX_ATTRIB => self.mode.into(),
            prop::IS_ANTI | prop::IS_ALT_STREAM => false.into(),
            _ => Variant::default(),
        }
    }
}

#[repr(C)]
struct UpdateCallbackVtbl {
    unknown: UnknownVtbl,
    set_total: unsafe extern "C" fn(*mut c_void, u64) -> Hresult,
    set_completed: unsafe extern "C" fn(*mut c_void, *const u64) -> Hresult,
    item_info: unsafe extern "C" fn(*mut c_void, u32, *mut i32, *mut i32, *mut u32) -> Hresult,
    property: unsafe extern "C" fn(*mut c_void, u32, u32, *mut Variant) -> Hresult,
    stream: unsafe extern "C" fn(*mut c_void, u32, *mut *mut c_void) -> Hresult,
    set_result: unsafe extern "C" fn(*mut c_void, i32) -> Hresult,
    volume_size: unsafe extern "C" fn(*mut c_void, u32, *mut u64) -> Hresult,
    volume_stream: unsafe extern "C" fn(*mut c_void, u32, *mut *mut c_void) -> Hresult,
}

#[repr(C)]
struct NewPasswordVtbl {
    unknown: UnknownVtbl,
    password: unsafe extern "C" fn(*mut c_void, *mut i32, *mut *mut u32) -> Hresult,
}

#[repr(C)]
struct OldPasswordVtbl {
    unknown: UnknownVtbl,
    password: unsafe extern "C" fn(*mut c_void, *mut *mut u32) -> Hresult,
}

unsafe extern "C" fn update_total(this: *mut c_void, total: u64) -> Hresult {
    unsafe { ComObject::<UpdateCallback>::data::<0>(this) }.handler.total(total);
    S_OK
}

unsafe extern "C" fn update_completed(this: *mut c_void, done: *const u64) -> Hresult {
    unsafe {
        let callback = ComObject::<UpdateCallback>::data::<0>(this);
        let done = if done.is_null() { 0 } else { *done };
        if callback.handler.progress(done) { S_OK } else { E_ABORT }
    }
}

unsafe extern "C" fn update_item_info(
    this: *mut c_void,
    index: u32,
    new_data: *mut i32,
    new_properties: *mut i32,
    index_in_archive: *mut u32,
) -> Hresult {
    unsafe {
        let callback = ComObject::<UpdateCallback>::data::<0>(this);
        let (data, properties, old) = match callback.items.get(index as usize) {
            Some(Item::Keep { index }) => (0, 0, *index),
            Some(Item::Rename { index, .. }) => (0, 1, *index),
            Some(Item::New(_)) => (1, 1, u32::MAX),
            None => return E_INVALIDARG,
        };
        for (out, value) in [(new_data, data), (new_properties, properties)] {
            if !out.is_null() {
                *out = value;
            }
        }
        if !index_in_archive.is_null() {
            *index_in_archive = old;
        }
        S_OK
    }
}

unsafe extern "C" fn update_property(this: *mut c_void, index: u32, id: u32, out: *mut Variant) -> Hresult {
    unsafe {
        ComObject::<UpdateCallback>::data::<0>(this).property(index, id).store(out);
        S_OK
    }
}

unsafe extern "C" fn update_stream(this: *mut c_void, index: u32, out: *mut *mut c_void) -> Hresult {
    unsafe {
        *out = ptr::null_mut();
        let callback = ComObject::<UpdateCallback>::data::<0>(this);
        let Some(Item::New(item)) = callback.items.get(index as usize) else { return E_INVALIDARG };
        callback.handler.begin(&item.path);
        *out = match item.kind {
            EntryKind::Folder => return S_OK,
            EntryKind::Symlink => {
                Reader::create(Box::new(io::Cursor::new(item.link.clone())), item.link.len() as u64)
            }
            _ => match File::open(&item.file) {
                Ok(file) => {
                    let size = file.metadata().map_or(item.size, |data| data.len());
                    Reader::create(Box::new(file), size)
                }
                Err(error) => {
                    callback.handler.unreadable(&item.path, &error);
                    return S_FALSE;
                }
            },
        }
        .into_raw();
        S_OK
    }
}

unsafe extern "C" fn update_result(_: *mut c_void, _: i32) -> Hresult {
    S_OK
}

unsafe extern "C" fn update_volume_size(_: *mut c_void, _: u32, _: *mut u64) -> Hresult {
    S_FALSE
}

unsafe extern "C" fn update_volume_stream(_: *mut c_void, _: u32, _: *mut *mut c_void) -> Hresult {
    E_NOTIMPL
}

unsafe extern "C" fn new_password(this: *mut c_void, defined: *mut i32, out: *mut *mut u32) -> Hresult {
    unsafe {
        let callback = ComObject::<UpdateCallback>::data::<1>(this);
        *defined = callback.password.is_some().into();
        *out = Bstr::new(callback.password.as_deref().unwrap_or("")).into_raw();
        S_OK
    }
}

unsafe extern "C" fn old_password(this: *mut c_void, out: *mut *mut u32) -> Hresult {
    unsafe {
        match &ComObject::<UpdateCallback>::data::<2>(this).password {
            Some(password) => {
                *out = Bstr::new(password).into_raw();
                S_OK
            }
            None => E_ABORT,
        }
    }
}

// SAFETY: IArchiveUpdateCallback2 with its bases, ICryptoGetTextPassword2 and ICryptoGetTextPassword.
unsafe impl ComClass for UpdateCallback<'_> {
    const INTERFACES: &'static [(Guid, usize)] = &[
        (IID_ARCHIVE_UPDATE_CALLBACK2, 0),
        (IID_ARCHIVE_UPDATE_CALLBACK, 0),
        (IID_PROGRESS, 0),
        (IID_CRYPTO_GET_TEXT_PASSWORD2, 1),
        (IID_CRYPTO_GET_TEXT_PASSWORD, 2),
    ];
    const TABLES: [*const c_void; 4] = [
        (&const {
            UpdateCallbackVtbl {
                unknown: unknown::<Self, 0>(),
                set_total: update_total,
                set_completed: update_completed,
                item_info: update_item_info,
                property: update_property,
                stream: update_stream,
                set_result: update_result,
                volume_size: update_volume_size,
                volume_stream: update_volume_stream,
            }
        } as *const UpdateCallbackVtbl)
            .cast(),
        (&const { NewPasswordVtbl { unknown: unknown::<Self, 1>(), password: new_password } }
            as *const NewPasswordVtbl)
            .cast(),
        (&const { OldPasswordVtbl { unknown: unknown::<Self, 2>(), password: old_password } }
            as *const OldPasswordVtbl)
            .cast(),
        ptr::null(),
    ];
}
