//! Menu items of Seabag in GNOME Files. Every item starts `seabag-gui`; nothing here opens an archive.

mod ffi;
mod menu;

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    mem::{size_of, transmute},
    panic::catch_unwind,
    ptr::{null, null_mut},
};

use gio_sys::{
    G_APP_INFO_CREATE_NONE, GFile, g_app_info_create_from_commandline, g_app_info_launch,
    g_file_get_basename, g_file_get_path, g_file_get_uri_scheme,
};
use glib_sys::{GError, GList, GType, g_dgettext, g_error_free, g_free, g_list_append, g_list_free};
use gobject_sys::{
    G_CONNECT_DEFAULT, G_TYPE_FLAG_NONE, G_TYPE_OBJECT, GClosure, GInterfaceInfo, GObject, GObjectClass,
    GTypeInfo, GTypeModule, g_object_ref, g_object_unref, g_signal_connect_data, g_type_module_add_interface,
    g_type_module_register_type, g_type_module_use,
};

use ffi::{NautilusFileInfo, NautilusMenuItem, NautilusMenuProvider, NautilusMenuProviderInterface};

/// The gettext domain, the name of the application.
const DOMAIN: &CStr = c"seabag";
const LOCALE_DIR: &CStr = c"/usr/share/locale";

/// The type of the provider. Written in `nautilus_module_initialize`, read by `nautilus_module_list_types`.
static mut PROVIDER_TYPE: GType = 0;

/// # Safety
///
/// Called by Nautilus with a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nautilus_module_initialize(module: *mut GTypeModule) {
    let _ = catch_unwind(|| unsafe { initialize(module) });
}

#[unsafe(no_mangle)]
pub extern "C" fn nautilus_module_shutdown() {
    // The module is resident, so there is nothing to undo.
}

/// # Safety
///
/// Called by Nautilus with valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nautilus_module_list_types(types: *mut *const GType, count: *mut c_int) {
    unsafe {
        *types = &raw const PROVIDER_TYPE;
        *count = 1;
    }
}

unsafe fn initialize(module: *mut GTypeModule) {
    unsafe {
        ffi::bindtextdomain(DOMAIN.as_ptr(), LOCALE_DIR.as_ptr());
        ffi::bind_textdomain_codeset(DOMAIN.as_ptr(), c"UTF-8".as_ptr());

        if g_type_module_use(module) == 0 {
            eprintln!("seabag: the GNOME Files extension could not be made resident");
            return;
        }

        let info = GTypeInfo {
            class_size: size_of::<GObjectClass>() as u16,
            base_init: None,
            base_finalize: None,
            class_init: None,
            class_finalize: None,
            class_data: null(),
            instance_size: size_of::<GObject>() as u16,
            n_preallocs: 0,
            instance_init: None,
            value_table: null(),
        };
        let provider = g_type_module_register_type(
            module,
            G_TYPE_OBJECT,
            c"SeabagMenuProvider".as_ptr(),
            &info,
            G_TYPE_FLAG_NONE,
        );
        let interface = GInterfaceInfo {
            interface_init: Some(menu_provider_init),
            interface_finalize: None,
            interface_data: null_mut(),
        };
        g_type_module_add_interface(module, provider, ffi::nautilus_menu_provider_get_type(), &interface);
        PROVIDER_TYPE = provider;
    }
}

unsafe extern "C" fn menu_provider_init(interface: *mut c_void, _data: *mut c_void) {
    unsafe {
        let interface = interface as *mut NautilusMenuProviderInterface;
        (*interface).get_file_items = Some(get_file_items);
        (*interface).get_background_items = Some(get_background_items);
    }
}

unsafe extern "C" fn get_file_items(_provider: *mut NautilusMenuProvider, files: *mut GList) -> *mut GList {
    match catch_unwind(|| unsafe { file_items(files) }) {
        Ok(list) => list,
        Err(_) => null_mut(),
    }
}

unsafe extern "C" fn get_background_items(
    _provider: *mut NautilusMenuProvider,
    _folder: *mut NautilusFileInfo,
) -> *mut GList {
    null_mut()
}

unsafe fn file_items(files: *mut GList) -> *mut GList {
    unsafe {
        let mut infos = Vec::new();
        let mut node = files;
        while !node.is_null() {
            infos.push((*node).data as *mut NautilusFileInfo);
            node = (*node).next;
        }
        if infos.is_empty() {
            return null_mut();
        }

        let mut locations = Locations(Vec::with_capacity(infos.len()));
        let mut selected = Vec::with_capacity(infos.len());
        for &info in &infos {
            let location = ffi::nautilus_file_info_get_location(info);
            if location.is_null() || !is_local(location) {
                if !location.is_null() {
                    g_object_unref(location as *mut GObject);
                }
                return null_mut();
            }
            let name = take_string(ffi::nautilus_file_info_get_name(info));
            let mime = take_string(ffi::nautilus_file_info_get_mime_type(info));
            let folder = ffi::nautilus_file_info_is_directory(info) != 0;
            selected.push(menu::File { name, mime, folder });
            locations.0.push(location);
        }

        let items = menu::items(&selected, &parent_name(infos[0]), |text| translate(text));
        build_list(&items, &locations.0)
    }
}

/// The `GFile`s of the selection. The references it owns are dropped with it.
struct Locations(Vec<*mut GFile>);

impl Drop for Locations {
    fn drop(&mut self) {
        for &location in &self.0 {
            unsafe { g_object_unref(location as *mut GObject) };
        }
    }
}

unsafe fn is_local(location: *mut GFile) -> bool {
    unsafe {
        let scheme = g_file_get_uri_scheme(location);
        let path = g_file_get_path(location);
        let local = !scheme.is_null() && CStr::from_ptr(scheme).to_bytes() == b"file" && !path.is_null();
        g_free(scheme as *mut c_void);
        g_free(path as *mut c_void);
        local
    }
}

unsafe fn take_string(text: *mut c_char) -> String {
    unsafe {
        if text.is_null() {
            return String::new();
        }
        let string = CStr::from_ptr(text).to_string_lossy().into_owned();
        g_free(text as *mut c_void);
        string
    }
}

unsafe fn parent_name(info: *mut NautilusFileInfo) -> String {
    unsafe {
        let location = ffi::nautilus_file_info_get_parent_location(info);
        if location.is_null() {
            return String::new();
        }
        let name = take_string(g_file_get_basename(location));
        g_object_unref(location as *mut GObject);
        name
    }
}

unsafe fn build_list(items: &[menu::Item], locations: &[*mut GFile]) -> *mut GList {
    unsafe {
        let mut list = null_mut();
        for item in items {
            let menu_item = build_item(item, locations);
            list = g_list_append(list, menu_item as *mut c_void);
        }
        list
    }
}

unsafe fn build_item(item: &menu::Item, locations: &[*mut GFile]) -> *mut NautilusMenuItem {
    unsafe {
        let name = CString::new(item.id).unwrap_or_default();
        let label = CString::new(item.label.as_str()).unwrap_or_default();
        let menu_item = ffi::nautilus_menu_item_new(name.as_ptr(), label.as_ptr(), c"".as_ptr(), null());
        if item.children.is_empty() {
            let action = Box::new(Action::new(item.option, locations));
            let callback = transmute::<*const (), unsafe extern "C" fn()>(activate as *const ());
            g_signal_connect_data(
                menu_item as *mut GObject,
                c"activate".as_ptr(),
                Some(callback),
                Box::into_raw(action) as *mut c_void,
                Some(destroy),
                G_CONNECT_DEFAULT,
            );
        } else {
            let submenu = ffi::nautilus_menu_new();
            for child in &item.children {
                let child_item = build_item(child, locations);
                ffi::nautilus_menu_append_item(submenu, child_item);
                // The submenu holds a reference of its own now.
                g_object_unref(child_item as *mut GObject);
            }
            ffi::nautilus_menu_item_set_submenu(menu_item, submenu);
            // The item holds a reference of its own now.
            g_object_unref(submenu as *mut GObject);
        }
        menu_item
    }
}

unsafe fn translate(text: &str) -> String {
    unsafe {
        let id = CString::new(text).unwrap_or_default();
        CStr::from_ptr(g_dgettext(DOMAIN.as_ptr(), id.as_ptr())).to_string_lossy().into_owned()
    }
}

/// What an item does: the option for `seabag-gui` and the files it works on. Owned by the signal closure.
struct Action {
    option: &'static str,
    files: Vec<*mut GFile>,
}

impl Action {
    unsafe fn new(option: &'static str, locations: &[*mut GFile]) -> Self {
        unsafe {
            let files =
                locations.iter().map(|&file| g_object_ref(file as *mut GObject) as *mut GFile).collect();
            Self { option, files }
        }
    }
}

impl Drop for Action {
    fn drop(&mut self) {
        for &file in &self.files {
            unsafe { g_object_unref(file as *mut GObject) };
        }
    }
}

unsafe extern "C" fn activate(_item: *mut NautilusMenuItem, data: *mut c_void) {
    let _ = catch_unwind(|| unsafe {
        let action = &*(data as *const Action);
        launch(action.option, &action.files);
    });
}

unsafe extern "C" fn destroy(data: *mut c_void, _closure: *mut GClosure) {
    let _ = catch_unwind(|| unsafe { drop(Box::from_raw(data as *mut Action)) });
}

unsafe fn launch(option: &str, files: &[*mut GFile]) {
    unsafe {
        let commandline = CString::new(format!("seabag-gui {option} %F")).unwrap_or_default();
        let mut error: *mut GError = null_mut();
        let app_info = g_app_info_create_from_commandline(
            commandline.as_ptr(),
            c"Seabag".as_ptr(),
            // Most actions show no window, and nothing would end the busy pointer.
            G_APP_INFO_CREATE_NONE,
            &mut error,
        );
        if app_info.is_null() {
            report(error);
            return;
        }

        let display = ffi::gdk_display_get_default();
        let context =
            if display.is_null() { null_mut() } else { ffi::gdk_display_get_app_launch_context(display) };

        let mut list = null_mut();
        for &file in files {
            list = g_list_append(list, file as *mut c_void);
        }
        // The list is borrowed: the files stay owned by the action.
        let launched = g_app_info_launch(app_info, list, context, &mut error);
        g_list_free(list);
        if !context.is_null() {
            g_object_unref(context as *mut GObject);
        }
        g_object_unref(app_info as *mut GObject);
        if launched == 0 {
            report(error);
        }
    }
}

unsafe fn report(error: *mut GError) {
    unsafe {
        if error.is_null() {
            return;
        }
        eprintln!("seabag: {}", CStr::from_ptr((*error).message).to_string_lossy());
        g_error_free(error);
    }
}
