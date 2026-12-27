//! Compare the result with the original tools, in both directions.

mod common;

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use common::*;

/// Run a program in `dir` without its output. Returns false when it is not installed.
fn run(dir: &Path, line: &str) -> bool {
    let mut words = line.split(' ');
    let program = words.next().expect("an empty command line");
    if !tool(program) {
        return false;
    }
    let out = output(Command::new(program).env("LC_ALL", "C.UTF-8").current_dir(dir).args(words));
    assert!(out.status.success(), "{line}: {}{}", text(&out.stdout), text(&out.stderr));
    true
}

struct Place {
    dir: tempfile::TempDir,
    tree: PathBuf,
}

fn place() -> Place {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = dir.path().join("sample");
    sample(&tree);
    std::fs::create_dir(dir.path().join("out")).expect("cannot create a folder");
    Place { dir, tree }
}

impl Place {
    fn assert_extracted(&self, what: &str) {
        assert_same(&Tree::read(&self.tree), &Tree::read(&self.dir.path().join("out/sample")), what);
    }
}

/// The tool packs the folder, seabag extracts it, and nothing is different.
fn unpacks_what(archive: &str, line: &str) {
    let place = place();
    if run(place.dir.path(), line) {
        assert_success(&output(seabag().current_dir(&place.dir).args(["extract", "-o", "out", archive])));
        place.assert_extracted(line);
    }
}

/// seabag packs the folder, the tool finds no fault with it and extracts the same.
fn is_understood_by(archive: &str, lines: &[&str]) {
    let place = place();
    assert_success(&output(seabag().current_dir(&place.dir).args(["create", archive, "sample"])));
    if lines.iter().filter(|line| run(place.dir.path(), line)).count() == lines.len() {
        place.assert_extracted(lines[0]);
    }
}

#[test]
fn unpacks_zip() {
    unpacks_what("a.zip", "zip -r -y -q a.zip sample");
    unpacks_what("a.zip", "7z a -bd -snl a.zip sample");
}

#[test]
fn unpacks_7z_and_wim() {
    unpacks_what("a.7z", "7z a -bd -snl a.7z sample");
    unpacks_what("a.wim", "7z a -bd -snl a.wim sample");
}

#[test]
fn unpacks_tar() {
    unpacks_what("a.tar", "tar -cf a.tar sample");
    unpacks_what("a.tar", "tar --sparse -cf a.tar sample");
    unpacks_what("a.tar", "bsdtar --format=pax -cf a.tar sample");
    unpacks_what("a.cpio", "bsdtar --format=newc -cf a.cpio sample");
}

#[test]
fn unpacks_compressed_tar() {
    unpacks_what("a.tar.gz", "tar -czf a.tar.gz sample");
    unpacks_what("a.tar.xz", "tar -cJf a.tar.xz sample");
    unpacks_what("a.tar.bz2", "tar -cjf a.tar.bz2 sample");
    unpacks_what("a.tar.zst", "tar --zstd -cf a.tar.zst sample");
    unpacks_what("a.tar.lz4", "bsdtar --lz4 -cf a.tar.lz4 sample");
    unpacks_what("a.tar.lz", "bsdtar --lzip -cf a.tar.lz sample");
}

#[test]
fn zip_is_understood() {
    is_understood_by("a.zip", &["unzip -q a.zip -d out", "unzip -tq a.zip"]);
    is_understood_by("a.zip", &["7z x -bd -oout a.zip", "7z t a.zip"]);
}

/// More entries than the 16 bits of the original zip format can count.
#[test]
fn zip_with_many_files_is_understood() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    for number in 0..66_000 {
        let folder = dir.path().join(format!("many/{}", number / 1000));
        if number % 1000 == 0 {
            std::fs::create_dir_all(&folder).expect("cannot create a folder");
        }
        write(&folder.join(number.to_string()), b"");
    }
    assert_success(&output(seabag().current_dir(&dir).args(["create", "a.zip", "many"])));
    run(dir.path(), "unzip -tq a.zip");
    run(dir.path(), "7z t a.zip");
    assert_success(&output(seabag().current_dir(&dir).args(["extract", "-o", "out", "a.zip"])));
    assert_same(&Tree::read(&dir.path().join("many")), &Tree::read(&dir.path().join("out/many")), "a.zip");
}

#[test]
fn sevenzip_is_understood() {
    is_understood_by("a.7z", &["7z x -bd -oout a.7z", "7z t a.7z"]);
}

#[test]
fn tar_is_understood() {
    is_understood_by("a.tar", &["tar -xf a.tar -C out"]);
    is_understood_by("a.tar.gz", &["tar -xzf a.tar.gz -C out", "gzip -t a.tar.gz"]);
    is_understood_by("a.tar.xz", &["tar -xJf a.tar.xz -C out", "xz -t a.tar.xz"]);
    is_understood_by("a.tar.bz2", &["tar -xjf a.tar.bz2 -C out", "bzip2 -t a.tar.bz2"]);
    is_understood_by("a.tar.zst", &["tar --zstd -xf a.tar.zst -C out", "zstd -tq a.tar.zst"]);
    is_understood_by("a.tar.lz4", &["bsdtar -xf a.tar.lz4 -C out", "lz4 -tq a.tar.lz4"]);
}

#[test]
fn checksums_are_the_same() {
    let place = place();
    for (algorithm, line) in [
        ("sha256", "sha256sum sample/random.bin"),
        ("sha512", "sha512sum sample/random.bin"),
        ("sha1", "sha1sum sample/random.bin"),
        ("md5", "md5sum sample/random.bin"),
        ("blake3", "b3sum sample/random.bin"),
    ] {
        let mut words = line.split(' ');
        let program = words.next().expect("an empty command line");
        if !tool(program) {
            continue;
        }
        let first = |out: std::process::Output| {
            assert_success(&out);
            text(&out.stdout).split_whitespace().next().unwrap_or_default().to_owned()
        };
        let ours =
            output(seabag().current_dir(&place.dir).args(["hash", "-a", algorithm, "sample/random.bin"]));
        let theirs = output(Command::new(program).current_dir(&place.dir).args(words));
        assert_eq!(first(ours), first(theirs), "{algorithm}");
    }
}
