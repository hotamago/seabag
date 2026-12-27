//! Change archives in place: add, replace, delete, rename, mkdir.

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use common::*;

fn base_tree(dir: &Path) -> PathBuf {
    let tree = dir.join("base");
    fs::create_dir(&tree).expect("cannot create a folder");
    write(&tree.join("keep.txt"), b"keep");
    write(&tree.join("change.txt"), b"old");
    write(&tree.join("delete.txt"), b"delete");
    fs::create_dir(tree.join("folder")).expect("cannot create a folder");
    write(&tree.join("folder/inner.txt"), b"inner");
    fs::create_dir(tree.join("folder/deep")).expect("cannot create a folder");
    write(&tree.join("folder/deep/leaf.txt"), b"leaf");
    fs::create_dir(tree.join("other")).expect("cannot create a folder");
    write(&tree.join("other/one.txt"), b"one");
    tree
}

fn create_archive(archive: &Path, tree: &Path) -> Output {
    let mut command = seabag();
    command.arg("create").arg(archive);
    for name in ["change.txt", "keep.txt", "delete.txt", "folder", "other"] {
        command.arg(tree.join(name));
    }
    output(&mut command)
}

struct Model {
    files: BTreeMap<String, Vec<u8>>,
    folders: BTreeSet<String>,
}

impl Model {
    fn new() -> Model {
        let mut files = BTreeMap::new();
        files.insert("keep.txt".into(), b"keep".to_vec());
        files.insert("change.txt".into(), b"old".to_vec());
        files.insert("delete.txt".into(), b"delete".to_vec());
        files.insert("folder/inner.txt".into(), b"inner".to_vec());
        files.insert("folder/deep/leaf.txt".into(), b"leaf".to_vec());
        files.insert("other/one.txt".into(), b"one".to_vec());
        let folders = ["folder", "folder/deep", "other"].iter().map(|name| name.to_string()).collect();
        Model { files, folders }
    }
}

fn check_listing(archive: &Path, model: &Model) {
    let out = output(seabag().args(["list", "--json"]).arg(archive));
    assert_success(&out);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("list --json is not JSON");
    let entries = json["entries"].as_array().expect("entries");
    let mut files = BTreeSet::new();
    let mut folders = BTreeSet::new();
    for entry in entries {
        let path = entry["path"].as_str().expect("path").to_owned();
        match entry["kind"].as_str().expect("kind") {
            "file" => {
                files.insert(path);
            }
            "folder" => {
                folders.insert(path);
            }
            other => panic!("unexpected kind {other}"),
        }
    }
    let expected_files: BTreeSet<String> = model.files.keys().cloned().collect();
    assert_eq!(files, expected_files, "the files of the listing");
    assert_eq!(folders, model.folders, "the folders of the listing");
}

fn snapshot(root: &Path) -> (BTreeSet<String>, BTreeMap<String, Vec<u8>>) {
    let mut folders = BTreeSet::new();
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_owned()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).expect("cannot read a folder") {
            let entry = entry.expect("cannot read a folder entry");
            let path = entry.path();
            let relative = path.strip_prefix(root).expect("outside the root").to_string_lossy().into_owned();
            let data = fs::symlink_metadata(&path).expect("cannot read an entry");
            if data.is_dir() {
                folders.insert(relative);
                stack.push(path);
            } else {
                files.insert(relative, read(&path));
            }
        }
    }
    (folders, files)
}

fn check_extraction(archive: &Path, model: &Model, dest: &Path) {
    let mut command = seabag();
    command.arg("extract").arg(archive).arg("--output").arg(dest);
    assert_success(&output(&mut command));
    let (folders, files) = snapshot(&dest.join("base"));
    assert_eq!(folders, model.folders, "the folders of the extraction");
    assert_eq!(files, model.files, "the files of the extraction");
}

fn check(archive: &Path, model: &Model, dir: &Path, step: usize) {
    check_listing(archive, model);
    check_extraction(archive, model, &dir.join(format!("out-{step}")));
    let mode = fs::metadata(archive).expect("the archive is missing").permissions().mode() & 0o777;
    assert_eq!(mode, 0o640, "the permissions of the archive changed");
}

fn edit_roundtrip(format: &str) {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = base_tree(dir.path());
    let archive = dir.path().join(format!("base.{format}"));
    assert_success(&create_archive(&archive, &tree));
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o640)).expect("cannot set permissions");
    let mut model = Model::new();
    check(&archive, &model, dir.path(), 0);
    // Add a file.
    let new = dir.path().join("new.txt");
    write(&new, b"new");
    assert_success(&output(seabag().arg("add").arg(&archive).arg(&new)));
    model.files.insert("new.txt".into(), b"new".to_vec());
    check(&archive, &model, dir.path(), 1);
    // Add into a folder.
    let extra = dir.path().join("extra.txt");
    write(&extra, b"extra");
    let mut command = seabag();
    command.arg("add").arg(&archive).arg(&extra).args(["--into", "folder"]);
    assert_success(&output(&mut command));
    model.files.insert("folder/extra.txt".into(), b"extra".to_vec());
    check(&archive, &model, dir.path(), 2);
    // Replace an existing file.
    write(&new, b"new content");
    assert_success(&output(seabag().arg("add").arg(&archive).arg(&new)));
    model.files.insert("new.txt".into(), b"new content".to_vec());
    check(&archive, &model, dir.path(), 3);
    // Delete a file.
    assert_success(&output(seabag().arg("delete").arg(&archive).arg("delete.txt")));
    model.files.remove("delete.txt");
    check(&archive, &model, dir.path(), 4);
    // Delete a folder with content.
    assert_success(&output(seabag().arg("delete").arg(&archive).arg("folder")));
    model.files.retain(|path, _| !path.starts_with("folder/"));
    model.folders.retain(|path| path != "folder" && path != "folder/deep");
    check(&archive, &model, dir.path(), 5);
    // Rename a file.
    assert_success(&output(seabag().arg("rename").arg(&archive).arg("change.txt").arg("renamed.txt")));
    let content = model.files.remove("change.txt").expect("change.txt is missing");
    model.files.insert("renamed.txt".into(), content);
    check(&archive, &model, dir.path(), 6);
    // Rename a folder: the children move along.
    assert_success(&output(seabag().arg("rename").arg(&archive).arg("other").arg("moved")));
    let content = model.files.remove("other/one.txt").expect("other/one.txt is missing");
    model.files.insert("moved/one.txt".into(), content);
    model.folders.remove("other");
    model.folders.insert("moved".into());
    check(&archive, &model, dir.path(), 7);
    // Create a folder.
    assert_success(&output(seabag().arg("mkdir").arg(&archive).arg("created")));
    model.folders.insert("created".into());
    check(&archive, &model, dir.path(), 8);
}

#[test]
fn zip_edit_roundtrip() {
    edit_roundtrip("zip");
}

#[test]
fn sevenzip_edit_roundtrip() {
    edit_roundtrip("7z");
}

#[test]
fn tar_edit_roundtrip() {
    edit_roundtrip("tar");
}

#[test]
fn tar_gz_edit_roundtrip() {
    edit_roundtrip("tar.gz");
}

#[test]
fn tar_zst_edit_roundtrip() {
    edit_roundtrip("tar.zst");
}

#[test]
fn a_rename_onto_an_existing_name_fails_and_keeps_the_archive() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = base_tree(dir.path());
    let archive = dir.path().join("base.zip");
    assert_success(&create_archive(&archive, &tree));
    let before = read(&archive);
    // change.txt comes before keep.txt in the archive, so its name is taken when keep.txt is renamed.
    let out = output(seabag().arg("rename").arg(&archive).arg("keep.txt").arg("change.txt"));
    assert_code(&out, 2);
    assert_eq!(read(&archive), before, "the archive changed");
}

#[test]
fn deleting_a_missing_path_leaves_the_archive_valid() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = base_tree(dir.path());
    let archive = dir.path().join("base.zip");
    assert_success(&create_archive(&archive, &tree));
    assert_success(&output(seabag().arg("delete").arg(&archive).arg("does-not-exist")));
    assert_success(&output(seabag().arg("test").arg(&archive)));
}

#[test]
fn an_encrypted_sevenzip_with_hidden_names_stays_encrypted() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = base_tree(dir.path());
    let archive = dir.path().join("secret.7z");
    let password = dir.path().join("password.txt");
    write(&password, b"secret\n");
    let mut command = seabag();
    command.arg("--password-file").arg(&password);
    command.arg("create").arg("--encrypt-names").arg(&archive).arg(&tree);
    assert_success(&output(&mut command));
    let new = dir.path().join("new.txt");
    write(&new, b"new");
    let mut command = seabag();
    command.arg("--password-file").arg(&password);
    command.arg("add").arg(&archive).arg(&new);
    assert_success(&output(&mut command));
    // The names are still hidden.
    assert_code(&output(seabag().arg("list").arg(&archive)), 2);
    // With the password the new file is listed.
    let mut command = seabag();
    command.arg("--password-file").arg(&password);
    command.arg("list").arg(&archive);
    let out = output(&mut command);
    assert_success(&out);
    assert!(text(&out.stdout).contains("new.txt"), "the new file is not listed");
    // And the archive is still valid.
    let mut command = seabag();
    command.arg("--password-file").arg(&password);
    command.arg("test").arg(&archive);
    assert_success(&output(&mut command));
}

/// A minimal RAR4 archive with one stored file.
fn rar4(name: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x00]);
    // Archive header.
    let mut archive = Vec::new();
    archive.push(0x73);
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&13u16.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&((crc32(&archive) & 0xFFFF) as u16).to_le_bytes());
    out.extend_from_slice(&archive);
    // File header.
    let name = name.as_bytes();
    let mut file = Vec::new();
    file.push(0x74);
    file.extend_from_slice(&0u16.to_le_bytes());
    file.extend_from_slice(&((32 + name.len()) as u16).to_le_bytes());
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.push(3); // Unix
    file.extend_from_slice(&crc32(data).to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.push(20);
    file.push(0x30); // stored
    file.extend_from_slice(&(name.len() as u16).to_le_bytes());
    file.extend_from_slice(&0o100644u32.to_le_bytes());
    file.extend_from_slice(name);
    out.extend_from_slice(&((crc32(&file) & 0xFFFF) as u16).to_le_bytes());
    out.extend_from_slice(&file);
    out.extend_from_slice(data);
    // End block.
    let mut end = Vec::new();
    end.push(0x7B);
    end.extend_from_slice(&0u16.to_le_bytes());
    end.extend_from_slice(&7u16.to_le_bytes());
    out.extend_from_slice(&((crc32(&end) & 0xFFFF) as u16).to_le_bytes());
    out.extend_from_slice(&end);
    out
}

#[test]
fn editing_a_rar_or_an_iso_is_refused() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    // A minimal RAR4 with one stored file.
    let rar = dir.path().join("test.rar");
    write(&rar, &rar4("test.txt", b"hello\n"));
    let before = read(&rar);
    let out = output(seabag().arg("delete").arg(&rar).arg("test.txt"));
    assert_code(&out, 2);
    assert_eq!(read(&rar), before, "the rar changed");
    // An ISO made by xorriso.
    if !tool("xorriso") {
        return;
    }
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).expect("cannot create a folder");
    write(&tree.join("a.txt"), b"a");
    let iso = dir.path().join("test.iso");
    let status = Command::new("xorriso")
        .args(["-as", "mkisofs", "-quiet", "-o"])
        .arg(&iso)
        .arg(&tree)
        .status()
        .expect("cannot run xorriso");
    assert!(status.success(), "xorriso failed");
    let before = read(&iso);
    let out = output(seabag().arg("delete").arg(&iso).arg("a.txt"));
    assert_code(&out, 2);
    assert_eq!(read(&iso), before, "the iso changed");
}
