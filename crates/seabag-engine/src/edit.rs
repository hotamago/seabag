//! Change an existing archive: add, delete, rename.

use std::{
    collections::HashSet,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicU64},
};

use crate::{
    collect::Collector,
    create::{Progress, SharedOutput, add_to_tar, compression_level, parent},
    indexed::{Indexed, State},
    names::{Clean, NameDecoder, clean},
    open::Reader,
    output::OutputFile,
    proto::{Change, EditJob, EntryKind, ErrorKind},
    select::contains,
    session::{JobError, JobResult, Session},
    sevenzip::{
        Library, Output,
        update::{self, Item, NewItem, Setting, Settings},
    },
    stream::{Stream, reader::Header, writer::TarWriter},
};

pub fn run(session: &Session, job: &EditJob) -> JobResult<PathBuf> {
    let reader = Reader::open(session, &job.archive)?;
    let path = reader.location().path.clone();
    let folder = parent(&path);
    let edit = Edit::new(session, &job.changes, &path)?;
    let output = OutputFile::create(folder, None).map_err(JobError::at(folder))?;
    let output = Arc::new(Mutex::new(output));
    match reader {
        Reader::Indexed(mut archive) => {
            if !archive.info().editable {
                return Err(cannot_change(&archive.info().format));
            }
            archive.settle_password(session)?;
            edit_indexed(session, job, &archive, edit, output.clone())?;
        }
        Reader::Stream(stream) => {
            if !stream.is_tar() || stream.location.parts.count() != 1 {
                return Err(cannot_change("this kind of"));
            }
            edit_tar(session, job, &stream, &edit, output.clone())?;
        }
    }
    session.check()?;
    let output =
        Arc::into_inner(output).ok_or_else(|| JobError::new(ErrorKind::Other, "the output is in use"))?;
    let output = output.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    let permissions = fs::metadata(&path).map_err(JobError::at(&path))?.permissions();
    let result = output.commit(&path, true)?;
    // The new file has the permissions of a new file; the user may have chosen others.
    let _ = fs::set_permissions(&result, permissions);
    Ok(result)
}

fn cannot_change(format: &str) -> JobError {
    JobError::new(ErrorKind::Unsupported, format!("{format} archives cannot be changed"))
}

/// The changes, ready to be applied to one entry after the other.
struct Edit {
    steps: Vec<Step>,
    added: Vec<NewItem>,
}

enum Step {
    Delete(HashSet<String>),
    Rename { from: String, to: String },
}

impl Edit {
    fn new(session: &Session, changes: &[Change], archive: &std::path::Path) -> JobResult<Edit> {
        let mut edit = Edit { steps: Vec::new(), added: Vec::new() };
        for change in changes {
            match change {
                Change::Add { sources, into } => {
                    let into = if into.is_empty() { String::new() } else { valid(into)? };
                    let collector = Collector { session, exclude: &[], output: archive };
                    let items = collector.collect(sources, &into)?;
                    // A new file replaces the old one. Folders are merged.
                    let files = items.iter().filter(|item| item.kind != EntryKind::Folder);
                    edit.step(Step::Delete(files.map(|item| item.path.clone()).collect()));
                    edit.added.extend(items);
                }
                Change::Delete { paths } => {
                    edit.step(Step::Delete(
                        paths.iter().map(|path| path.trim_matches('/').to_owned()).collect(),
                    ));
                }
                Change::Rename { from, to } => {
                    edit.step(Step::Rename { from: from.trim_matches('/').to_owned(), to: valid(to)? });
                }
                Change::NewFolder { path } => {
                    let modified = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
                    edit.added.push(NewItem {
                        path: valid(path)?,
                        kind: EntryKind::Folder,
                        file: PathBuf::new(),
                        link: Vec::new(),
                        size: 0,
                        mode: 0o040_755,
                        modified: modified.map_or(0, |time| time.as_nanos() as i128),
                    });
                }
            }
        }
        Ok(edit)
    }

    /// Changes also apply to what was added before them.
    fn step(&mut self, step: Step) {
        self.added = std::mem::take(&mut self.added)
            .into_iter()
            .filter_map(|item| Some(NewItem { path: step.apply(&item.path)?, ..item }))
            .collect();
        self.steps.push(step);
    }

    /// New path of an entry, `None` when it is deleted.
    fn map(&self, path: &str) -> Option<String> {
        self.steps.iter().try_fold(path.to_owned(), |path, step| step.apply(&path))
    }
}

impl Step {
    fn apply(&self, path: &str) -> Option<String> {
        match self {
            Step::Delete(paths) => (!contains(paths, path)).then(|| path.to_owned()),
            Step::Rename { from, to } => Some(match path.strip_prefix(from.as_str()) {
                Some("") => to.clone(),
                Some(rest) if rest.starts_with('/') => format!("{to}{rest}"),
                _ => path.to_owned(),
            }),
        }
    }
}

fn valid(path: &str) -> JobResult<String> {
    match clean(path, false) {
        Clean::Path { path, changed: false } => Ok(path),
        _ => Err(JobError::new(ErrorKind::Other, format!("“{path}” is not a valid name"))),
    }
}

/// Names in the new archive.
#[derive(Default)]
struct Names {
    taken: HashSet<String>,
    /// Those of them that an entry got by a change.
    changed: HashSet<String>,
}

impl Names {
    /// An entry that stays as it is. Duplicates that were there before are not our business.
    fn keep(&mut self, path: &str, kind: EntryKind) -> JobResult<()> {
        if kind != EntryKind::Folder && self.changed.contains(path) {
            return Err(exists(path));
        }
        self.taken.insert(path.to_owned());
        Ok(())
    }

    /// A new name. Returns false for a folder that is there already.
    fn claim(&mut self, path: &str, kind: EntryKind) -> JobResult<bool> {
        if self.taken.insert(path.to_owned()) {
            self.changed.insert(path.to_owned());
            return Ok(true);
        }
        if kind == EntryKind::Folder { Ok(false) } else { Err(exists(path)) }
    }
}

fn exists(path: &str) -> JobError {
    JobError::new(ErrorKind::Exists, format!("“{path}” exists already"))
}

fn edit_indexed(
    session: &Session,
    job: &EditJob,
    archive: &Indexed,
    edit: Edit,
    output: Arc<Mutex<OutputFile>>,
) -> JobResult<()> {
    let info = archive.info();
    let zip = info.format == "zip";
    let mut taken = Names::default();
    let mut items = Vec::with_capacity(archive.items.len() + edit.added.len());
    for item in &archive.items {
        let index = item.index;
        if item.state == State::Unsafe {
            items.push(Item::Keep { index });
            continue;
        }
        let Some(path) = edit.map(&item.entry.path) else { continue };
        if path == item.entry.path {
            taken.keep(&path, item.entry.kind)?;
            items.push(Item::Keep { index });
            continue;
        }
        taken.claim(&path, item.entry.kind)?;
        items.push(Item::Rename { index, path });
    }
    for item in edit.added {
        if taken.claim(&item.path, item.kind)? {
            items.push(Item::New(item));
        }
    }
    let mut values = vec![("x", Setting::Number(compression_level(job.level)))];
    if zip {
        values.push(("cu", Setting::Flag(true)));
        if archive.password.is_some() {
            values.push(("em", Setting::Text("AES256".into())));
        }
    } else if info.names_encrypted {
        values.push(("he", Setting::Flag(true)));
    }
    let settings = Settings { values, password: archive.password.as_deref() };
    let handler = Progress { session, extra: AtomicU64::new(0) };
    let output: Arc<Mutex<dyn Output>> = output;
    update::write(
        Library::get()?,
        archive.format(),
        Some(archive.archive()),
        &items,
        &settings,
        output,
        &handler,
    )?;
    Ok(())
}

fn edit_tar(
    session: &Session,
    job: &EditJob,
    stream: &Stream,
    edit: &Edit,
    output: Arc<Mutex<OutputFile>>,
) -> JobResult<()> {
    let consumed = Arc::new(AtomicU64::new(0));
    session.set_total(Some(stream.location.parts.len()));
    let mut reader = stream.reader(consumed.clone())?;
    let mut writer = TarWriter::new(Box::new(SharedOutput(output)), stream.filter(), job.level, 0)?;
    let mut names = NameDecoder::new(job.archive.encoding.as_deref());
    let mut taken = Names::default();
    while let Some(header) = reader.next()? {
        if !session.progress(consumed.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(JobError::cancelled());
        }
        let name = names.decode(&header.path);
        let size = header.size.unwrap_or(0);
        let path = match clean(&name, false) {
            Clean::Path { path, .. } => path,
            Clean::Nothing | Clean::Unsafe => {
                writer.header(&header)?;
                writer.copy(&mut reader, size)?;
                continue;
            }
        };
        session.set_current(&path);
        let Some(new) = edit.map(&path) else { continue };
        // Targets of hard links are names of entries, so they move along.
        let link = match (&header.link, header.kind) {
            (Some(target), EntryKind::Hardlink) => match clean(&names.decode(target), false) {
                Clean::Path { path, .. } => match edit.map(&path) {
                    Some(target) => Some(target.into_bytes()),
                    None => {
                        return Err(JobError::new(
                            ErrorKind::Other,
                            format!("“{new}” is a hard link to an entry that would be deleted"),
                        ));
                    }
                },
                _ => Some(target.clone()),
            },
            (link, _) => link.clone(),
        };
        let changed = new != path || link != header.link;
        if changed {
            taken.claim(&new, header.kind)?;
        } else {
            taken.keep(&new, header.kind)?;
        }
        let path = if changed { new.into_bytes() } else { header.path.clone() };
        writer.header(&Header { path, link, ..header })?;
        writer.copy(&mut reader, size)?;
    }
    let mut added = Vec::new();
    for item in &edit.added {
        if taken.claim(&item.path, item.kind)? {
            added.push(item.clone());
        }
    }
    add_to_tar(session, &mut writer, &added)?;
    Ok(writer.finish()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_apply_in_order() {
        let session = Session::new(Box::new(|_| ()), crossbeam_channel::never());
        let changes = [
            Change::NewFolder { path: "new".into() },
            Change::Rename { from: "a".into(), to: "b/c".into() },
            Change::Delete { paths: vec!["b/c/x/".into()] },
            Change::Rename { from: "new".into(), to: "renamed".into() },
        ];
        let edit = Edit::new(&session, &changes, "x.zip".as_ref()).unwrap();
        assert_eq!(edit.map("a/y").as_deref(), Some("b/c/y"));
        assert_eq!(edit.map("a/x/z"), None);
        assert_eq!(edit.map("ab").as_deref(), Some("ab"));
        assert_eq!(edit.added[0].path, "renamed");
        assert!(Edit::new(&session, &[Change::NewFolder { path: "../x".into() }], "x.zip".as_ref()).is_err());
    }
}
