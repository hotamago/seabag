//! Which menu items Seabag offers for a selection. Pure, so it can be tested without GLib.

/// The one list of types that Seabag opens.
const DESKTOP_FILE: &str = include_str!("../../../data/io.github.hotamago.Seabag.desktop");

/// Longest name in a label before it is shortened.
const NAME_MAX: usize = 40;

/// A selected file, as far as the menu cares.
#[derive(Debug)]
pub struct File {
    pub name: String,
    pub mime: String,
    pub folder: bool,
}

/// A menu item. `option` is the argument for `seabag-gui`; an item with `children` opens a submenu instead.
#[derive(Debug)]
pub struct Item {
    pub id: &'static str,
    pub label: String,
    pub option: &'static str,
    pub children: Vec<Item>,
}

impl File {
    fn is_archive(&self) -> bool {
        // The first part of a split archive has no type of its own.
        !self.folder && (self.name.ends_with(".001") || archive_types().any(|mime| mime == self.mime))
    }
}

fn archive_types() -> impl Iterator<Item = &'static str> {
    let types = DESKTOP_FILE.lines().find_map(|line| line.strip_prefix("MimeType="));
    types.unwrap_or_default().split(';').filter(|mime| !mime.is_empty())
}

/// The items for a selection: what is wanted most on the first level, the rest in a submenu. `parent` is the name of
/// the folder the files are in, `tr` translates.
pub fn items(files: &[File], parent: &str, tr: impl Fn(&str) -> String) -> Vec<Item> {
    if files.is_empty() {
        return Vec::new();
    }
    let compress = |id, extension: &str, option| {
        let name = format!("{}.{extension}", shorten(archive_name(files, parent)));
        leaf(id, tr("Compress to “{}”").replace("{}", &name), option)
    };
    let archives = files.iter().all(File::is_archive);
    let first;
    let mut more = Vec::new();
    if archives {
        first = leaf("Seabag::extract-here", tr("Extract Here"), "--extract-here");
        more.push(leaf("Seabag::open", tr("Show Content"), "--open"));
        more.push(leaf("Seabag::extract-folder", tr("Extract to New Folder"), "--extract-folder"));
        more.push(leaf("Seabag::extract-to", tr("Extract To…"), "--extract-to"));
        more.push(leaf("Seabag::test", tr("Test"), "--test"));
    } else {
        first = compress("Seabag::quick-compress-zip", "zip", "--quick-compress zip");
        more.push(compress("Seabag::quick-compress-7z", "7z", "--quick-compress 7z"));
    }
    more.push(leaf("Seabag::compress", tr("Compress…"), "--compress"));
    if files.iter().all(|file| !file.folder) {
        more.push(leaf("Seabag::checksums", tr("Checksums…"), "--checksums"));
    }
    vec![first, Item { id: "Seabag::menu", label: "Seabag".into(), option: "", children: more }]
}

fn leaf(id: &'static str, label: String, option: &'static str) -> Item {
    Item { id, label, option, children: Vec::new() }
}

/// The name for a new archive.
fn archive_name<'a>(files: &'a [File], parent: &'a str) -> &'a str {
    match files {
        [file] if file.folder => &file.name,
        [file] => {
            std::path::Path::new(&file.name).file_stem().and_then(|stem| stem.to_str()).unwrap_or(&file.name)
        }
        _ => parent,
    }
}

/// Shorten a name in the middle, keeping both ends.
fn shorten(name: &str) -> String {
    let count = name.chars().count();
    if count <= NAME_MAX {
        return name.to_owned();
    }
    let head: String = name.chars().take(NAME_MAX / 2).collect();
    let tail: String = name.chars().skip(count - (NAME_MAX - NAME_MAX / 2 - 1)).collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, mime: &str) -> File {
        File { name: name.into(), mime: mime.into(), folder: mime == "inode/directory" }
    }

    /// The labels of the first level and the options of the submenu.
    fn menu(files: &[File]) -> (Vec<String>, String) {
        let items = items(files, "Downloads", str::to_owned);
        let options = items[1].children.iter().map(|item| item.option.trim_start_matches("--"));
        let options = options.collect::<Vec<_>>().join(", ");
        (items.into_iter().map(|item| item.label).collect(), options)
    }

    #[test]
    fn archives() {
        for files in [
            vec![file("photos.zip", "application/zip")],
            vec![
                file("backup.7z.001", "application/octet-stream"),
                file("b.tar.zst", "application/x-zstd-compressed-tar"),
            ],
        ] {
            let (first, more) = menu(&files);
            assert_eq!(first, ["Extract Here", "Seabag"]);
            assert_eq!(more, "open, extract-folder, extract-to, test, compress, checksums");
        }
    }

    #[test]
    fn other_files() {
        let (first, more) = menu(&[file("Documents.old", "inode/directory")]);
        assert_eq!(first, ["Compress to “Documents.old.zip”", "Seabag"]);
        assert_eq!(more, "quick-compress 7z, compress");
        let (first, more) = menu(&[file("notes.txt", "text/plain")]);
        assert_eq!(first[0], "Compress to “notes.zip”");
        assert_eq!(more, "quick-compress 7z, compress, checksums");
        let (first, _) = menu(&[file("a.zip", "application/zip"), file("notes.txt", "text/plain")]);
        assert_eq!(first[0], "Compress to “Downloads.zip”");
    }

    #[test]
    fn long_names_are_shortened_in_the_middle() {
        let (first, _) = menu(&[file(&format!("{}-{}", "a".repeat(30), "b".repeat(30)), "text/plain")]);
        assert_eq!(first[0], format!("Compress to “{}…{}.zip”", "a".repeat(20), "b".repeat(19)));
    }
}
