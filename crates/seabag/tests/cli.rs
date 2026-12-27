//! The command line itself: options, layouts, names and the small commands.

mod common;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

use common::*;

fn extract(archive: &Path, dest: &Path) -> Output {
    let mut command = seabag();
    command.arg("extract").arg(archive).arg("--output").arg(dest);
    output(&mut command)
}

/// A zip with stored entries, written by hand: the names are raw bytes, without the UTF-8 flag.
fn stored_zip(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        // Local header.
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(data);
        // Central directory.
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&0x0314u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }
    let start = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn is_root() -> bool {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .is_some_and(|line| line.split_whitespace().nth(1) == Some("0"))
}

#[test]
fn version_and_help() {
    let out = output(seabag().arg("--version"));
    assert_success(&out);
    assert!(text(&out.stdout).contains(env!("CARGO_PKG_VERSION")), "stdout: {}", text(&out.stdout));
    let out = output(seabag().arg("--help"));
    assert_success(&out);
    let help = text(&out.stdout);
    assert!(help.contains("Usage"), "stdout: {help}");
    assert!(help.contains("extract"), "stdout: {help}");
    assert!(help.contains("create"), "stdout: {help}");
}

#[test]
fn list_json_has_the_fields() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).expect("cannot create a folder");
    write(&tree.join("a.txt"), b"aaa");
    fs::create_dir(tree.join("folder")).expect("cannot create a folder");
    write(&tree.join("folder/b.txt"), b"bb");
    let archive = dir.path().join("list.zip");
    assert_success(&output(seabag().arg("create").arg(&archive).arg(&tree)));
    let out = output(seabag().args(["list", "--json"]).arg(&archive));
    assert_success(&out);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("list --json is not JSON");
    assert_eq!(json["format"], "zip");
    assert!(json["packed"].as_u64().expect("packed") > 0);
    assert!(json["unpacked"].as_u64().expect("unpacked") > 0);
    assert_eq!(json["editable"], true);
    let entries = json["entries"].as_array().expect("entries");
    let mut paths: Vec<&str> = entries.iter().map(|entry| entry["path"].as_str().expect("path")).collect();
    paths.sort();
    assert_eq!(paths, ["tree", "tree/a.txt", "tree/folder", "tree/folder/b.txt"]);
    let file = entries.iter().find(|entry| entry["path"] == "tree/a.txt").expect("tree/a.txt is missing");
    assert_eq!(file["kind"], "file");
    assert_eq!(file["size"], 3);
    let folder = entries.iter().find(|entry| entry["path"] == "tree/folder").expect("tree/folder is missing");
    assert_eq!(folder["kind"], "folder");
}

#[test]
fn only_extracts_a_file_or_a_folder() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).expect("cannot create a folder");
    write(&tree.join("a.txt"), b"a");
    write(&tree.join("other.txt"), b"other");
    fs::create_dir(tree.join("folder")).expect("cannot create a folder");
    write(&tree.join("folder/b.txt"), b"b");
    write(&tree.join("folder/c.txt"), b"c");
    let archive = dir.path().join("only.zip");
    assert_success(&output(seabag().arg("create").arg(&archive).arg(&tree)));
    // One file.
    let dest = dir.path().join("file");
    let mut command = seabag();
    command.arg("extract").arg(&archive).arg("--output").arg(&dest).args(["--only", "tree/a.txt"]);
    assert_success(&output(&mut command));
    assert_eq!(read(&dest.join("tree/a.txt")), b"a".to_vec());
    assert!(!dest.join("tree/other.txt").exists());
    // One folder.
    let dest = dir.path().join("folder");
    let mut command = seabag();
    command.arg("extract").arg(&archive).arg("--output").arg(&dest).args(["--only", "tree/folder"]);
    assert_success(&output(&mut command));
    assert_eq!(read(&dest.join("tree/folder/b.txt")), b"b".to_vec());
    assert_eq!(read(&dest.join("tree/folder/c.txt")), b"c".to_vec());
    assert!(!dest.join("tree/a.txt").exists());
}

#[test]
fn folder_always_wraps() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).expect("cannot create a folder");
    fs::create_dir(tree.join("app")).expect("cannot create a folder");
    write(&tree.join("app/a.txt"), b"a");
    write(&tree.join("app/b.txt"), b"b");
    let archive = dir.path().join("wrapped.zip");
    assert_success(&output(seabag().arg("create").arg(&archive).arg(&tree)));
    let dest = dir.path().join("out");
    let mut command = seabag();
    command.arg("extract").arg(&archive).arg("--output").arg(&dest).arg("--folder");
    assert_success(&output(&mut command));
    // The archive has one top-level folder "tree"; --folder puts it into "wrapped".
    assert_eq!(read(&dest.join("wrapped/tree/app/a.txt")), b"a".to_vec());
}

#[test]
fn direct_merges_with_every_conflict() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).expect("cannot create a folder");
    fs::create_dir(tree.join("d")).expect("cannot create a folder");
    write(&tree.join("d/a.txt"), b"new");
    write(&tree.join("d/new.txt"), b"new file");
    let archive = dir.path().join("direct.zip");
    assert_success(&output(seabag().arg("create").arg(&archive).arg(&tree)));
    // Skip.
    let dest = dir.path().join("skip");
    fs::create_dir_all(dest.join("tree/d")).expect("cannot create a folder");
    write(&dest.join("tree/d/a.txt"), b"old");
    write(&dest.join("tree/d/old.txt"), b"old file");
    let mut command = seabag();
    command.arg("extract").arg(&archive).arg("--output").arg(&dest).args(["--direct", "--conflict", "skip"]);
    assert_success(&output(&mut command));
    assert_eq!(read(&dest.join("tree/d/a.txt")), b"old".to_vec());
    assert_eq!(read(&dest.join("tree/d/new.txt")), b"new file".to_vec());
    assert_eq!(read(&dest.join("tree/d/old.txt")), b"old file".to_vec());
    // Replace.
    let dest = dir.path().join("replace");
    fs::create_dir_all(dest.join("tree/d")).expect("cannot create a folder");
    write(&dest.join("tree/d/a.txt"), b"old");
    let mut command = seabag();
    command.arg("extract").arg(&archive).arg("--output").arg(&dest).args([
        "--direct",
        "--conflict",
        "replace",
    ]);
    assert_success(&output(&mut command));
    assert_eq!(read(&dest.join("tree/d/a.txt")), b"new".to_vec());
    assert_eq!(read(&dest.join("tree/d/new.txt")), b"new file".to_vec());
    // Keep both.
    let dest = dir.path().join("keep");
    fs::create_dir_all(dest.join("tree/d")).expect("cannot create a folder");
    write(&dest.join("tree/d/a.txt"), b"old");
    let mut command = seabag();
    command.arg("extract").arg(&archive).arg("--output").arg(&dest).args([
        "--direct",
        "--conflict",
        "keep-both",
    ]);
    assert_success(&output(&mut command));
    assert_eq!(read(&dest.join("tree/d/a.txt")), b"old".to_vec());
    assert_eq!(read(&dest.join("tree/d/a (2).txt")), b"new".to_vec());
    assert_eq!(read(&dest.join("tree/d/new.txt")), b"new file".to_vec());
    // Ask without a terminal: the job stops and nothing is merged.
    let dest = dir.path().join("ask");
    fs::create_dir_all(dest.join("tree/d")).expect("cannot create a folder");
    write(&dest.join("tree/d/a.txt"), b"old");
    let mut command = seabag();
    command.arg("extract").arg(&archive).arg("--output").arg(&dest).args(["--direct", "--conflict", "ask"]);
    assert_code(&output(&mut command), 2);
    assert_eq!(read(&dest.join("tree/d/a.txt")), b"old".to_vec());
    assert!(!dest.join("tree/d/new.txt").exists());
}

#[test]
fn smart_layout_keeps_a_single_folder_and_wraps_several_items() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    // A single top-level folder is extracted as it is.
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).expect("cannot create a folder");
    fs::create_dir(tree.join("app")).expect("cannot create a folder");
    write(&tree.join("app/a.txt"), b"a");
    let archive = dir.path().join("single.zip");
    assert_success(&output(seabag().arg("create").arg(&archive).arg(&tree)));
    let dest = dir.path().join("single");
    assert_success(&extract(&archive, &dest));
    assert_eq!(read(&dest.join("tree/app/a.txt")), b"a".to_vec());
    // Several items go into a wrapper named after the archive.
    let tree = dir.path().join("many");
    fs::create_dir(&tree).expect("cannot create a folder");
    write(&tree.join("a.txt"), b"a");
    write(&tree.join("b.txt"), b"b");
    let archive = dir.path().join("many.zip");
    let mut command = seabag();
    command.arg("create").arg(&archive).arg(tree.join("a.txt")).arg(tree.join("b.txt"));
    assert_success(&output(&mut command));
    let dest = dir.path().join("many-out");
    assert_success(&extract(&archive, &dest));
    assert_eq!(read(&dest.join("many/a.txt")), b"a".to_vec());
    assert_eq!(read(&dest.join("many/b.txt")), b"b".to_vec());
    // A taken name gets a number.
    assert_success(&extract(&archive, &dest));
    assert_eq!(read(&dest.join("many (2)/a.txt")), b"a".to_vec());
}

#[test]
fn a_file_that_is_not_an_archive_fails_with_a_message() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let file = dir.path().join("not.zip");
    write(&file, b"This is a text file, not an archive.\n");
    let out = output(seabag().arg("list").arg(&file));
    assert_code(&out, 2);
    assert!(text(&out.stderr).contains("not an archive"), "stderr: {}", text(&out.stderr));
}

#[test]
fn a_missing_file_fails_with_a_message() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let file = dir.path().join("missing.zip");
    let out = output(seabag().arg("list").arg(&file));
    assert_code(&out, 2);
    assert!(text(&out.stderr).contains("missing.zip"), "stderr: {}", text(&out.stderr));
}

#[test]
fn extraction_into_a_folder_without_write_permission_fails() {
    if is_root() {
        return;
    }
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).expect("cannot create a folder");
    write(&tree.join("a.txt"), b"a");
    let archive = dir.path().join("readonly.zip");
    assert_success(&output(seabag().arg("create").arg(&archive).arg(&tree)));
    let dest = dir.path().join("readonly");
    fs::create_dir(&dest).expect("cannot create a folder");
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o555)).expect("cannot set permissions");
    let out = output(seabag().arg("extract").arg(&archive).arg("--output").arg(&dest));
    assert_code(&out, 2);
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).expect("cannot set permissions");
}

#[test]
fn a_single_compressed_file_gets_its_name_back() {
    if !tool("gzip") {
        return;
    }
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let file = dir.path().join("x.txt");
    write(&file, b"hello gzip\n");
    let status = Command::new("gzip").arg("-k").arg(&file).status().expect("cannot run gzip");
    assert!(status.success(), "gzip failed");
    let archive = dir.path().join("x.txt.gz");
    assert!(archive.exists(), "gzip wrote no file");
    let dest = dir.path().join("out");
    assert_success(&extract(&archive, &dest));
    assert_eq!(read(&dest.join("x.txt")), b"hello gzip\n".to_vec());
}

#[test]
fn names_in_other_encodings_are_decoded() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    // CP437.
    let archive = dir.path().join("cp437.zip");
    write(&archive, &stored_zip(&[(&b"Gr\x94\xE1e/\x81bung.txt"[..], &b"cp437\n"[..])]));
    let dest = dir.path().join("cp437");
    assert_success(&extract(&archive, &dest));
    assert_eq!(read(&dest.join("Größe/übung.txt")), b"cp437\n".to_vec());
    // Shift_JIS.
    let archive = dir.path().join("sjis.zip");
    write(
        &archive,
        &stored_zip(&[(&b"\x93\xFA\x96\x7B\x8C\xEA/\x83\x65\x83\x58\x83\x67.txt"[..], &b"sjis\n"[..])]),
    );
    let dest = dir.path().join("sjis");
    assert_success(&extract(&archive, &dest));
    assert_eq!(read(&dest.join("日本語/テスト.txt")), b"sjis\n".to_vec());
    // GBK.
    let archive = dir.path().join("gbk.zip");
    write(
        &archive,
        &stored_zip(&[(
            &b"\xD6\xD0\xCE\xC4\xBC\xFE\xBC\xD0/\xB2\xE2\xCA\xD4\xBC\xFE.txt"[..],
            &b"gbk\n"[..],
        )]),
    );
    let dest = dir.path().join("gbk");
    assert_success(&extract(&archive, &dest));
    assert_eq!(read(&dest.join("中文件夹/测试件.txt")), b"gbk\n".to_vec());
}

#[test]
fn encoding_can_be_forced() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let archive = dir.path().join("latin.zip");
    write(&archive, &stored_zip(&[(&b"caf\xE9.txt"[..], &b"coffee\n"[..])]));
    let dest = dir.path().join("out");
    let mut command = seabag();
    command.arg("extract").arg(&archive).arg("--output").arg(&dest).args(["--encoding", "ibm437"]);
    assert_success(&output(&mut command));
    // 0xE9 is "Θ" in CP437.
    assert_eq!(read(&dest.join("cafΘ.txt")), b"coffee\n".to_vec());
}

#[test]
fn completions_for_bash() {
    let out = output(seabag().args(["completions", "bash"]));
    assert_success(&out);
    assert!(text(&out.stdout).contains("_seabag"), "the completion script does not mention seabag");
}

#[test]
fn man_pages_are_written() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let out = output(seabag().arg("man").arg(dir.path()));
    assert_success(&out);
    let page = dir.path().join("seabag.1");
    assert!(page.exists(), "seabag.1 is missing");
    assert!(text(&read(&page)).contains(".TH seabag"), "the man page is empty");
}
