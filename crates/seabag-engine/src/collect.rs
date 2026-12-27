//! Find the files that go into an archive.

use std::{
    collections::HashSet,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

use crate::{
    names::{matches_glob, numbered},
    proto::{EntryKind, WarningKind},
    session::{JobError, JobResult, Session},
    sevenzip::update::NewItem,
    sink::STAGING_PREFIX,
};

pub struct Collector<'a> {
    pub session: &'a Session,
    pub exclude: &'a [String],
    /// The archive that is being written, which may lie in a folder that goes into it.
    pub output: &'a Path,
}

impl Collector<'_> {
    /// Everything below `sources`, folders before their content. Each source becomes an item in the folder `into` of
    /// the archive. Two sources with the same name are numbered.
    pub fn collect(&self, sources: &[PathBuf], into: &str) -> JobResult<Vec<NewItem>> {
        let mut items = Vec::new();
        let mut names = HashSet::new();
        for source in sources {
            // `.` and `..` have no name of their own.
            let source = match source.file_name() {
                Some(_) => source.clone(),
                None => source.canonicalize().map_err(JobError::at(source))?,
            };
            let data = source.symlink_metadata().map_err(JobError::at(&source))?;
            let name = source.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let mut free = name.clone();
            for number in 2.. {
                if names.insert(free.clone()) {
                    break;
                }
                free = numbered(&name, number, data.is_dir());
            }
            let path = if into.is_empty() { free } else { format!("{}/{free}", into.trim_matches('/')) };
            self.add(&source, path, &data, &mut items)?;
        }
        Ok(items)
    }

    fn add(&self, file: &Path, path: String, data: &fs::Metadata, items: &mut Vec<NewItem>) -> JobResult<()> {
        self.session.check()?;
        let mut item = NewItem {
            path,
            kind: EntryKind::File,
            file: file.to_owned(),
            link: Vec::new(),
            size: 0,
            mode: data.mode(),
            modified: i128::from(data.mtime()) * 1_000_000_000 + i128::from(data.mtime_nsec()),
        };
        let kind = data.file_type();
        if kind.is_symlink() {
            match fs::read_link(file) {
                Ok(target) => {
                    item.kind = EntryKind::Symlink;
                    item.link = target.as_os_str().as_bytes().to_vec();
                    item.size = item.link.len() as u64;
                    items.push(item);
                }
                Err(error) => self.session.warn(WarningKind::Failed, &item.path, error),
            }
        } else if kind.is_dir() {
            item.kind = EntryKind::Folder;
            let folder = item.path.clone();
            items.push(item);
            self.add_children(file, &folder, items)?;
        } else if kind.is_file() {
            item.size = data.len();
            items.push(item);
        } else {
            self.session.warn(
                WarningKind::SpecialFile,
                &item.path,
                "devices, pipes and sockets are left out",
            );
        }
        Ok(())
    }

    fn add_children(&self, folder: &Path, path: &str, items: &mut Vec<NewItem>) -> JobResult<()> {
        let entries = match fs::read_dir(folder).and_then(|entries| entries.collect::<io::Result<Vec<_>>>()) {
            Ok(entries) => entries,
            Err(error) => {
                self.session.warn(WarningKind::Failed, path, error);
                return Ok(());
            }
        };
        let mut entries: Vec<_> =
            entries.into_iter().map(|entry| (entry.file_name(), entry.path())).collect();
        entries.sort();
        for (name, file) in entries {
            let name = name.to_string_lossy();
            let excluded = self.exclude.iter().any(|pattern| matches_glob(pattern, &name));
            if excluded || name.starts_with(STAGING_PREFIX) || file == self.output {
                continue;
            }
            let path = format!("{path}/{name}");
            match file.symlink_metadata() {
                Ok(data) => self.add(&file, path, &data, items)?,
                // Deleted in the meantime.
                Err(error) => self.session.warn(WarningKind::Failed, &path, error),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_with_exclusions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("photos");
        fs::create_dir_all(root.join("sub/node_modules/x")).unwrap();
        fs::create_dir_all(dir.path().join("other/photos")).unwrap();
        for file in ["b.jpg", "a.jpg", "c.tmp", "sub/d.jpg", "me.zip", ".seabag-12345678.001"] {
            fs::write(root.join(file), "x").unwrap();
        }
        std::os::unix::fs::symlink("a.jpg", root.join("link")).unwrap();
        let session = Session::new(Box::new(|_| ()), crossbeam_channel::never());
        let collector = Collector {
            session: &session,
            exclude: &["*.tmp".into(), "node_modules".into()],
            output: &root.join("me.zip"),
        };
        let items = collector.collect(&[root.clone(), dir.path().join("other/photos")], "in/").unwrap();
        let paths: Vec<_> = items.iter().map(|item| item.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "in/photos",
                "in/photos/a.jpg",
                "in/photos/b.jpg",
                "in/photos/link",
                "in/photos/sub",
                "in/photos/sub/d.jpg",
                "in/photos (2)"
            ]
        );
        assert_eq!(items[3].link, b"a.jpg");
    }
}
