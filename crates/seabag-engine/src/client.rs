//! Start a worker process and talk to it.

use std::{
    io::{self, BufRead, BufReader, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::{
    proto::{ErrorKind, Event, Job, Reply},
    sevenzip::streams::lock,
    sink,
};

/// How long a worker may take to end after its last message.
const GRACE: Duration = Duration::from_secs(5);

/// A running job: an iterator over its events. The last one is always [`Event::Done`] or [`Event::Failed`].
pub struct Worker {
    events: BufReader<ChildStdout>,
    control: Control,
    /// Where the job may leave an unfinished result.
    dest: Option<PathBuf>,
    /// Unfinished result that has to go away when the worker cannot do it itself.
    staging: Option<PathBuf>,
    finished: bool,
}

/// Steers a [`Worker`] from another thread.
#[derive(Clone)]
pub struct Control(Arc<Mutex<Process>>);

struct Process {
    child: Child,
    input: Option<ChildStdin>,
}

/// The `seabag` program: next to the running one, or in the search path. `SEABAG_WORKER` overrides it.
pub fn worker_program() -> PathBuf {
    if let Some(path) = std::env::var_os("SEABAG_WORKER") {
        return path.into();
    }
    std::env::current_exe()
        .ok()
        .map(|path| path.with_file_name("seabag"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| "seabag".into())
}

impl Worker {
    pub fn start(program: &Path, job: &Job) -> io::Result<Worker> {
        let mut child =
            Command::new(program).arg("--worker").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input = child.stdin.take();
        let events = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let control = Control(Arc::new(Mutex::new(Process { child, input })));
        control.send(job)?;
        let dest = if let Job::Extract(job) = job { Some(job.dest.clone()) } else { None };
        let events = BufReader::with_capacity(256 * 1024, events);
        Ok(Worker { events, control, dest, staging: None, finished: false })
    }

    pub fn control(&self) -> Control {
        self.control.clone()
    }

    /// The worker may have been taken over by an archive, and what it names here is deleted later.
    fn is_staging(&self, path: &Path) -> bool {
        self.dest.is_some()
            && path.parent() == self.dest.as_deref()
            && path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(sink::STAGING_PREFIX))
            && path.symlink_metadata().is_ok_and(|data| data.is_dir())
    }

    /// The process ended without a last word.
    fn crashed(&mut self) -> Event {
        let status = self.control.finish();
        if let Some(staging) = self.staging.take() {
            sink::discard(&staging);
        }
        let signal = status.ok().and_then(|status| status.signal());
        match signal {
            Some(libc::SIGKILL | libc::SIGTERM | libc::SIGINT) => {
                Event::Failed { kind: ErrorKind::Cancelled, message: "cancelled".into() }
            }
            Some(signal) => Event::Failed {
                kind: ErrorKind::Damaged,
                message: format!("the program that reads the archive crashed (signal {signal})"),
            },
            None => Event::Failed {
                kind: ErrorKind::Other,
                message: "the program that reads the archive stopped unexpectedly".into(),
            },
        }
    }
}

impl Iterator for Worker {
    type Item = Event;

    fn next(&mut self) -> Option<Event> {
        if self.finished {
            return None;
        }
        let mut line = String::new();
        let event = match self.events.read_line(&mut line) {
            Ok(count) if count > 0 => serde_json::from_str(&line).unwrap_or_else(|_| {
                self.control.kill();
                self.crashed()
            }),
            _ => self.crashed(),
        };
        match &event {
            Event::Staging { path } if self.is_staging(path) => self.staging = Some(path.clone()),
            Event::Done(_) | Event::Failed { .. } => {
                self.finished = true;
                let _ = self.control.finish();
            }
            _ => {}
        }
        Some(event)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if !self.finished {
            self.control.kill();
            self.crashed();
        }
    }
}

impl Control {
    fn send(&self, message: &impl serde::Serialize) -> io::Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        match &mut lock(&self.0).input {
            Some(input) => input.write_all(&line),
            None => Ok(()),
        }
    }

    /// Answer a question. A worker that is gone does not need the answer.
    pub fn reply(&self, reply: &Reply) {
        let _ = self.send(reply);
    }

    /// Ask the worker to stop and clean up.
    pub fn cancel(&self) {
        self.resume();
        self.reply(&Reply::Cancel);
    }

    /// Stop it now. [`Worker`] cleans up.
    pub fn kill(&self) {
        let _ = lock(&self.0).child.kill();
    }

    /// Wait for the end of the process, but not for ever. The lock is free in between, for [`Self::cancel`].
    fn finish(&self) -> io::Result<ExitStatus> {
        lock(&self.0).input = None;
        self.resume();
        let start = Instant::now();
        let mut pause = Duration::from_micros(200);
        loop {
            {
                let child = &mut lock(&self.0).child;
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
                if start.elapsed() > GRACE {
                    child.kill()?;
                }
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(20));
        }
    }

    pub fn pause(&self) {
        self.signal(libc::SIGSTOP);
    }

    pub fn resume(&self) {
        self.signal(libc::SIGCONT);
    }

    fn signal(&self, signal: i32) {
        let process = &mut lock(&self.0).child;
        // Once the process was waited for, its number may belong to another one.
        if matches!(process.try_wait(), Ok(None)) {
            // SAFETY: a plain system call.
            unsafe { libc::kill(process.id() as i32, signal) };
        }
    }
}
