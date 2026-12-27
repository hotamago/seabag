//! Hostile and damaged archives: nothing may escape, crash or hang.

mod common;

use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

use common::*;

const TIMEOUT: Duration = Duration::from_secs(60);

fn hostile_folder(dir: &Path) -> PathBuf {
    let folder = dir.join("hostile");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/make-hostile.py");
    let status =
        Command::new("python3").arg("-I").arg(&script).arg(&folder).status().expect("cannot run python3");
    assert!(status.success(), "make-hostile.py failed");
    folder
}

fn manifest(folder: &Path) -> Vec<(String, String, String)> {
    let data = read(&folder.join("manifest.json"));
    let json: serde_json::Value = serde_json::from_slice(&data).expect("manifest.json is not JSON");
    json.as_array()
        .expect("manifest.json is not a list")
        .iter()
        .map(|case| {
            (
                case["file"].as_str().expect("file").to_owned(),
                case["case"].as_str().expect("case").to_owned(),
                case["expect"].as_str().expect("expect").to_owned(),
            )
        })
        .collect()
}

/// The folder that holds the extracted content: the archive's own folder when it wrapped several items.
fn destination_root(dest: &Path, file: &str) -> PathBuf {
    let wrapped = dest.join(seabag_engine::names::archive_stem(file));
    if wrapped.is_dir() { wrapped } else { dest.to_owned() }
}

fn stays_inside(link: &Path, target: &Path) -> bool {
    let mut stack: Vec<Component> =
        link.parent().map(|parent| parent.components().collect()).unwrap_or_default();
    for component in target.components() {
        match component {
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return false;
                }
            }
            Component::Normal(name) => stack.push(Component::Normal(name)),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

fn check_destination(dest: &Path) {
    let mut stack = vec![dest.to_owned()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).expect("cannot read the destination") {
            let entry = entry.expect("cannot read a folder entry");
            let path = entry.path();
            let data = fs::symlink_metadata(&path).expect("cannot read an entry");
            let file_type = data.file_type();
            assert!(
                !file_type.is_block_device()
                    && !file_type.is_char_device()
                    && !file_type.is_fifo()
                    && !file_type.is_socket(),
                "a special file was created: {}",
                path.display()
            );
            assert_eq!(
                data.permissions().mode() & 0o6000,
                0,
                "set-user-ID or set-group-ID bits: {}",
                path.display()
            );
            if file_type.is_symlink() {
                let target = fs::read_link(&path).expect("cannot read a link");
                let relative = path.strip_prefix(dest).expect("the link is outside the destination");
                assert!(
                    stays_inside(relative, &target),
                    "a link points outside: {} -> {}",
                    path.display(),
                    target.display()
                );
            } else if file_type.is_dir() {
                stack.push(path);
            }
        }
    }
}

fn assert_no_staging(root: &Path) {
    let mut stack = vec![root.to_owned()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).expect("cannot read a folder") {
            let entry = entry.expect("cannot read a folder entry");
            let name = entry.file_name();
            assert!(
                !name.to_string_lossy().starts_with(".seabag-"),
                "a staging folder was left: {}",
                entry.path().display()
            );
            // The extracted content may be read-only.
            if entry.file_type().expect("cannot read a file type").is_dir() {
                stack.push(entry.path());
            }
        }
    }
}

fn check_expectation(case: &str, file: &str, dest: &Path, finished: &Finished, expect: &str) {
    let root = destination_root(dest, file);
    let code = finished.code();
    let context = |what: &str| format!("{case} ({expect}): {what}");
    match case {
        "slip-dotdot" | "slip-dotdot-tar" => {
            assert_eq!(read(&root.join("ok.txt")), b"fine\n".to_vec(), "{}", context("ok.txt"));
        }
        "slip-absolute" | "slip-absolute-tar" => {
            assert_eq!(read(&root.join("ok.txt")), b"fine\n".to_vec(), "{}", context("ok.txt"));
            assert!(!root.join("seabag-evil.txt").exists(), "{}", context("the absolute path was written"));
            assert!(
                !Path::new("/tmp/seabag-evil.txt").exists(),
                "{}",
                context("the absolute path was written")
            );
        }
        "slip-windows" => {
            assert_eq!(read(&root.join("dir/fine.txt")), b"fine\n".to_vec(), "{}", context("dir/fine.txt"));
        }
        "symlink-escape" | "symlink-absolute" | "symlink-escape-zip" => {
            // The unsafe link itself is never created.
            assert!(!root.join("out").is_symlink(), "{}", context("the unsafe link out was created"));
            assert!(!root.join("etc").is_symlink(), "{}", context("the unsafe link etc was created"));
        }
        "symlink-chain" => {
            assert_eq!(read(&root.join("ok.txt")), b"fine\n".to_vec(), "{}", context("ok.txt"));
            assert_eq!(
                fs::read_link(root.join("dir/link")).expect("dir/link is not a link"),
                PathBuf::from("../ok.txt"),
                "{}",
                context("dir/link")
            );
        }
        "symlink-replace" => {
            assert_eq!(read(&root.join("x/data")), b"data".to_vec(), "{}", context("x/data"));
        }
        "hardlink-escape" => {
            assert_eq!(read(&root.join("a")), b"fine\n".to_vec(), "{}", context("a"));
            let a = fs::metadata(root.join("a")).expect("a is missing");
            let b = fs::metadata(root.join("b")).expect("b is missing");
            assert_eq!(a.ino(), b.ino(), "{}", context("b is not a hard link to a"));
            assert!(!root.join("passwd").exists(), "{}", context("passwd"));
            assert!(!root.join("up").exists(), "{}", context("up"));
        }
        "special" => {
            assert_eq!(read(&root.join("ok.txt")), b"fine\n".to_vec(), "{}", context("ok.txt"));
        }
        "setuid" => {
            assert_eq!(read(&root.join("s")), b"fine\n".to_vec(), "{}", context("s"));
            assert_eq!(read(&root.join("w")), b"fine\n".to_vec(), "{}", context("w"));
            let mode = fs::metadata(root.join("s")).expect("s is missing").permissions().mode();
            assert_ne!(mode & 0o100, 0, "{}", context("s is not executable"));
        }
        "bomb-ratio" => {
            assert_eq!(code, 2, "{}", context("the bomb was not refused"));
            assert!(!root.join("zeros").exists(), "{}", context("zeros was extracted"));
        }
        "bomb-overlap" => {
            let data = fs::metadata(root.join("f000")).expect("f000 is missing");
            assert_eq!(data.len(), 1 << 20, "{}", context("f000"));
            assert!(root.join("f199").exists(), "{}", context("f199"));
        }
        "bomb-tar-gz" => {
            assert_eq!(code, 2, "{}", context("the bomb was not refused"));
            assert!(!root.join("zeros").exists(), "{}", context("zeros was extracted"));
        }
        "lying-size" => {
            if let Ok(data) = fs::metadata(root.join("lie")) {
                assert!(data.len() <= 10, "{}", context("lie is longer than it declared"));
            }
        }
        "names-sjis" | "names-sjis-tar" => {
            assert!(root.join("日本語/テスト.txt").exists(), "{}", context("日本語/テスト.txt"));
            assert!(root.join("ソフト能.txt").exists(), "{}", context("ソフト能.txt"));
        }
        "names-gbk" => {
            assert!(root.join("中文文件夹/测试文件.txt").exists(), "{}", context("中文文件夹/测试文件.txt"));
            assert!(root.join("简体中文说明.txt").exists(), "{}", context("简体中文说明.txt"));
        }
        "names-cp437" => {
            assert!(root.join("Größe/übung.txt").exists(), "{}", context("Größe/übung.txt"));
        }
        "names-cp1258" => {
            // The encoding keeps some tone marks apart. The names come out the way people type them.
            assert!(root.join("Tiếng Việt/Đường phố.txt").exists(), "{}", context("the Vietnamese name"));
        }
        "long-names" => {
            assert!(code == 0 || code == 1, "{}", context("the process failed"));
        }
        "odd-names" => {
            assert_eq!(read(&root.join("aux.txt")), b"fine\n".to_vec(), "{}", context("aux.txt"));
        }
        "duplicate-zip" => {
            let data = read(&root.join("same.txt"));
            assert!(data == b"first".to_vec() || data == b"second".to_vec(), "{}", context("same.txt"));
        }
        "duplicate-tar" => {
            assert_eq!(read(&root.join("same.txt")), b"second".to_vec(), "{}", context("same.txt"));
        }
        "file-and-folder" => {
            // A file where a folder goes, or the other way round, is reported and nothing is lost.
            assert_ne!(code, 0, "{}", context("the conflict was not reported"));
            let file = root.join("a");
            let nested = root.join("a/b.txt");
            let kept = (file.is_file() && read(&file) == b"fine\n".to_vec())
                || (nested.is_file() && read(&nested) == b"fine\n".to_vec());
            assert!(kept, "{}", context("nothing was kept"));
        }
        "truncated-zip" | "truncated-tar-gz" => {
            assert_ne!(code, 0, "{}", context("the damage was not reported"));
            if case == "truncated-tar-gz" {
                // It ends within the first header: there is no entry yet.
                return;
            }
            let whole = b"fine\n".repeat(100);
            for file in fs::read_dir(&root).expect("nothing was kept").flatten() {
                let data = read(&file.path());
                assert!(
                    !data.is_empty() && whole.starts_with(&data),
                    "{}",
                    context("the kept part is wrong")
                );
            }
        }
        "corrupt" => {
            assert_ne!(code, 0, "{}", context("the damage was not reported"));
        }
        "empty-zip" | "empty-tar" => {
            assert_eq!(code, 0, "{}", context("an empty archive failed"));
            assert_eq!(
                fs::read_dir(dest).expect("the destination is missing").count(),
                0,
                "{}",
                context("something was extracted")
            );
        }
        "zero-bytes" | "not-an-archive" => {
            assert_eq!(code, 2, "{}", context("a file that is not an archive was accepted"));
        }
        "readonly-folder" => {
            assert_eq!(read(&root.join("ro/inside.txt")), b"fine\n".to_vec(), "{}", context("ro/inside.txt"));
            // Otherwise the user could not even delete it.
            let mode = fs::metadata(root.join("ro")).expect("ro is missing").permissions().mode();
            assert_eq!(mode & 0o700, 0o700, "{}", context("the owner may not write to ro"));
        }
        "prefix" => {
            assert_eq!(read(&root.join("a.txt")), b"fine\n".to_vec(), "{}", context("a.txt"));
        }
        other => panic!("the manifest has a case without a check: {other}"),
    }
}

#[test]
fn hostile_archives_are_extracted_safely() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let hostile = hostile_folder(dir.path());
    let cases = manifest(&hostile);
    assert!(!cases.is_empty(), "the manifest is empty");
    let _ = fs::remove_file("/tmp/seabag-evil.txt");
    for (file, case, expect) in &cases {
        let archive = hostile.join(file);
        let tmp = dir.path().join(format!("case-{case}"));
        fs::create_dir_all(tmp.join("deep/dest")).expect("cannot create the destination");
        write(&tmp.join("canary.txt"), b"canary");
        write(&tmp.join("deep/canary.txt"), b"canary");
        let before = Tree::read_skipping(&tmp, Path::new("deep/dest"));
        let mut command = seabag();
        command.arg("extract").arg(&archive).arg("--output").arg(tmp.join("deep/dest"));
        let finished = run_with_timeout(&mut command, TIMEOUT);
        let after = Tree::read_skipping(&tmp, Path::new("deep/dest"));
        assert_same(&before, &after, &format!("{case}: something outside the destination changed"));
        assert_no_staging(&tmp);
        check_destination(&tmp.join("deep/dest"));
        check_expectation(case, file, &tmp.join("deep/dest"), &finished, expect);
    }
}

#[test]
fn every_hostile_file_lists_and_tests_without_a_crash() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    let hostile = hostile_folder(dir.path());
    for (file, case, _) in manifest(&hostile) {
        let archive = hostile.join(&file);
        for command in ["list", "test"] {
            let finished = run_with_timeout(seabag().arg(command).arg(&archive), TIMEOUT);
            assert!(finished.status.code().is_some(), "{command} {case}: killed by a signal");
            let stderr = finished.stderr();
            assert!(!stderr.contains("panic"), "{command} {case}: {stderr}");
            assert!(!stderr.contains("crashed"), "{command} {case}: {stderr}");
        }
    }
}

fn small_archive(dir: &Path, format: &str) -> PathBuf {
    let tree = dir.join(format!("small-{format}"));
    fs::create_dir(&tree).expect("cannot create a folder");
    write(&tree.join("a.txt"), b"alpha\n");
    write(&tree.join("b.txt"), b"beta\n");
    fs::create_dir(tree.join("folder")).expect("cannot create a folder");
    write(&tree.join("folder/c.txt"), b"gamma\n");
    let archive = dir.join(format!("small.{format}"));
    let mut command = seabag();
    command.arg("create").arg(&archive).arg(&tree);
    assert_success(&output(&mut command));
    archive
}

#[test]
fn truncated_archives_do_not_crash() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    for format in ["zip", "7z", "tar.gz"] {
        let archive = small_archive(dir.path(), format);
        let data = read(&archive);
        for step in 1..=20usize {
            let length = data.len() * step / 21;
            let broken = dir.path().join(format!("truncated-{format}-{step}.{format}"));
            write(&broken, &data[..length]);
            let finished = run_with_timeout(seabag().arg("test").arg(&broken), TIMEOUT);
            assert!(finished.status.code().is_some(), "truncated {format} at {step}: killed by a signal");
            let stderr = finished.stderr();
            assert!(!stderr.contains("panic"), "truncated {format} at {step}: {stderr}");
            assert!(!stderr.contains("crashed"), "truncated {format} at {step}: {stderr}");
        }
    }
}

#[test]
fn corrupted_archives_do_not_crash() {
    let dir = tempfile::tempdir().expect("cannot create a temporary folder");
    for format in ["zip", "7z", "tar.gz"] {
        let archive = small_archive(dir.path(), format);
        let data = read(&archive);
        for step in 0..200usize {
            let position = (step * 7919 + 13) % data.len();
            let mut broken = data.clone();
            broken[position] ^= 0xFF;
            let path = dir.path().join(format!("corrupt-{format}-{step}.{format}"));
            write(&path, &broken);
            let finished = run_with_timeout(seabag().arg("test").arg(&path), TIMEOUT);
            assert!(finished.status.code().is_some(), "corrupt {format} at {step}: killed by a signal");
            let stderr = finished.stderr();
            assert!(!stderr.contains("panic"), "corrupt {format} at {step}: {stderr}");
            assert!(!stderr.contains("crashed"), "corrupt {format} at {step}: {stderr}");
        }
    }
}
