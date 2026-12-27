//! The application: one process for all windows, and what the command line asks for.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gio, glib};
use seabag_engine::proto::Format;

use crate::{
    APP_ID, VERSION, checksums, compress,
    flows::{self, Target},
    job::spawn,
    preferences,
    settings::Settings,
    text::tr,
    widgets::show_in_files,
    window::Window,
};

pub struct App {
    pub app: adw::Application,
    pub settings: Settings,
    /// Folders for files that were opened or dragged out of an archive. They live as long as the application.
    temporary: RefCell<Vec<PathBuf>>,
}

pub fn run() -> glib::ExitCode {
    let gtk_app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let state: Rc<RefCell<Option<Rc<App>>>> = Rc::default();
    gtk_app.connect_startup(glib::clone!(
        #[strong]
        state,
        move |gtk_app| {
            let app = Rc::new(App {
                app: gtk_app.clone(),
                settings: Settings::new(),
                temporary: RefCell::default(),
            });
            app.add_actions();
            // Only one process has this name, so what is there was left behind.
            let _ = std::fs::remove_dir_all(cache());
            state.replace(Some(app));
        }
    ));
    gtk_app.connect_command_line(glib::clone!(
        #[strong]
        state,
        move |_, line| {
            let Some(app) = state.borrow().clone() else { return glib::ExitCode::FAILURE };
            let arguments: Vec<_> = line.arguments().into_iter().skip(1).collect();
            app.command(arguments, |argument| line.create_file_for_arg(argument).path())
        }
    ));
    gtk_app.connect_shutdown(move |_| {
        if let Some(app) = state.take() {
            for folder in app.temporary.take() {
                let _ = std::fs::remove_dir_all(folder);
            }
        }
    });
    gtk_app.run()
}

fn cache() -> PathBuf {
    glib::user_cache_dir().join("seabag")
}

/// The installed desktop file.
pub fn desktop_app() -> Option<gio_unix::DesktopAppInfo> {
    gio_unix::DesktopAppInfo::new(&format!("{APP_ID}.desktop"))
}

/// The types in the desktop file, which is the only list of them.
pub fn archive_types() -> Vec<glib::GString> {
    desktop_app().map(|app| app.supported_types()).unwrap_or_default()
}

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

pub fn for_others(kind: &str) -> bool {
    FOR_OTHERS.contains(&kind)
}

fn kind(path: &Path) -> glib::GString {
    gio::content_type_guess(Some(path), None::<&[u8]>).0
}

/// Whether the file type is one that Seabag registers for.
pub fn is_archive(path: &Path) -> bool {
    let kind = kind(path);
    path.is_file()
        && (archive_types().contains(&kind) || path.extension().is_some_and(|extension| extension == "001"))
}

impl App {
    fn command(
        self: &Rc<Self>,
        arguments: Vec<std::ffi::OsString>,
        to_path: impl Fn(&std::ffi::OsStr) -> Option<PathBuf>,
    ) -> glib::ExitCode {
        let mut arguments = arguments.into_iter().peekable();
        let mut action = String::new();
        let mut format = Format::default();
        while let Some(option) = arguments.next_if(|argument| argument.to_string_lossy().starts_with("--")) {
            let option = option.to_string_lossy().into_owned();
            if option == "--" {
                break;
            }
            if option == "--quick-compress" {
                let name = arguments.next().unwrap_or_default();
                let Some(known) = Format::from_extension(&name.to_string_lossy()) else {
                    eprintln!("seabag-gui: unknown format");
                    return glib::ExitCode::FAILURE;
                };
                format = known;
            }
            action = option;
        }
        let files: Vec<PathBuf> = arguments.filter_map(|argument| to_path(&argument)).collect();
        let this = self.clone();
        let extract = |target| self.run(flows::extract(this.clone(), files.clone(), target));
        match action.as_str() {
            "" if files.is_empty() => Window::new(self).present(),
            "" if self.settings.extract_on_open()
                && files.iter().all(|file| is_archive(file) && !for_others(&kind(file))) =>
            {
                extract(Target::Here)
            }
            "" | "--open" => {
                for file in files {
                    let window = Window::new(self);
                    window.present();
                    window.open(file);
                }
            }
            "--extract-here" => extract(Target::Here),
            "--extract-folder" => extract(Target::NewFolder),
            "--extract-to" => extract(Target::Choose),
            "--quick-compress" => self.run(flows::quick_compress(this, files, format)),
            "--compress" => self.run(async move {
                let jobs = compress::ask(None, &this.settings, files).await;
                flows::create(this.clone(), jobs).await;
            }),
            "--test" => self.run(flows::test(this, files)),
            "--checksums" => self.run(checksums::show(None, files)),
            _ => {
                eprintln!("seabag-gui: unknown option {action}");
                return glib::ExitCode::FAILURE;
            }
        }
        glib::ExitCode::SUCCESS
    }

    /// Work without a window that would keep the application running.
    fn run(&self, future: impl Future<Output = ()> + 'static) {
        let hold = self.app.hold();
        spawn(async move {
            future.await;
            drop(hold);
        });
    }

    fn add_actions(self: &Rc<Self>) {
        let action = |name: &str, run: fn(&Rc<App>)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| run(&this)
            ));
            self.app.add_action(&action);
        };
        action("new-window", |app| Window::new(app).present());
        action("quit", |app| {
            for window in app.app.windows() {
                window.close();
            }
        });
        action("preferences", |app| preferences::show(app.parent().as_ref(), &app.settings));
        action("about", |app| about(app.parent().as_ref()));
        action("shortcuts", |app| shortcuts(app.parent().as_ref()));
        let show = gio::SimpleAction::new("show", Some(glib::VariantTy::STRING));
        show.connect_activate(|_, target| {
            if let Some(path) = target.and_then(|target| target.get::<String>()) {
                spawn(show_in_files(path.into()));
            }
        });
        self.app.add_action(&show);
        for (action, keys) in [
            ("app.new-window", &["<Control>n"][..]),
            ("app.quit", &["<Control>q"]),
            ("app.preferences", &["<Control>comma"]),
            ("app.shortcuts", &["<Control>question"]),
            ("window.close", &["<Control>w"]),
            ("win.open", &["<Control>o"]),
            ("win.compress", &["<Control><Shift>n"]),
            ("win.search", &["<Control>f"]),
            ("win.extract", &["<Control>e"]),
            ("win.extract-to", &["<Control><Shift>e"]),
            ("win.test", &["<Control>t"]),
            ("win.properties", &["<Alt>Return"]),
            ("win.up", &["<Alt>Up", "<Alt>Left"]),
            ("win.rename", &["F2"]),
            ("win.delete", &["Delete"]),
            ("win.new-folder", &["<Control><Shift>f"]),
        ] {
            self.app.set_accels_for_action(action, keys);
        }
    }

    fn parent(&self) -> Option<gtk::Widget> {
        self.app.active_window().map(Cast::upcast)
    }

    pub fn notify(&self, title: &str, body: &str, result: &std::path::Path) {
        let note = gio::Notification::new(title);
        if !body.is_empty() {
            note.set_body(Some(body));
        }
        let target = result.to_string_lossy().to_variant();
        note.set_default_action_and_target_value("app.show", Some(&target));
        note.add_button_with_target_value(&tr("Show in Files"), "app.show", Some(&target));
        self.app.send_notification(None, &note);
    }

    /// A new folder that is removed when the application ends.
    pub fn temporary_folder(&self) -> std::io::Result<PathBuf> {
        let number = self.temporary.borrow().len();
        let folder = cache().join(format!("{}-{number}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        self.temporary.borrow_mut().push(folder.clone());
        Ok(folder)
    }
}

fn about(parent: Option<&gtk::Widget>) {
    let dialog = adw::AboutDialog::builder()
        .application_icon(APP_ID)
        .application_name("Seabag")
        .version(VERSION)
        .developer_name("hotamago")
        .website("https://github.com/hotamago/seabag")
        .issue_url("https://github.com/hotamago/seabag/issues")
        .license_type(gtk::License::MitX11)
        .copyright("© 2026 hotamago")
        .build();
    dialog.add_acknowledgement_section(
        Some(&tr("Archive formats by")),
        &[
            "7-Zip https://www.7-zip.org",
            "libarchive https://libarchive.org",
            "zlib-rs https://github.com/trifectatechfoundation/zlib-rs",
        ],
    );
    dialog.present(parent);
}

fn shortcuts(parent: Option<&gtk::Widget>) {
    let dialog = adw::ShortcutsDialog::new();
    let sections = [
        (
            tr("Archive"),
            vec![
                (tr("Open"), "win.open"),
                (tr("Compress Files"), "win.compress"),
                (tr("Extract"), "win.extract"),
                (tr("Extract to Another Folder"), "win.extract-to"),
                (tr("Test"), "win.test"),
                (tr("Properties"), "win.properties"),
            ],
        ),
        (
            tr("Content"),
            vec![
                (tr("Search"), "win.search"),
                (tr("Go Up"), "win.up"),
                (tr("Rename"), "win.rename"),
                (tr("Delete"), "win.delete"),
                (tr("New Folder"), "win.new-folder"),
            ],
        ),
        (
            tr("Application"),
            vec![
                (tr("New Window"), "app.new-window"),
                (tr("Close Window"), "window.close"),
                (tr("Preferences"), "app.preferences"),
                (tr("Quit"), "app.quit"),
            ],
        ),
    ];
    for (title, items) in sections {
        let section = adw::ShortcutsSection::new(Some(&title));
        for (title, action) in items {
            section.add(adw::ShortcutsItem::from_action(&title, action));
        }
        dialog.add(section);
    }
    dialog.present(parent);
}
