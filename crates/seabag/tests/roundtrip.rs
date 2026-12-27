//! Create, test and extract every format, with the options the command line offers.

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use common::*;

fn make_sample(dir: &Path) -> PathBuf {
    let tree = dir.join("sample");
    sample(&tree);
    tree
}

fn create(archive: &Path, tree: &Path, extra: &[&str]) -> Output {
    let mut command = seabag();
    command.arg("create");
    command.args(extra);
    command.arg(archive);
    command.arg(tree);
    output(&mut command)
}

fn test(archive: &Path) -> Output {
    output(seabag().arg("test").arg(archive))
}

fn extract(archive: &Path, dest: &Path, extra: &[&str]) -> Output {
    let mut command = seabag();
    command.arg("extract");
    command.args(extra);
    command.arg(archive);
    command.arg("--output");
    command.arg(dest);
    output(&mut command)
}

fn roundtrip(format: &str) {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = make_sample(dir.path());
    let archive = dir.path().join(format!("sample.{format}"));
    assert_success(&create(&archive, &tree, &[]));
    assert_success(&test(&archive));
    let dest = dir.path().join("out");
    assert_success(&extract(&archive, &dest, &[]));
    assert_same(&Tree::read(&tree), &Tree::read(&dest.join("sample")), format);
}

#[test]
fn zip_roundtrip() {
    roundtrip("zip");
}

#[test]
fn sevenzip_roundtrip() {
    roundtrip("7z");
}

#[test]
fn tar_zst_roundtrip() {
    roundtrip("tar.zst");
}

#[test]
fn tar_xz_roundtrip() {
    roundtrip("tar.xz");
}

#[test]
fn tar_gz_roundtrip() {
    roundtrip("tar.gz");
}

#[test]
fn tar_bz2_roundtrip() {
    roundtrip("tar.bz2");
}

#[test]
fn tar_lz4_roundtrip() {
    roundtrip("tar.lz4");
}

#[test]
fn tar_roundtrip() {
    roundtrip("tar");
}

fn password_roundtrip(format: &str, extra: &[&str]) {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = make_sample(dir.path());
    let archive = dir.path().join(format!("sample.{format}"));
    let password = dir.path().join("password.txt");
    write(&password, b"correct horse\n");
    let mut command = seabag();
    command.arg("--password-file").arg(&password);
    command.arg("create");
    command.args(extra);
    command.arg(&archive).arg(&tree);
    assert_success(&output(&mut command));
    // With the password the archive opens.
    let mut command = seabag();
    command.arg("--password-file").arg(&password);
    command.arg("test").arg(&archive);
    assert_success(&output(&mut command));
    // Without one it does not.
    assert_code(&test(&archive), 2);
    // With a wrong one neither.
    let wrong = dir.path().join("wrong.txt");
    write(&wrong, b"wrong\n");
    let mut command = seabag();
    command.arg("--password-file").arg(&wrong);
    command.arg("test").arg(&archive);
    assert_code(&output(&mut command), 2);
    // Extraction with the password gives the same tree.
    let dest = dir.path().join("out");
    let mut command = seabag();
    command.arg("--password-file").arg(&password);
    command.arg("extract").arg(&archive).arg("--output").arg(&dest);
    assert_success(&output(&mut command));
    assert_same(&Tree::read(&tree), &Tree::read(&dest.join("sample")), format);
}

#[test]
fn zip_with_a_password() {
    password_roundtrip("zip", &[]);
}

#[test]
fn zip_with_zipcrypto() {
    password_roundtrip("zip", &["--zipcrypto"]);
}

#[test]
fn sevenzip_with_a_password() {
    password_roundtrip("7z", &[]);
}

#[test]
fn sevenzip_hidden_names_need_the_password() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = make_sample(dir.path());
    let archive = dir.path().join("sample.7z");
    let password = dir.path().join("password.txt");
    write(&password, b"secret\n");
    let mut command = seabag();
    command.arg("--password-file").arg(&password);
    command.arg("create").arg("--encrypt-names").arg(&archive).arg(&tree);
    assert_success(&output(&mut command));
    // The names are hidden: listing without a password fails.
    assert_code(&output(seabag().arg("list").arg(&archive)), 2);
    // With a wrong password too.
    let wrong = dir.path().join("wrong.txt");
    write(&wrong, b"wrong\n");
    let mut command = seabag();
    command.arg("--password-file").arg(&wrong);
    command.arg("list").arg(&archive);
    assert_code(&output(&mut command), 2);
    // A failed extraction leaves nothing in the folder.
    let dest = dir.path().join("out");
    assert_code(&extract(&archive, &dest, &[]), 2);
    assert_eq!(
        fs::read_dir(&dest).expect("the destination is missing").count(),
        0,
        "the failed extraction left something behind"
    );
    // With the password everything works.
    let mut command = seabag();
    command.arg("--password-file").arg(&password);
    command.arg("extract").arg(&archive).arg("--output").arg(&dest);
    assert_success(&output(&mut command));
    assert_same(&Tree::read(&tree), &Tree::read(&dest.join("sample")), "7z with hidden names");
}

fn split(format: &str) {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = make_sample(dir.path());
    let archive = dir.path().join(format!("sample.{format}"));
    assert_success(&create(&archive, &tree, &["--split", "1M"]));
    let first = dir.path().join(format!("sample.{format}.001"));
    assert!(first.exists(), "the first part is missing");
    assert!(dir.path().join(format!("sample.{format}.002")).exists(), "there is only one part");
    // Extraction from the first part gives the same tree.
    let dest = dir.path().join("out");
    assert_success(&extract(&first, &dest, &[]));
    assert_same(&Tree::read(&tree), &Tree::read(&dest.join("sample")), format);
    // A missing middle part is an error.
    fs::remove_file(dir.path().join(format!("sample.{format}.002"))).expect("cannot remove a part");
    let dest = dir.path().join("broken");
    assert_ne!(code(&extract(&first, &dest, &[])), 0, "a missing part was not reported");
}

#[test]
fn zip_split() {
    split("zip");
}

#[test]
fn sevenzip_split() {
    split("7z");
}

#[test]
fn tar_gz_split() {
    split("tar.gz");
}

fn levels(format: &str) {
    for level in ["store", "fast", "normal", "high", "maximum"] {
        let dir = tempfile::tempdir().expect("cannot create a temporary folder");
        let tree = make_sample(dir.path());
        let archive = dir.path().join(format!("sample.{format}"));
        assert_success(&create(&archive, &tree, &["--level", level]));
        assert_success(&test(&archive));
        let dest = dir.path().join("out");
        assert_success(&extract(&archive, &dest, &[]));
        assert_same(&Tree::read(&tree), &Tree::read(&dest.join("sample")), &format!("{format} at {level}"));
    }
}

#[test]
fn zip_levels() {
    levels("zip");
}

#[test]
fn sevenzip_levels() {
    levels("7z");
}

#[test]
fn tar_zst_levels() {
    levels("tar.zst");
}

#[test]
fn sevenzip_methods() {
    for method in ["LZMA2", "LZMA", "PPMd", "BZip2", "Deflate"] {
        let dir = tempfile::tempdir().expect("cannot create a temporary folder");
        let tree = make_sample(dir.path());
        let archive = dir.path().join("sample.7z");
        assert_success(&create(&archive, &tree, &["--method", method]));
        assert_success(&test(&archive));
        let dest = dir.path().join("out");
        assert_success(&extract(&archive, &dest, &[]));
        assert_same(&Tree::read(&tree), &Tree::read(&dest.join("sample")), method);
    }
}

#[test]
fn zip_methods() {
    for method in ["Deflate", "Deflate64", "BZip2", "LZMA", "PPMd", "XZ"] {
        let dir = tempfile::tempdir().expect("cannot create a temporary folder");
        let tree = make_sample(dir.path());
        let archive = dir.path().join("sample.zip");
        assert_success(&create(&archive, &tree, &["--method", method]));
        assert_success(&test(&archive));
        let dest = dir.path().join("out");
        assert_success(&extract(&archive, &dest, &[]));
        assert_same(&Tree::read(&tree), &Tree::read(&dest.join("sample")), method);
    }
}

#[test]
fn exclude_leaves_files_out() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = make_sample(dir.path());
    write(&tree.join("junk.tmp"), b"junk");
    fs::create_dir(tree.join("skip")).expect("cannot create a folder");
    write(&tree.join("skip/inside.txt"), b"inside");
    let archive = dir.path().join("sample.zip");
    assert_success(&create(&archive, &tree, &["--exclude", "*.tmp", "--exclude", "skip"]));
    let dest = dir.path().join("out");
    assert_success(&extract(&archive, &dest, &[]));
    let expected = Tree::read(&tree).without(Path::new("junk.tmp")).without(Path::new("skip"));
    assert_same(&expected, &Tree::read(&dest.join("sample")), "excluded files");
}

#[test]
fn an_existing_output_needs_force() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = make_sample(dir.path());
    let archive = dir.path().join("sample.zip");
    assert_success(&create(&archive, &tree, &[]));
    let before = read(&archive);
    let again = create(&archive, &tree, &[]);
    assert_code(&again, 2);
    assert!(text(&again.stderr).contains("--force"), "stderr: {}", text(&again.stderr));
    assert_eq!(read(&archive), before, "the archive changed");
    assert_success(&create(&archive, &tree, &["--force"]));
}

#[test]
fn several_sources_with_the_same_base_name() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let first = dir.path().join("a/photos");
    let second = dir.path().join("b/photos");
    fs::create_dir_all(&first).expect("cannot create a folder");
    fs::create_dir_all(&second).expect("cannot create a folder");
    write(&first.join("one.txt"), b"one");
    write(&second.join("two.txt"), b"two");
    let archive = dir.path().join("both.zip");
    let mut command = seabag();
    command.arg("create").arg(&archive).arg(&first).arg(&second);
    assert_success(&output(&mut command));
    let dest = dir.path().join("out");
    assert_success(&extract(&archive, &dest, &[]));
    // Two top-level folders with the same name: the second is numbered, and both go into a wrapper.
    assert_eq!(read(&dest.join("both/photos/one.txt")), b"one".to_vec());
    assert_eq!(read(&dest.join("both/photos (2)/two.txt")), b"two".to_vec());
}
