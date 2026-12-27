//! Where extracted entries are written: a private folder inside the destination.
//!
//! This is the only place that creates files during an extraction. The folder is new and readable by the user only,
//! paths were cleaned by [`crate::names::clean`], the kernel is told not to leave the folder or to follow links, and links
//! are created when everything else is done.

use std::{
    collections::HashSet,
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

use crossbeam_channel::{Receiver, Sender};
use rustix::fs::{self as sys, AtFlags, Mode, OFlags, ResolveFlags, Timespec, Timestamps};

use crate::{
    names,
    proto::WarningKind,
    session::{Session, is_fatal},
    sevenzip::streams::lock,
};

/// Files up to this size are collected in memory and written by the pool.
pub const SMALL_FILE: usize = 256 * 1024;
/// Files waiting for the pool. With [`SMALL_FILE`] this bounds the memory.
const QUEUE: usize = 256;
/// Preallocating is worth a system call from this size on.
const PREALLOCATE: u64 = 4 * 1024 * 1024;

/// Permissions and time of an entry.
#[derive(Clone, Copy, Debug, Default)]
pub struct Meta {
    /// `st_mode`; only the permission bits are used, without set-user-ID and the like.
    pub mode: Option<u32>,
    /// Nanoseconds since 1970.
    pub modified: Option<i128>,
}

impl Meta {
    fn permissions(self, default: u32) -> Mode {
        // Some programs store a mode of zero, which means that they do not know.
        let known = self.mode.map(|mode| mode & 0o777).filter(|mode| *mode != 0);
        Mode::from_raw_mode(known.unwrap_or(default))
    }

    fn times(self) -> Option<Timestamps> {
        let nanos = self.modified?;
        let time = Timespec {
            tv_sec: i64::try_from(nanos.div_euclid(1_000_000_000)).ok()?,
            tv_nsec: nanos.rem_euclid(1_000_000_000) as _,
        };
        Some(Timestamps { last_access: time, last_modification: time })
    }
}

/// Folders to remember: each saves a system call and costs up to 4 kB.
const KNOWN_FOLDERS: usize = 20_000;

enum Link {
    Hard { path: String, target: String },
    Symbolic { path: String, target: Vec<u8> },
}

pub struct Sink<'a> {
    session: &'a Session,
    root: OwnedFd,
    path: PathBuf,
    umask: u32,
    unsafe_links: bool,
    /// Some of the folders that exist below the root.
    folders: Mutex<HashSet<String>>,
    /// Folders whose permissions and times are set at the end, when nothing is created in them any more.
    folder_meta: Mutex<Vec<(String, Meta)>>,
    links: Mutex<Vec<Link>>,
    fatal: Mutex<Option<io::Error>>,
    failed: AtomicBool,
}

struct SmallFile {
    path: String,
    meta: Meta,
    data: Vec<u8>,
}

/// Hands small files to the threads of the pool.
pub struct Pool {
    queue: Sender<SmallFile>,
    pending: Arc<Pending>,
}

/// Number of files that are queued or being written.
#[derive(Default)]
struct Pending {
    count: Mutex<usize>,
    changed: Condvar,
}

impl<'a> Sink<'a> {
    /// Create the private folder in `dest`, which exists.
    pub fn create(session: &'a Session, dest: &Path, unsafe_links: bool) -> io::Result<Sink<'a>> {
        let (path, root) = private_folder(dest)?;
        session.emit(crate::proto::Event::Staging { path: path.clone() });
        Ok(Sink {
            session,
            root,
            path,
            umask: umask(),
            unsafe_links,
            folders: Mutex::default(),
            folder_meta: Mutex::default(),
            links: Mutex::default(),
            fatal: Mutex::new(None),
            failed: AtomicBool::new(false),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Permissions a new folder normally gets.
    pub fn folder_mode(&self) -> u32 {
        0o777 & !self.umask
    }

    /// Run `work` with a pool of `threads` for small files, and wait until all of them are written.
    pub fn with_pool<T>(&self, threads: usize, work: impl FnOnce(&Pool) -> io::Result<T>) -> io::Result<T> {
        std::thread::scope(|scope| {
            let (queue, files): (_, Receiver<SmallFile>) = crossbeam_channel::bounded(QUEUE);
            let pending = Arc::new(Pending::default());
            for _ in 0..threads {
                let files = files.clone();
                let pending = pending.clone();
                scope.spawn(move || {
                    for file in files {
                        if !self.failed.load(Ordering::Relaxed)
                            && let Err(error) = self.write_small(&file)
                        {
                            self.report(&file.path, error);
                        }
                        *lock(&pending.count) -= 1;
                        pending.changed.notify_all();
                    }
                });
            }
            drop(files);
            work(&Pool { queue, pending })
        })
        .and_then(|value| self.check().map(|()| value))
    }

    /// The first error that made going on pointless.
    pub fn check(&self) -> io::Result<()> {
        if self.failed.load(Ordering::Relaxed)
            && let Some(error) = lock(&self.fatal).take()
        {
            return Err(error);
        }
        self.session.check()
    }

    /// Count an error of one entry, or remember it as the end of the job.
    fn report(&self, path: &str, error: io::Error) {
        if is_fatal(&error) {
            lock(&self.fatal).get_or_insert(error);
            self.failed.store(true, Ordering::Relaxed);
        } else {
            self.session.warn(WarningKind::Failed, path, error);
        }
    }

    /// Errors of single entries become warnings; what is left stops the job.
    pub fn tolerate(&self, path: &str, result: io::Result<()>) -> io::Result<()> {
        match result {
            Err(error) if is_fatal(&error) => Err(error),
            Err(error) => {
                self.session.warn(WarningKind::Failed, path, error);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    pub fn folder(&self, path: &str, meta: Meta) -> io::Result<()> {
        self.make_folders(path)?;
        self.session.folders.fetch_add(1, Ordering::Relaxed);
        if meta.mode.is_some() || meta.modified.is_some() {
            lock(&self.folder_meta).push((path.into(), meta));
        }
        Ok(())
    }

    fn make_folders(&self, path: &str) -> io::Result<()> {
        let mut missing = Vec::new();
        {
            let known = lock(&self.folders);
            let mut next = path;
            while !next.is_empty() && !known.contains(next) {
                missing.push(next);
                next = parent(next);
            }
        }
        for path in missing.into_iter().rev() {
            match self.in_parent(path, |dir, name| Ok(sys::mkdirat(dir, name, Mode::from_raw_mode(0o777))?)) {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
                Err(error) if !self.is_folder(path) => return Err(error),
                _ => {}
            }
            let mut known = lock(&self.folders);
            if known.len() == KNOWN_FOLDERS {
                known.clear();
            }
            known.insert(path.into());
        }
        Ok(())
    }

    fn is_folder(&self, path: &str) -> bool {
        self.open(path, OFlags::PATH | OFlags::DIRECTORY, Mode::empty()).is_ok()
    }

    /// Create a file for writing. An entry that appears twice replaces the first one.
    pub fn file(&self, path: &str, meta: Meta, size: Option<u64>) -> io::Result<File> {
        self.make_folders(parent(path))?;
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL;
        let file = match self.open(path, flags, meta.permissions(0o666)) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                self.in_parent(path, |dir, name| Ok(sys::unlinkat(dir, name, AtFlags::empty())?))?;
                self.session.files.fetch_sub(1, Ordering::Relaxed);
                self.open(path, flags, meta.permissions(0o666))?
            }
            result => result?,
        };
        if let Some(size) = size.filter(|size| *size >= PREALLOCATE) {
            // Keeps the file in one piece and finds out early that the disk is full. Not every file system can.
            match sys::fallocate(&file, sys::FallocateFlags::KEEP_SIZE, 0, size) {
                Err(error) if error == rustix::io::Errno::NOSPC => return Err(error.into()),
                _ => {}
            }
        }
        Ok(File::from(file))
    }

    /// Finish a file from [`Self::file`].
    pub fn finish_file(&self, file: &File, meta: Meta, written: u64) -> io::Result<()> {
        if let Some(times) = meta.times() {
            sys::futimens(file, &times)?;
        }
        self.session.files.fetch_add(1, Ordering::Relaxed);
        self.session.bytes.fetch_add(written, Ordering::Relaxed);
        Ok(())
    }

    /// Give back what was preallocated but not used, after an entry that turned out shorter.
    pub fn trim(&self, file: &File, length: u64) {
        // The content is right either way; this is only about space.
        let _ = file.set_len(length);
    }

    fn write_small(&self, small: &SmallFile) -> io::Result<()> {
        let mut file = self.file(&small.path, small.meta, None)?;
        file.write_all(&small.data)?;
        self.finish_file(&file, small.meta, small.data.len() as u64)
    }

    pub fn hard_link(&self, path: String, target: String) {
        lock(&self.links).push(Link::Hard { path, target });
    }

    pub fn symbolic_link(&self, path: String, target: Vec<u8>) {
        lock(&self.links).push(Link::Symbolic { path, target });
    }

    /// Create the links and set times and permissions of folders. Call it once, after all files.
    pub fn finish(&self) -> io::Result<()> {
        for link in std::mem::take(&mut *lock(&self.links)) {
            self.session.check()?;
            match link {
                Link::Hard { path, target } => {
                    let result = self.make_folders(parent(&path)).and_then(|()| self.link(&target, &path));
                    self.tolerate(&path, result)?;
                }
                Link::Symbolic { path, target } => {
                    let inside =
                        std::str::from_utf8(&target).is_ok_and(|t| names::link_stays_inside(&path, t));
                    if !inside && !self.unsafe_links {
                        self.session.warn(WarningKind::UnsafeLink, &path, String::from_utf8_lossy(&target));
                        continue;
                    }
                    let result = self.make_folders(parent(&path)).and_then(|()| {
                        self.in_parent(&path, |dir, name| {
                            Ok(sys::symlinkat(OsStr::from_bytes(&target), dir, name)?)
                        })?;
                        self.session.files.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    });
                    self.tolerate(&path, result)?;
                }
            }
        }
        // Deepest first: a folder without write permission does not get in the way of its children.
        let mut folders = std::mem::take(&mut *lock(&self.folder_meta));
        folders.sort_by_key(|(path, _)| std::cmp::Reverse(path.matches('/').count()));
        for (path, meta) in folders {
            let Ok(folder) = self.open(&path, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()) else {
                continue;
            };
            if let Some(mode) = meta.mode {
                // Without all rights the owner could neither look into the result nor delete or move it.
                let _ = sys::fchmod(&folder, Mode::from_raw_mode(mode & 0o777 & !self.umask | 0o700));
            }
            if let Some(times) = meta.times() {
                let _ = sys::futimens(&folder, &times);
            }
        }
        Ok(())
    }

    fn link(&self, target: &str, path: &str) -> io::Result<()> {
        // Opening the target checks that it is a file inside of the folder.
        self.open(target, OFlags::PATH | OFlags::NOFOLLOW, Mode::empty())?;
        self.in_parent(target, |from, old| {
            self.in_parent(path, |to, new| Ok(sys::linkat(from, old, to, new, AtFlags::empty())?))
        })?;
        self.session.files.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn open(&self, path: &str, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
        let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
        Ok(sys::openat2(&self.root, path, flags | OFlags::CLOEXEC, mode, resolve)?)
    }

    /// Call `action` with the opened parent folder and the last component.
    fn in_parent<T>(
        &self,
        path: &str,
        action: impl FnOnce(rustix::fd::BorrowedFd, &str) -> io::Result<T>,
    ) -> io::Result<T> {
        match path.rsplit_once('/') {
            Some((parent, name)) => {
                let folder = self.open(parent, OFlags::PATH | OFlags::DIRECTORY, Mode::empty())?;
                action(folder.as_fd(), name)
            }
            None => action(self.root.as_fd(), path),
        }
    }

    /// Throw everything away.
    pub fn discard(&self) {
        discard(&self.path);
    }
}

impl Pool {
    /// Queue a small file. Errors show up in the session.
    pub fn write(&self, path: String, meta: Meta, data: Vec<u8>) {
        *lock(&self.pending.count) += 1;
        // Fails only when all threads of the pool are gone, which happens after a panic.
        let _ = self.queue.send(SmallFile { path, meta, data });
    }

    /// Wait until everything so far is written. Needed when an entry replaces an earlier one.
    pub fn flush(&self) {
        let count = lock(&self.pending.count);
        let done = self.pending.changed.wait_while(count, |count| *count > 0);
        drop(done);
    }
}

/// Remove an unfinished result. Folders of the archive may lack the permission to delete their content.
pub fn discard(path: &Path) {
    if std::fs::remove_dir_all(path).is_err() {
        make_writable(path);
        let _ = std::fs::remove_dir_all(path);
    }
}

fn make_writable(folder: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700));
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            make_writable(&entry.path());
        }
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// Prefix of everything unfinished that Seabag leaves in a folder of the user for a while.
pub const STAGING_PREFIX: &str = ".seabag-";

fn private_folder(dest: &Path) -> io::Result<(PathBuf, OwnedFd)> {
    loop {
        let path = dest.join(format!("{STAGING_PREFIX}{}", random_name()));
        match sys::mkdir(&path, Mode::from_raw_mode(0o700)) {
            Ok(()) => {
                let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                let folder = sys::open(&path, flags, Mode::empty())?;
                return Ok((path, folder));
            }
            Err(error) if error == rustix::io::Errno::EXIST => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Eight characters that no other process picks at the same time.
pub fn random_name() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64);
    let seed = [nanos, std::process::id().into(), COUNTER.fetch_add(1, Ordering::Relaxed).into()];
    let bytes: Vec<u8> = seed.iter().flat_map(|part| part.to_le_bytes()).collect();
    format!("{:08x}", crc32fast::hash(&bytes))
}

fn umask() -> u32 {
    // The only way to read it without changing it for a moment.
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            let line = status.lines().find_map(|line| line.strip_prefix("Umask:"))?;
            u32::from_str_radix(line.trim(), 8).ok()
        })
        .unwrap_or(0o022)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::*;

    fn session() -> Session {
        Session::new(Box::new(|_| ()), crossbeam_channel::never())
    }

    #[test]
    fn writes_files_links_and_folder_times() {
        let dest = tempfile::tempdir().unwrap();
        let session = session();
        let sink = Sink::create(&session, dest.path(), false).unwrap();
        let old = Meta { mode: Some(0o6555), modified: Some(1_000_000_000_500_000_000) };
        sink.folder("ro", old).unwrap();
        sink.with_pool(2, |pool| {
            pool.write("ro/a.txt".into(), old, b"hello".to_vec());
            Ok(())
        })
        .unwrap();
        sink.hard_link("ro/b.txt".into(), "ro/a.txt".into());
        sink.symbolic_link("ro/c.txt".into(), b"a.txt".to_vec());
        sink.symbolic_link("up".into(), b"../..".to_vec());
        sink.finish().unwrap();

        let folder = sink.path().join("ro");
        let data = std::fs::metadata(&folder).unwrap();
        assert_eq!((data.permissions().mode() & 0o7777, data.mtime()), (0o755, 1_000_000_000));
        assert_eq!(std::fs::read(folder.join("c.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::metadata(folder.join("b.txt")).unwrap().nlink(), 2);
        assert!(!sink.path().join("up").is_symlink());
        assert_eq!(session.summary().warnings, 1);
        sink.discard();
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 0);
    }

    #[test]
    fn never_leaves_the_folder() {
        let dest = tempfile::tempdir().unwrap();
        let session = session();
        let sink = Sink::create(&session, dest.path(), false).unwrap();
        std::os::unix::fs::symlink(dest.path(), sink.path().join("out")).unwrap();
        // Paths like these do not get past `names::clean`; the kernel refuses them as well.
        for path in ["../evil", "out/evil", "/tmp/seabag-evil"] {
            assert!(sink.file(path, Meta::default(), None).is_err(), "{path}");
        }
        assert!(sink.link("../x", "y").is_err());
        assert!(!dest.path().join("evil").exists());
    }

    #[test]
    fn a_second_entry_replaces_the_first() {
        let dest = tempfile::tempdir().unwrap();
        let session = session();
        let sink = Sink::create(&session, dest.path(), false).unwrap();
        for text in ["first", "second"] {
            sink.file("a", Meta::default(), None).unwrap().write_all(text.as_bytes()).unwrap();
        }
        assert_eq!(std::fs::read_to_string(sink.path().join("a")).unwrap(), "second");
    }
}
