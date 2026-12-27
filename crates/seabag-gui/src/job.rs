//! Run a worker process next to the main loop.

use std::cell::{Cell, RefCell};

use async_channel::Receiver;
use gtk::glib;
use seabag_engine::{
    client::{Control, Worker, worker_program},
    proto::{ErrorKind, Event, Job, Reply, Summary, Warning},
};

use crate::questions;

/// More problems than anybody reads.
const WARNINGS_MAX: usize = 200;

#[derive(Clone, Debug)]
pub struct Failure {
    pub kind: ErrorKind,
    pub message: String,
}

impl Failure {
    pub fn is_cancelled(&self) -> bool {
        self.kind == ErrorKind::Cancelled
    }
}

#[derive(Debug, Default)]
pub struct Finished {
    pub summary: Summary,
    pub warnings: Vec<Warning>,
    /// The password that worked, when one was asked for.
    pub password: Option<String>,
}

/// A started job. Dropping it ends the worker and removes what it left behind.
pub struct Task {
    control: Control,
    events: Receiver<Event>,
    paused: Cell<bool>,
}

impl Task {
    pub fn start(job: &Job) -> Result<Task, Failure> {
        let worker = Worker::start(&worker_program(), job)
            .map_err(|error| Failure { kind: ErrorKind::Other, message: format!("seabag: {error}") })?;
        let control = worker.control();
        let (sender, events) = async_channel::bounded(64);
        std::thread::spawn(move || {
            for event in worker {
                // Leaving the loop drops the worker, which kills it.
                if sender.send_blocking(event).is_err() {
                    break;
                }
            }
        });
        Ok(Task { control, events, paused: Cell::new(false) })
    }

    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// Returns whether the job is paused now.
    pub fn toggle_pause(&self) -> bool {
        let pause = !self.paused.get();
        if pause {
            self.control.pause();
        } else {
            self.control.resume();
        }
        self.paused.set(pause);
        pause
    }

    /// Wait for the end. Questions of the worker become dialogs on `parent`, looked up when there is one: a window may
    /// have appeared in the meantime. `subject` is the name of the archive.
    pub async fn run(
        &self,
        parent: impl Fn() -> Option<gtk::Widget>,
        subject: &str,
        mut on_event: impl FnMut(&Event),
    ) -> Result<Finished, Failure> {
        let mut finished = Finished::default();
        while let Ok(event) = self.events.recv().await {
            on_event(&event);
            match event {
                Event::NeedPassword { wrong } => {
                    finished.password = questions::password(parent().as_ref(), subject, wrong).await;
                    if finished.password.is_some() {
                        self.control.reply(&Reply::Password { password: finished.password.clone() });
                    } else {
                        self.control.cancel();
                    }
                }
                Event::Conflicts { count, sample } => {
                    let action = questions::conflict(parent().as_ref(), count, &sample).await;
                    self.control.reply(&Reply::Conflict { action });
                }
                Event::Suspicious { packed, unpacked } => {
                    let proceed = questions::suspicious(parent().as_ref(), subject, packed, unpacked).await;
                    self.control.reply(&Reply::Proceed { proceed });
                }
                Event::Warning(warning) if finished.warnings.len() < WARNINGS_MAX => {
                    finished.warnings.push(warning)
                }
                Event::Done(summary) => {
                    finished.summary = summary;
                    return Ok(finished);
                }
                Event::Failed { kind, message } => return Err(Failure { kind, message }),
                _ => {}
            }
        }
        Err(Failure { kind: ErrorKind::Other, message: String::new() })
    }
}

/// The one job a window works on, if any.
#[derive(Default)]
pub struct Slot(RefCell<Option<std::rc::Rc<Task>>>);

impl Slot {
    pub fn set(&self, task: Option<std::rc::Rc<Task>>) {
        self.0.replace(task);
    }

    pub fn get(&self) -> Option<std::rc::Rc<Task>> {
        self.0.borrow().clone()
    }

    pub fn is_busy(&self) -> bool {
        self.0.borrow().is_some()
    }
}

/// Work that must not block the main loop.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    gtk::gio::spawn_blocking(work).await.ok()
}

pub fn spawn(future: impl Future<Output = ()> + 'static) {
    glib::spawn_future_local(future);
}
