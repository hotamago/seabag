use std::io::{self, BufWriter, Write};

use jiff::{Timestamp, tz::TimeZone};
use seabag_engine::proto::{ArchiveInfo, Entry, EntryKind, Event};

use crate::drive::{bytes, visible};

#[derive(serde::Serialize)]
pub struct Listing {
    #[serde(skip)]
    json: bool,
    #[serde(flatten)]
    info: ArchiveInfo,
    entries: Vec<Entry>,
}

impl Listing {
    pub fn new(json: bool) -> Listing {
        Listing { json, info: ArchiveInfo::default(), entries: Vec::new() }
    }

    pub fn add(&mut self, event: &Event) {
        match event {
            Event::Opened(info) => self.info = info.clone(),
            Event::Entries { entries } => self.entries.extend_from_slice(entries),
            _ => {}
        }
    }

    pub fn print(&self) -> io::Result<()> {
        let mut out = BufWriter::new(io::stdout().lock());
        if self.json {
            serde_json::to_writer_pretty(&mut out, self)?;
            writeln!(out)?;
            return out.flush();
        }
        let zone = TimeZone::system();
        for entry in &self.entries {
            let time = entry
                .modified
                .and_then(|seconds| Timestamp::from_second(seconds).ok())
                .map(|time| time.to_zoned_datetime(zone.clone()).strftime("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default();
            let size = match entry.kind {
                EntryKind::File => entry.size.map(bytes).unwrap_or_default(),
                _ => String::new(),
            };
            let lock = if entry.encrypted { '*' } else { ' ' };
            let tail = match (entry.kind, &entry.link) {
                (EntryKind::Folder, _) => "/".into(),
                (_, Some(target)) => format!(" → {}", visible(target)),
                _ => String::new(),
            };
            writeln!(out, "{time:16}  {size:>9} {lock} {}{tail}", visible(&entry.path))?;
        }
        let files = self.entries.iter().filter(|entry| entry.kind != EntryKind::Folder).count();
        let unpacked = self.entries.iter().filter_map(|entry| entry.size).sum();
        writeln!(
            out,
            "{}: {files} files, {} in {}{}",
            self.info.format,
            bytes(unpacked),
            bytes(self.info.packed),
            if self.info.encrypted { ", encrypted (*)" } else { "" }
        )?;
        out.flush()
    }
}
