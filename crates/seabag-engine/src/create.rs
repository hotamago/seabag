//! Create new archives.

use std::{
    collections::HashMap,
    fs::File,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::{
    collect::Collector,
    deflate,
    indexed::cores,
    output::OutputFile,
    proto::{CreateJob, CreateOptions, EntryKind, ErrorKind, Format, Level, WarningKind},
    session::{JobError, JobResult, Session},
    sevenzip::{
        Library, Output,
        streams::lock,
        update::{self, Item, NewItem, Setting, Settings, UpdateHandler},
    },
    stream::{decode::Filter, reader::Header, writer::TarWriter},
    zip,
};

/// Returns the new archive, or its first volume.
pub fn run(session: &Session, job: &CreateJob) -> JobResult<PathBuf> {
    let folder = parent(&job.output);
    if !job.overwrite && job.options.volume_size.is_none() && job.output.symlink_metadata().is_ok() {
        return Err(JobError::new(ErrorKind::Exists, format!("{} exists", job.output.display())));
    }
    let collector = Collector { session, exclude: &job.options.exclude, output: &job.output };
    let items = collector.collect(&job.sources, "")?;
    session.set_total(Some(items.iter().map(|item| item.size).sum()));
    let output = OutputFile::create(folder, job.options.volume_size).map_err(JobError::at(folder))?;
    let output = Arc::new(Mutex::new(output));
    match job.options.format {
        Format::Zip if ordinary_zip(&job.options) => {
            let threads = if job.options.threads == 0 { cores() } else { job.options.threads as usize };
            zip::write(
                session,
                &items,
                SharedOutput(output.clone()),
                deflate::level(job.options.level),
                threads,
            )?;
            count(session, items.iter());
        }
        Format::Zip | Format::SevenZip => {
            let items: Vec<Item> = items.into_iter().map(Item::New).collect();
            with_7zip(session, &job.options, &items, output.clone())?;
            count(
                session,
                items.iter().filter_map(|item| match item {
                    Item::New(item) => Some(item),
                    _ => None,
                }),
            );
        }
        format => {
            let shared = SharedOutput(output.clone());
            let threads = job.options.threads;
            let mut writer =
                TarWriter::new(Box::new(shared), tar_filter(format), job.options.level, threads)?;
            add_to_tar(session, &mut writer, &items)?;
            writer.finish()?;
        }
    }
    session.check()?;
    let output =
        Arc::into_inner(output).ok_or_else(|| JobError::new(ErrorKind::Other, "the output is in use"))?;
    let output = output.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(output.commit(&job.output, job.overwrite)?)
}

/// The zip of every day, which `zip.rs` writes many times faster than 7-Zip.
fn ordinary_zip(options: &CreateOptions) -> bool {
    let encrypted = options.password.as_ref().is_some_and(|password| !password.is_empty());
    // The highest level is for the last few percent, which only the encoder of 7-Zip finds.
    let thorough = options.level == Level::Maximum;
    !encrypted && !thorough && options.method.as_deref().is_none_or(|method| method == "Deflate")
}

pub fn parent(path: &Path) -> &Path {
    path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

fn count<'a>(session: &Session, items: impl Iterator<Item = &'a NewItem>) {
    for item in items {
        let counter = if item.kind == EntryKind::Folder { &session.folders } else { &session.files };
        counter.fetch_add(1, Ordering::Relaxed);
        session.bytes.fetch_add(item.size, Ordering::Relaxed);
    }
}

/// The output for a writer that wants to own it.
pub struct SharedOutput(pub Arc<Mutex<OutputFile>>);

impl io::Write for SharedOutput {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        lock(&self.0).write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl io::Seek for SharedOutput {
    fn seek(&mut self, position: io::SeekFrom) -> io::Result<u64> {
        lock(&self.0).seek(position)
    }
}

pub fn tar_filter(format: Format) -> Option<Filter> {
    match format {
        Format::TarGz => Some(Filter::Gzip),
        Format::TarXz => Some(Filter::Xz),
        Format::TarZst => Some(Filter::Zstd),
        Format::TarBz2 => Some(Filter::Bzip2),
        Format::TarLz4 => Some(Filter::Lz4),
        Format::Tar | Format::Zip | Format::SevenZip => None,
    }
}

fn with_7zip(
    session: &Session,
    options: &CreateOptions,
    items: &[Item],
    output: Arc<Mutex<OutputFile>>,
) -> JobResult<()> {
    let library = Library::get()?;
    let format = library.format(options.format.extension()).ok_or_else(|| {
        JobError::new(ErrorKind::Unsupported, format!("7-Zip cannot write {}", options.format.extension()))
    })?;
    let settings = settings(options);
    let handler = Progress { session, extra: AtomicU64::new(0) };
    let output: Arc<Mutex<dyn Output>> = output;
    update::write(library, format, None, items, &settings, output, &handler)?;
    Ok(())
}

pub fn compression_level(level: Level) -> u32 {
    match level {
        Level::Store => 0,
        Level::Fast => 1,
        Level::Normal => 5,
        Level::High => 7,
        Level::Maximum => 9,
    }
}

fn settings(options: &CreateOptions) -> Settings<'_> {
    let zip = options.format == Format::Zip;
    let mut values = vec![("x", Setting::Number(compression_level(options.level)))];
    if let Some(method) = options.method.clone().filter(|_| options.level != Level::Store) {
        values.push((if zip { "m" } else { "0" }, Setting::Text(method)));
    }
    if let Some(dictionary) = options.dictionary.filter(|_| options.level != Level::Store) {
        values.push(("d", Setting::Text(format!("{dictionary}b"))));
    }
    if options.threads > 0 {
        values.push(("mt", Setting::Number(options.threads)));
    }
    let password = options.password.as_deref().filter(|password| !password.is_empty());
    if zip {
        // Names that are not ASCII are marked as UTF-8 instead of being stored in a code page.
        values.push(("cu", Setting::Flag(true)));
        if password.is_some() {
            let method = if options.legacy_encryption { "ZipCrypto" } else { "AES256" };
            values.push(("em", Setting::Text(method.into())));
        }
    } else {
        if let Some(solid) = options.solid {
            values.push(("s", Setting::Flag(solid)));
        }
        if password.is_some() && options.encrypt_names {
            values.push(("he", Setting::Flag(true)));
        }
    }
    Settings { values, password }
}

/// Reports the progress of 7-Zip.
pub struct Progress<'a> {
    pub session: &'a Session,
    /// Bytes 7-Zip counts in addition to the new files, when it copies entries.
    pub extra: AtomicU64,
}

impl UpdateHandler for Progress<'_> {
    fn progress(&self, done: u64) -> bool {
        self.session.progress(done)
    }

    fn total(&self, total: u64) {
        self.extra.store(total, Ordering::Relaxed);
        self.session.set_total(Some(total));
    }

    fn begin(&self, path: &str) {
        self.session.set_current(path);
    }

    fn unreadable(&self, path: &str, error: &io::Error) {
        self.session.warn(WarningKind::Failed, path, error);
    }
}

/// Append files to a tar. Files that are hard links of each other are stored once.
pub fn add_to_tar(session: &Session, writer: &mut TarWriter, items: &[NewItem]) -> JobResult<()> {
    let mut linked: HashMap<(u64, u64), &str> = HashMap::new();
    let mut done = 0;
    for item in items {
        session.check()?;
        session.set_current(&item.path);
        let mut header = Header {
            path: item.path.clone().into_bytes(),
            kind: item.kind,
            size: None,
            mode: item.mode,
            modified: Some(item.modified),
            link: (item.kind == EntryKind::Symlink).then(|| item.link.clone()),
            encrypted: false,
        };
        if item.kind != EntryKind::File {
            writer.header(&header)?;
            count(session, std::iter::once(item));
            continue;
        }
        let opened = File::open(&item.file).and_then(|file| Ok((file.metadata()?, file)));
        let (data, mut file) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                session.warn(WarningKind::Failed, &item.path, error);
                continue;
            }
        };
        if data.nlink() > 1 {
            if let Some(first) = linked.get(&(data.dev(), data.ino())) {
                header.kind = EntryKind::Hardlink;
                header.link = Some(first.as_bytes().to_vec());
                writer.header(&header)?;
                count(session, std::iter::once(item));
                continue;
            }
            linked.insert((data.dev(), data.ino()), &item.path);
        }
        header.size = Some(data.len());
        writer.header(&header)?;
        writer.content(&mut file, data.len(), &mut |bytes| {
            done += bytes;
            if session.progress(done) { Ok(()) } else { Err(io::ErrorKind::Interrupted.into()) }
        })?;
        count(session, std::iter::once(item));
    }
    Ok(())
}
