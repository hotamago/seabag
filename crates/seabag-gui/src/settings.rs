//! Typed access to the preferences.

use gtk::{gio, prelude::*};
use seabag_engine::proto::{Format, Level};

use crate::{APP_ID, tree::Column};

#[derive(Clone)]
pub struct Settings(pub gio::Settings);

const LEVELS: [(&str, Level); 5] = [
    ("store", Level::Store),
    ("fast", Level::Fast),
    ("normal", Level::Normal),
    ("high", Level::High),
    ("maximum", Level::Maximum),
];

impl Settings {
    pub fn new() -> Settings {
        Settings(gio::Settings::new(APP_ID))
    }

    /// Extract right away instead of showing the content when an archive is opened from the file manager.
    pub fn extract_on_open(&self) -> bool {
        self.0.boolean("extract-on-open")
    }

    pub fn show_result(&self) -> bool {
        self.0.boolean("show-result")
    }

    pub fn delete_after_extract(&self) -> bool {
        self.0.boolean("delete-after-extract")
    }

    pub fn format(&self) -> Format {
        Format::from_extension(&self.0.string("format")).unwrap_or_default()
    }

    pub fn set_format(&self, format: Format) {
        self.set("format", format.extension());
    }

    pub fn level(&self) -> Level {
        let name = self.0.string("level");
        LEVELS.iter().find(|(label, _)| *label == name).map(|(_, level)| *level).unwrap_or_default()
    }

    pub fn set_level(&self, level: Level) {
        if let Some((name, _)) = LEVELS.iter().find(|(_, other)| *other == level) {
            self.set("level", name);
        }
    }

    pub fn sort(&self) -> (Column, bool) {
        let column = match self.0.string("sort-column").as_str() {
            "size" => Column::Size,
            "modified" => Column::Modified,
            _ => Column::Name,
        };
        (column, self.0.boolean("sort-descending"))
    }

    pub fn set_sort(&self, column: Column, descending: bool) {
        let name = match column {
            Column::Name => "name",
            Column::Size => "size",
            Column::Modified => "modified",
        };
        self.set("sort-column", name);
        let _ = self.0.set_boolean("sort-descending", descending);
    }

    /// A read-only configuration is not worth an error: the choice is just not remembered.
    fn set(&self, key: &str, value: &str) {
        let _ = self.0.set_string(key, value);
    }
}
