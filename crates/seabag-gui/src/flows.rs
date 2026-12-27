//! Jobs that start from the file manager and need no window of their own: a progress window only when they take long,
//! and at the end the result is selected in the file manager.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use adw::prelude::*;
use gtk::{gio, glib};
use seabag_engine::proto::{
    CreateJob, CreateOptions, ErrorKind, Event, ExtractJob, Format, Job, Layout, Source,
};

use crate::{
    app::App,
    compress::{default_name, free_path},
    job::{Failure, Finished, Task},
    progress::ProgressWindow,
    report::{self, Problems},
    text::{amount, failure, file_name, folder_name, size, tr, trf, trn},
    widgets::{choose_folder, show_in_files},
};

const FILES_NOTICES: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The folder the archive is in.
    Here,
    /// A new folder next to the archive.
    NewFolder,
    /// Ask.
    Choose,
}

/// Several jobs that share one progress window.
struct Batch<'a> {
    window: ProgressWindow,
    problems: Vec<Problems>,
    done: Vec<(PathBuf, Finished)>,
    cancelled: bool,
    count: usize,
    app: &'a App,
}

impl<'a> Batch<'a> {
    fn new(app: &'a App, count: usize) -> Batch<'a> {
        Batch {
            window: ProgressWindow::new(&app.app),
            problems: Vec::new(),
            done: Vec::new(),
            cancelled: false,
            count,
            app,
        }
    }

    async fn run(&mut self, title: &str, subject: &str, job: &Job) -> Result<Finished, Failure> {
        let task = Rc::new(Task::start(job)?);
        let title = if self.count > 1 {
            format!("{title} ({} / {})", self.done.len() + self.problems.len() + 1, self.count)
        } else {
            title.to_owned()
        };
        self.window.panel.start(&title, task.clone());
        let window = &self.window;
        window.show_later();
        let result = task
            .run(
                || window.parent(),
                subject,
                |event| match event {
                    Event::Progress(progress) => {
                        window.show_later();
                        window.panel.show(progress);
                    }
                    Event::NeedPassword { .. } | Event::Conflicts { .. } | Event::Suspicious { .. } => {
                        window.do_not_show()
                    }
                    _ => {}
                },
            )
            .await;
        self.window.panel.stop();
        result
    }

    fn add(&mut self, subject: &str, result: Result<Finished, Failure>) {
        match result {
            Ok(finished) => {
                if !finished.warnings.is_empty() {
                    self.problems.push(Problems::new(subject, &finished.warnings));
                }
                let output = finished.summary.output.clone().unwrap_or_default();
                self.done.push((output, finished));
            }
            Err(problem) if problem.is_cancelled() => self.cancelled = true,
            Err(problem) => {
                self.problems.push(Problems {
                    subject: subject.to_owned(),
                    lines: vec![(tr("Failed"), failure(&problem))],
                });
            }
        }
    }

    /// Show the results, then the problems.
    async fn finish(self, heading: &str, notify: impl Fn(&[(PathBuf, Finished)]) -> (String, String)) {
        let shown = self.window.was_shown();
        drop(self.window);
        let result = self.done.iter().rev().map(|(path, _)| path).find(|path| !path.as_os_str().is_empty());
        if let Some(path) = result {
            // After a long job people are somewhere else by now.
            if shown {
                let (title, body) = notify(&self.done);
                self.app.notify(&title, &body, path);
            } else if self.app.settings.show_result() {
                // Files needs a moment to notice what is new; before that it has nothing to select.
                glib::timeout_future(FILES_NOTICES).await;
                show_in_files(path.clone()).await;
            }
        }
        if !self.problems.is_empty() {
            report::show(None, heading, &self.problems).await;
        }
    }
}

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("/"))
}

pub async fn extract(app: Rc<App>, archives: Vec<PathBuf>, target: Target) {
    let Some(first) = archives.first() else { return };
    let mut chosen = None;
    if target == Target::Choose {
        chosen = choose_folder(None, &tr("Extract To"), Some(parent(first))).await;
        if chosen.is_none() {
            return;
        }
    }
    let mut batch = Batch::new(&app, archives.len());
    let mut password = None;
    for archive in &archives {
        let name = file_name(archive);
        let title = trf("Extracting “{name}”", &[("name", &name)]);
        let mut job = ExtractJob {
            archive: Source { path: archive.clone(), password: password.clone(), encoding: None },
            dest: chosen.clone().unwrap_or_else(|| parent(archive).to_owned()),
            layout: if target == Target::NewFolder { Layout::Folder } else { Layout::Smart },
            conflict: Default::default(),
            selection: None,
            unsafe_links: false,
        };
        let mut result = batch.run(&title, &name, &Job::Extract(job.clone())).await;
        // A CD, a share without write access: another folder is needed after all.
        if matches!(&result, Err(problem) if problem.kind == ErrorKind::PermissionDenied) && chosen.is_none()
        {
            chosen =
                choose_folder(None, &tr("Extract to a Folder You Can Write To"), Some(&glib::home_dir()))
                    .await;
            if let Some(folder) = &chosen {
                job.dest.clone_from(folder);
                result = batch.run(&title, &name, &Job::Extract(job)).await;
            }
        }
        if let Ok(finished) = &result {
            // Archives that belong together often have the same password.
            password = finished.password.clone().or(password);
            if app.settings.delete_after_extract() && finished.summary.errors == 0 {
                let _ = gio::File::for_path(archive).trash_future(glib::Priority::DEFAULT).await;
            }
        }
        batch.add(&name, result);
        if batch.cancelled {
            break;
        }
    }
    let heading = tr("Extracted with Problems");
    batch
        .finish(&heading, |done| match done {
            [(path, finished)] => (
                trf("“{name}” Extracted", &[("name", &file_name(first))]),
                trf(
                    "{amount}, in “{folder}”",
                    &[("amount", &amount(&finished.summary)), ("folder", &folder_name(parent(path)))],
                ),
            ),
            many => (
                trn("{n} Archive Extracted", "{n} Archives Extracted", many.len() as u64, &[]),
                String::new(),
            ),
        })
        .await;
}

/// Returns the first new archive.
pub async fn create(app: Rc<App>, jobs: Vec<CreateJob>) -> Option<PathBuf> {
    if jobs.is_empty() {
        return None;
    }
    let mut batch = Batch::new(&app, jobs.len());
    for job in jobs {
        let name = file_name(&job.output);
        let title = trf("Creating “{name}”", &[("name", &name)]);
        let result = batch.run(&title, &name, &Job::Create(job)).await;
        batch.add(&name, result);
        if batch.cancelled {
            break;
        }
    }
    let first = batch.done.first().map(|(path, _)| path.clone());
    let heading = tr("Compressed with Problems");
    batch
        .finish(&heading, |done| match done {
            [(path, finished)] => {
                let packed = path.metadata().map(|data| data.len()).unwrap_or_default();
                let body = match finished.summary.bytes {
                    bytes if bytes > packed && packed > 0 => {
                        let saved = 100 - packed * 100 / bytes;
                        trf(
                            "{size}, {percent} % smaller",
                            &[("size", &size(packed)), ("percent", &saved.to_string())],
                        )
                    }
                    _ => size(packed),
                };
                (trf("“{name}” Is Ready", &[("name", &file_name(path))]), body)
            }
            many => {
                (trn("{n} Archive Is Ready", "{n} Archives Are Ready", many.len() as u64, &[]), String::new())
            }
        })
        .await;
    first
}

/// One click: no questions, the usual settings, a free name.
pub async fn quick_compress(app: Rc<App>, sources: Vec<PathBuf>, format: Format) {
    let Some(first) = sources.first() else { return };
    let output = free_path(parent(first), &default_name(&sources), format.extension());
    let options = CreateOptions { format, level: app.settings.level(), ..CreateOptions::default() };
    create(app, vec![CreateJob { sources, output, overwrite: false, options }]).await;
}

pub async fn test(app: Rc<App>, archives: Vec<PathBuf>) {
    let mut batch = Batch::new(&app, archives.len());
    let mut password = None;
    for archive in &archives {
        let name = file_name(archive);
        let job = Job::Test {
            archive: Source { path: archive.clone(), password: password.clone(), encoding: None },
        };
        let result = batch.run(&trf("Testing “{name}”", &[("name", &name)]), &name, &job).await;
        if let Ok(finished) = &result {
            password = finished.password.clone().or(password);
        }
        batch.add(&name, result);
        if batch.cancelled {
            return;
        }
    }
    let Batch { window, problems, done, .. } = batch;
    drop(window);
    if problems.is_empty() {
        let body = match done.as_slice() {
            [(_, finished)] => trf(
                "“{name}”: {amount}",
                &[
                    ("name", &archives.first().map(|path| file_name(path)).unwrap_or_default()),
                    ("amount", &amount(&finished.summary)),
                ],
            ),
            many => trn("{n} archive", "{n} archives", many.len() as u64, &[]),
        };
        let dialog = adw::AlertDialog::new(Some(&tr("No Problems Found")), Some(&body));
        dialog.add_response("close", &tr("Close"));
        dialog.choose_future(gtk::Widget::NONE).await;
    } else {
        report::show(None, &tr("The Test Found Problems"), &problems).await;
    }
}
