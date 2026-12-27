//! What every job needs: sending events, asking questions, being cancelled.

use std::{
    fmt, io,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::Receiver;

use crate::proto::{Conflict, ErrorKind, Event, Progress, Reply, Summary, Warning, WarningKind};

/// Time between two progress events.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);
/// A damaged archive can produce a warning for each of a million entries.
const MAX_WARNINGS: u64 = 1000;

/// Why a job ended early.
#[derive(Clone, Debug)]
pub struct JobError {
    pub kind: ErrorKind,
    pub message: String,
}

pub type JobResult<T> = Result<T, JobError>;

impl JobError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> JobError {
        JobError { kind, message: message.into() }
    }

    pub fn cancelled() -> JobError {
        JobError::new(ErrorKind::Cancelled, "cancelled")
    }

    /// An error about a file, with its name.
    pub fn at(path: &Path) -> impl Fn(io::Error) -> JobError + '_ {
        move |error| {
            let error = JobError::from(error);
            JobError { message: format!("{}: {}", path.display(), error.message), ..error }
        }
    }
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JobError {}

impl From<io::Error> for JobError {
    fn from(error: io::Error) -> JobError {
        let kind = match error.kind() {
            io::ErrorKind::Interrupted => return JobError::cancelled(),
            io::ErrorKind::NotFound => ErrorKind::NotFound,
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
                ErrorKind::PermissionDenied
            }
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => ErrorKind::NoSpace,
            io::ErrorKind::AlreadyExists => ErrorKind::Exists,
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => ErrorKind::Damaged,
            io::ErrorKind::Unsupported => ErrorKind::Unsupported,
            _ => ErrorKind::Other,
        };
        JobError::new(kind, error.to_string())
    }
}

impl From<anyhow::Error> for JobError {
    fn from(error: anyhow::Error) -> JobError {
        match error.downcast::<io::Error>() {
            Ok(error) => error.into(),
            Err(error) => JobError::new(ErrorKind::Other, format!("{error:#}")),
        }
    }
}

/// Errors that make it pointless to go on with the next entry.
pub fn is_fatal(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::StorageFull
            | io::ErrorKind::QuotaExceeded
            | io::ErrorKind::ReadOnlyFilesystem
    ) || error.raw_os_error() == Some(libc::EIO)
}

pub struct Session {
    events: Mutex<Box<dyn FnMut(Event) + Send>>,
    replies: Receiver<Reply>,
    cancelled: AtomicBool,
    started: Instant,
    progress: Mutex<ProgressState>,
    pub files: AtomicU64,
    pub folders: AtomicU64,
    pub bytes: AtomicU64,
    pub skipped: AtomicU64,
    warnings: AtomicU64,
    errors: AtomicU64,
}

struct ProgressState {
    sent: Option<Instant>,
    total: Option<u64>,
    current: String,
}

impl Session {
    pub fn new(events: Box<dyn FnMut(Event) + Send>, replies: Receiver<Reply>) -> Session {
        Session {
            events: Mutex::new(events),
            replies,
            cancelled: AtomicBool::new(false),
            started: Instant::now(),
            progress: Mutex::new(ProgressState { sent: None, total: None, current: String::new() }),
            files: AtomicU64::new(0),
            folders: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            warnings: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        }
    }

    pub fn emit(&self, event: Event) {
        (self.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner))(event);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn check(&self) -> io::Result<()> {
        if self.is_cancelled() { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) }
    }

    pub fn warn(&self, kind: WarningKind, path: &str, detail: impl fmt::Display) {
        if matches!(kind, WarningKind::Damaged | WarningKind::Failed) {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
        if self.warnings.fetch_add(1, Ordering::Relaxed) < MAX_WARNINGS {
            self.emit(Event::Warning(Warning { path: path.into(), kind, detail: detail.to_string() }));
        }
    }

    pub fn set_total(&self, total: Option<u64>) {
        self.lock_progress().total = total;
    }

    pub fn set_current(&self, name: &str) {
        let mut state = self.lock_progress();
        state.current.clear();
        state.current.push_str(name);
    }

    /// `done` out of the total. Returns `false` when the job was cancelled.
    pub fn progress(&self, done: u64) -> bool {
        if self.is_cancelled() {
            return false;
        }
        // Called from several threads for every block; the one that finds the lock taken has nothing to add.
        let Ok(mut state) = self.progress.try_lock() else { return true };
        if state.sent.is_some_and(|sent| sent.elapsed() < PROGRESS_INTERVAL) {
            return true;
        }
        state.sent = Some(Instant::now());
        let progress = Progress {
            done: state.total.map_or(done, |total| done.min(total)),
            total: state.total,
            files: self.files.load(Ordering::Relaxed),
            current: state.current.clone(),
        };
        drop(state);
        self.emit(Event::Progress(progress));
        true
    }

    fn lock_progress(&self) -> std::sync::MutexGuard<'_, ProgressState> {
        self.progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ask<T>(&self, question: Event, answer: impl Fn(Reply) -> Option<T>) -> JobResult<T> {
        self.emit(question);
        // The channel closes when the application goes away.
        while let Ok(reply) = self.replies.recv() {
            if let Some(answer) = answer(reply) {
                return Ok(answer);
            }
        }
        Err(JobError::cancelled())
    }

    pub fn ask_password(&self, wrong: bool) -> JobResult<String> {
        let password = self.ask(Event::NeedPassword { wrong }, |reply| match reply {
            Reply::Password { password } => Some(password),
            _ => None,
        })?;
        password.ok_or_else(|| {
            JobError::new(
                ErrorKind::WrongPassword,
                if wrong { "wrong password" } else { "a password is needed" },
            )
        })
    }

    pub fn ask_conflict(&self, count: u64, sample: Vec<String>) -> JobResult<Conflict> {
        let action = self.ask(Event::Conflicts { count, sample }, |reply| match reply {
            Reply::Conflict { action } => Some(action),
            _ => None,
        })?;
        action.filter(|action| *action != Conflict::Ask).ok_or_else(JobError::cancelled)
    }

    pub fn ask_proceed(&self, packed: u64, unpacked: u64) -> JobResult<()> {
        let proceed = self.ask(Event::Suspicious { packed, unpacked }, |reply| match reply {
            Reply::Proceed { proceed } => Some(proceed),
            _ => None,
        })?;
        if proceed { Ok(()) } else { Err(JobError::cancelled()) }
    }

    pub fn summary(&self) -> Summary {
        let get = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        Summary {
            output: None,
            files: get(&self.files),
            folders: get(&self.folders),
            bytes: get(&self.bytes),
            skipped: get(&self.skipped),
            warnings: get(&self.warnings),
            errors: get(&self.errors),
            millis: self.started.elapsed().as_millis() as u64,
        }
    }
}
