//! The main window: welcome, loading, the content of an archive, or what went wrong with it.

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use seabag_engine::{
    names::Charset,
    proto::{ArchiveInfo, Change, EditJob, Event, ExtractJob, Job, Layout, Selection, Source},
};

use crate::{
    APP_ID,
    app::{App, archive_types, is_archive},
    checksums, compress,
    drag::Provider,
    flows,
    job::{Failure, Finished, Slot, Task, spawn},
    list::ContentList,
    progress::Panel,
    questions,
    report::{self, Problems},
    text::{date, failure, file_name, folder_name, size, tr, trf, trn},
    tree::Id,
    widgets::{choose_files, choose_folder, dropped_files, group, show_in_files},
};

pub struct Window {
    app: Rc<App>,
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    title: adw::WindowTitle,
    pages: gtk::Stack,
    view: adw::ToolbarView,
    content: Rc<ContentList>,
    bottom: gtk::Stack,
    panel: Rc<Panel>,
    place: gtk::Label,
    places: gtk::MenuButton,
    extract: gtk::Button,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    add_menu: gtk::MenuButton,
    search_button: gtk::ToggleButton,
    problem: adw::StatusPage,
    banner: adw::Banner,
    /// Folder that receives the content; `None` is the folder of the archive.
    dest: RefCell<Option<PathBuf>>,
    archive: RefCell<Option<Archive>>,
    slot: Slot,
    closing: Cell<bool>,
}

struct Archive {
    path: PathBuf,
    info: ArchiveInfo,
    password: Option<String>,
    encoding: Option<String>,
}

impl Archive {
    fn source(&self) -> Source {
        Source { path: self.path.clone(), password: self.password.clone(), encoding: self.encoding.clone() }
    }
}

const CSS: &str = "
.seabag-path { padding: 4px 10px; }
.seabag-path button { padding: 2px 8px; min-height: 26px; font-weight: normal; }
.seabag-path button.current { font-weight: bold; }
.seabag-list > listview > row > cell { padding-top: 6px; padding-bottom: 6px; }
.seabag-list > listview > row > cell:first-child, .seabag-list > header > button:first-child { padding-left: 18px; }
.seabag-extract { padding: 8px 28px; border-radius: 9999px; }
.seabag-bottom { padding: 10px 18px; border-top: 1px solid var(--headerbar-shade-color); }
.seabag-drop { background: alpha(var(--accent-bg-color), 0.12); }
.seabag-destination > button { padding: 4px 12px; }
";

fn load_css() {
    static LOADED: std::sync::Once = std::sync::Once::new();
    LOADED.call_once(|| {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(CSS);
        if let Some(display) = gdk::Display::default() {
            let priority = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION;
            gtk::style_context_add_provider_for_display(&display, &provider, priority);
        }
    });
}

fn main_menu() -> gio::Menu {
    let files = gio::Menu::new();
    files.append(Some(&tr("New Window")), Some("app.new-window"));
    files.append(Some(&tr("Open…")), Some("win.open"));
    files.append(Some(&tr("Compress…")), Some("win.compress"));
    files.append(Some(&tr("Checksums…")), Some("win.checksums"));
    let encodings = gio::Menu::new();
    encodings.append(Some(&tr("Automatic")), Some("win.encoding::"));
    let list = gio::Menu::new();
    for label in Charset::CHOICES {
        list.append(Some(&encoding_name(label)), Some(&format!("win.encoding::{label}")));
    }
    encodings.append_section(None, &list);
    let archive = gio::Menu::new();
    archive.append(Some(&tr("Test")), Some("win.test"));
    archive.append_submenu(Some(&tr("Encoding of the File Names")), &encodings);
    archive.append(Some(&tr("Properties")), Some("win.properties"));
    let app = gio::Menu::new();
    app.append(Some(&tr("Preferences")), Some("app.preferences"));
    app.append(Some(&tr("Keyboard Shortcuts")), Some("app.shortcuts"));
    app.append(Some(&tr("About Seabag")), Some("app.about"));
    let menu = gio::Menu::new();
    for section in [&files, &archive, &app] {
        menu.append_section(None, section);
    }
    menu
}

fn encoding_name(label: &str) -> String {
    let language = match label {
        "shift_jis" | "euc-jp" => tr("Japanese"),
        "gb18030" => tr("Simplified Chinese"),
        "big5" => tr("Traditional Chinese"),
        "euc-kr" => tr("Korean"),
        "windows-1258" => tr("Vietnamese"),
        "windows-874" => tr("Thai"),
        "windows-1251" | "ibm866" | "koi8-r" => tr("Cyrillic"),
        "windows-1250" => tr("Central European"),
        "windows-1256" => tr("Arabic"),
        _ => tr("Western"),
    };
    format!("{language} ({label})")
}

/// `next` is the folder of the archive, which is not listed twice.
fn destination_menu(next: Option<&Path>) -> gio::Menu {
    let menu = gio::Menu::new();
    let known = gio::Menu::new();
    known.append(Some(&tr("Next to the Archive")), Some("win.destination::here"));
    for (label, action, folder) in [
        (tr("Downloads"), "win.destination::downloads", glib::UserDirectory::Downloads),
        (tr("Desktop"), "win.destination::desktop", glib::UserDirectory::Desktop),
    ] {
        if glib::user_special_dir(folder).is_some_and(|folder| Some(folder.as_path()) != next) {
            known.append(Some(&label), Some(action));
        }
    }
    menu.append_section(None, &known);
    let other = gio::Menu::new();
    other.append(Some(&tr("Another Folder…")), Some("win.choose-destination"));
    menu.append_section(None, &other);
    menu
}

fn add_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    menu.append(Some(&tr("Add Files…")), Some("win.add-files"));
    menu.append(Some(&tr("Add Folder…")), Some("win.add-folder"));
    menu.append(Some(&tr("New Folder…")), Some("win.new-folder"));
    menu
}

fn context_menu() -> gio::Menu {
    let open = gio::Menu::new();
    open.append(Some(&tr("Open")), Some("win.open-entry"));
    open.append(Some(&tr("Extract")), Some("win.extract"));
    open.append(Some(&tr("Extract To…")), Some("win.extract-to"));
    let edit = gio::Menu::new();
    edit.append(Some(&tr("Rename…")), Some("win.rename"));
    edit.append(Some(&tr("Delete")), Some("win.delete"));
    edit.append(Some(&tr("New Folder…")), Some("win.new-folder"));
    let copy = gio::Menu::new();
    copy.append(Some(&tr("Copy Path")), Some("win.copy-path"));
    let menu = gio::Menu::new();
    for section in [&open, &edit, &copy] {
        menu.append_section(None, section);
    }
    menu
}

impl Window {
    pub fn new(app: &Rc<App>) -> Rc<Window> {
        load_css();
        let title = adw::WindowTitle::new("Seabag", "");
        let menu = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&main_menu())
            .tooltip_text(tr("Main Menu"))
            .primary(true)
            .build();
        let add_menu = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .menu_model(&add_menu())
            .tooltip_text(tr("Add to the Archive"))
            .build();
        let search_button =
            gtk::ToggleButton::builder().icon_name("edit-find-symbolic").tooltip_text(tr("Search")).build();
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_start(&add_menu);
        header.pack_end(&menu);
        header.pack_end(&search_button);

        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text(tr("Search the Archive"))
            .hexpand(true)
            .search_delay(120)
            .build();
        let clamp = adw::Clamp::builder().maximum_size(480).child(&search_entry).build();
        let search_bar = gtk::SearchBar::builder().child(&clamp).build();
        search_bar.connect_entry(&search_entry);
        search_button
            .bind_property("active", &search_bar, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();

        let content = ContentList::new(&app.settings);
        let banner = adw::Banner::new("");
        let browser = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
        browser.append(&banner);
        browser.append(&content.root);

        let spinner = adw::SpinnerPaintable::new(None::<&gtk::Widget>);
        let loading =
            adw::StatusPage::builder().title(tr("Reading the Archive…")).paintable(&spinner).build();
        spinner.set_widget(Some(&loading));
        let problem = adw::StatusPage::builder().icon_name("dialog-warning-symbolic").build();
        let pages =
            gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).vexpand(true).build();
        pages.add_named(&welcome(), Some("welcome"));
        pages.add_named(&loading, Some("loading"));
        pages.add_named(&browser, Some("content"));
        pages.add_named(&problem, Some("problem"));

        let place = gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::Middle).xalign(0.0).build();
        let place_box = gtk::Box::builder().spacing(8).build();
        place_box.append(&gtk::Image::from_icon_name("folder-symbolic"));
        place_box.append(&place);
        place_box.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
        let destination = gtk::MenuButton::builder()
            .child(&place_box)
            .menu_model(&destination_menu(None))
            .tooltip_text(tr("Where the Files Go"))
            .direction(gtk::ArrowType::Up)
            .css_classes(["flat", "seabag-destination"])
            .build();
        let caption = gtk::Label::builder().label(tr("Extract to")).css_classes(["dimmed"]).build();
        let extract = gtk::Button::builder()
            .label(tr("Extract"))
            .action_name("win.extract")
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action", "seabag-extract"])
            .build();
        let bar = gtk::Box::builder().spacing(6).build();
        bar.append(&caption);
        bar.append(&destination);
        bar.append(&gtk::Box::builder().hexpand(true).build());
        bar.append(&extract);
        let panel = Panel::new();
        let bottom = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .css_classes(["seabag-bottom"])
            .build();
        bottom.add_named(&bar, Some("extract"));
        bottom.add_named(&panel.root, Some("progress"));

        let view = adw::ToolbarView::builder().content(&pages).build();
        view.add_top_bar(&header);
        view.add_top_bar(&search_bar);
        view.add_bottom_bar(&bottom);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&view));
        let window = adw::ApplicationWindow::builder()
            .application(&app.app)
            .title("Seabag")
            .icon_name(APP_ID)
            .width_request(360)
            .height_request(320)
            .content(&toasts)
            .build();
        for (key, property) in [
            ("window-width", "default-width"),
            ("window-height", "default-height"),
            ("window-maximized", "maximized"),
        ] {
            app.settings.0.bind(key, &window, property).build();
        }
        search_bar.set_key_capture_widget(Some(&window));

        let this = Rc::new(Window {
            app: app.clone(),
            window,
            toasts,
            title,
            pages,
            view,
            content,
            bottom,
            panel,
            place,
            places: destination,
            extract,
            search_bar,
            search_entry,
            add_menu,
            search_button,
            problem,
            banner,
            dest: RefCell::default(),
            archive: RefCell::default(),
            slot: Slot::default(),
            closing: Cell::new(false),
        });
        this.connect();
        this.show_page("welcome");
        this
    }

    pub fn present(&self) {
        self.window.present();
    }

    fn parent(&self) -> Option<&gtk::Widget> {
        Some(self.window.upcast_ref())
    }

    fn connect(self: &Rc<Self>) {
        let action = |name: &str, run: fn(&Rc<Window>)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| run(&this)
            ));
            self.window.add_action(&action);
        };
        action("open", |this| spawn(this.clone().choose_archive()));
        action("compress", |this| spawn(this.clone().compress(Vec::new(), true)));
        action("checksums", |this| spawn(this.clone().checksums()));
        action("extract", |this| spawn(this.clone().extract(None)));
        action("extract-to", |this| spawn(this.clone().extract_to()));
        action("choose-destination", |this| spawn(this.clone().choose_destination()));
        action("search", |this| {
            this.search_bar.set_search_mode(true);
            this.search_entry.grab_focus();
        });
        action("up", |this| {
            this.content.go_up();
        });
        action("test", |this| spawn(this.clone().test()));
        action("properties", |this| this.properties());
        action("open-entry", |this| {
            if let [id] = this.content.selected()[..] {
                if this.content.tree.borrow().is_folder(id) {
                    this.content.go(id);
                } else {
                    spawn(this.clone().open_entry(id));
                }
            }
        });
        action("copy-path", |this| {
            this.window.clipboard().set_text(&this.content.selected_paths().join("\n"))
        });
        action("add-files", |this| {
            let this = this.clone();
            spawn(async move {
                let files = choose_files(Some(this.window.upcast_ref()), &tr("Add Files"), None).await;
                this.add(files).await;
            });
        });
        action("add-folder", |this| {
            let this = this.clone();
            spawn(async move {
                let folder = choose_folder(Some(this.window.upcast_ref()), &tr("Add Folder"), None).await;
                this.add(folder.into_iter().collect()).await;
            });
        });
        action("new-folder", |this| spawn(this.clone().new_folder()));
        action("rename", |this| spawn(this.clone().rename()));
        action("delete", |this| spawn(this.clone().delete()));

        let target = |name: &str, kind: &glib::VariantTy, run: fn(&Rc<Window>, &glib::Variant)| {
            let action = gio::SimpleAction::new(name, Some(kind));
            action.connect_activate(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, value| {
                    if let Some(value) = value {
                        run(&this, value);
                    }
                }
            ));
            self.window.add_action(&action);
        };
        target("go", glib::VariantTy::UINT32, |this, id| {
            if let Some(id) = id.get::<Id>() {
                this.content.go(id);
            }
        });
        target("destination", glib::VariantTy::STRING, |this, name| {
            let special = match name.str() {
                Some("downloads") => glib::user_special_dir(glib::UserDirectory::Downloads),
                Some("desktop") => glib::user_special_dir(glib::UserDirectory::Desktop),
                _ => None,
            };
            this.dest.replace(special);
            this.show_destination();
        });
        let encoding =
            gio::SimpleAction::new_stateful("encoding", Some(glib::VariantTy::STRING), &"".to_variant());
        encoding.connect_change_state(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |action, value| {
                let Some(label) = value.and_then(|value| value.str()) else { return };
                action.set_state(&label.to_variant());
                let source = this.archive.borrow().as_ref().map(Archive::source);
                if let Some(mut source) = source {
                    source.encoding = (!label.is_empty()).then(|| label.to_owned());
                    spawn(this.clone().load(source, String::new()));
                }
            }
        ));
        self.window.add_action(&encoding);

        self.search_entry.connect_search_changed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |entry| this.content.set_search(entry.text().trim())
        ));
        self.search_entry.connect_activate(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.content.focus_first()
        ));
        self.search_bar.connect_search_mode_enabled_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |bar| {
                if !bar.is_search_mode() {
                    this.content.set_search("");
                }
            }
        ));
        let content = &self.content;
        content.on_change.replace(Some(Box::new(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |()| this.update()
        ))));
        content.on_open.replace(Some(Box::new(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |id| spawn(this.clone().open_entry(id))
        ))));
        let popover = gtk::PopoverMenu::from_model(Some(&context_menu()));
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
        popover.set_parent(&self.content.view);
        let menu = popover.clone();
        content.on_menu.replace(Some(Box::new(move |(x, y)| {
            menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            menu.popup();
        })));
        content.on_drag.replace(Some(Box::new(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            None,
            move || this.drag()
        ))));

        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        drop.connect_enter(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            gdk::DragAction::empty(),
            move |target, _, _| {
                // Files that come from this archive have nothing to do here.
                let own = target.current_drop().is_some_and(|drop| drop.drag().is_some());
                if own || this.slot.is_busy() {
                    return gdk::DragAction::empty();
                }
                this.pages.add_css_class("seabag-drop");
                gdk::DragAction::COPY
            }
        ));
        drop.connect_leave(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.pages.remove_css_class("seabag-drop")
        ));
        drop.connect_drop(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |_, value, _, _| {
                this.pages.remove_css_class("seabag-drop");
                this.receive(dropped_files(value));
                true
            }
        ));
        self.pages.add_controller(drop);

        self.window.connect_close_request(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                if !this.slot.is_busy() || this.closing.get() {
                    return glib::Propagation::Proceed;
                }
                spawn(this.clone().close_while_busy());
                glib::Propagation::Stop
            }
        ));
        // The window owns this state: every callback above only has a weak reference.
        let owner = RefCell::new(Some(self.clone()));
        self.window.connect_destroy(move |_| {
            popover.unparent();
            if let Some(this) = owner.take() {
                this.content.on_menu.take();
                if let Some(task) = this.slot.get() {
                    task.cancel();
                }
            }
        });
    }

    async fn close_while_busy(self: Rc<Self>) {
        let stop = questions::confirm(
            self.parent(),
            &tr("Cancel the Running Job?"),
            &tr("What is not finished will be removed."),
            &tr("Cancel Job and Close"),
        )
        .await;
        if stop {
            self.closing.set(true);
            self.window.close();
        }
    }

    fn show_page(&self, name: &str) {
        self.pages.set_visible_child_name(name);
        let content = name == "content";
        self.view.set_reveal_bottom_bars(content);
        self.add_menu.set_visible(content);
        self.search_button.set_visible(content);
        if !content {
            self.search_bar.set_search_mode(false);
        }
        self.update();
    }

    fn is_content(&self) -> bool {
        self.pages.visible_child_name().is_some_and(|name| name == "content")
    }

    /// Bring actions and labels in line with the state.
    fn update(&self) {
        let archive = self.archive.borrow();
        let loaded = archive.is_some() && self.is_content();
        let ready = loaded && !self.slot.is_busy();
        let editable = ready && archive.as_ref().is_some_and(|archive| archive.info.editable);
        let selected = self.content.selected().len();
        for (name, enabled) in [
            ("extract", ready),
            ("extract-to", ready),
            ("test", ready),
            ("encoding", ready),
            ("properties", loaded),
            ("search", loaded),
            ("up", loaded),
            ("open-entry", ready && selected == 1),
            ("copy-path", loaded && selected > 0),
            ("add-files", editable),
            ("add-folder", editable),
            ("new-folder", editable),
            ("rename", editable && selected == 1),
            ("delete", editable && selected > 0),
        ] {
            if let Some(action) = self.window.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                action.set_enabled(enabled);
            }
        }
        self.add_menu.set_sensitive(editable);
        self.extract.set_label(&match selected {
            0 => tr("Extract"),
            count => trn("Extract {n} Item", "Extract {n} Items", count as u64, &[]),
        });
        let Some(archive) = &*archive else { return };
        let files = self.content.tree.borrow().files() as u64;
        let bytes = size(archive.info.packed);
        self.title.set_title(&file_name(&archive.path));
        self.window.set_title(Some(&file_name(&archive.path)));
        self.title.set_subtitle(&trn("{n} file, {size}", "{n} files, {size}", files, &[("size", &bytes)]));
    }

    fn destination(&self) -> PathBuf {
        let archive = self.archive.borrow();
        let next = archive.as_ref().and_then(|archive| archive.path.parent()).map(Path::to_owned);
        self.dest.borrow().clone().or(next).unwrap_or_else(glib::home_dir)
    }

    fn show_destination(&self) {
        let folder = self.destination();
        self.place.set_text(&folder_name(&folder));
        self.place.set_tooltip_text(Some(&folder.to_string_lossy()));
        let archive = self.archive.borrow();
        let next = archive.as_ref().and_then(|archive| archive.path.parent());
        self.places.set_menu_model(Some(&destination_menu(next)));
    }

    fn toast(&self, text: &str) -> adw::Toast {
        let toast = adw::Toast::builder().title(text).use_markup(false).timeout(5).build();
        self.toasts.add_toast(toast.clone());
        toast
    }

    /// Files that were dropped: an archive is opened, everything else goes into the archive or becomes one.
    fn receive(self: &Rc<Self>, files: Vec<PathBuf>) {
        let editable = self.archive.borrow().as_ref().is_some_and(|archive| archive.info.editable);
        match files.as_slice() {
            [] => {}
            _ if self.is_content() && editable => spawn(self.clone().add(files)),
            [one] if is_archive(one) => self.open(one.clone()),
            _ => spawn(self.clone().compress(files, false)),
        }
    }

    pub fn open(self: &Rc<Self>, path: PathBuf) {
        if self.slot.is_busy() || (self.archive.borrow().is_some() && self.is_content()) {
            let window = Window::new(&self.app);
            window.present();
            window.open(path);
            return;
        }
        spawn(self.clone().load(Source { path, ..Source::default() }, String::new()));
    }

    async fn choose_archive(self: Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&tr("Archives")));
        for kind in archive_types() {
            filter.add_mime_type(&kind);
        }
        filter.add_pattern("*.001");
        for file in choose_files(Some(self.window.upcast_ref()), &tr("Open Archives"), Some(&filter)).await {
            self.open(file);
        }
    }

    /// Read the archive and go to `folder`.
    async fn load(self: Rc<Self>, source: Source, folder: String) {
        let name = file_name(&source.path);
        self.title.set_title(&name);
        self.title.set_subtitle("");
        self.content.clear();
        self.archive.replace(Some(Archive {
            path: source.path.clone(),
            info: ArchiveInfo::default(),
            password: source.password.clone(),
            encoding: source.encoding.clone(),
        }));
        self.show_destination();
        self.show_page("loading");
        let task = match Task::start(&Job::List { archive: source.clone() }) {
            Ok(task) => Rc::new(task),
            Err(problem) => return self.show_problem(&problem),
        };
        self.slot.set(Some(task.clone()));
        let mut refreshed = std::time::Instant::now();
        let result = task
            .run(
                || self.parent().cloned(),
                &name,
                |event| match event {
                    Event::Opened(info) => {
                        if let Some(archive) = &mut *self.archive.borrow_mut() {
                            archive.info = info.clone();
                        }
                    }
                    Event::Entries { entries } => {
                        for entry in entries {
                            self.content.tree.borrow_mut().add(entry.clone());
                        }
                        if !self.is_content() || refreshed.elapsed().as_millis() > 400 {
                            self.content.refresh();
                            self.show_page("content");
                            refreshed = std::time::Instant::now();
                        }
                    }
                    _ => {}
                },
            )
            .await;
        self.slot.set(None);
        match result {
            Ok(finished) => {
                if let Some(archive) = &mut *self.archive.borrow_mut() {
                    archive.password = finished.password.or(source.password);
                }
                self.banner.set_revealed(!finished.warnings.is_empty());
                if let Some(warning) = finished.warnings.first() {
                    self.banner.set_title(&crate::text::warning(warning));
                }
                self.content.refresh();
                self.content.go_to_path(&folder);
                self.show_page("content");
                self.extract.grab_focus();
            }
            Err(problem) if problem.is_cancelled() => {
                self.archive.replace(None);
                self.title.set_title("Seabag");
                self.title.set_subtitle("");
                self.show_page("welcome");
            }
            Err(problem) => self.show_problem(&problem),
        }
    }

    fn show_problem(self: &Rc<Self>, problem: &Failure) {
        self.problem.set_title(&tr("Cannot Open This File"));
        self.problem.set_description(Some(&glib::markup_escape_text(&failure(problem))));
        self.archive.replace(None);
        self.show_page("problem");
    }

    /// Run a job in the bottom bar.
    async fn run(self: &Rc<Self>, title: &str, job: Job) -> Result<Finished, Failure> {
        let task = Rc::new(Task::start(&job)?);
        self.slot.set(Some(task.clone()));
        self.panel.start(title, task.clone());
        self.update();
        // Most jobs are over before the bar would have changed.
        let bar = glib::timeout_add_local_once(
            std::time::Duration::from_millis(250),
            glib::clone!(
                #[weak(rename_to = this)]
                self,
                move || {
                    if this.slot.is_busy() {
                        this.bottom.set_visible_child_name("progress");
                    }
                }
            ),
        );
        let name = self.archive.borrow().as_ref().map(|archive| file_name(&archive.path)).unwrap_or_default();
        let result = task
            .run(
                || self.parent().cloned(),
                &name,
                |event| {
                    if let Event::Progress(progress) = event {
                        self.panel.show(progress);
                    }
                },
            )
            .await;
        if self.bottom.visible_child_name().is_some_and(|name| name == "extract") {
            // Removing a timer that has fired is an error.
            if glib::MainContext::default().find_source_by_id(&bar).is_some() {
                bar.remove();
            }
        }
        self.slot.set(None);
        self.panel.stop();
        self.bottom.set_visible_child_name("extract");
        self.update();
        if let Ok(Finished { password: Some(password), .. }) = &result
            && let Some(archive) = &mut *self.archive.borrow_mut()
        {
            archive.password = Some(password.clone());
        }
        result
    }

    /// Tell about an error. Returns the result of a job that worked.
    async fn check(&self, heading: &str, result: Result<Finished, Failure>) -> Option<Finished> {
        match result {
            Ok(finished) => {
                if !finished.warnings.is_empty() {
                    let name = self.archive.borrow().as_ref().map(|archive| file_name(&archive.path));
                    let problems = Problems::new(&name.unwrap_or_default(), &finished.warnings);
                    report::show(self.parent(), heading, &[problems]).await;
                }
                Some(finished)
            }
            Err(problem) if problem.is_cancelled() => None,
            Err(problem) => {
                let dialog = adw::AlertDialog::new(Some(heading), Some(&failure(&problem)));
                dialog.add_response("close", &tr("Close"));
                dialog.choose_future(self.parent()).await;
                None
            }
        }
    }

    fn extract_job(&self, dest: PathBuf, ids: &[Id]) -> Option<ExtractJob> {
        let archive = self.archive.borrow();
        let tree = self.content.tree.borrow();
        let selection = (!ids.is_empty()).then(|| {
            let mut parents = ids.iter().map(|id| tree.node(*id).parent);
            let first = parents.next().unwrap_or_default();
            // Items that a search found in different folders keep their paths.
            let base = if parents.all(|parent| parent == first) { tree.path(first) } else { String::new() };
            Selection { paths: ids.iter().map(|id| tree.path(*id)).collect(), base }
        });
        Some(ExtractJob {
            archive: archive.as_ref()?.source(),
            dest,
            layout: if selection.is_some() { Layout::Direct } else { Layout::Smart },
            conflict: Default::default(),
            selection,
            unsafe_links: false,
        })
    }

    async fn extract(self: Rc<Self>, dest: Option<PathBuf>) {
        let dest = dest.unwrap_or_else(|| self.destination());
        let Some(job) = self.extract_job(dest.clone(), &self.content.selected()) else { return };
        let everything = job.selection.is_none();
        let title = trf("Extracting to “{folder}”", &[("folder", &folder_name(&dest))]);
        let result = self.run(&title, Job::Extract(job)).await;
        let Some(finished) = self.check(&tr("Extracted with Problems"), result).await else { return };
        let Some(output) = finished.summary.output else { return };
        if everything && self.app.settings.delete_after_extract() && finished.summary.errors == 0 {
            let path = self.archive.borrow().as_ref().map(|archive| archive.path.clone());
            if let Some(path) = path {
                let _ = gio::File::for_path(path).trash_future(glib::Priority::DEFAULT).await;
            }
        }
        let toast = self.toast(&trf("Extracted to “{folder}”", &[("folder", &folder_name(&dest))]));
        toast.set_button_label(Some(&tr("Show")));
        toast.connect_button_clicked(move |_| spawn(show_in_files(output.clone())));
    }

    async fn extract_to(self: Rc<Self>) {
        let start = self.destination();
        let folder = choose_folder(Some(self.window.upcast_ref()), &tr("Extract To"), Some(&start)).await;
        if folder.is_some() {
            self.extract(folder).await;
        }
    }

    async fn choose_destination(self: Rc<Self>) {
        let start = self.destination();
        let folder = choose_folder(Some(self.window.upcast_ref()), &tr("Extract To"), Some(&start)).await;
        if folder.is_some() {
            self.dest.replace(folder);
            self.show_destination();
        }
    }

    async fn test(self: Rc<Self>) {
        let Some(archive) = self.archive.borrow().as_ref().map(Archive::source) else { return };
        let result = self.run(&tr("Testing"), Job::Test { archive }).await;
        if let Some(finished) = self.check(&tr("The Test Found Problems"), result).await
            && finished.warnings.is_empty()
        {
            self.toast(&tr("No problems found"));
        }
    }

    /// `ask` for files first when the dialog would start empty.
    async fn compress(self: Rc<Self>, sources: Vec<PathBuf>, ask: bool) {
        let sources = if ask && sources.is_empty() {
            choose_files(Some(self.window.upcast_ref()), &tr("Compress Files"), None).await
        } else {
            sources
        };
        let jobs = compress::ask(self.parent(), &self.app.settings, sources).await;
        let created = flows::create(self.app.clone(), jobs).await;
        if let Some(path) = created {
            let toast = self.toast(&trf("“{name}” is ready", &[("name", &file_name(&path))]));
            toast.set_button_label(Some(&tr("Open")));
            let this = Rc::downgrade(&self);
            toast.connect_button_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.open(path.clone());
                }
            });
        }
    }

    async fn checksums(self: Rc<Self>) {
        let files = choose_files(Some(self.window.upcast_ref()), &tr("Checksums"), None).await;
        checksums::show(self.parent(), files).await;
    }

    /// Change the archive and show the result.
    async fn edit(self: &Rc<Self>, title: &str, change: Change) -> bool {
        let Some(source) = self.archive.borrow().as_ref().map(Archive::source) else { return false };
        let job = EditJob { archive: source, changes: vec![change], level: self.app.settings.level() };
        let result = self.run(title, Job::Edit(job)).await;
        if self.check(&tr("The Archive Was Not Changed"), result).await.is_none() {
            return false;
        }
        let Some(source) = self.archive.borrow().as_ref().map(Archive::source) else { return false };
        self.clone().load(source, self.content.folder_path()).await;
        true
    }

    async fn add(self: Rc<Self>, sources: Vec<PathBuf>) {
        if sources.is_empty() || self.slot.is_busy() {
            return;
        }
        let count = sources.len() as u64;
        let into = self.content.folder_path();
        let title = trn("Adding {n} Item", "Adding {n} Items", count, &[]);
        if self.edit(&title, Change::Add { sources, into }).await {
            self.toast(&trn("{n} item added", "{n} items added", count, &[]));
        }
    }

    /// Whether a name in the current folder is taken.
    fn name_check(&self) -> impl Fn(&str) -> Option<String> + 'static {
        let tree = self.content.tree.borrow();
        let folder = tree.find_folder(&self.content.folder_path()).unwrap_or_default();
        let names: Vec<String> =
            tree.node(folder).children.iter().map(|id| tree.node(*id).name.clone()).collect();
        move |name| names.iter().any(|other| other == name).then(|| tr("This name is taken."))
    }

    async fn new_folder(self: Rc<Self>) {
        let check = self.name_check();
        let name = questions::name(self.parent(), &tr("New Folder"), &tr("Create"), "", check).await;
        if let Some(name) = name {
            let path = join(&self.content.folder_path(), &name);
            self.edit(&tr("Creating a Folder"), Change::NewFolder { path }).await;
        }
    }

    async fn rename(self: Rc<Self>) {
        let [from] = &self.content.selected_paths()[..] else { return };
        let (parent, current) = from.rsplit_once('/').unwrap_or(("", from));
        let check = self.name_check();
        let name = questions::name(self.parent(), &tr("Rename"), &tr("Rename"), current, check).await;
        if let Some(name) = name {
            let to = join(parent, &name);
            self.edit(&tr("Renaming"), Change::Rename { from: from.clone(), to }).await;
        }
    }

    async fn delete(self: Rc<Self>) {
        let paths = self.content.selected_paths();
        let count = paths.len() as u64;
        let heading = match &paths[..] {
            [] => return,
            [one] => trf("Delete “{name}”?", &[("name", one.rsplit('/').next().unwrap_or(one))]),
            _ => trn("Delete {n} Item?", "Delete {n} Items?", count, &[]),
        };
        let body = tr("It will be removed from the archive. This cannot be undone.");
        if questions::confirm(self.parent(), &heading, &body, &tr("Delete")).await
            && self.edit(&tr("Deleting"), Change::Delete { paths }).await
        {
            self.toast(&trn("{n} item deleted", "{n} items deleted", count, &[]));
        }
    }

    /// Extract one file to a temporary folder and open it with its application.
    async fn open_entry(self: Rc<Self>, id: Id) {
        if self.slot.is_busy() {
            return;
        }
        let Ok(folder) = self.app.temporary_folder() else { return };
        let Some(job) = self.extract_job(folder.clone(), &[id]) else { return };
        let name = self.content.tree.borrow().node(id).name.clone();
        let result = self.run(&trf("Opening “{name}”", &[("name", &name)]), Job::Extract(job)).await;
        if self.check(&tr("Extracted with Problems"), result).await.is_none() {
            return;
        }
        let path = folder.join(&name);
        if is_archive(&path) {
            let window = Window::new(&self.app);
            window.present();
            window.open(path);
            return;
        }
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        if let Err(error) = launcher.launch_future(Some(&self.window)).await
            && !error.matches(gtk::DialogError::Dismissed)
        {
            self.toast(&trf("No application opens “{name}”", &[("name", &name)]));
        }
    }

    /// The selected entries for another application.
    fn drag(self: &Rc<Self>) -> Option<gdk::ContentProvider> {
        if self.slot.is_busy() || self.content.selected().is_empty() {
            return None;
        }
        let this = Rc::downgrade(self);
        let provider = Provider::new(move || {
            Box::pin(async move {
                let this = this.upgrade()?;
                let folder = this.app.temporary_folder().ok()?;
                let job = this.extract_job(folder.clone(), &this.content.selected())?;
                let result = this.run(&tr("Extracting"), Job::Extract(job)).await;
                this.check(&tr("Extracted with Problems"), result).await?;
                let entries = std::fs::read_dir(folder).ok()?;
                Some(entries.flatten().map(|entry| entry.path()).collect())
            })
        });
        Some(provider.upcast())
    }

    fn properties(&self) {
        let archive = self.archive.borrow();
        let Some(archive) = &*archive else { return };
        let info = &archive.info;
        let row = |title: String, value: String| {
            adw::ActionRow::builder()
                .use_markup(false)
                .title(title)
                .subtitle(value)
                .subtitle_selectable(true)
                .css_classes(["property"])
                .build()
        };
        let tree = self.content.tree.borrow();
        let unpacked = tree.node(crate::tree::ROOT).total;
        let mut rows = vec![
            row(tr("Folder"), self.archive_folder(&archive.path)),
            row(
                tr("Format"),
                match &info.method {
                    Some(method) => format!("{} · {method}", info.format),
                    None => info.format.clone(),
                },
            ),
            row(tr("Files"), tree.files().to_string()),
            row(tr("Size of the Archive"), size(info.packed)),
        ];
        if unpacked > 0 {
            let percent = (info.packed as f64 / unpacked as f64 * 100.0).round();
            rows.push(row(tr("Size of the Content"), size(unpacked)));
            rows.push(row(tr("Ratio"), format!("{percent} %")));
        }
        if let Some(modified) = archive.path.metadata().ok().and_then(|data| data.modified().ok()) {
            let seconds = modified.duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
            rows.push(row(tr("Modified"), date(seconds as i64)));
        }
        if info.encrypted || info.names_encrypted {
            let text = if info.names_encrypted { tr("Content and file names") } else { tr("Content") };
            rows.push(row(tr("Encrypted"), text));
        }
        if info.volumes > 1 {
            rows.push(row(tr("Parts"), info.volumes.to_string()));
        }
        if let Some(encoding) = &info.encoding {
            rows.push(row(tr("Encoding of the File Names"), encoding.clone()));
        }
        if let Some(comment) = info.comment.as_ref().filter(|comment| !comment.trim().is_empty()) {
            rows.push(row(tr("Comment"), comment.trim().to_owned()));
        }
        let rows: Vec<&gtk::Widget> = rows.iter().map(|row| row.upcast_ref()).collect();
        let page = adw::PreferencesPage::new();
        page.add(&group(None, &rows));
        let title = adw::WindowTitle::new(&tr("Properties"), &file_name(&archive.path));
        let view = adw::ToolbarView::builder().content(&page).build();
        view.add_top_bar(&adw::HeaderBar::builder().title_widget(&title).build());
        let dialog = adw::Dialog::builder()
            .title(tr("Properties"))
            .content_width(440)
            .content_height(520)
            .child(&view)
            .build();
        dialog.present(self.parent());
    }

    fn archive_folder(&self, path: &Path) -> String {
        path.parent().unwrap_or(path).to_string_lossy().into_owned()
    }
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
}

fn welcome() -> adw::StatusPage {
    let open = gtk::Button::builder()
        .label(tr("Open an Archive…"))
        .action_name("win.open")
        .css_classes(["pill", "suggested-action"])
        .build();
    let compress = gtk::Button::builder()
        .label(tr("Compress Files…"))
        .action_name("win.compress")
        .css_classes(["pill"])
        .build();
    let buttons = gtk::Box::builder().spacing(12).halign(gtk::Align::Center).homogeneous(true).build();
    buttons.append(&open);
    buttons.append(&compress);
    adw::StatusPage::builder()
        .icon_name(APP_ID)
        .title(tr("Pack and Unpack"))
        .description(tr("Drop an archive to look inside, or any other files to compress them"))
        .child(&buttons)
        .build()
}
