//! Helpers shared by the end-to-end tests of the command line.

#![allow(dead_code)]

use std::{
    collections::BTreeMap,
    fs::{self, File},
    hash::Hasher,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Output, Stdio},
    time::{Duration, Instant},
};

/// The command line program under test, with no terminal on its standard input.
pub fn seabag() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_seabag"));
    command.stdin(Stdio::null());
    command
}

/// Run a command and collect its output.
pub fn output(command: &mut Command) -> Output {
    command.output().unwrap_or_else(|error| panic!("cannot run {command:?}: {error}"))
}

/// Exit code of a finished command; panics when a signal ended it.
pub fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or_else(|| panic!("the process was killed by a signal: {:?}", output.status))
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn assert_success(output: &Output) {
    assert_eq!(code(output), 0, "stdout:\n{}\nstderr:\n{}", text(&output.stdout), text(&output.stderr));
}

pub fn assert_code(output: &Output, expected: i32) {
    assert_eq!(
        code(output),
        expected,
        "stdout:\n{}\nstderr:\n{}",
        text(&output.stdout),
        text(&output.stderr)
    );
}

pub fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

pub fn write(path: &Path, data: &[u8]) {
    fs::write(path, data).unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()))
}

/// A finished command whose output was read while it ran.
pub struct Finished {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Finished {
    pub fn code(&self) -> i32 {
        self.status.code().unwrap_or_else(|| panic!("the process was killed by a signal: {:?}", self.status))
    }

    pub fn stderr(&self) -> String {
        text(&self.stderr)
    }
}

/// Run a command, reading its output while it runs, and kill it when it takes too long.
pub fn run_with_timeout(command: &mut Command, timeout: Duration) -> Finished {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("cannot run {command:?}: {error}"));
    let stdout = child.stdout.take().expect("the standard output is piped");
    let stderr = child.stderr.take().expect("the standard error is piped");
    let out = std::thread::spawn(move || {
        let mut reader = stdout;
        let mut data = Vec::new();
        reader.read_to_end(&mut data).expect("cannot read the standard output");
        data
    });
    let err = std::thread::spawn(move || {
        let mut reader = stderr;
        let mut data = Vec::new();
        reader.read_to_end(&mut data).expect("cannot read the standard error");
        data
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait().expect("cannot wait for the process") {
            Some(status) => break status,
            None if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{command:?} did not end within {timeout:?}");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    Finished {
        status,
        stdout: out.join().expect("the reader of the standard output panicked"),
        stderr: err.join().expect("the reader of the standard error panicked"),
    }
}

/// Whether a program is in the search path.
pub fn tool(name: &str) -> bool {
    let found = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|folder| folder.join(name).is_file()));
    if !found && std::env::var_os("SEABAG_REQUIRE_TOOLS").is_some() {
        panic!("{name} is not installed and SEABAG_REQUIRE_TOOLS is set");
    }
    found
}

/// The CRC-32 of zlib and zip.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    File,
    Symlink,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    None,
    Hash(u64),
    Link(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub kind: Kind,
    pub mode: u32,
    pub modified: Option<i64>,
    pub content: Content,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tree {
    pub entries: BTreeMap<PathBuf, Node>,
}

impl Tree {
    pub fn read(root: &Path) -> Tree {
        Tree::read_skipping(root, Path::new(""))
    }

    /// Like [`Tree::read`], but leaves out `skip` and everything below it.
    pub fn read_skipping(root: &Path, skip: &Path) -> Tree {
        let mut tree = Tree::default();
        tree.add(root, Path::new(""), skip);
        tree
    }

    fn add(&mut self, path: &Path, relative: &Path, skip: &Path) {
        let data = fs::symlink_metadata(path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let kind = if data.is_dir() {
            Kind::Folder
        } else if data.file_type().is_symlink() {
            Kind::Symlink
        } else if data.is_file() {
            Kind::File
        } else {
            Kind::Other
        };
        let content = match kind {
            Kind::File => Content::Hash(hash_file(path)),
            Kind::Symlink => Content::Link(fs::read_link(path).expect("cannot read a symbolic link")),
            _ => Content::None,
        };
        let modified = match kind {
            Kind::File | Kind::Folder => Some(data.mtime()),
            _ => None,
        };
        if !relative.as_os_str().is_empty() {
            self.entries.insert(
                relative.to_owned(),
                Node { kind, mode: data.permissions().mode() & 0o7777, modified, content },
            );
        }
        if kind == Kind::Folder {
            let mut children: Vec<_> = fs::read_dir(path)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
                .map(|entry| entry.expect("cannot read a folder entry"))
                .collect();
            children.sort_by_key(|entry| entry.file_name());
            for child in children {
                let child_relative = relative.join(child.file_name());
                if !skip.as_os_str().is_empty() && child_relative.starts_with(skip) {
                    continue;
                }
                self.add(&child.path(), &child_relative, skip);
            }
        }
    }

    /// The tree without `prefix` and everything below it.
    pub fn without(&self, prefix: &Path) -> Tree {
        Tree {
            entries: self
                .entries
                .iter()
                .filter(|(path, _)| !path.starts_with(prefix))
                .map(|(path, node)| (path.clone(), node.clone()))
                .collect(),
        }
    }
}

fn hash_file(path: &Path) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut file = File::open(path).unwrap_or_else(|error| panic!("cannot open {}: {error}", path.display()));
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).expect("cannot read a file");
        if count == 0 {
            break;
        }
        hasher.write(&buffer[..count]);
    }
    hasher.finish()
}

/// Compare two trees and print only the differences.
pub fn assert_same(left: &Tree, right: &Tree, what: &str) {
    let mut differences = Vec::new();
    for (path, node) in &left.entries {
        match right.entries.get(path) {
            None => differences.push(format!("{}: missing", path.display())),
            Some(other) if other != node => {
                differences.push(format!("{}: {:?} here, {:?} there", path.display(), node, other))
            }
            Some(_) => {}
        }
    }
    for path in right.entries.keys() {
        if !left.entries.contains_key(path) {
            differences.push(format!("{}: unexpected", path.display()));
        }
    }
    if !differences.is_empty() {
        panic!("{what}: {} differences\n{}", differences.len(), differences.join("\n"));
    }
}

/// A varied tree for the round trips.
pub fn sample(dir: &Path) {
    fs::create_dir_all(dir).expect("cannot create the sample folder");
    fs::write(dir.join("empty.txt"), b"").expect("cannot write a file");
    fs::create_dir(dir.join("empty folder")).expect("cannot create a folder");

    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut random = Vec::with_capacity(3 << 20);
    while random.len() < 3 << 20 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        random.extend_from_slice(&state.to_le_bytes());
    }
    random.truncate(3 << 20);
    fs::write(dir.join("random.bin"), &random).expect("cannot write a file");

    let line = b"The quick brown fox jumps over the lazy dog.\n";
    let mut text = Vec::with_capacity(5 << 20);
    while text.len() < 5 << 20 {
        text.extend_from_slice(line);
    }
    text.truncate(5 << 20);
    fs::write(dir.join("text.txt"), &text).expect("cannot write a file");

    for folder in 0..10 {
        let folder = dir.join("small").join(format!("f{folder:02}"));
        fs::create_dir_all(&folder).expect("cannot create a folder");
        for file in 0..30 {
            fs::write(
                folder.join(format!("file{file:03}.txt")),
                format!("file {} {file}\n", folder.display()),
            )
            .expect("cannot write a file");
        }
    }

    fs::write(dir.join("with space.txt"), b"space\n").expect("cannot write a file");
    fs::write(dir.join("Tiếng Việt.txt"), b"vietnamese\n").expect("cannot write a file");
    fs::write(dir.join("日本語.txt"), b"japanese\n").expect("cannot write a file");
    fs::write(dir.join("-dash.txt"), b"dash\n").expect("cannot write a file");

    let executable = dir.join("executable.sh");
    fs::write(&executable, b"#!/bin/sh\necho hello\n").expect("cannot write a file");

    let readonly = dir.join("readonly.txt");
    fs::write(&readonly, b"read only\n").expect("cannot write a file");

    fs::write(dir.join("target.txt"), b"target\n").expect("cannot write a file");
    std::os::unix::fs::symlink("target.txt", dir.join("link.txt")).expect("cannot create a symbolic link");

    fs::create_dir(dir.join("hard")).expect("cannot create a folder");
    fs::write(dir.join("hard/a.txt"), b"hard linked\n").expect("cannot write a file");
    fs::hard_link(dir.join("hard/a.txt"), dir.join("hard/b.txt")).expect("cannot create a hard link");

    let old = dir.join("old.txt");
    fs::write(&old, b"old\n").expect("cannot write a file");

    let sparse = dir.join("sparse.bin");
    let mut file = File::create(&sparse).expect("cannot create a file");
    file.write_all(b"start").expect("cannot write a file");
    file.seek(SeekFrom::Start(1 << 20)).expect("cannot seek");
    file.write_all(b"end").expect("cannot write a file");
    drop(file);

    // Even seconds, so that formats with a two-second resolution keep the time.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is before 1970")
        .as_secs() as i64;
    set_all_mtimes(dir, now & !1);
    set_mtime(&old, 981_173_106);
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).expect("cannot set permissions");
    fs::set_permissions(&readonly, fs::Permissions::from_mode(0o444)).expect("cannot set permissions");
}

fn set_all_mtimes(path: &Path, seconds: i64) {
    set_mtime(path, seconds);
    if path.is_dir() {
        for entry in fs::read_dir(path).expect("cannot read a folder") {
            set_all_mtimes(&entry.expect("cannot read a folder entry").path(), seconds);
        }
    }
}

fn set_mtime(path: &Path, seconds: i64) {
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds as u64);
    let file = if path.is_dir() { File::open(path) } else { File::options().write(true).open(path) }
        .unwrap_or_else(|error| panic!("cannot open {}: {error}", path.display()));
    file.set_modified(time)
        .unwrap_or_else(|error| panic!("cannot set the time of {}: {error}", path.display()));
}
