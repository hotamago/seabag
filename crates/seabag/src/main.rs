//! `seabag`: archives on the command line, and the worker process behind the applications.

mod args;
mod drive;
mod list;

use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, bail};
use args::{Args, Command};
use clap::{CommandFactory, Parser};
use drive::{Driver, Outcome};
use seabag_engine::{
    hash::Algorithm,
    proto::{
        Change, CreateJob, CreateOptions, EditJob, Event, ExtractJob, Format, Job, Layout, Level, Selection,
        Source,
    },
    worker,
};

fn main() -> ExitCode {
    // Not part of the command line for people: the protocol is private to one version.
    if std::env::args_os().nth(1).is_some_and(|argument| argument == "--worker") {
        return if worker::main() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    match run(Args::parse()) {
        Ok(outcome) => outcome.into(),
        Err(error) => {
            eprintln!("seabag: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run(args: Args) -> anyhow::Result<Outcome> {
    let mut driver = Driver::new(&args.global)?;
    match args.command {
        Command::Extract(options) => {
            if !options.only.is_empty() && options.archives.len() > 1 {
                bail!("--only works with one archive at a time");
            }
            let dest = options.output.as_deref().unwrap_or(Path::new("."));
            let layout = match (options.folder, options.direct) {
                (true, _) => Layout::Folder,
                (_, true) => Layout::Direct,
                _ => Layout::Smart,
            };
            let selection =
                (!options.only.is_empty()).then(|| Selection { paths: options.only, base: String::new() });
            let mut result = Outcome::Success;
            for archive in &options.archives {
                let job = Job::Extract(ExtractJob {
                    archive: driver.source(archive, options.encoding.as_deref())?,
                    dest: absolute(dest)?,
                    layout,
                    conflict: options.conflict.into(),
                    selection: selection.clone(),
                    unsafe_links: options.allow_unsafe_links,
                });
                result = result.max(driver.run(&job, &archive.to_string_lossy(), &mut |_| ())?);
            }
            Ok(result)
        }
        Command::List(options) => {
            let job = Job::List { archive: driver.source(&options.archive, options.encoding.as_deref())? };
            let mut listing = list::Listing::new(options.json);
            let outcome = driver.run(&job, "", &mut |event| listing.add(event))?;
            if outcome != Outcome::Failure {
                listing.print().or_else(ignore_closed_pipe)?;
            }
            Ok(outcome)
        }
        Command::Test { archives } => {
            let mut result = Outcome::Success;
            for archive in &archives {
                let job = Job::Test { archive: driver.source(archive, None)? };
                result = result.max(driver.run(&job, &archive.to_string_lossy(), &mut |_| ())?);
            }
            Ok(result)
        }
        Command::Create(options) => {
            let name = options.output.to_string_lossy();
            let format = match options.format {
                Some(format) => format,
                None => Format::from_file_name(&name).with_context(|| {
                    format!("cannot tell the format from “{name}”, choose one with --format")
                })?,
            };
            if options.encrypt && !format.supports_password() {
                bail!("{} archives cannot be encrypted, use 7z or zip", format.extension());
            }
            if options.encrypt_names && format != Format::SevenZip {
                bail!("only 7z hides the names of the files");
            }
            let encrypt = options.encrypt || options.encrypt_names || args.global.password_file.is_some();
            let password = if encrypt { Some(driver.new_password()?) } else { None };
            let job = Job::Create(CreateJob {
                sources: options.files.iter().map(|path| absolute(path)).collect::<Result<_, _>>()?,
                output: absolute(&options.output)?,
                overwrite: options.force,
                options: CreateOptions {
                    format,
                    level: options.level,
                    password,
                    encrypt_names: options.encrypt_names,
                    legacy_encryption: options.zipcrypto,
                    volume_size: options.split,
                    method: options.method,
                    dictionary: options.dictionary,
                    solid: options.solid,
                    threads: options.threads,
                    exclude: options.exclude,
                },
            });
            driver.run(&job, &name, &mut |_| ())
        }
        Command::Add { archive, files, into, level } => {
            let sources = files.iter().map(|path| absolute(path)).collect::<Result<_, _>>()?;
            edit(&mut driver, &archive, Change::Add { sources, into }, level)
        }
        Command::Delete { archive, paths } => {
            edit(&mut driver, &archive, Change::Delete { paths }, Level::default())
        }
        Command::Rename { archive, from, to } => {
            edit(&mut driver, &archive, Change::Rename { from, to }, Level::default())
        }
        Command::Mkdir { archive, path } => {
            edit(&mut driver, &archive, Change::NewFolder { path }, Level::default())
        }
        Command::Hash { files, algorithms } => {
            let algorithms = if algorithms.is_empty() { vec![Algorithm::Sha256] } else { algorithms };
            let many = algorithms.len() > 1;
            let files: Vec<PathBuf> = files.iter().map(|path| absolute(path)).collect::<Result<_, _>>()?;
            driver.run(&Job::Hash { files, algorithms }, "", &mut |event| {
                if let Event::Checksum { file, algorithm, value } = event {
                    // Like sha256sum, or like its --tag option when there are several.
                    let line = if many {
                        format!("{} ({}) = {value}", algorithm.name(), file.display())
                    } else {
                        format!("{value}  {}", file.display())
                    };
                    let _ = writeln!(io::stdout(), "{line}");
                }
            })
        }
        Command::Completions { shell } => {
            clap_complete::generate(shell, &mut Args::command(), "seabag", &mut io::stdout());
            Ok(Outcome::Success)
        }
        Command::Man { folder } => {
            clap_mangen::generate_to(Args::command(), folder)?;
            Ok(Outcome::Success)
        }
    }
}

fn edit(driver: &mut Driver, archive: &Path, change: Change, level: Level) -> anyhow::Result<Outcome> {
    let job = Job::Edit(EditJob { archive: driver.source(archive, None)?, changes: vec![change], level });
    driver.run(&job, &archive.to_string_lossy(), &mut |_| ())
}

fn absolute(path: &Path) -> anyhow::Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("{} is not a valid path", path.display()))
}

/// `seabag list x.zip | head`
fn ignore_closed_pipe(error: io::Error) -> io::Result<()> {
    if error.kind() == io::ErrorKind::BrokenPipe { Ok(()) } else { Err(error) }
}

impl Driver {
    fn source(&self, path: &Path, encoding: Option<&str>) -> anyhow::Result<Source> {
        Ok(Source {
            path: absolute(path)?,
            password: self.password().map(str::to_owned),
            encoding: encoding.map(str::to_owned),
        })
    }
}
