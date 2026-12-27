//! Move a finished extraction from its private folder to where the user wants it.

use std::{
    ffi::OsString,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use rustix::{
    fs::{CWD, RenameFlags},
    io::Errno,
};

use crate::{
    names::numbered,
    proto::{Conflict, Layout},
    session::{JobError, JobResult, Session},
};

/// Conflicting names that are sent along with the question.
const SAMPLE: usize = 5;

pub struct Placement<'a> {
    pub session: &'a Session,
    pub staging: &'a Path,
    pub dest: &'a Path,
    /// Name for a folder of the archive's own.
    pub stem: &'a str,
    pub layout: Layout,
    pub conflict: Conflict,
    /// Permissions of a new folder.
    pub folder_mode: u32,
}

impl Placement<'_> {
    /// Returns the one item to show, or the destination when there are several. `None` for an empty archive.
    pub fn run(&self) -> JobResult<Option<PathBuf>> {
        let names = children(self.staging).map_err(JobError::at(self.staging))?;
        let result = match (self.layout, names.as_slice()) {
            (_, []) => {
                fs::remove_dir(self.staging).map_err(JobError::at(self.staging))?;
                return Ok(None);
            }
            (Layout::Smart, [only]) => {
                let folder = self.staging.join(only).symlink_metadata().is_ok_and(|data| data.is_dir());
                rename_free(&self.staging.join(only), self.dest, only, folder)
            }
            (Layout::Smart | Layout::Folder, _) => {
                fs::set_permissions(self.staging, fs::Permissions::from_mode(self.folder_mode))
                    .and_then(|()| rename_free(self.staging, self.dest, self.stem.as_ref(), true))
            }
            (Layout::Direct, names) => return self.merge_all(names).map(Some),
        };
        let output = result.map_err(JobError::at(self.dest))?;
        if self.staging.exists() {
            fs::remove_dir(self.staging).map_err(JobError::at(self.staging))?;
        }
        Ok(Some(output))
    }

    fn merge_all(&self, names: &[OsString]) -> JobResult<PathBuf> {
        let mut conflict = self.conflict;
        if conflict == Conflict::Ask {
            let mut found = Conflicts::default();
            for name in names {
                find_conflicts(&self.staging.join(name), &self.dest.join(name), Path::new(name), &mut found);
            }
            if found.count > 0 {
                conflict = self.session.ask_conflict(found.count, found.sample)?;
            }
        }
        let mut shown = None;
        for name in names {
            let target = self.merge(&self.staging.join(name), &self.dest.join(name), conflict)?;
            shown = shown.or(target);
        }
        crate::sink::discard(self.staging);
        Ok(match (names, shown) {
            ([_], Some(only)) => only,
            _ => self.dest.to_owned(),
        })
    }

    /// Move `from` to `to`, which may exist. Links are never followed on either side.
    fn merge(&self, from: &Path, to: &Path, conflict: Conflict) -> JobResult<Option<PathBuf>> {
        self.session.check()?;
        let moved = match rename_new(from, to) {
            Ok(()) => return Ok(Some(to.to_owned())),
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
            Err(_) if is_folder(from) && is_folder(to) => {
                // A folder of the archive without write permission would not let go of its content.
                let _ = fs::set_permissions(from, fs::Permissions::from_mode(0o700));
                for name in children(from).map_err(JobError::at(from))? {
                    self.merge(&from.join(&name), &to.join(&name), conflict)?;
                }
                return Ok(Some(to.to_owned()));
            }
            Err(_) => match (conflict, to.parent().zip(to.file_name())) {
                (Conflict::Skip | Conflict::Ask, _) | (_, None) => {
                    self.session.skipped.fetch_add(1, Ordering::Relaxed);
                    return Ok(None);
                }
                // A folder is never deleted to make room for a file, so that case keeps both.
                (Conflict::Replace, _) if !is_folder(from) && !is_folder(to) => {
                    fs::rename(from, to).map(|()| to.to_owned())
                }
                (_, Some((parent, name))) => rename_free(from, parent, name, is_folder(from)),
            },
        };
        moved.map(Some).map_err(JobError::at(to))
    }
}

fn children(folder: &Path) -> io::Result<Vec<OsString>> {
    let mut names =
        fs::read_dir(folder)?.map(|entry| Ok(entry?.file_name())).collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn is_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|data| data.is_dir())
}

#[derive(Default)]
struct Conflicts {
    count: u64,
    sample: Vec<String>,
}

fn find_conflicts(from: &Path, to: &Path, shown: &Path, found: &mut Conflicts) {
    if to.symlink_metadata().is_err() {
        return;
    }
    if is_folder(from) && is_folder(to) {
        for name in children(from).unwrap_or_default() {
            find_conflicts(&from.join(&name), &to.join(&name), &shown.join(&name), found);
        }
        return;
    }
    found.count += 1;
    if found.sample.len() < SAMPLE {
        found.sample.push(shown.to_string_lossy().into_owned());
    }
}

/// Rename without replacing anything.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    match rustix::fs::renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        // Some network and FUSE file systems do not know the flag.
        Err(Errno::INVAL | Errno::NOSYS) => {
            if to.symlink_metadata().is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(from, to)
        }
        result => Ok(result?),
    }
}

/// Rename to `name` in `folder`, or to `name (2)` and so on when that is taken.
pub fn rename_free(
    from: &Path,
    folder: &Path,
    name: &std::ffi::OsStr,
    is_folder: bool,
) -> io::Result<PathBuf> {
    let mut to = folder.join(name);
    let mut number = 1;
    loop {
        match rename_new(from, &to) {
            Ok(()) => return Ok(to),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                number += 1;
                to = folder.join(numbered(&name.to_string_lossy(), number, is_folder));
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Event, Reply};

    struct Case {
        dir: tempfile::TempDir,
    }

    impl Case {
        /// `staging` and `dest` get the files that are listed, with their own path as content.
        fn new(staging: &[&str], dest: &[&str]) -> Case {
            let dir = tempfile::tempdir().unwrap();
            for (folder, files) in [("dest/.staging", staging), ("dest", dest)] {
                fs::create_dir_all(dir.path().join(folder)).unwrap();
                for file in files {
                    let path = dir.path().join(folder).join(file);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, folder).unwrap();
                }
            }
            Case { dir }
        }

        fn run(&self, layout: Layout, conflict: Conflict) -> (Option<String>, u64) {
            let (replies, receiver) = crossbeam_channel::unbounded();
            let session = Session::new(
                Box::new(move |event| {
                    if let Event::Conflicts { .. } = event {
                        replies.send(Reply::Conflict { action: Some(Conflict::Replace) }).unwrap();
                    }
                }),
                receiver,
            );
            let dest = self.dir.path().join("dest");
            let placement = Placement {
                session: &session,
                staging: &dest.join(".staging"),
                dest: &dest,
                stem: "archive",
                layout,
                conflict,
                folder_mode: 0o755,
            };
            let output = placement.run().unwrap();
            assert!(!dest.join(".staging").exists());
            let shown = output.map(|path| path.strip_prefix(&dest).unwrap().to_string_lossy().into_owned());
            (shown, session.summary().skipped)
        }

        fn new_content(&self, path: &str) -> bool {
            fs::read_to_string(self.dir.path().join("dest").join(path)).unwrap() == "dest/.staging"
        }
    }

    #[test]
    fn smart_keeps_a_single_item() {
        let case = Case::new(&["app/a", "app/b"], &["app/a"]);
        assert_eq!(case.run(Layout::Smart, Conflict::Ask).0.unwrap(), "app (2)");
        assert!(!case.new_content("app/a") && case.new_content("app (2)/b"));
        let case = Case::new(&["a.txt"], &[]);
        assert_eq!(case.run(Layout::Smart, Conflict::Ask).0.unwrap(), "a.txt");
    }

    #[test]
    fn smart_wraps_several_items() {
        let case = Case::new(&["a", "b/c"], &["archive/x"]);
        assert_eq!(case.run(Layout::Smart, Conflict::Ask).0.unwrap(), "archive (2)");
        assert!(case.new_content("archive (2)/b/c"));
    }

    #[test]
    fn folder_always_wraps() {
        let case = Case::new(&["a"], &[]);
        assert_eq!(case.run(Layout::Folder, Conflict::Ask).0.unwrap(), "archive");
        assert_eq!(Case::new(&[], &[]).run(Layout::Folder, Conflict::Ask).0, None);
    }

    #[test]
    fn direct_merges_with_every_policy() {
        let files = ["d/a", "d/new"];
        let case = Case::new(&files, &["d/a", "d/old"]);
        assert_eq!(case.run(Layout::Direct, Conflict::Skip), (Some("d".into()), 1));
        assert!(!case.new_content("d/a") && case.new_content("d/new") && !case.new_content("d/old"));

        let case = Case::new(&files, &["d/a"]);
        case.run(Layout::Direct, Conflict::Ask);
        assert!(case.new_content("d/a"));

        let case = Case::new(&files, &["d/a"]);
        case.run(Layout::Direct, Conflict::KeepBoth);
        assert!(!case.new_content("d/a") && case.new_content("d/a (2)"));

        // A folder in the way of a file stays.
        let case = Case::new(&["d"], &["d/a"]);
        case.run(Layout::Direct, Conflict::Replace);
        assert!(case.new_content("d (2)") && !case.new_content("d/a"));
    }

    #[test]
    fn direct_does_not_follow_links() {
        let case = Case::new(&["d/a"], &[]);
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), case.dir.path().join("dest/d")).unwrap();
        case.run(Layout::Direct, Conflict::Replace);
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        assert!(case.new_content("d (2)/a"));
    }
}
