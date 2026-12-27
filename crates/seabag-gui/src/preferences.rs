use adw::prelude::*;
use gtk::gio;

use crate::{
    APP_ID,
    app::desktop_app,
    job::spawn,
    settings::Settings,
    text::{format_name, tr},
    widgets::group,
};
use seabag_engine::proto::Format;

/// Types that people mean when they say “archives”. The desktop file lists many more.
const MAIN_TYPES: [&str; 12] = [
    "application/zip",
    "application/x-7z-compressed",
    "application/vnd.rar",
    "application/x-tar",
    "application/x-compressed-tar",
    "application/x-xz-compressed-tar",
    "application/x-zstd-compressed-tar",
    "application/x-bzip2-compressed-tar",
    "application/gzip",
    "application/x-xz",
    "application/zstd",
    "application/x-bzip2",
];

/// Packages, disk images and comic books are archives too, but opening one means something else to most people.
const FOR_OTHERS: [&str; 9] = [
    "application/vnd.debian.binary-package",
    "application/x-rpm",
    "application/x-source-rpm",
    "application/vnd.android.package-archive",
    "application/vnd.efi.iso",
    "application/x-iso9660-appimage",
    "application/vnd.squashfs",
    "application/vnd.comicbook+zip",
    "application/vnd.comicbook-rar",
];

/// Make Seabag the application that opens archives. Returns whether that worked.
pub fn make_default() -> bool {
    let Some(app) = desktop_app() else { return false };
    let mut kinds = app.supported_types().into_iter().filter(|kind| !FOR_OTHERS.contains(&kind.as_str()));
    kinds.all(|kind| app.set_as_default_for_type(&kind).is_ok())
}

pub fn show(parent: Option<&gtk::Widget>, settings: &Settings) {
    let switch = |key: &str, title: String, subtitle: String| {
        let row = adw::SwitchRow::builder().title(title).subtitle(subtitle).build();
        settings.0.bind(key, &row, "active").build();
        row
    };
    let open = adw::ComboRow::builder()
        .title(tr("Opening an Archive in Files"))
        .subtitle(tr("The other choice is always in the menu of the right mouse button"))
        .model(&gtk::StringList::new(&[&tr("Extracts It"), &tr("Shows the Content")]))
        .selected(if settings.extract_on_open() { 0 } else { 1 })
        .build();
    let store = settings.clone();
    open.connect_selected_notify(move |row| {
        let _ = store.0.set_boolean("extract-on-open", row.selected() == 0);
    });
    let select = switch("show-result", tr("Select the Result in Files"), String::new());
    let trash = switch(
        "delete-after-extract",
        tr("Move Extracted Archives to the Trash"),
        tr("Only after everything was extracted without a problem"),
    );
    let extract =
        group(Some(&tr("Extracting")), &[open.upcast_ref(), select.upcast_ref(), trash.upcast_ref()]);

    let names: Vec<String> = Format::ALL.into_iter().map(format_name).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let current = Format::ALL.iter().position(|format| *format == settings.format()).unwrap_or(0);
    let format = adw::ComboRow::builder()
        .title(tr("Format of New Archives"))
        .model(&gtk::StringList::new(&names))
        .selected(current as u32)
        .build();
    let store = settings.clone();
    format.connect_selected_notify(move |row| {
        if let Some(format) = Format::ALL.get(row.selected() as usize) {
            store.set_format(*format);
        }
    });
    let compress = group(Some(&tr("Compressing")), &[format.upcast_ref()]);

    let default = adw::ButtonRow::builder().title(tr("Open All Archives with Seabag")).build();
    set_default_state(&default);
    default.connect_activated(|row| {
        let row = row.clone();
        spawn(async move {
            make_default();
            set_default_state(&row);
        });
    });
    let system = group(None, &[default.upcast_ref()]);

    let page = adw::PreferencesPage::new();
    for group in [&extract, &compress, &system] {
        page.add(group);
    }
    let dialog = adw::PreferencesDialog::builder().title(tr("Preferences")).build();
    dialog.add(&page);
    dialog.present(parent);
}

/// Nothing to do when Seabag has the common types already.
fn set_default_state(row: &adw::ButtonRow) {
    let id = format!("{APP_ID}.desktop");
    let installed = desktop_app().is_some();
    let ours = |kind: &&str| {
        gio::AppInfo::default_for_type(kind, false).and_then(|app| app.id()).is_some_and(|other| other == id)
    };
    let complete = MAIN_TYPES.iter().all(ours);
    row.set_sensitive(installed && !complete);
    row.set_title(&if complete {
        tr("Seabag Opens All Archives")
    } else {
        tr("Open All Archives with Seabag")
    });
}
