//! Run a job in a worker process and talk to the person in the terminal about it.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use seabag_engine::{
    client::Worker,
    proto::{Conflict, ErrorKind, Event, Job, Progress, Reply, Summary, WarningKind},
};

use crate::args::Global;

/// Short jobs finish without a progress line.
const PROGRESS_AFTER: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    Success,
    /// Something is damaged or missing in the result.
    Incomplete,
    Failure,
}

impl From<Outcome> for ExitCode {
    fn from(outcome: Outcome) -> ExitCode {
        ExitCode::from(match outcome {
            Outcome::Success => 0,
            Outcome::Incomplete => 1,
            Outcome::Failure => 2,
        })
    }
}

pub struct Driver {
    program: PathBuf,
    password: Option<String>,
    yes: bool,
    quiet: bool,
    /// Somebody can answer.
    interactive: bool,
    /// A progress line is visible.
    line: bool,
}

/// Names come from strangers and must not control the terminal.
pub fn visible(name: &str) -> String {
    let hidden = |letter: char| {
        letter.is_control() || matches!(letter, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
    };
    name.replace(hidden, "\u{FFFD}")
}

impl Driver {
    pub fn new(options: &Global) -> anyhow::Result<Driver> {
        let password = match &options.password_file {
            Some(path) => Some(read_password(path)?),
            None => None,
        };
        Ok(Driver {
            program: std::env::current_exe()?,
            password,
            yes: options.yes,
            quiet: options.quiet,
            interactive: io::stdin().is_terminal() && io::stderr().is_terminal(),
            line: false,
        })
    }

    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// The password for a new archive.
    pub fn new_password(&self) -> anyhow::Result<String> {
        if let Some(password) = &self.password {
            return Ok(password.clone());
        }
        if !self.interactive {
            bail!("no terminal to ask for a password, use --password-file");
        }
        let password = rpassword::prompt_password("New password: ")?;
        if password.is_empty() {
            bail!("the password is empty");
        }
        if rpassword::prompt_password("Repeat it: ")? != password {
            bail!("the passwords are different");
        }
        Ok(password)
    }

    /// `subject` is what messages are about.
    pub fn run(
        &mut self,
        job: &Job,
        subject: &str,
        on_event: &mut dyn FnMut(&Event),
    ) -> anyhow::Result<Outcome> {
        let started = Instant::now();
        let worker = Worker::start(&self.program, job).context("cannot start the worker process")?;
        let control = worker.control();
        for event in worker {
            on_event(&event);
            match event {
                Event::Progress(progress) if started.elapsed() > PROGRESS_AFTER => self.show(&progress),
                Event::NeedPassword { wrong } => {
                    self.clear();
                    let password = self.ask_password(wrong)?;
                    control.reply(&Reply::Password { password });
                }
                Event::Conflicts { count, sample } => {
                    self.clear();
                    control.reply(&Reply::Conflict { action: self.ask_conflict(count, &sample)? });
                }
                Event::Suspicious { packed, unpacked } => {
                    self.clear();
                    let text = format!("{subject}: {} grow to {}.", bytes(packed), bytes(unpacked));
                    let proceed = self.yes || self.confirm(&format!("{text} Extract anyway?"))?;
                    if !proceed && !self.interactive {
                        eprintln!("{text} Use --yes to extract it anyway.");
                    }
                    control.reply(&Reply::Proceed { proceed });
                }
                Event::Warning(warning) => {
                    self.clear();
                    let detail = visible(&warning.detail);
                    let detail = match warning.kind {
                        WarningKind::UnsafeLink => format!("left out, the link points to {detail}"),
                        _ => detail,
                    };
                    eprintln!("warning: {}: {detail}", visible(&warning.path));
                }
                Event::Done(summary) => {
                    self.clear();
                    self.report(job, subject, &summary);
                    return Ok(if summary.errors > 0 { Outcome::Incomplete } else { Outcome::Success });
                }
                Event::Failed { kind, message } => {
                    self.clear();
                    let subject = if subject.is_empty() { String::new() } else { format!("{subject}: ") };
                    eprintln!("seabag: {subject}{}", visible(&message));
                    match kind {
                        ErrorKind::MissingCodec => {
                            eprintln!("Install the package 7zip-rar to extract RAR archives.")
                        }
                        ErrorKind::WrongPassword if !self.interactive => {
                            eprintln!("Use --password-file to pass a password without a terminal.");
                        }
                        ErrorKind::Exists => eprintln!("Use --force to replace it."),
                        _ => {}
                    }
                    return Ok(Outcome::Failure);
                }
                _ => {}
            }
        }
        bail!("the worker process stopped without a result")
    }

    fn report(&self, job: &Job, subject: &str, summary: &Summary) {
        if self.quiet || matches!(job, Job::List { .. } | Job::Hash { .. }) {
            return;
        }
        let amount = format!(
            "{} {}, {}, {:.1} s",
            summary.files,
            if summary.files == 1 { "file" } else { "files" },
            bytes(summary.bytes),
            summary.millis as f64 / 1000.0
        );
        let skipped =
            if summary.skipped > 0 { format!(", {} skipped", summary.skipped) } else { String::new() };
        let text = match (job, &summary.output) {
            (Job::Test { .. }, _) if summary.errors > 0 => format!("{subject}: {} errors", summary.errors),
            (Job::Test { .. }, _) => format!("{subject}: no errors ({amount})"),
            (Job::Edit(_), _) => format!("{subject}: changed"),
            (Job::Create(_), Some(output)) => {
                let size = output.metadata().map(|data| data.len()).unwrap_or_default();
                format!("{} ({amount}, now {})", output.display(), bytes(size))
            }
            (_, Some(output)) => format!("{subject} → {} ({amount}{skipped})", output.display()),
            _ => format!("{subject}: nothing extracted"),
        };
        println!("{text}");
    }

    fn ask_password(&mut self, wrong: bool) -> anyhow::Result<Option<String>> {
        if !self.interactive {
            return Ok(None);
        }
        let prompt = if wrong { "Wrong password. Password: " } else { "Password: " };
        let password = Some(rpassword::prompt_password(prompt)?).filter(|password| !password.is_empty());
        // The next archive of the same command often has the same one.
        self.password.clone_from(&password);
        Ok(password)
    }

    fn ask_conflict(&self, count: u64, sample: &[String]) -> anyhow::Result<Option<Conflict>> {
        eprintln!("{count} files exist already, for example {}", visible(&sample.join(", ")));
        if !self.interactive {
            eprintln!("Choose with --conflict what to do with them.");
            return Ok(None);
        }
        loop {
            match self.prompt("[k]eep both, [r]eplace, [s]kip, [c]ancel? ")?.as_str() {
                "k" => return Ok(Some(Conflict::KeepBoth)),
                "r" => return Ok(Some(Conflict::Replace)),
                "s" => return Ok(Some(Conflict::Skip)),
                "c" | "" => return Ok(None),
                _ => {}
            }
        }
    }

    fn confirm(&self, question: &str) -> anyhow::Result<bool> {
        Ok(self.interactive && matches!(self.prompt(&format!("{question} [y/N] "))?.as_str(), "y" | "yes"))
    }

    fn prompt(&self, question: &str) -> io::Result<String> {
        eprint!("{question}");
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        Ok(answer.trim().to_lowercase())
    }

    fn show(&mut self, progress: &Progress) {
        if self.quiet || !io::stderr().is_terminal() {
            return;
        }
        let done = match progress.total {
            Some(total) if total > 0 => {
                format!("{:3}%", (progress.done as f64 / total as f64 * 100.0).min(100.0) as u32)
            }
            _ => bytes(progress.done),
        };
        let name: String = progress.current.chars().filter(|letter| !letter.is_control()).collect();
        let name = match name.char_indices().rev().nth(59) {
            Some((at, _)) if at > 0 => format!("…{}", &name[at..]),
            _ => name,
        };
        eprint!("\r\x1b[K{done}  {name}");
        let _ = io::stderr().flush();
        self.line = true;
    }

    fn clear(&mut self) {
        if std::mem::take(&mut self.line) {
            eprint!("\r\x1b[K");
        }
    }
}

fn read_password(path: &std::path::Path) -> anyhow::Result<String> {
    let input: Box<dyn Read> = if path.as_os_str() == "-" {
        Box::new(io::stdin())
    } else {
        Box::new(File::open(path).with_context(|| format!("cannot open {}", path.display()))?)
    };
    let mut line = String::new();
    BufReader::new(input).read_line(&mut line)?;
    let password = line.trim_end_matches(['\n', '\r']);
    if password.is_empty() {
        bail!("the password file is empty");
    }
    Ok(password.to_owned())
}

pub fn bytes(count: u64) -> String {
    const UNITS: [&str; 5] = ["kB", "MB", "GB", "TB", "PB"];
    if count < 1000 {
        return format!("{count} B");
    }
    let mut value = count as f64 / 1000.0;
    let mut unit = 0;
    while value >= 999.95 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_for_people() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(1000), "1.0 kB");
        assert_eq!(bytes(999_960), "1.0 MB");
        assert_eq!(bytes(2_310_000_000), "2.3 GB");
    }
}
