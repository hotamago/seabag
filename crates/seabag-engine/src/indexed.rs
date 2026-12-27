//! Archives that 7-Zip opens: a list of entries that can be read in any order.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Write},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::{
    names::{Clean, NameDecoder, clean, numbered},
    proto::{ArchiveInfo, Entry, EntryKind, ErrorKind, Source, WarningKind},
    select::Selector,
    session::{JobError, JobResult, Session},
    sevenzip::{
        Archive, EntryHandler, Format, Library, Location, OpenError, Outcome, Start, archive, prop,
        streams::lock,
    },
    sink::{Meta, Pool, SMALL_FILE, Sink},
};

/// Compressed size and number of files that one thread takes at a time.
const BATCH_BYTES: u64 = 4 * 1024 * 1024;
const BATCH_FILES: usize = 256;
/// Threads that write small files while one thread decompresses.
const WRITERS: usize = 4;
/// A symbolic link that is stored as the content of an entry is not longer than a path can be.
const LINK_MAX: usize = 4096;
/// Content of at least this size that is this many times larger than the archive needs a confirmation.
const SUSPICIOUS_SIZE: u64 = 1 << 30;
const SUSPICIOUS_RATIO: u64 = 500;

pub struct Indexed {
    library: &'static Library,
    archive: Archive,
    start: Start,
    pub password: Option<String>,
    /// The password opened the list of names, so it is right.
    password_checked: bool,
    pub items: Vec<Item>,
    encoding: Option<String>,
}

pub struct Item {
    pub index: u32,
    pub entry: Entry,
    pub state: State,
    /// Nanoseconds since 1970.
    pub modified: Option<i128>,
    /// Entries of the same block are compressed together.
    block: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Normal,
    Renamed,
    /// The path would leave the destination.
    Unsafe,
}

impl Indexed {
    /// Try the handlers that fit the content and the name. `None` when no handler accepts the file.
    pub fn open(session: &Session, location: &Location, source: &Source) -> JobResult<Option<Indexed>> {
        let library = Library::get()?;
        let mut password = source.password.clone();
        for (format, start) in candidates(library, location)? {
            loop {
                match Archive::open(library, &format, location, password.as_deref(), start) {
                    Ok(archive) => {
                        let hidden = archive.archive_property(prop::ENCRYPTED).as_bool().unwrap_or(false)
                            || archive.flags(prop::ERROR_FLAGS) & archive::error_flag::ENCRYPTED_HEADERS != 0;
                        let mut indexed = Indexed {
                            library,
                            archive,
                            start,
                            password,
                            password_checked: hidden,
                            items: Vec::new(),
                            encoding: None,
                        };
                        indexed.read_items(source.encoding.as_deref());
                        return Ok(Some(indexed));
                    }
                    Err(OpenError::NeedPassword) => password = Some(session.ask_password(false)?),
                    Err(OpenError::WrongPassword) => password = Some(session.ask_password(true)?),
                    Err(OpenError::MissingVolume(name)) => {
                        return Err(JobError::new(ErrorKind::MissingVolume, name));
                    }
                    Err(OpenError::Io(error)) => return Err(JobError::at(&location.path)(error)),
                    Err(OpenError::NotArchive) => break,
                }
            }
        }
        Ok(None)
    }

    pub fn format(&self) -> &Format {
        &self.archive.format
    }

    pub fn archive(&self) -> &Archive {
        &self.archive
    }

    /// RAR needs a codec that is a package of its own.
    pub fn needs_rar_codec(&self) -> bool {
        self.archive.format.name.starts_with("Rar") && !self.library.has_rar_codec()
    }

    fn read_items(&mut self, encoding: Option<&str>) {
        let archive = &self.archive;
        let mut decoder = NameDecoder::new(encoding);
        let raw: Vec<(u32, Vec<u8>)> = (0..archive.len())
            .filter(|&index| {
                // Streams of NTFS files and internal tables of disk images are not files of the user.
                let set = |id| archive.property(index, id).as_bool().unwrap_or(false);
                !set(prop::IS_ALT_STREAM) && !set(prop::IS_AUX)
            })
            .map(|index| (index, archive.property(index, prop::PATH).as_raw_string().unwrap_or_default()))
            .collect();
        for (_, name) in &raw {
            decoder.learn(name);
        }
        // Tar and the Unix file systems may have a backslash in a name, everything else comes from Windows.
        let backslash =
            !matches!(archive.format.name.as_str(), "tar" | "Cpio" | "Ar" | "SquashFS" | "Ext" | "Xar");
        self.items = raw
            .into_iter()
            .filter_map(|(index, name)| {
                let name = if name.is_empty() { self.unnamed(index).into_bytes() } else { name };
                let name = decoder.decode(&name);
                let (path, state) = match clean(&name, backslash) {
                    Clean::Path { path, changed } => {
                        (path, if changed { State::Renamed } else { State::Normal })
                    }
                    Clean::Unsafe => (name, State::Unsafe),
                    Clean::Nothing => return None,
                };
                Some(self.item(index, path, state, &mut decoder))
            })
            .collect();
        self.encoding = decoder.label();
    }

    /// Formats that hold one file often do not know its name.
    fn unnamed(&self, index: u32) -> String {
        let name = self.archive.location.path.file_name().unwrap_or_default().to_string_lossy();
        let stem = crate::names::archive_stem(&name);
        if index == 0 && self.archive.len() == 1 { stem.to_owned() } else { format!("{stem}.{index}") }
    }

    fn item(&self, index: u32, path: String, state: State, decoder: &mut NameDecoder) -> Item {
        let get = |id| self.archive.property(index, id);
        let attributes = get(prop::ATTRIB).as_u32();
        let mode = get(prop::POSIX_ATTRIB)
            .as_u32()
            .or_else(|| attributes.filter(|bits| bits & 0x8000 != 0).map(|bits| bits >> 16))
            .filter(|mode| *mode != 0);
        let modified = get(prop::MTIME).as_time();
        let symbolic = get(prop::SYM_LINK).as_raw_string().filter(|target| !target.is_empty());
        let hard = get(prop::HARD_LINK).as_raw_string().filter(|target| !target.is_empty());
        let folder = get(prop::IS_DIR).as_bool().unwrap_or(false);
        let kind = match mode.map(|mode| mode & 0o170_000) {
            _ if folder => EntryKind::Folder,
            _ if hard.is_some() => EntryKind::Hardlink,
            _ if symbolic.is_some() => EntryKind::Symlink,
            Some(0o120_000) => EntryKind::Symlink,
            Some(0o010_000 | 0o020_000 | 0o060_000 | 0o140_000) => EntryKind::Special,
            _ => EntryKind::File,
        };
        Item {
            index,
            state,
            modified,
            block: get(prop::BLOCK).as_u64(),
            entry: Entry {
                path,
                kind,
                size: get(prop::SIZE).as_u64().filter(|_| kind != EntryKind::Folder),
                packed: get(prop::PACK_SIZE).as_u64().filter(|_| kind != EntryKind::Folder),
                modified: modified.map(|nanos| nanos.div_euclid(1_000_000_000) as i64),
                mode,
                crc: get(prop::CRC).as_u32(),
                method: get(prop::METHOD).as_string().filter(|method| !method.is_empty()),
                encrypted: get(prop::ENCRYPTED).as_bool().unwrap_or(false),
                link: hard.or(symbolic).map(|target| decoder.decode(&target)),
            },
        }
    }

    pub fn info(&self) -> ArchiveInfo {
        let archive = &self.archive;
        let text = |id| archive.archive_property(id).as_string().filter(|text| !text.trim().is_empty());
        let volumes =
            (archive.archive_property(prop::NUM_VOLUMES).as_u32().unwrap_or(1)).max(archive.volumes);
        let cut = archive.location.parts.count() as u32;
        let names_encrypted = self.password_checked;
        ArchiveInfo {
            format: archive.format.name.clone(),
            method: text(prop::METHOD),
            packed: archive.packed,
            unpacked: self.items.iter().try_fold(0_u64, |sum, item| match item.entry.kind {
                EntryKind::File => Some(sum.saturating_add(item.entry.size?)),
                _ => Some(sum),
            }),
            encrypted: names_encrypted || self.items.iter().any(|item| item.entry.encrypted),
            names_encrypted,
            solid: archive.archive_property(prop::SOLID).as_bool().unwrap_or(false),
            volumes: volumes.max(cut),
            comment: text(prop::COMMENT),
            editable: archive.format.updatable
                && matches!(archive.format.name.as_str(), "zip" | "7z" | "tar")
                && volumes.max(cut) == 1
                && self.start == Start::Beginning,
            encoding: self.encoding.clone(),
        }
    }

    pub fn warn_about_headers(&self, session: &Session) {
        let errors = self.archive.flags(prop::ERROR_FLAGS);
        let name = self.archive.location.path.file_name().unwrap_or_default().to_string_lossy();
        if errors & archive::error_flag::UNEXPECTED_END != 0 {
            session.warn(WarningKind::Damaged, &name, "the archive ends too early");
        } else if errors & !archive::error_flag::DATA_AFTER_END != 0 {
            session.warn(WarningKind::Archive, &name, "the headers of the archive are damaged");
        }
    }

    /// Ask until the password decrypts an entry. Wrong ones are found out before anything is written.
    pub fn settle_password(&mut self, session: &Session) -> JobResult<()> {
        if self.password_checked {
            return Ok(());
        }
        let mut first_of_block = HashSet::new();
        let probe = self
            .items
            .iter()
            .filter(|item| item.entry.encrypted && item.entry.kind != EntryKind::Folder)
            .filter(|item| item.block.is_none_or(|block| first_of_block.insert(block)))
            .min_by_key(|item| item.entry.size.unwrap_or(u64::MAX));
        let Some(index) = probe.map(|item| item.index) else { return Ok(()) };
        let mut wrong = false;
        loop {
            let password = match self.password.take() {
                Some(password) => password,
                None => session.ask_password(wrong)?,
            };
            let mut probe = Probe::default();
            self.archive
                .extract(Some(&[index]), true, Some(&password), &mut probe, &|_| !session.is_cancelled())
                .map_err(JobError::from)?;
            if probe.outcome == Some(Outcome::UnsupportedMethod) {
                return Err(self.missing_codec());
            }
            if probe.outcome == Some(Outcome::Ok) {
                self.password = Some(password);
                self.password_checked = true;
                return Ok(());
            }
            wrong = true;
        }
    }

    fn missing_codec(&self) -> JobError {
        let name = &self.archive.format.name;
        let kind = if self.needs_rar_codec() { ErrorKind::MissingCodec } else { ErrorKind::Unsupported };
        JobError::new(kind, format!("the compression method of this {name} archive is not supported"))
    }

    /// Look for signs of a decompression bomb, and for a disk that is too small.
    fn check_size(&self, session: &Session, plan: &Plan, sink: Option<&Sink>) -> JobResult<()> {
        let stored: u64 = plan.jobs.iter().filter_map(|job| self.items[job.item].entry.packed).sum();
        let packed = self.archive.packed;
        // Entries that share their data claim more compressed bytes than there are.
        let overlap = stored > packed.saturating_mul(2);
        if plan.bytes >= SUSPICIOUS_SIZE && (overlap || plan.bytes / packed.max(1) >= SUSPICIOUS_RATIO) {
            session.ask_proceed(packed, plan.bytes)?;
        }
        if let Some(sink) = sink
            && let Ok(disk) = rustix::fs::statvfs(sink.path())
        {
            let free = disk.f_bavail.saturating_mul(disk.f_frsize);
            // Special file systems report zero blocks; that says nothing.
            if disk.f_blocks > 0 && plan.bytes > free {
                let text = format!("{} bytes are needed, {free} are free", plan.bytes);
                return Err(JobError::new(ErrorKind::NoSpace, text));
            }
        }
        Ok(())
    }

    pub fn extract(&mut self, session: &Session, selector: &Selector, sink: &Sink) -> JobResult<()> {
        if self.needs_rar_codec() {
            return Err(self.missing_codec());
        }
        let plan = self.plan(session, selector, sink)?;
        if plan.jobs.is_empty() {
            return Ok(());
        }
        self.settle_password(session)?;
        self.check_size(session, &plan, Some(sink))?;
        self.run(session, &plan, Some(sink))
    }

    /// Read every entry and compare the checksums.
    pub fn test(&mut self, session: &Session) -> JobResult<()> {
        if self.needs_rar_codec() {
            return Err(self.missing_codec());
        }
        self.settle_password(session)?;
        let mut plan = Plan::default();
        for (position, item) in self.items.iter().enumerate() {
            if !matches!(item.entry.kind, EntryKind::Folder) {
                plan.add(position, item, item.entry.path.clone(), Target::File);
            }
        }
        self.check_size(session, &plan, None)?;
        self.run(session, &plan, None)
    }

    /// Decide where every entry goes. Folders and links that need no data are handled right here.
    fn plan(&self, session: &Session, selector: &Selector, sink: &Sink) -> JobResult<Plan> {
        let mut plan = Plan::default();
        let mut taken: HashSet<String> = HashSet::new();
        for (position, item) in self.items.iter().enumerate() {
            let entry = &item.entry;
            let Some(path) = selector.map(&entry.path) else { continue };
            match item.state {
                State::Unsafe => {
                    session.warn(
                        WarningKind::UnsafePath,
                        &entry.path,
                        "the path leads out of the destination",
                    );
                    continue;
                }
                State::Renamed => {
                    session.warn(WarningKind::Renamed, path, "the stored name is not valid here")
                }
                State::Normal => {}
            }
            let meta = item.meta();
            let mut path = path.to_owned();
            match entry.kind {
                EntryKind::Folder => {
                    let result = sink.folder(&path, meta);
                    sink.tolerate(&path, result)?;
                    continue;
                }
                EntryKind::Special => {
                    session.warn(WarningKind::SpecialFile, &path, "devices and pipes are not extracted");
                    continue;
                }
                _ => {}
            }
            if !taken.insert(path.clone()) {
                path = free_name(&taken, &path);
                taken.insert(path.clone());
            }
            match (entry.kind, &entry.link) {
                (EntryKind::Symlink, Some(target)) => sink.symbolic_link(path, target.clone().into_bytes()),
                (EntryKind::Hardlink, Some(target)) => match clean(target, false) {
                    Clean::Path { path: ref first, .. } if let Some(first) = selector.map(first) => {
                        sink.hard_link(path, first.to_owned());
                    }
                    _ => session.warn(WarningKind::UnsafeLink, &path, target),
                },
                (EntryKind::Symlink, None) => plan.add(position, item, path, Target::Link),
                _ => plan.add(position, item, path, Target::File),
            }
        }
        Ok(plan)
    }

    fn run(&mut self, session: &Session, plan: &Plan, sink: Option<&Sink>) -> JobResult<()> {
        session.set_total(Some(plan.bytes));
        let batches = self.batches(plan);
        let threads = self.threads(batches.len());
        let done = AtomicU64::new(0);
        let test = sink.is_none();
        let password = self.password.clone();
        if threads <= 1 {
            let everything = plan.jobs.len() == self.archive.len() as usize;
            let indices: Vec<u32> = plan.jobs.iter().map(|job| self.items[job.item].index).collect();
            let indices = if everything { None } else { Some(indices.as_slice()) };
            let items = &self.items;
            let archive = &mut self.archive;
            let mut read = |pool: Option<&Pool>| {
                let mut writer = Writer::new(session, items, plan, sink, pool, &done);
                archive.extract(indices, test, password.as_deref(), &mut writer, &|_| !session.is_cancelled())
            };
            return Ok(match sink {
                Some(sink) => sink.with_pool(WRITERS, |pool| read(Some(pool))),
                None => read(None),
            }?);
        }
        let parallel = Parallel {
            session,
            library: self.library,
            format: &self.archive.format,
            location: &self.archive.location,
            password: self.password.as_deref(),
            start: self.start,
            items: &self.items,
            plan,
            sink,
            queue: Mutex::new(batches.iter()),
            failure: Mutex::new(None),
            done: &done,
            // LZMA2 can use several threads for one block; together they should not be more than there are cores.
            inner_threads: (cores() / threads).max(1) as u32,
        };
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    if let Err(error) = parallel.work() {
                        lock(&parallel.failure).get_or_insert(error);
                    }
                });
            }
        });
        match lock(&parallel.failure).take() {
            Some(error) => Err(error),
            None => Ok(session.check()?),
        }
    }

    /// Groups of entries that can be read independently of each other.
    fn batches(&self, plan: &Plan) -> Vec<Vec<u32>> {
        let zip = self.archive.format.name == "zip";
        if !zip && self.archive.format.name != "7z" {
            return vec![];
        }
        let mut batches: Vec<Vec<u32>> = Vec::new();
        let mut bytes = 0;
        let mut block = None;
        for item in plan.jobs.iter().map(|job| &self.items[job.item]) {
            let full = match batches.last() {
                None => true,
                Some(batch) if zip => bytes >= BATCH_BYTES || batch.len() >= BATCH_FILES,
                Some(_) => item.block.is_some() && block != item.block,
            };
            if full {
                batches.push(Vec::new());
                bytes = 0;
            }
            if let Some(batch) = batches.last_mut() {
                batch.push(item.index);
            }
            bytes += item.entry.packed.unwrap_or(0);
            block = item.block;
        }
        batches
    }

    fn threads(&self, batches: usize) -> usize {
        let threads = batches.min(cores());
        if self.archive.format.name == "zip" {
            return threads;
        }
        // Every 7z decoder holds a dictionary, which can be gigabytes.
        let dictionary =
            self.items.iter().filter_map(|item| dictionary_size(item.entry.method.as_deref()?)).max();
        let each = dictionary.unwrap_or(1 << 24) + (64 << 20);
        let memory = rustix::system::sysinfo();
        let available = available_memory().unwrap_or(memory.freeram as u64 * u64::from(memory.mem_unit));
        threads.min((available / 2 / each).max(1) as usize)
    }
}

impl Item {
    fn meta(&self) -> Meta {
        Meta { mode: self.entry.mode, modified: self.modified }
    }
}

/// Reclaimable caches count as available, so the kernel has the better number.
pub fn available_memory() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find_map(|line| line.strip_prefix("MemAvailable:"))?;
    line.trim().strip_suffix(" kB")?.trim().parse::<u64>().ok().map(|kib| kib * 1024)
}

pub fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, Into::into)
}

/// Dictionary in a method such as `LZMA2:26` (a power of two) or `LZMA:48m`.
fn dictionary_size(method: &str) -> Option<u64> {
    method
        .split_whitespace()
        .filter_map(|part| {
            let (name, size) = part.split_once(':')?;
            if !name.starts_with("LZMA") {
                return None;
            }
            let size = size.split(':').next()?;
            let digits = size.trim_end_matches(|char: char| char.is_ascii_alphabetic());
            let number: u64 = digits.parse().ok()?;
            match &size[digits.len()..] {
                "" => 1_u64.checked_shl(number.try_into().ok()?),
                "k" => Some(number << 10),
                "m" => Some(number << 20),
                "g" => Some(number << 30),
                _ => None,
            }
        })
        .max()
}

fn free_name(taken: &HashSet<String>, path: &str) -> String {
    let (folder, name) = path.rsplit_once('/').map_or(("", path), |(folder, name)| (folder, name));
    (2..)
        .map(|number| {
            let name = numbered(name, number, false);
            if folder.is_empty() { name } else { format!("{folder}/{name}") }
        })
        .find(|candidate| !taken.contains(candidate))
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    File,
    /// The content is the target of a symbolic link.
    Link,
}

struct Job {
    /// Position in [`Indexed::items`].
    item: usize,
    path: String,
    target: Target,
}

/// Entries whose data is read, sorted by index.
#[derive(Default)]
struct Plan {
    jobs: Vec<Job>,
    by_index: HashMap<u32, usize>,
    bytes: u64,
}

impl Plan {
    fn add(&mut self, position: usize, item: &Item, path: String, target: Target) {
        self.by_index.insert(item.index, self.jobs.len());
        self.jobs.push(Job { item: position, path, target });
        self.bytes = self.bytes.saturating_add(item.entry.size.unwrap_or(0));
    }
}

/// Only finds out how reading an entry ends.
#[derive(Default)]
struct Probe {
    outcome: Option<Outcome>,
}

impl EntryHandler for Probe {
    fn begin(&mut self, _: u32) -> io::Result<bool> {
        Ok(true)
    }

    fn write(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn end(&mut self, _: u32, outcome: Outcome) -> io::Result<()> {
        self.outcome = Some(outcome);
        Ok(())
    }
}

/// Several threads that read one archive. Each opens it for itself.
struct Parallel<'a> {
    session: &'a Session,
    library: &'static Library,
    format: &'a Format,
    location: &'a Location,
    password: Option<&'a str>,
    start: Start,
    items: &'a [Item],
    plan: &'a Plan,
    sink: Option<&'a Sink<'a>>,
    queue: Mutex<std::slice::Iter<'a, Vec<u32>>>,
    failure: Mutex<Option<JobError>>,
    done: &'a AtomicU64,
    inner_threads: u32,
}

impl Parallel<'_> {
    /// One thread: take batches until none is left.
    fn work(&self) -> JobResult<()> {
        let mut archive = Archive::open(self.library, self.format, self.location, self.password, self.start)
            .map_err(|_| JobError::new(ErrorKind::Damaged, "the archive changed while it was read"))?;
        archive.set_threads(self.inner_threads);
        let mut writer = Writer::new(self.session, self.items, self.plan, self.sink, None, self.done);
        while let Some(batch) = { lock(&self.queue).next() } {
            if lock(&self.failure).is_some() {
                break;
            }
            archive.extract(Some(batch), self.sink.is_none(), self.password, &mut writer, &|_| {
                !self.session.is_cancelled()
            })?;
        }
        Ok(())
    }
}

/// Writes entries into the sink, or only checks them when there is none.
struct Writer<'a> {
    session: &'a Session,
    items: &'a [Item],
    plan: &'a Plan,
    sink: Option<&'a Sink<'a>>,
    pool: Option<&'a Pool>,
    /// Bytes of all threads.
    done: &'a AtomicU64,
    current: Option<&'a Job>,
    state: Content,
    /// Bytes of the current entry.
    length: u64,
    /// The entry has more data than it declared.
    overrun: bool,
}

enum Content {
    /// Collected until it is known to be small.
    Memory(Vec<u8>),
    File(File),
    Ignored,
}

impl<'a> Writer<'a> {
    fn new(
        session: &'a Session,
        items: &'a [Item],
        plan: &'a Plan,
        sink: Option<&'a Sink>,
        pool: Option<&'a Pool>,
        done: &'a AtomicU64,
    ) -> Writer<'a> {
        Writer {
            session,
            items,
            plan,
            sink,
            pool,
            done,
            current: None,
            state: Content::Ignored,
            length: 0,
            overrun: false,
        }
    }

    fn job(&self, index: u32) -> Option<(&'a Job, &'a Item)> {
        let job = &self.plan.jobs[*self.plan.by_index.get(&index)?];
        Some((job, &self.items[job.item]))
    }

    fn finish(&mut self, sink: &Sink, job: &Job, item: &Item, outcome: Outcome) -> io::Result<()> {
        let meta = item.meta();
        match std::mem::replace(&mut self.state, Content::Ignored) {
            Content::Memory(target) if job.target == Target::Link => {
                if outcome == Outcome::Ok && target.len() <= LINK_MAX {
                    sink.symbolic_link(job.path.clone(), target);
                }
                Ok(())
            }
            // Nothing could be read: an empty file would look like a result.
            Content::Memory(data) if data.is_empty() && outcome != Outcome::Ok => Ok(()),
            Content::Memory(data) => match self.pool {
                Some(pool) => {
                    pool.write(job.path.clone(), meta, data);
                    Ok(())
                }
                None => {
                    let mut file = sink.file(&job.path, meta, None)?;
                    file.write_all(&data)?;
                    sink.finish_file(&file, meta, data.len() as u64)
                }
            },
            Content::File(file) => {
                if item.entry.size != Some(self.length) {
                    sink.trim(&file, self.length);
                }
                sink.finish_file(&file, meta, self.length)
            }
            Content::Ignored => Ok(()),
        }
    }

    /// The collected content outgrew the memory limit.
    fn spill(&mut self, sink: &Sink, buffer: Vec<u8>, data: &[u8]) -> io::Result<()> {
        let Some(job) = self.current else { return Ok(()) };
        let item = &self.items[job.item];
        if job.target == Target::Link {
            self.overrun = true;
            self.state = Content::Memory(buffer);
            return Ok(());
        }
        match sink.file(&job.path, item.meta(), None) {
            Ok(mut file) => {
                file.write_all(&buffer)?;
                file.write_all(data)?;
                self.state = Content::File(file);
                Ok(())
            }
            Err(error) => {
                self.state = Content::Ignored;
                sink.tolerate(&job.path, Err(error))
            }
        }
    }
}

impl EntryHandler for Writer<'_> {
    fn begin(&mut self, index: u32) -> io::Result<bool> {
        self.length = 0;
        self.overrun = false;
        self.state = Content::Ignored;
        self.current = None;
        let Some((job, item)) = self.job(index) else { return Ok(false) };
        self.current = Some(job);
        let Some(sink) = self.sink else {
            self.session.check()?;
            self.session.set_current(&job.path);
            return Ok(true);
        };
        sink.check()?;
        self.session.set_current(&job.path);
        let size = item.entry.size;
        if size.is_none_or(|size| size <= SMALL_FILE as u64) || job.target == Target::Link {
            self.state =
                Content::Memory(Vec::with_capacity(size.unwrap_or(0).min(SMALL_FILE as u64) as usize));
        } else {
            match sink.file(&job.path, item.meta(), size) {
                Ok(file) => self.state = Content::File(file),
                Err(error) => sink.tolerate(&job.path, Err(error))?,
            }
        }
        Ok(true)
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.length += data.len() as u64;
        let done = self.done.fetch_add(data.len() as u64, Ordering::Relaxed) + data.len() as u64;
        if !self.session.progress(done) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.overrun {
            return Ok(());
        }
        let mut data = data;
        // The checks for bombs and for free space went by the size that the archive declares.
        let declared = self.current.filter(|job| job.target != Target::Link);
        if let Some(size) = declared.and_then(|job| self.items[job.item].entry.size)
            && self.length > size
        {
            self.overrun = true;
            data = &data[..data.len() - (self.length - size) as usize];
            self.length = size;
        }
        let Some(sink) = self.sink else { return Ok(()) };
        match &mut self.state {
            Content::File(file) => file.write_all(data),
            Content::Memory(buffer) if buffer.len() + data.len() <= SMALL_FILE => {
                buffer.extend_from_slice(data);
                Ok(())
            }
            Content::Memory(buffer) => {
                let buffer = std::mem::take(buffer);
                self.spill(sink, buffer, data)
            }
            Content::Ignored => Ok(()),
        }
    }

    fn end(&mut self, index: u32, outcome: Outcome) -> io::Result<()> {
        let Some((job, item)) = self.job(index) else { return Ok(()) };
        if let Some(sink) = self.sink {
            let result = self.finish(sink, job, item, outcome);
            sink.tolerate(&job.path, result)?;
        } else if outcome == Outcome::Ok {
            self.session.files.fetch_add(1, Ordering::Relaxed);
            self.session.bytes.fetch_add(self.length, Ordering::Relaxed);
        }
        let problem = match outcome {
            _ if self.overrun => (WarningKind::Damaged, "the content is larger than the archive says"),
            Outcome::Ok | Outcome::TrailingData => return Ok(()),
            Outcome::UnsupportedMethod => (WarningKind::Failed, "the compression method is not supported"),
            Outcome::Damaged => (WarningKind::Damaged, "the data does not match its checksum"),
            Outcome::WrongPassword => (WarningKind::Failed, "encrypted with another password"),
            Outcome::Unavailable => (WarningKind::Damaged, "a part of the archive is missing"),
        };
        self.session.warn(problem.0, &job.path, problem.1);
        Ok(())
    }
}

/// Handlers to try, the likeliest first.
fn candidates(library: &Library, location: &Location) -> JobResult<Vec<(Format, Start)>> {
    // Far enough for the volume descriptors of ISO images.
    let mut head = vec![0; 0x8800];
    let mut length = 0;
    while length < head.len() {
        match location
            .parts
            .read_at(&mut head[length..], length as u64)
            .map_err(JobError::at(&location.path))?
        {
            0 => break,
            count => length += count,
        }
    }
    head.truncate(length);
    let name = location.path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    let name = name.strip_suffix(".001").unwrap_or(&name);
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    // Programs and lookalikes: only when nothing better fits.
    let weak = |format: &Format| {
        matches!(
            format.name.as_str(),
            "PE" | "COFF" | "TE" | "ELF" | "MachO" | "Mub" | "Base64" | "IHex" | "Split"
        )
    };
    let signed = |format: &&Format| {
        format.signatures.iter().any(|signature| {
            head.get(format.signature_offset..).is_some_and(|rest| rest.starts_with(signature))
        })
    };
    let named = |format: &&Format| format.extensions.iter().any(|known| known == extension);
    let formats = || library.formats().iter().filter(|format| !weak(format));
    let mut list: Vec<(Format, Start)> = Vec::new();
    let mut add = |format: &Format, start: Start| {
        if !list.iter().any(|(known, known_start)| known.id == format.id && *known_start == start) {
            list.push((format.clone(), start));
        }
    };
    for format in formats().filter(signed).filter(named) {
        add(format, Start::Beginning);
    }
    // A hybrid disc has a partition table in front of the ISO file system: the later signature says more.
    let mut by_signature: Vec<&Format> = formats().filter(signed).collect();
    by_signature.sort_by_key(|format| std::cmp::Reverse(format.signature_offset));
    for format in by_signature {
        add(format, Start::Beginning);
    }
    for format in formats().filter(named) {
        add(format, Start::Beginning);
    }
    // Self-extracting archives, and archives with something in front.
    for name in ["zip", "7z", "Rar5", "Rar", "Cab", "Nsis"] {
        if let Some(format) = library.format(name) {
            add(format, Start::Search);
        }
    }
    for format in library.formats().iter().filter(|format| weak(format)).filter(signed).filter(named) {
        add(format, Start::Beginning);
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dictionary_sizes() {
        assert_eq!(dictionary_size("LZMA2:26"), Some(1 << 26));
        assert_eq!(dictionary_size("BCJ LZMA:48m 7zAES:19"), Some(48 << 20));
        assert_eq!(dictionary_size("LZMA:24:lc4"), Some(1 << 24));
        assert_eq!(dictionary_size("Deflate"), None);
        assert_eq!(dictionary_size("LZMA2:99"), None);
    }

    #[test]
    fn finds_free_names() {
        let taken = HashSet::from(["d/a.txt".to_owned(), "d/a (2).txt".to_owned()]);
        assert_eq!(free_name(&taken, "d/a.txt"), "d/a (3).txt");
    }
}
