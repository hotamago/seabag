//! The C side: the few functions of libnautilus-extension-4, GTK 4 and libc that the extension calls.

use std::ffi::c_char;

use gio_sys::{GAppLaunchContext, GFile};
use glib_sys::{GList, GType, gboolean};
use gobject_sys::GTypeInterface;

/// A `NautilusMenuProvider` instance. Only its pointer is used.
#[repr(C)]
pub struct NautilusMenuProvider {
    _private: [u8; 0],
}

/// A `NautilusFileInfo` instance. Only its pointer is used.
#[repr(C)]
pub struct NautilusFileInfo {
    _private: [u8; 0],
}

/// A `NautilusMenu` instance. Only its pointer is used.
#[repr(C)]
pub struct NautilusMenu {
    _private: [u8; 0],
}

/// A `NautilusMenuItem` instance. Only its pointer is used.
#[repr(C)]
pub struct NautilusMenuItem {
    _private: [u8; 0],
}

/// A `GdkDisplay` instance. Only its pointer is used.
#[repr(C)]
pub struct GdkDisplay {
    _private: [u8; 0],
}

pub type GetFileItems = unsafe extern "C" fn(*mut NautilusMenuProvider, *mut GList) -> *mut GList;
pub type GetBackgroundItems =
    unsafe extern "C" fn(*mut NautilusMenuProvider, *mut NautilusFileInfo) -> *mut GList;

/// The vtable of `NautilusMenuProvider`, as in `nautilus-menu-provider.h`. The fields are written here and
/// read by GLib, so none of them is read on the Rust side.
#[repr(C)]
#[allow(dead_code)]
pub struct NautilusMenuProviderInterface {
    pub g_iface: GTypeInterface,
    pub get_file_items: Option<GetFileItems>,
    pub get_background_items: Option<GetBackgroundItems>,
}

unsafe extern "C" {
    // libnautilus-extension-4
    pub fn nautilus_menu_provider_get_type() -> GType;
    pub fn nautilus_menu_new() -> *mut NautilusMenu;
    pub fn nautilus_menu_append_item(menu: *mut NautilusMenu, item: *mut NautilusMenuItem);
    pub fn nautilus_menu_item_new(
        name: *const c_char,
        label: *const c_char,
        tip: *const c_char,
        icon: *const c_char,
    ) -> *mut NautilusMenuItem;
    pub fn nautilus_menu_item_set_submenu(item: *mut NautilusMenuItem, menu: *mut NautilusMenu);
    pub fn nautilus_file_info_get_location(file: *mut NautilusFileInfo) -> *mut GFile;
    pub fn nautilus_file_info_get_name(file: *mut NautilusFileInfo) -> *mut c_char;
    pub fn nautilus_file_info_get_mime_type(file: *mut NautilusFileInfo) -> *mut c_char;
    pub fn nautilus_file_info_get_parent_location(file: *mut NautilusFileInfo) -> *mut GFile;
    pub fn nautilus_file_info_is_directory(file: *mut NautilusFileInfo) -> gboolean;

    // GTK 4
    pub fn gdk_display_get_default() -> *mut GdkDisplay;
    pub fn gdk_display_get_app_launch_context(display: *mut GdkDisplay) -> *mut GAppLaunchContext;

    // libc
    pub fn bindtextdomain(domainname: *const c_char, dirname: *const c_char) -> *mut c_char;
    pub fn bind_textdomain_codeset(domainname: *const c_char, codeset: *const c_char) -> *mut c_char;
}
