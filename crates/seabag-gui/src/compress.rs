//! The dialog that asks how a new archive should be made. The defaults are ready to go: name, format and level are in
//! sight, everything else is below “More Options”.

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, glib};
use seabag_engine::{
    names::part_path,
    proto::{CreateJob, CreateOptions, Format, Level},
};

use crate::{
    job::{blocking, spawn},
    settings::Settings,
    text::{file_name, folder_name, format_hint, format_name, level_name, size, tr, trn},
    widgets::{choose_files, choose_folder, dropped_files, group, icon_button},
};

const MB: u64 = 1 << 20;
/// Mail attachments, a CD, and the largest file on FAT32 are the usual reasons.
const VOLUMES: [u64; 5] = [10 * MB, 25 * MB, 100 * MB, 700 * MB, 4095 * MB];
const DICTIONARIES: [u64; 7] = [MB, 4 * MB, 16 * MB, 32 * MB, 64 * MB, 128 * MB, 256 * MB];

struct Compress {
    dialog: adw::Dialog,
    settings: Settings,
    sources: RefCell<Vec<PathBuf>>,
    folder: RefCell<PathBuf>,
    /// The name was typed and must not follow the sources any more.
    named: Cell<bool>,
    /// The button says “Replace”.
    replace: Cell<bool>,
    /// Number of the current size calculation; older ones are ignored.
    counting: Cell<u32>,
    items: adw::ExpanderRow,
    item_rows: RefCell<Vec<gtk::Widget>>,
    name: adw::EntryRow,
    suffix: gtk::Label,
    location: adw::ActionRow,
    format: adw::ComboRow,
    level: gtk::Scale,
    level_row: gtk::Widget,
    password_group: adw::PreferencesGroup,
    password: adw::PasswordEntryRow,
    hide_names: adw::SwitchRow,
    legacy: adw::SwitchRow,
    separate: adw::SwitchRow,
    volume: adw::ComboRow,
    volume_size: adw::SpinRow,
    method: adw::ComboRow,
    dictionary: adw::ComboRow,
    solid: adw::SwitchRow,
    threads: adw::SpinRow,
    exclude: adw::EntryRow,
    create: gtk::Button,
}

/// The jobs to run, or nothing when the user changed their mind.
pub async fn ask(parent: Option<&gtk::Widget>, settings: &Settings, sources: Vec<PathBuf>) -> Vec<CreateJob> {
    let (sender, receiver) = async_channel::bounded(1);
    let compress = Compress::new(settings, sources);
    // The closure owns the state until the dialog is gone.
    let state = RefCell::new(Some(compress.clone()));
    let answer = sender.clone();
    compress.dialog.connect_closed(move |_| {
        state.take();
        let _ = answer.try_send(Vec::new());
    });
    compress.create.connect_clicked(glib::clone!(
        #[weak]
        compress,
        move |_| {
            let _ = sender.try_send(compress.jobs());
            compress.dialog.close();
        }
    ));
    compress.dialog.present(parent);
    drop(compress);
    receiver.recv().await.unwrap_or_default()
}

/// The name an archive of `sources` gets, without extension.
pub fn default_name(sources: &[PathBuf]) -> String {
    match sources {
        [] => String::new(),
        [one] => {
            let name = file_name(one);
            match name.rfind('.') {
                Some(dot) if dot > 0 && !one.is_dir() => name[..dot].to_owned(),
                _ => name,
            }
        }
        [first, ..] => {
            let folder = first.parent().map(file_name).filter(|name| !name.is_empty() && name != "/");
            folder.unwrap_or_else(|| tr("Archive"))
        }
    }
}

/// `path` or the first free `name (2).ext`.
pub fn free_path(folder: &Path, name: &str, extension: &str) -> PathBuf {
    let first = folder.join(format!("{name}.{extension}"));
    let taken = |path: &Path| path.symlink_metadata().is_ok();
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|number| folder.join(format!("{name} ({number}).{extension}")))
        .find(|path| !taken(path))
        .unwrap_or(first)
}

fn combo(title: &str, choices: &[String]) -> adw::ComboRow {
    let choices: Vec<&str> = choices.iter().map(String::as_str).collect();
    adw::ComboRow::builder().title(title).model(&gtk::StringList::new(&choices)).build()
}

impl Compress {
    fn new(settings: &Settings, sources: Vec<PathBuf>) -> Rc<Compress> {
        let create = gtk::Button::builder().label(tr("Create")).css_classes(["suggested-action"]).build();
        let cancel = gtk::Button::builder().label(tr("Cancel")).build();
        let header =
            adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
        header.pack_start(&cancel);
        header.pack_end(&create);

        let items = adw::ExpanderRow::builder().title_lines(1).subtitle_lines(1).build();
        let add_files = icon_button("document-new-symbolic", &tr("Add Files…"));
        let add_folder = icon_button("folder-new-symbolic", &tr("Add Folder…"));
        items.add_suffix(&add_files);
        items.add_suffix(&add_folder);
        let name = adw::EntryRow::builder().title(tr("Name")).activates_default(true).build();
        let suffix = gtk::Label::builder().css_classes(["dimmed"]).build();
        name.add_suffix(&suffix);
        let location = adw::ActionRow::builder()
            .use_markup(false)
            .title(tr("Location"))
            .activatable(true)
            .css_classes(["property"])
            .build();
        location.add_suffix(&gtk::Image::from_icon_name("folder-open-symbolic"));
        let what = group(None, &[items.upcast_ref(), name.upcast_ref(), location.upcast_ref()]);

        let formats: Vec<String> = Format::ALL.into_iter().map(format_name).collect();
        let format = combo(&tr("Format"), &formats);
        let level = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 4.0, 1.0);
        level.set_round_digits(0);
        level.set_draw_value(false);
        level.set_hexpand(true);
        // The labels at both ends are wider than the ends of the scale.
        level.set_margin_start(12);
        level.set_margin_end(18);
        for (index, value) in Level::ALL.into_iter().enumerate() {
            level.add_mark(index as f64, gtk::PositionType::Bottom, Some(&level_name(value)));
        }
        let label =
            gtk::Label::builder().label(tr("Compression")).xalign(0.0).mnemonic_widget(&level).build();
        let level_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(12)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .build();
        level_box.append(&label);
        level_box.append(&level);
        let level_row =
            adw::PreferencesRow::builder().child(&level_box).activatable(false).focusable(false).build();
        level.update_property(&[gtk::accessible::Property::Label(&tr("Compression"))]);
        let how = group(None, &[format.upcast_ref(), level_row.upcast_ref()]);

        let password = adw::PasswordEntryRow::builder().title(tr("Password (optional)")).build();
        let hide_names = adw::SwitchRow::builder()
            .title(tr("Hide File Names"))
            .subtitle(tr("Nobody can see what is inside without the password"))
            .active(true)
            .build();
        let legacy = adw::SwitchRow::builder()
            .title(tr("Weak Encryption for Old Programs"))
            .subtitle(tr("Windows Explorer cannot open strongly encrypted ZIP files"))
            .build();
        let password_group =
            group(None, &[password.upcast_ref(), hide_names.upcast_ref(), legacy.upcast_ref()]);

        let more = adw::ExpanderRow::builder().title(tr("More Options")).build();
        let separate = adw::SwitchRow::builder().title(tr("One Archive for Each Item")).build();
        let mut volumes = vec![tr("Do Not Split")];
        volumes.extend(VOLUMES.iter().map(|size| match size / MB {
            4095 => tr("4 GB (USB sticks with FAT32)"),
            700 => tr("700 MB (CD)"),
            25 => tr("25 MB (e-mail)"),
            size => format!("{size} MB"),
        }));
        volumes.push(tr("Other Size"));
        let volume = combo(&tr("Split into Parts"), &volumes);
        let volume_size = adw::SpinRow::with_range(1.0, 1_000_000.0, 1.0);
        volume_size.set_title(&tr("Size of a Part in MB"));
        volume_size.set_value(100.0);
        let method = combo(&tr("Method"), &[]);
        let mut sizes = vec![tr("Automatic")];
        sizes.extend(DICTIONARIES.iter().map(|size| format!("{} MB", size / MB)));
        let dictionary = combo(&tr("Dictionary"), &sizes);
        let solid = adw::SwitchRow::builder()
            .title(tr("Solid"))
            .subtitle(tr("Smaller, but extracting a single file takes longer"))
            .active(true)
            .build();
        let cores = glib::num_processors();
        let threads = adw::SpinRow::with_range(1.0, f64::from(cores), 1.0);
        threads.set_title(&tr("Processor Threads"));
        threads.set_value(f64::from(cores));
        let exclude =
            adw::EntryRow::builder().title(tr("Leave Out, for Example *.tmp, node_modules")).build();
        for row in [
            separate.upcast_ref::<gtk::Widget>(),
            volume.upcast_ref(),
            volume_size.upcast_ref(),
            method.upcast_ref(),
            dictionary.upcast_ref(),
            solid.upcast_ref(),
            threads.upcast_ref(),
            exclude.upcast_ref(),
        ] {
            more.add_row(row);
        }
        let deep = group(None, &[more.upcast_ref()]);

        let page = adw::PreferencesPage::new();
        for group in [&what, &how, &password_group, &deep] {
            page.add(group);
        }
        let view = adw::ToolbarView::builder().content(&page).build();
        view.add_top_bar(&header);
        let dialog = adw::Dialog::builder()
            .title(tr("Compress"))
            .content_width(500)
            .content_height(590)
            .child(&view)
            .default_widget(&create)
            .build();

        let folder =
            sources.first().and_then(|path| path.parent()).map_or_else(glib::home_dir, Path::to_owned);
        let compress = Rc::new(Compress {
            dialog,
            settings: settings.clone(),
            sources: RefCell::default(),
            folder: RefCell::new(folder),
            named: Cell::new(false),
            replace: Cell::new(false),
            counting: Cell::new(0),
            items,
            item_rows: RefCell::default(),
            name,
            suffix,
            location,
            format,
            level,
            level_row: level_row.upcast(),
            password_group,
            password,
            hide_names,
            legacy,
            separate,
            volume,
            volume_size,
            method,
            dictionary,
            solid,
            threads,
            exclude,
            create,
        });
        compress.connect(&cancel, &add_files, &add_folder);
        let index = Format::ALL.iter().position(|format| *format == settings.format()).unwrap_or(0);
        compress.format.set_selected(index as u32);
        let index = Level::ALL.iter().position(|level| *level == settings.level()).unwrap_or(2);
        compress.level.set_value(index as f64);
        compress.format_changed();
        compress.show_folder();
        compress.add(sources);
        compress.dialog.set_focus(Some(&compress.name));
        compress
    }

    fn connect(self: &Rc<Self>, cancel: &gtk::Button, add_files: &gtk::Button, add_folder: &gtk::Button) {
        let this = self;
        cancel.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                this.dialog.close();
            }
        ));
        add_files.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |button| {
                let window = button.root().and_downcast::<gtk::Window>();
                spawn(async move { this.add(choose_files(window.as_ref(), &tr("Add Files"), None).await) });
            }
        ));
        add_folder.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |button| {
                let window = button.root().and_downcast::<gtk::Window>();
                spawn(async move {
                    this.add(
                        choose_folder(window.as_ref(), &tr("Add Folder"), None).await.into_iter().collect(),
                    );
                });
            }
        ));
        this.location.connect_activated(glib::clone!(
            #[weak]
            this,
            move |row| {
                let window = row.root().and_downcast::<gtk::Window>();
                spawn(async move {
                    let current = this.folder.borrow().clone();
                    if let Some(folder) =
                        choose_folder(window.as_ref(), &tr("Location"), Some(&current)).await
                    {
                        this.folder.replace(folder);
                        this.show_folder();
                        this.validate();
                    }
                });
            }
        ));
        this.name.connect_changed(glib::clone!(
            #[weak]
            this,
            move |row| {
                if row.is_focus() || row.focus_child().is_some() {
                    this.named.set(true);
                }
                this.validate();
            }
        ));
        this.format.connect_selected_notify(glib::clone!(
            #[weak]
            this,
            move |_| this.format_changed()
        ));
        this.password.connect_changed(glib::clone!(
            #[weak]
            this,
            move |_| this.update_visibility()
        ));
        for row in [&this.volume, &this.method] {
            row.connect_selected_notify(glib::clone!(
                #[weak]
                this,
                move |_| {
                    this.update_visibility();
                    this.validate();
                }
            ));
        }
        this.separate.connect_active_notify(glib::clone!(
            #[weak]
            this,
            move |_| {
                this.update_visibility();
                this.validate();
            }
        ));
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        drop.connect_drop(glib::clone!(
            #[weak]
            this,
            #[upgrade_or]
            false,
            move |_, value, _, _| {
                this.add(dropped_files(value));
                true
            }
        ));
        this.dialog.add_controller(drop);
    }

    fn format(&self) -> Format {
        Format::ALL.get(self.format.selected() as usize).copied().unwrap_or_default()
    }

    fn level(&self) -> Level {
        Level::ALL.get(self.level.value().round() as usize).copied().unwrap_or_default()
    }

    fn method(&self) -> Option<&'static str> {
        // The first choice is “Automatic”.
        self.format().methods().get((self.method.selected() as usize).checked_sub(1)?).copied()
    }

    fn format_changed(&self) {
        let format = self.format();
        self.format.set_subtitle(&format_hint(format));
        self.suffix.set_text(&format!(".{}", format.extension()));
        let mut methods = vec![tr("Automatic")];
        methods.extend(format.methods().iter().map(|method| (*method).to_owned()));
        let methods: Vec<&str> = methods.iter().map(String::as_str).collect();
        self.method.set_model(Some(&gtk::StringList::new(&methods)));
        self.update_visibility();
        self.validate();
    }

    /// Only show what has an effect.
    fn update_visibility(&self) {
        let format = self.format();
        let encrypted = !self.password.text().is_empty();
        self.level_row.set_sensitive(format.supports_levels());
        self.password_group.set_visible(format.supports_password());
        self.hide_names.set_visible(encrypted && format == Format::SevenZip);
        self.legacy.set_visible(encrypted && format == Format::Zip);
        self.method.set_visible(!format.methods().is_empty());
        let lzma = self.method().is_none_or(|method| method.starts_with("LZMA"));
        self.dictionary.set_visible(format == Format::SevenZip && lzma);
        self.solid.set_visible(format == Format::SevenZip);
        self.volume_size.set_visible(self.volume.selected() as usize == VOLUMES.len() + 1);
        self.separate.set_visible(self.sources.borrow().len() > 1);
        let separate = self.is_separate();
        self.name.set_visible(!separate);
    }

    fn is_separate(&self) -> bool {
        self.separate.is_active() && self.sources.borrow().len() > 1
    }

    fn show_folder(&self) {
        self.location.set_subtitle(&folder_name(&self.folder.borrow()));
        self.location.set_tooltip_text(Some(&self.folder.borrow().to_string_lossy()));
    }

    fn add(self: &Rc<Self>, paths: Vec<PathBuf>) {
        if self.sources.borrow().is_empty()
            && let Some(folder) = paths.first().and_then(|path| path.parent())
        {
            self.folder.replace(folder.to_owned());
            self.show_folder();
        }
        for path in paths {
            if !self.sources.borrow().contains(&path) {
                self.sources.borrow_mut().push(path);
            }
        }
        self.show_items();
    }

    fn show_items(self: &Rc<Self>) {
        for row in self.item_rows.take() {
            self.items.remove(&row);
        }
        let sources = self.sources.borrow().clone();
        for path in &sources {
            let row =
                adw::ActionRow::builder().title(file_name(path)).use_markup(false).title_lines(1).build();
            let icon = if path.is_dir() { "folder-symbolic" } else { "text-x-generic-symbolic" };
            row.add_prefix(&gtk::Image::from_icon_name(icon));
            let remove = icon_button("list-remove-symbolic", &tr("Leave This Out"));
            remove.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                #[strong]
                path,
                move |_| {
                    this.sources.borrow_mut().retain(|other| *other != path);
                    this.show_items();
                }
            ));
            row.add_suffix(&remove);
            self.items.add_row(&row);
            self.item_rows.borrow_mut().push(row.upcast());
        }
        self.items.set_enable_expansion(!sources.is_empty());
        let title = match sources.as_slice() {
            [] => tr("Nothing Selected"),
            [one] => file_name(one),
            many => trn("{n} Item", "{n} Items", many.len() as u64, &[]),
        };
        self.items.set_use_markup(false);
        self.items.set_title(&title);
        let hint = if sources.is_empty() {
            tr("Add files or drop them here")
        } else {
            tr("Calculating the size…")
        };
        self.items.set_subtitle(&hint);
        if !self.named.get() {
            self.name.set_text(&default_name(&sources));
        }
        self.update_visibility();
        self.validate();
        self.count(sources);
    }

    /// Fill in the size once it is known.
    fn count(self: &Rc<Self>, sources: Vec<PathBuf>) {
        let number = self.counting.get().wrapping_add(1);
        self.counting.set(number);
        if sources.is_empty() {
            return;
        }
        spawn(glib::clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let Some((files, bytes)) = blocking(move || measure(&sources)).await else { return };
                if this.counting.get() == number {
                    let text = trn("{n} file, {size}", "{n} files, {size}", files, &[("size", &size(bytes))]);
                    this.items.set_subtitle(&text);
                }
            }
        ));
    }

    /// The final path, unless the name is not usable.
    fn output(&self) -> Option<PathBuf> {
        let name = self.name.text();
        let name = name.trim();
        let extension = self.format().extension();
        let name = name.strip_suffix(&format!(".{extension}")).unwrap_or(name);
        if matches!(name, "" | "." | "..") || name.contains('/') {
            return None;
        }
        Some(self.folder.borrow().join(format!("{name}.{extension}")))
    }

    fn validate(&self) {
        let output = self.output();
        let separate = self.is_separate();
        let split = self.volume.selected() != 0;
        let exists = !separate
            && output.as_ref().is_some_and(|path| {
                let first = if split { part_path(path, 1) } else { path.clone() };
                first.symlink_metadata().is_ok()
            });
        self.replace.set(exists);
        self.create.set_sensitive((separate || output.is_some()) && !self.sources.borrow().is_empty());
        self.create.set_label(&if exists { tr("Replace") } else { tr("Create") });
        self.name.set_title(&if exists { tr("Name (exists already)") } else { tr("Name") });
        for (class, on) in [("destructive-action", exists), ("suggested-action", !exists)] {
            if on { self.create.add_css_class(class) } else { self.create.remove_css_class(class) }
        }
        for (class, on) in [("warning", exists), ("error", output.is_none() && self.named.get())] {
            if on { self.name.add_css_class(class) } else { self.name.remove_css_class(class) }
        }
    }

    fn options(&self) -> CreateOptions {
        let format = self.format();
        let password = Some(self.password.text().to_string())
            .filter(|password| format.supports_password() && !password.is_empty());
        let volume_size = match self.volume.selected() as usize {
            0 => None,
            choice => Some(VOLUMES.get(choice - 1).copied().unwrap_or(self.volume_size.value() as u64 * MB)),
        };
        let threads = self.threads.value() as u32;
        let excluded = self.exclude.text();
        CreateOptions {
            format,
            level: self.level(),
            encrypt_names: password.is_some() && format == Format::SevenZip && self.hide_names.is_active(),
            legacy_encryption: format == Format::Zip && self.legacy.is_active(),
            password,
            volume_size,
            method: self.method().map(str::to_owned),
            dictionary: (self.dictionary.is_visible())
                .then(|| DICTIONARIES.get((self.dictionary.selected() as usize).checked_sub(1)?).copied())
                .flatten(),
            // The usual setting depends on the level, so only the other one is passed on.
            solid: (format == Format::SevenZip && !self.solid.is_active()).then_some(false),
            threads: if threads == glib::num_processors() { 0 } else { threads },
            exclude: excluded
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    fn jobs(&self) -> Vec<CreateJob> {
        let options = self.options();
        self.settings.set_format(options.format);
        self.settings.set_level(options.level);
        let sources = self.sources.borrow().clone();
        if self.is_separate() {
            let folder = self.folder.borrow().clone();
            let extension = options.format.extension();
            // Names are chosen now, so two sources with one name must not get the same.
            let mut taken: Vec<PathBuf> = Vec::new();
            return sources
                .into_iter()
                .map(|source| {
                    let name = default_name(std::slice::from_ref(&source));
                    let mut output = free_path(&folder, &name, extension);
                    let mut number = 2;
                    while taken.contains(&output) {
                        output = free_path(&folder, &format!("{name} ({number})"), extension);
                        number += 1;
                    }
                    taken.push(output.clone());
                    CreateJob { sources: vec![source], output, overwrite: false, options: options.clone() }
                })
                .collect();
        }
        let Some(output) = self.output() else { return Vec::new() };
        vec![CreateJob { sources, overwrite: self.replace.get(), output, options }]
    }
}

/// Number and size of all files, links not followed.
fn measure(sources: &[PathBuf]) -> (u64, u64) {
    let mut stack = sources.to_vec();
    let (mut files, mut bytes) = (0, 0);
    while let Some(path) = stack.pop() {
        let Ok(data) = path.symlink_metadata() else { continue };
        if data.is_dir() {
            stack.extend(path.read_dir().into_iter().flatten().flatten().map(|entry| entry.path()));
        } else {
            files += 1;
            bytes += data.len();
        }
    }
    (files, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("photos.old");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(default_name(std::slice::from_ref(&folder)), "photos.old");
        assert_eq!(default_name(&["/x/report.pdf".into()]), "report");
        assert_eq!(default_name(&["/x/.config".into()]), ".config");
        assert_eq!(default_name(&["/x/a".into(), "/x/b".into()]), "x");
        assert_eq!(free_path(dir.path(), "a", "zip"), dir.path().join("a.zip"));
        std::fs::write(dir.path().join("a.zip"), "").unwrap();
        assert_eq!(free_path(dir.path(), "a", "zip"), dir.path().join("a (2).zip"));
        std::fs::write(folder.join("x"), "123").unwrap();
        assert_eq!(measure(&[dir.path().to_owned()]), (2, 3));
    }
}
