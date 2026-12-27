//! The content of the open archive: a path bar and a list of the current folder, or what a search found.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gio, glib};
use seabag_engine::proto::EntryKind;

use crate::{
    settings::Settings,
    text::{date, size, tr},
    tree::{Column, Id, ROOT, Tree},
    widgets::set_class,
};

type Callback<T> = RefCell<Option<Box<dyn Fn(T)>>>;

/// Makes the content for a drag of the selection.
type DragSource = Box<dyn Fn() -> Option<gtk::gdk::ContentProvider>>;

pub struct ContentList {
    pub root: gtk::Box,
    pub view: gtk::ColumnView,
    pub tree: RefCell<Tree>,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    path: gtk::Box,
    path_scroll: gtk::ScrolledWindow,
    empty: gtk::Stack,
    folder: Cell<Id>,
    search: RefCell<String>,
    settings: Settings,
    /// A file was activated.
    pub on_open: Callback<Id>,
    /// The selection or the folder changed.
    pub on_change: Callback<()>,
    /// Right click at this place of the view.
    pub on_menu: Callback<(f64, f64)>,
    /// Drag source for a row.
    pub on_drag: RefCell<Option<DragSource>>,
}

fn id_of(item: &glib::Object) -> Option<Id> {
    item.downcast_ref::<glib::BoxedAnyObject>()
        .and_then(|object| object.try_borrow::<Id>().ok().map(|id| *id))
}

impl ContentList {
    pub fn new(settings: &Settings) -> Rc<ContentList> {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));
        let view = gtk::ColumnView::builder()
            .model(&selection)
            .enable_rubberband(true)
            .css_classes(["seabag-list"])
            .build();
        let scroll = gtk::ScrolledWindow::builder().child(&view).vexpand(true).build();
        let nothing = adw::StatusPage::builder()
            .icon_name("edit-find-symbolic")
            .title(tr("Nothing Found"))
            .css_classes(["compact"])
            .build();
        let hollow = adw::StatusPage::builder()
            .icon_name("folder-symbolic")
            .title(tr("Empty Folder"))
            .css_classes(["compact"])
            .build();
        let empty = gtk::Stack::new();
        empty.add_named(&scroll, Some("list"));
        empty.add_named(&nothing, Some("nothing"));
        empty.add_named(&hollow, Some("hollow"));
        let path = gtk::Box::builder().spacing(2).build();
        let path_scroll = gtk::ScrolledWindow::builder()
            .child(&path)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .css_classes(["seabag-path"])
            .build();
        let root = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
        root.append(&path_scroll);
        root.append(&empty);
        let list = Rc::new(ContentList {
            root,
            view,
            tree: RefCell::default(),
            store,
            selection,
            path,
            path_scroll,
            empty,
            folder: Cell::new(ROOT),
            search: RefCell::default(),
            settings: settings.clone(),
            on_open: RefCell::default(),
            on_change: RefCell::default(),
            on_menu: RefCell::default(),
            on_drag: RefCell::default(),
        });
        list.add_columns();
        list.connect();
        list
    }

    fn add_columns(self: &Rc<Self>) {
        let (sorted, descending) = self.settings.sort();
        for (column, title) in
            [(Column::Name, tr("Name")), (Column::Size, tr("Size")), (Column::Modified, tr("Modified"))]
        {
            let factory = gtk::SignalListItemFactory::new();
            factory.connect_setup(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, item| {
                    if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                        item.set_child(Some(&if column == Column::Name {
                            this.name_cell(item)
                        } else {
                            value_cell()
                        }));
                    }
                }
            ));
            factory.connect_bind(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, item| {
                    if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                        this.bind(item, column);
                    }
                }
            ));
            // Sorting happens in `refresh`: folders stay on top in both directions, which a sorter cannot do.
            let sorter = gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal);
            let view_column = gtk::ColumnViewColumn::builder()
                .title(title)
                .factory(&factory)
                .sorter(&sorter)
                .expand(column == Column::Name)
                .resizable(column != Column::Name)
                .build();
            match column {
                Column::Name => {}
                Column::Size => view_column.set_fixed_width(110),
                Column::Modified => view_column.set_fixed_width(170),
            }
            self.view.append_column(&view_column);
            if column == sorted {
                let direction = if descending { gtk::SortType::Descending } else { gtk::SortType::Ascending };
                self.view.sort_by_column(Some(&view_column), direction);
            }
        }
    }

    fn connect(self: &Rc<Self>) {
        self.view.connect_activate(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, position| {
                if let Some(id) = this.store.item(position).as_ref().and_then(id_of) {
                    this.activate(id);
                }
            }
        ));
        self.selection.connect_selection_changed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _| this.changed()
        ));
        if let Some(sorter) = self.view.sorter() {
            sorter.connect_changed(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| {
                    let (column, descending) = this.sort();
                    this.settings.set_sort(column, descending);
                    this.refresh();
                }
            ));
        }
        // Right click on the empty part of the list is about the folder.
        let click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, x, y| {
                this.selection.unselect_all();
                call(&this.on_menu, (x, y));
            }
        ));
        self.view.add_controller(click);
    }

    fn sort(&self) -> (Column, bool) {
        let sorter = self.view.sorter().and_downcast::<gtk::ColumnViewSorter>();
        let Some(sorter) = sorter else { return Default::default() };
        let position = self
            .view
            .columns()
            .iter::<gtk::ColumnViewColumn>()
            .position(|column| column.ok() == sorter.primary_sort_column());
        let column = match position {
            Some(1) => Column::Size,
            Some(2) => Column::Modified,
            _ => Column::Name,
        };
        (column, sorter.primary_sort_order() == gtk::SortType::Descending)
    }

    fn name_cell(self: &Rc<Self>, item: &gtk::ListItem) -> gtk::Widget {
        let icon = gtk::Image::builder().pixel_size(24).build();
        let name = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).build();
        let place = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Start)
            .css_classes(["caption", "dimmed"])
            .build();
        let lock = gtk::Image::builder()
            .icon_name("changes-prevent-symbolic")
            .tooltip_text(tr("Encrypted"))
            .css_classes(["dimmed"])
            .build();
        let names =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
        names.append(&name);
        names.append(&place);
        let cell = gtk::Box::builder().spacing(10).build();
        cell.append(&icon);
        cell.append(&names);
        cell.append(&lock);

        let click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            item,
            #[weak]
            cell,
            move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                this.select_if_needed(item.position());
                let point = cell.compute_point(&this.view, &gtk::graphene::Point::new(x as f32, y as f32));
                if let Some(point) = point {
                    call(&this.on_menu, (f64::from(point.x()), f64::from(point.y())));
                }
            }
        ));
        cell.add_controller(click);

        let drag = gtk::DragSource::builder().actions(gtk::gdk::DragAction::COPY).build();
        drag.connect_prepare(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            item,
            #[upgrade_or]
            None,
            move |_, _, _| {
                this.select_if_needed(item.position());
                this.on_drag.borrow().as_ref().and_then(|drag| drag())
            }
        ));
        drag.connect_drag_begin(glib::clone!(
            #[weak]
            icon,
            move |source, _| source.set_icon(icon.paintable().as_ref(), 0, 0)
        ));
        cell.add_controller(drag);
        cell.upcast()
    }

    fn select_if_needed(&self, position: u32) {
        if !self.selection.is_selected(position) {
            self.selection.select_item(position, true);
        }
    }

    fn bind(&self, item: &gtk::ListItem, column: Column) {
        let Some(id) = item.item().as_ref().and_then(id_of) else { return };
        let tree = self.tree.borrow();
        let node = tree.node(id);
        let folder = tree.is_folder(id);
        if column != Column::Name {
            let Some(label) = item.child().and_downcast::<gtk::Label>() else { return };
            label.set_text(&match column {
                Column::Size if folder || node.entry.size.is_some() => size(node.total),
                Column::Modified => node.entry.modified.map(date).unwrap_or_default(),
                _ => String::new(),
            });
            return;
        }
        let Some(cell) = item.child() else { return };
        let Some(icon) = cell.first_child().and_downcast::<gtk::Image>() else { return };
        let kind = match node.entry.kind {
            EntryKind::Folder => "inode/directory".into(),
            EntryKind::Symlink => "inode/symlink".into(),
            _ => gio::content_type_guess(Some(&node.name), None::<&[u8]>).0,
        };
        icon.set_from_gicon(&gio::content_type_get_icon(&kind));
        let names = icon.next_sibling();
        let name = names.as_ref().and_then(|names| names.first_child()).and_downcast::<gtk::Label>();
        let place = names.as_ref().and_then(|names| names.last_child()).and_downcast::<gtk::Label>();
        if let (Some(name), Some(place)) = (name, place) {
            name.set_text(&node.name);
            name.set_tooltip_text(node.entry.link.as_ref().map(|target| format!("→ {target}")).as_deref());
            let shown = !self.search.borrow().is_empty() && node.parent != ROOT;
            place.set_visible(shown);
            place.set_text(&if shown { tree.path(node.parent) } else { String::new() });
        }
        if let Some(lock) = cell.last_child() {
            lock.set_visible(node.entry.encrypted);
        }
    }

    /// Start with an empty archive.
    pub fn clear(&self) {
        self.tree.replace(Tree::default());
        self.folder.set(ROOT);
        self.search.replace(String::new());
        self.refresh();
    }

    /// Show the tree as it is now.
    pub fn refresh(&self) {
        {
            let tree = self.tree.borrow();
            let search = self.search.borrow();
            let mut ids = if search.is_empty() {
                tree.node(self.folder.get()).children.clone()
            } else {
                tree.search(&search)
            };
            let (column, descending) = self.sort();
            ids.sort_by(|a, b| tree.compare(*a, *b, column, descending));
            let page = match (ids.is_empty(), search.is_empty()) {
                (false, _) => "list",
                (true, false) => "nothing",
                (true, true) => "hollow",
            };
            self.empty.set_visible_child_name(page);
            let items: Vec<_> = ids.into_iter().map(glib::BoxedAnyObject::new).collect();
            self.store.splice(0, self.store.n_items(), &items);
        }
        self.show_path();
        self.changed();
    }

    fn changed(&self) {
        call(&self.on_change, ());
    }

    fn show_path(&self) {
        while let Some(child) = self.path.first_child() {
            self.path.remove(&child);
        }
        let tree = self.tree.borrow();
        let searching = !self.search.borrow().is_empty();
        let folders = tree.ancestry(self.folder.get());
        self.path_scroll.set_visible(!folders.is_empty() && !searching);
        let home = gtk::Image::builder().icon_name("go-home-symbolic").tooltip_text(tr("Top Level")).build();
        let last = folders.last().copied();
        for (index, id) in std::iter::once(ROOT).chain(folders).enumerate() {
            if index > 0 {
                self.path.append(&gtk::Label::builder().label("/").css_classes(["dimmed"]).build());
            }
            let button = gtk::Button::builder().css_classes(["flat"]).build();
            if id == ROOT {
                button.set_child(Some(&home));
            } else {
                button.set_label(&tree.node(id).name);
            }
            set_class(&button, "current", Some(id) == last);
            button.set_action_name(Some("win.go"));
            button.set_action_target_value(Some(&id.to_variant()));
            self.path.append(&button);
        }
        // Keep the end in sight.
        let adjustment = self.path_scroll.hadjustment();
        glib::idle_add_local_once(move || adjustment.set_value(adjustment.upper()));
    }

    fn activate(&self, id: Id) {
        if self.tree.borrow().is_folder(id) {
            self.go(id);
        } else {
            call(&self.on_open, id);
        }
    }

    pub fn go(&self, id: Id) {
        self.search.replace(String::new());
        self.folder.set(id);
        self.refresh();
        self.view.scroll_to(0, None, gtk::ListScrollFlags::NONE, None);
    }

    /// Returns whether there was somewhere to go.
    pub fn go_up(&self) -> bool {
        let folder = self.folder.get();
        if folder == ROOT {
            return false;
        }
        let parent = self.tree.borrow().node(folder).parent;
        self.go(parent);
        // Where one came from.
        let position =
            self.store.iter::<glib::Object>().flatten().position(|item| id_of(&item) == Some(folder));
        if let Some(position) = position {
            self.view.scroll_to(
                position as u32,
                None,
                gtk::ListScrollFlags::SELECT | gtk::ListScrollFlags::FOCUS,
                None,
            );
        }
        true
    }

    pub fn set_search(&self, text: &str) {
        if *self.search.borrow() != text {
            self.search.replace(text.to_owned());
            self.refresh();
        }
    }

    /// From the search to what it found.
    pub fn focus_first(&self) {
        if self.store.n_items() > 0 {
            self.view.scroll_to(0, None, gtk::ListScrollFlags::SELECT | gtk::ListScrollFlags::FOCUS, None);
        }
    }

    /// Path of the folder that is shown.
    pub fn folder_path(&self) -> String {
        self.tree.borrow().path(self.folder.get())
    }

    /// Go to a folder of a tree that was loaded anew.
    pub fn go_to_path(&self, path: &str) {
        let id = self.tree.borrow().find_folder(path).unwrap_or(ROOT);
        if id != self.folder.get() {
            self.go(id);
        }
    }

    pub fn selected(&self) -> Vec<Id> {
        let selected = self.selection.selection();
        let count = selected.size();
        (0..count)
            .filter_map(|at| self.store.item(selected.nth(at as u32)).as_ref().and_then(id_of))
            .collect()
    }

    pub fn selected_paths(&self) -> Vec<String> {
        let tree = self.tree.borrow();
        self.selected().into_iter().map(|id| tree.path(id)).collect()
    }
}

fn value_cell() -> gtk::Widget {
    gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["dimmed", "numeric"])
        .build()
        .upcast()
}

fn call<T>(callback: &Callback<T>, value: T) {
    if let Some(callback) = &*callback.borrow() {
        callback(value);
    }
}
