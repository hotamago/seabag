//! Find all parts of an archive that was cut into volumes.

use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    create::parent,
    names::archive_stem,
    proto::ErrorKind,
    session::{JobError, JobResult},
    sevenzip::{Location, Parts},
};

/// Open `path`, or the first volume when `path` is a later one.
pub fn locate(path: &Path) -> JobResult<Location> {
    let first = first_volume(path);
    let open = |path: &Path| -> JobResult<File> {
        let file = File::open(path).map_err(JobError::at(path))?;
        let data = file.metadata().map_err(JobError::at(path))?;
        if !data.is_file() {
            return Err(JobError::new(ErrorKind::Unsupported, format!("{} is not a file", path.display())));
        }
        Ok(file)
    };
    let mut files = vec![match (open(&first), first == path) {
        (Err(error), false) if error.kind == ErrorKind::NotFound => {
            return Err(JobError::new(ErrorKind::MissingVolume, file_name(&first)));
        }
        (result, _) => result?,
    }];
    if number_suffix(&first) == Some(1) {
        for number in 2.. {
            match File::open(first.with_extension(format!("{number:03}"))) {
                Ok(file) => files.push(file),
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(Location { path: first, parts: Arc::new(Parts::new(files)?) })
}

/// `path` and the files next to it that look like other parts of the same archive.
pub fn family(path: &Path) -> Vec<PathBuf> {
    let mut files = vec![path.to_owned()];
    let own = file_name(path);
    for entry in std::fs::read_dir(parent(path)).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_part(&name) && archive_stem(&name).eq_ignore_ascii_case(archive_stem(&own)) && name != own {
            files.push(entry.path());
        }
    }
    files
}

/// `.001`, `.rar`, `.zip`, and `.r00` or `.z01`.
fn is_part(name: &str) -> bool {
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension).to_ascii_lowercase();
    let digits = extension.trim_start_matches(|letter: char| letter.is_ascii_lowercase());
    let numbered = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    matches!(extension.as_str(), "rar" | "zip") || (numbered && extension.len() - digits.len() <= 1)
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// 7 for `name.007`.
fn number_suffix(path: &Path) -> Option<u32> {
    let extension = path.extension()?.to_str()?;
    (extension.len() == 3 && extension.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| extension.parse().ok())?
}

fn first_volume(path: &Path) -> PathBuf {
    if number_suffix(path).is_some_and(|number| number > 1) {
        let first = path.with_extension("001");
        return if first.exists() { first } else { path.to_owned() };
    }
    let (Some(stem), Some(extension)) = (path.file_stem(), path.extension()) else { return path.to_owned() };
    let (stem, extension) = (stem.to_string_lossy(), extension.to_string_lossy().to_ascii_lowercase());
    let numbered = extension.len() == 3 && extension[1..].bytes().all(|byte| byte.is_ascii_digit());
    // `name.part12.rar`
    if extension == "rar"
        && let Some((base, part)) = stem.rsplit_once(".part")
        && !part.is_empty()
        && part.bytes().all(|byte| byte.is_ascii_digit())
    {
        return path.with_file_name(format!("{base}.part{:0width$}.rar", 1, width = part.len()));
    }
    // `name.r00` belongs to `name.rar`, `name.z01` to `name.zip`.
    let main = match extension.as_bytes().first() {
        Some(b'r') if numbered => "rar",
        Some(b'z') if numbered => "zip",
        _ => return path.to_owned(),
    };
    let first = path.with_extension(main);
    if first.exists() { first } else { path.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_first_volume() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.7z.001", "a.7z.002", "b.zip", "b.z01", "c.rar", "c.r00", "d.007"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        for (name, first) in [
            ("a.7z.002", "a.7z.001"),
            ("b.z01", "b.zip"),
            ("c.r00", "c.rar"),
            ("d.007", "d.007"),
            ("e.part03.rar", "e.part01.rar"),
            ("e.partly.rar", "e.partly.rar"),
        ] {
            assert_eq!(first_volume(&dir.path().join(name)), dir.path().join(first), "{name}");
        }
        let family = |name: &str| {
            let names = family(&dir.path().join(name)).into_iter().map(|path| file_name(&path));
            names.collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(" ")
        };
        for name in ["b.txt", "a.7z", "e.part03.rar", "e.part2.rar"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        assert_eq!(family("a.7z.001"), "a.7z.001 a.7z.002");
        assert_eq!(family("b.zip"), "b.z01 b.zip");
        assert_eq!(family("c.rar"), "c.r00 c.rar");
        assert_eq!(family("e.part03.rar"), "e.part03.rar e.part2.rar");
        assert_eq!(locate(&dir.path().join("a.7z.002")).unwrap().parts.len(), 16);
        assert_eq!(locate(&dir.path().join("e.part03.rar")).err().unwrap().kind, ErrorKind::MissingVolume);
    }
}
