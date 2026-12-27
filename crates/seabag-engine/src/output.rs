//! The file, or the numbered parts, that a new archive is written to.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use crate::{
    commit::rename_new,
    names::part_path,
    sevenzip::Output,
    sink::{STAGING_PREFIX, random_name},
};

/// Smaller parts would mean thousands of files.
pub const MIN_VOLUME: u64 = 64 * 1024;

/// Written under hidden names next to the destination and renamed at the end.
pub struct OutputFile {
    folder: PathBuf,
    hidden: String,
    parts: Vec<File>,
    limit: Option<u64>,
    position: u64,
    length: u64,
    committed: bool,
}

impl OutputFile {
    pub fn create(folder: &Path, volume_size: Option<u64>) -> io::Result<OutputFile> {
        let mut output = OutputFile {
            folder: folder.to_owned(),
            hidden: format!("{STAGING_PREFIX}{}", random_name()),
            parts: Vec::new(),
            limit: volume_size.map(|size| size.max(MIN_VOLUME)),
            position: 0,
            length: 0,
            committed: false,
        };
        output.add_part()?;
        Ok(output)
    }

    fn add_part(&mut self) -> io::Result<()> {
        let path = self.hidden_path(self.parts.len());
        self.parts.push(OpenOptions::new().read(true).write(true).create_new(true).open(path)?);
        Ok(())
    }

    fn hidden_path(&self, part: usize) -> PathBuf {
        self.folder.join(format!("{}.{:03}", self.hidden, part + 1))
    }

    /// Part, offset in it, and room up to its end.
    fn place(&self) -> (usize, u64, u64) {
        match self.limit {
            Some(limit) => {
                ((self.position / limit) as usize, self.position % limit, limit - self.position % limit)
            }
            None => (0, self.position, u64::MAX),
        }
    }

    /// Names of the result for the final path `output`.
    fn final_paths(&self, output: &Path) -> Vec<PathBuf> {
        if self.limit.is_none() {
            return vec![output.to_owned()];
        }
        (1..=self.parts.len()).map(|number| part_path(output, number)).collect()
    }

    /// Give the parts their names. Returns the file to open: the archive or its first part.
    pub fn commit(mut self, output: &Path, overwrite: bool) -> io::Result<PathBuf> {
        let paths = self.final_paths(output);
        if !overwrite && let Some(taken) = paths.iter().find(|path| path.symlink_metadata().is_ok()) {
            let text = format!("{} exists", taken.display());
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, text));
        }
        for (index, path) in paths.iter().enumerate() {
            let hidden = self.hidden_path(index);
            if overwrite { fs::rename(hidden, path)? } else { rename_new(&hidden, path)? }
        }
        self.committed = true;
        if overwrite && self.limit.is_some() {
            // The old archive had more parts. They would be read as a part of the new one.
            let mut number = paths.len() + 1;
            while fs::remove_file(part_path(output, number)).is_ok() {
                number += 1;
            }
        }
        Ok(paths[0].clone())
    }
}

impl Drop for OutputFile {
    fn drop(&mut self) {
        if !self.committed {
            for part in 0..self.parts.len() {
                let _ = fs::remove_file(self.hidden_path(part));
            }
        }
    }
}

impl Write for OutputFile {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let (part, offset, room) = self.place();
        while self.parts.len() <= part {
            self.add_part()?;
        }
        let count = data.len().min(usize::try_from(room).unwrap_or(usize::MAX));
        let written = std::os::unix::fs::FileExt::write_at(&self.parts[part], &data[..count], offset)?;
        self.position += written as u64;
        self.length = self.length.max(self.position);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for OutputFile {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.length.checked_add_signed(offset),
        };
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

impl Output for OutputFile {
    fn set_len(&mut self, length: u64) -> io::Result<()> {
        let keep = match self.limit {
            Some(limit) => {
                let last = (length.saturating_sub(1) / limit) as usize;
                for part in (last + 1..self.parts.len()).rev() {
                    fs::remove_file(self.hidden_path(part))?;
                    self.parts.pop();
                }
                length - last as u64 * limit
            }
            None => length,
        };
        if let Some(last) = self.parts.last() {
            last.set_len(keep)?;
        }
        self.length = length;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_into_volumes_and_seeks_across_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut output = OutputFile::create(dir.path(), Some(MIN_VOLUME)).unwrap();
        let data: Vec<u8> = (0..MIN_VOLUME * 2 + 100).map(|number| (number % 253) as u8).collect();
        output.write_all(&data).unwrap();
        output.seek(SeekFrom::Start(MIN_VOLUME - 1)).unwrap();
        output.write_all(b"XY").unwrap();
        let first = output.commit(&dir.path().join("a.7z"), false).unwrap();
        assert_eq!(first, dir.path().join("a.7z.001"));
        let mut joined = Vec::new();
        for number in 1..=3 {
            joined.extend(fs::read(dir.path().join(format!("a.7z.{number:03}"))).unwrap());
        }
        let mut expected = data;
        expected[MIN_VOLUME as usize - 1..=MIN_VOLUME as usize].copy_from_slice(b"XY");
        assert!(joined == expected);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn leaves_nothing_behind_and_does_not_replace() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.zip"), "old").unwrap();
        let mut output = OutputFile::create(dir.path(), None).unwrap();
        output.write_all(b"new").unwrap();
        assert_eq!(
            output.commit(&dir.path().join("a.zip"), false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let mut output = OutputFile::create(dir.path(), None).unwrap();
        output.write_all(b"new").unwrap();
        output.commit(&dir.path().join("a.zip"), true).unwrap();
        assert_eq!(fs::read(dir.path().join("a.zip")).unwrap(), b"new");
    }

    #[test]
    fn replaces_all_parts() {
        let dir = tempfile::tempdir().unwrap();
        for parts in [3, 2] {
            let mut output = OutputFile::create(dir.path(), Some(MIN_VOLUME)).unwrap();
            output.write_all(&vec![0; (MIN_VOLUME * parts) as usize]).unwrap();
            output.commit(&dir.path().join("a.7z"), true).unwrap();
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), parts as usize);
        }
    }
}
