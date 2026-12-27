//! Loads `7z.so` and the codecs next to it.

use std::{
    ffi::{CStr, CString, c_char, c_void},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    sync::OnceLock,
};

use anyhow::{Context, Result, bail};

use super::com::*;

/// Folders with `7z.so`, by distribution: Debian and Ubuntu, Fedora, Arch.
const FOLDERS: [&str; 4] = ["/usr/lib/7zip", "/usr/libexec/7zip", "/usr/lib64/7zip", "/usr/local/lib/7zip"];

type CreateObject = unsafe extern "C" fn(*const Guid, *const Guid, *mut *mut c_void) -> Hresult;
type NumberOf = unsafe extern "C" fn(*mut u32) -> Hresult;
type IndexedProperty = unsafe extern "C" fn(u32, u32, *mut Variant) -> Hresult;
type ModuleProperty = unsafe extern "C" fn(u32, *mut Variant) -> Hresult;
type CreateCoder = unsafe extern "C" fn(u32, *const Guid, *mut *mut c_void) -> Hresult;
type SetCodecs = unsafe extern "C" fn(*mut c_void) -> Hresult;

pub struct Library {
    create_object: CreateObject,
    formats: Vec<Format>,
    rar_codec: bool,
}

/// An archive handler of 7-Zip.
#[derive(Clone, Debug)]
pub struct Format {
    pub name: String,
    pub id: u8,
    pub extensions: Vec<String>,
    /// Byte sequences that mark the format, at `signature_offset`.
    pub signatures: Vec<Vec<u8>>,
    pub signature_offset: usize,
    pub updatable: bool,
}

mod handler_property {
    pub const NAME: u32 = 0;
    pub const CLASS_ID: u32 = 1;
    pub const EXTENSION: u32 = 2;
    pub const UPDATE: u32 = 4;
    pub const SIGNATURE: u32 = 6;
    pub const MULTI_SIGNATURE: u32 = 7;
    pub const SIGNATURE_OFFSET: u32 = 8;
}

impl Library {
    /// Loaded at the first call and never unloaded.
    pub fn get() -> Result<&'static Library> {
        static LIBRARY: OnceLock<Result<Library, String>> = OnceLock::new();
        LIBRARY
            .get_or_init(|| Library::load().map_err(|error| format!("{error:#}")))
            .as_ref()
            .map_err(|text| anyhow::anyhow!("{text}"))
    }

    fn load() -> Result<Library> {
        let folder = folder().context("7-Zip is not installed (package 7zip)")?;
        // 7z.so decides once, while it is loaded, whether names are UTF-8. The locale of the user may say otherwise, for
        // example in a session without one.
        // SAFETY: a constant string; nothing else in the worker changes the locale.
        unsafe { libc::setlocale(libc::LC_CTYPE, c"C.UTF-8".as_ptr()) };
        let module = Module::open(&folder.join("7z.so"))?;
        // SAFETY: the signatures are those of Archive/DllExports2.cpp and Compress/CodecExports.cpp.
        unsafe {
            let property: ModuleProperty = std::mem::transmute(
                module
                    .symbol(c"GetModuleProp")
                    .context("this 7-Zip is too old, version 23 or later is needed")?,
            );
            let mut virtual_destructor = Variant::default();
            property(0, &mut virtual_destructor);
            if virtual_destructor.as_u32() != Some(0) {
                bail!("this build of 7-Zip has a different binary interface");
            }
            let create_object: CreateObject =
                std::mem::transmute(module.symbol(c"CreateObject").context("7z.so has no CreateObject")?);
            let formats = read_formats(&module)?;
            let rar_codec = load_codecs(&module, &folder);
            Ok(Library { create_object, formats, rar_codec })
        }
    }

    pub fn formats(&self) -> &[Format] {
        &self.formats
    }

    pub fn format(&self, name: &str) -> Option<&Format> {
        self.formats.iter().find(|format| format.name.eq_ignore_ascii_case(name))
    }

    /// RAR data can be decompressed.
    pub fn has_rar_codec(&self) -> bool {
        self.rar_codec
    }

    pub fn create<V: Interface>(&self, format: &Format) -> Result<ComPtr<V>> {
        let mut out = ptr::null_mut();
        // SAFETY: the table type belongs to the interface identifier, see `Interface`.
        unsafe {
            let status = (self.create_object)(&handler_clsid(format.id), &V::IID, &mut out);
            ComPtr::from_raw(out)
                .filter(|_| status == S_OK)
                .with_context(|| format!("7-Zip cannot handle {} here", format.name))
        }
    }
}

/// Folder of `7z.so`. `SEABAG_7ZIP_DIR` comes first, for tests and unusual installations.
fn folder() -> Option<PathBuf> {
    std::env::var_os("SEABAG_7ZIP_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain(FOLDERS.iter().map(PathBuf::from))
        .find(|folder| folder.join("7z.so").is_file())
}

struct Module(*mut c_void);

impl Module {
    fn open(path: &Path) -> Result<Module> {
        let name = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: a valid C string. The handle is never closed.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            // SAFETY: dlerror returns a string or null.
            let reason = unsafe {
                let text: *const c_char = libc::dlerror();
                if text.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(text).to_string_lossy().into_owned()
                }
            };
            bail!("cannot load {}: {reason}", path.display());
        }
        Ok(Module(handle))
    }

    fn symbol(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: the handle is valid.
        let address = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        (!address.is_null()).then_some(address)
    }
}

unsafe fn read_formats(module: &Module) -> Result<Vec<Format>> {
    unsafe {
        let count: NumberOf =
            std::mem::transmute(module.symbol(c"GetNumberOfFormats").context("7z.so lists no formats")?);
        let property: IndexedProperty =
            std::mem::transmute(module.symbol(c"GetHandlerProperty2").context("7z.so describes no formats")?);
        let mut number = 0;
        count(&mut number);
        let formats = (0..number).filter_map(|index| {
            let get = |id: u32| {
                let mut value = Variant::default();
                property(index, id, &mut value);
                value
            };
            // The format number is the sixth byte of the last part of the class identifier.
            let id = *get(handler_property::CLASS_ID).as_bytes()?.get(13)?;
            let mut signatures =
                split_signatures(get(handler_property::MULTI_SIGNATURE).as_bytes().unwrap_or(&[]));
            if let Some(signature) =
                get(handler_property::SIGNATURE).as_bytes().filter(|bytes| !bytes.is_empty())
            {
                signatures.push(signature.to_vec());
            }
            Some(Format {
                name: get(handler_property::NAME).as_string()?,
                id,
                extensions: get(handler_property::EXTENSION)
                    .as_string()
                    .unwrap_or_default()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect(),
                signatures,
                signature_offset: get(handler_property::SIGNATURE_OFFSET).as_u32().unwrap_or(0) as usize,
                updatable: get(handler_property::UPDATE).as_bool().unwrap_or(false),
            })
        });
        Ok(formats.collect())
    }
}

/// Several signatures in one value, each with its length in front.
fn split_signatures(mut bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Some((&length, rest)) = bytes.split_first() {
        let Some((signature, rest)) = rest.split_at_checked(length.into()) else { break };
        out.push(signature.to_vec());
        bytes = rest;
    }
    out
}

/// A codec module such as `Codecs/Rar.so`.
struct CodecModule {
    count: u32,
    property: IndexedProperty,
    create_decoder: CreateCoder,
}

/// `ICompressCodecsInfo`: tells `7z.so` about the coders in other modules.
struct Codecs(Vec<CodecModule>);

impl Codecs {
    fn find(&self, mut index: u32) -> Option<(&CodecModule, u32)> {
        for module in &self.0 {
            if index < module.count {
                return Some((module, index));
            }
            index -= module.count;
        }
        None
    }
}

#[repr(C)]
struct CodecsInfoVtbl {
    unknown: UnknownVtbl,
    number_of_methods: unsafe extern "C" fn(*mut c_void, *mut u32) -> Hresult,
    property: unsafe extern "C" fn(*mut c_void, u32, u32, *mut Variant) -> Hresult,
    create_decoder: unsafe extern "C" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> Hresult,
    create_encoder: unsafe extern "C" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> Hresult,
}

unsafe extern "C" fn codecs_count(this: *mut c_void, out: *mut u32) -> Hresult {
    unsafe {
        *out = ComObject::<Codecs>::data::<0>(this).0.iter().map(|module| module.count).sum();
        S_OK
    }
}

unsafe extern "C" fn codecs_property(this: *mut c_void, index: u32, id: u32, out: *mut Variant) -> Hresult {
    match unsafe { ComObject::<Codecs>::data::<0>(this) }.find(index) {
        Some((module, index)) => unsafe { (module.property)(index, id, out) },
        None => E_INVALIDARG,
    }
}

unsafe extern "C" fn codecs_decoder(
    this: *mut c_void,
    index: u32,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> Hresult {
    match unsafe { ComObject::<Codecs>::data::<0>(this) }.find(index) {
        Some((module, index)) => unsafe { (module.create_decoder)(index, iid, out) },
        None => E_INVALIDARG,
    }
}

unsafe extern "C" fn codecs_encoder(_: *mut c_void, _: u32, _: *const Guid, _: *mut *mut c_void) -> Hresult {
    E_NOTIMPL
}

// SAFETY: ICompressCodecsInfo in ICoder.h.
unsafe impl ComClass for Codecs {
    const INTERFACES: &'static [(Guid, usize)] = &[(IID_COMPRESS_CODECS_INFO, 0)];
    const TABLES: [*const c_void; 4] = [
        (&const {
            CodecsInfoVtbl {
                unknown: unknown::<Codecs, 0>(),
                number_of_methods: codecs_count,
                property: codecs_property,
                create_decoder: codecs_decoder,
                create_encoder: codecs_encoder,
            }
        } as *const CodecsInfoVtbl)
            .cast(),
        ptr::null(),
        ptr::null(),
        ptr::null(),
    ];
}

/// Returns whether a RAR codec was found.
unsafe fn load_codecs(main: &Module, folder: &Path) -> bool {
    let Ok(files) = std::fs::read_dir(folder.join("Codecs")) else { return false };
    let mut modules = Vec::new();
    let mut rar = false;
    for file in
        files.flatten().map(|file| file.path()).filter(|path| path.extension().is_some_and(|e| e == "so"))
    {
        let Ok(module) = Module::open(&file) else { continue };
        let (Some(count), Some(property), Some(decoder)) = (
            module.symbol(c"GetNumberOfMethods"),
            module.symbol(c"GetMethodProperty"),
            module.symbol(c"CreateDecoder"),
        ) else {
            continue;
        };
        // SAFETY: the signatures are those of Compress/CodecExports.cpp.
        unsafe {
            let count: NumberOf = std::mem::transmute(count);
            let mut number = 0;
            count(&mut number);
            modules.push(CodecModule {
                count: number,
                property: std::mem::transmute::<*mut c_void, IndexedProperty>(property),
                create_decoder: std::mem::transmute::<*mut c_void, CreateCoder>(decoder),
            });
        }
        rar |= file.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Rar.so"));
    }
    let Some(set) = main.symbol(c"SetCodecs").filter(|_| !modules.is_empty()) else { return false };
    // SAFETY: 7z.so takes its own reference; ours is given up on purpose because the library is never unloaded.
    unsafe {
        let set: SetCodecs = std::mem::transmute(set);
        set(ComObject::create(Codecs(modules)).into_raw()) == S_OK && rar
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_signatures() {
        assert_eq!(split_signatures(b"\x02PK\x03abc"), [b"PK".to_vec(), b"abc".to_vec()]);
        assert_eq!(split_signatures(b"\x05PK"), Vec::<Vec<u8>>::new());
    }

    #[test]
    fn knows_the_usual_formats() {
        let library = Library::get().unwrap();
        for name in ["zip", "7z", "Rar", "Rar5", "tar", "gzip", "xz", "bzip2", "Cab", "Iso", "wim"] {
            assert!(library.format(name).is_some(), "{name} is missing");
        }
        assert!(library.format("zip").unwrap().signatures.iter().any(|signature| signature == b"PK\x03\x04"));
        assert!(library.format("7z").unwrap().updatable);
        assert!(!library.format("Rar5").unwrap().updatable);
    }
}
