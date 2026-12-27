//! The process that does the work: one job from the standard input, events to the standard output.

use std::{
    fs::File,
    io::{self, BufRead, BufWriter, Write},
    path::PathBuf,
    sync::Arc,
};

use crate::{
    commit::Placement,
    create, edit, hash,
    names::archive_stem,
    open::Reader,
    proto::{Entry, Event, ExtractJob, Job, Reply, Source, Summary},
    sandbox::{self, Needs},
    select::Selector,
    session::{JobError, JobResult, Session},
    sevenzip::Library,
    sink::Sink,
    stream::file_name,
};

/// Entries in one message.
const BATCH: usize = 500;

/// Run the job on the standard input. Returns whether it succeeded.
pub fn main() -> bool {
    let mut output = BufWriter::with_capacity(256 * 1024, io::stdout());
    let mut emit = move |event: Event| {
        // The application is gone when this fails. The end of the standard input cancels the job then.
        let _ = serde_json::to_writer(&mut output, &event)
            .map_err(io::Error::from)
            .and_then(|()| output.write_all(b"\n"))
            .and_then(|()| output.flush());
    };
    let job = match prepare() {
        Ok(job) => job,
        Err(error) => {
            emit(Event::Failed { kind: error.kind, message: error.message });
            return false;
        }
    };
    let (sender, replies) = crossbeam_channel::unbounded();
    let session = Arc::new(Session::new(Box::new(emit), replies));
    let listener = session.clone();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            match line.ok().and_then(|line| serde_json::from_str(&line).ok()) {
                Some(Reply::Cancel) | None => break,
                Some(reply) => drop(sender.send(reply)),
            }
        }
        // Dropping the sender also ends a question that is waiting for an answer.
        listener.cancel();
    });
    let result = run(&session, job);
    let ok = result.is_ok();
    session.emit(match result {
        Ok(summary) => Event::Done(summary),
        // Errors that a cancelled job runs into on its way out are not interesting.
        Err(_) if session.is_cancelled() => JobError::cancelled().into(),
        Err(error) => error.into(),
    });
    ok
}

impl From<JobError> for Event {
    fn from(error: JobError) -> Event {
        Event::Failed { kind: error.kind, message: error.message }
    }
}

/// Everything that needs rights the job itself does not have.
fn prepare() -> JobResult<Job> {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let job: Job = serde_json::from_str(&line).map_err(io::Error::from)?;
    if !matches!(job, Job::Hash { .. }) {
        // Also sets the locale. The rest of the libraries is linked.
        Library::get()?;
    }
    if let Job::Extract(job) = &job {
        std::fs::create_dir_all(&job.dest).map_err(JobError::at(&job.dest))?;
    }
    if let Err(error) = sandbox::enter(&Needs::of(&job)) {
        eprintln!("seabag: running without a sandbox: {error:#}");
    }
    Ok(job)
}

/// Do a job in this process.
pub fn run(session: &Session, job: Job) -> JobResult<Summary> {
    let output = match job {
        Job::List { archive } => {
            list(session, &archive)?;
            None
        }
        Job::Extract(job) => extract(session, &job)?,
        Job::Test { archive } => {
            match Reader::open(session, &archive)? {
                Reader::Indexed(mut archive) => {
                    archive.warn_about_headers(session);
                    archive.test(session)?;
                }
                Reader::Stream(stream) => stream.test(session)?,
            }
            None
        }
        Job::Create(job) => Some(create::run(session, &job)?),
        Job::Edit(job) => Some(edit::run(session, &job)?),
        Job::Hash { files, algorithms } => {
            hash_files(session, &files, &algorithms)?;
            None
        }
    };
    Ok(Summary { output, ..session.summary() })
}

fn list(session: &Session, source: &Source) -> JobResult<()> {
    let mut batch = Batch { session, entries: Vec::with_capacity(BATCH) };
    match Reader::open(session, source)? {
        Reader::Indexed(archive) => {
            session.emit(Event::Opened(archive.info()));
            archive.warn_about_headers(session);
            for item in archive.items {
                batch.add(item.entry);
            }
        }
        Reader::Stream(stream) => {
            let mut opened = |info| session.emit(Event::Opened(info));
            let info = stream.list(session, &mut opened, &mut |entry| batch.add(entry))?;
            // Now the sizes are known.
            session.emit(Event::Opened(info));
        }
    }
    batch.send();
    Ok(())
}

struct Batch<'a> {
    session: &'a Session,
    entries: Vec<Entry>,
}

impl Batch<'_> {
    fn add(&mut self, entry: Entry) {
        self.entries.push(entry);
        if self.entries.len() == BATCH {
            self.send();
        }
    }

    fn send(&mut self) {
        if !self.entries.is_empty() {
            let entries = std::mem::replace(&mut self.entries, Vec::with_capacity(BATCH));
            self.session.emit(Event::Entries { entries });
        }
    }
}

fn extract(session: &Session, job: &ExtractJob) -> JobResult<Option<PathBuf>> {
    let mut reader = Reader::open(session, &job.archive)?;
    let selector = Selector::new(job.selection.as_ref());
    std::fs::create_dir_all(&job.dest).map_err(JobError::at(&job.dest))?;
    let sink = Sink::create(session, &job.dest, job.unsafe_links).map_err(JobError::at(&job.dest))?;
    let read = match &mut reader {
        Reader::Indexed(archive) => {
            archive.warn_about_headers(session);
            archive.extract(session, &selector, &sink)
        }
        Reader::Stream(stream) => stream.extract(session, &selector, &sink),
    };
    let placed = read.and_then(|()| {
        sink.finish()?;
        session.check()?;
        let name = file_name(reader.location());
        Placement {
            session,
            staging: sink.path(),
            dest: &job.dest,
            stem: archive_stem(&name),
            layout: job.layout,
            conflict: job.conflict,
            folder_mode: sink.folder_mode(),
        }
        .run()
    });
    if placed.is_err() {
        sink.discard();
    }
    placed
}

fn hash_files(session: &Session, files: &[PathBuf], algorithms: &[hash::Algorithm]) -> JobResult<()> {
    let total = files.iter().filter_map(|file| Some(file.metadata().ok()?.len())).sum();
    session.set_total(Some(total));
    let mut before = 0;
    for path in files {
        session.set_current(&path.to_string_lossy());
        let file = File::open(path).map_err(JobError::at(path))?;
        let length = file.metadata().map_err(JobError::at(path))?.len();
        let values = hash::digest(file, algorithms, |done| session.progress(before + done))
            .map_err(JobError::at(path))?;
        for (algorithm, value) in algorithms.iter().zip(values) {
            session.emit(Event::Checksum { file: path.clone(), algorithm: *algorithm, value });
        }
        before += length;
        session.files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        session.bytes.fetch_add(length, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(())
}
