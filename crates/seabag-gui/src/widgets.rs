//! Small helpers for building the interface.

use std::path::{Path, PathBuf};

use adw::prelude::*;
use gtk::{gdk, gio, glib};

pub fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build()
}

pub fn group(title: Option<&str>, rows: &[&gtk::Widget]) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    group.set_title(title.unwrap_or_default());
    for row in rows {
        group.add(*row);
    }
    group
}

fn local(files: Option<gio::ListModel>) -> Vec<PathBuf> {
    files
        .into_iter()
        .flat_map(|files| files.iter::<gio::File>().flatten().collect::<Vec<_>>())
        .filter_map(|file| file.path())
        .collect()
}

/// Empty when the user changed their mind.
pub async fn choose_files(
    parent: Option<&gtk::Window>,
    title: &str,
    filter: Option<&gtk::FileFilter>,
) -> Vec<PathBuf> {
    let dialog = gtk::FileDialog::builder().title(title).modal(true).build();
    if let Some(filter) = filter {
        let all = gtk::FileFilter::new();
        all.set_name(Some(&crate::text::tr("All Files")));
        all.add_pattern("*");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(filter);
        filters.append(&all);
        dialog.set_filters(Some(&filters));
    }
    local(dialog.open_multiple_future(parent).await.ok())
}

pub async fn choose_folder(
    parent: Option<&gtk::Window>,
    title: &str,
    start: Option<&Path>,
) -> Option<PathBuf> {
    let dialog = gtk::FileDialog::builder().title(title).modal(true).build();
    if let Some(start) = start {
        dialog.set_initial_folder(Some(&gio::File::for_path(start)));
    }
    dialog.select_folder_future(parent).await.ok()?.path()
}

pub fn dropped_files(value: &glib::Value) -> Vec<PathBuf> {
    let files = value.get::<gdk::FileList>().map(|list| list.files()).unwrap_or_default();
    files.into_iter().filter_map(|file| file.path()).collect()
}

/// Select `path` in the file manager. In the window that shows its folder already, if there is one.
pub async fn show_in_files(path: PathBuf) {
    let file = gio::File::for_path(&path);
    let call = async {
        let bus = gio::bus_get_future(gio::BusType::Session).await?;
        bus.call_future(
            Some("org.freedesktop.FileManager1"),
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1",
            "ShowItems",
            Some(&(vec![file.uri().to_string()], "").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5000,
        )
        .await
    };
    if call.await.is_err() {
        let _ = gtk::FileLauncher::new(Some(&file)).open_containing_folder_future(gtk::Window::NONE).await;
    }
}

/// A colour or emphasis that is on or off.
pub fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on { widget.add_css_class(class) } else { widget.remove_css_class(class) }
}
