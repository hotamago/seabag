//! Pick the backend for an archive.

use crate::{
    indexed::Indexed,
    location::locate,
    proto::Source,
    session::{JobResult, Session},
    sevenzip::Location,
    stream::Stream,
};

pub enum Reader {
    Indexed(Box<Indexed>),
    Stream(Stream),
}

impl Reader {
    pub fn open(session: &Session, source: &Source) -> JobResult<Reader> {
        let location = locate(&source.path)?;
        let encoding = source.encoding.as_deref();
        if let Some(stream) = Stream::detect(&location, encoding)? {
            return Ok(Reader::Stream(stream));
        }
        match Indexed::open(session, &location, source)? {
            // libarchive reads RAR archives without a password and in one part.
            Some(archive) if archive.needs_rar_codec() => {
                let info = archive.info();
                match Stream::fallback(&location, encoding) {
                    Ok(stream) if !info.encrypted && info.volumes == 1 => Ok(Reader::Stream(stream)),
                    _ => Ok(Reader::Indexed(Box::new(archive))),
                }
            }
            Some(archive) => Ok(Reader::Indexed(Box::new(archive))),
            None => Stream::fallback(&location, encoding).map(Reader::Stream),
        }
    }

    pub fn location(&self) -> &Location {
        match self {
            Reader::Indexed(archive) => &archive.archive().location,
            Reader::Stream(stream) => &stream.location,
        }
    }
}
