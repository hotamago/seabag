//! The messages between an application (GUI, CLI) and the worker process that touches the archives.
//!
//! Both directions carry one JSON object per line. The application writes one [`Job`] and then only answers
//! questions with [`Reply`]; the worker writes [`Event`]s and ends with [`Event::Done`] or [`Event::Failed`].
//! Passwords only ever travel through this pipe, never through arguments or the environment.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "job", rename_all = "snake_case")]
pub enum Job {
    /// Send [`Event::Opened`], the entries in batches of [`Event::Entries`], then [`Event::Done`].
    List {
        archive: Source,
    },
    Extract(ExtractJob),
    /// Read everything and check it against the stored checksums, without writing.
    Test {
        archive: Source,
    },
    Create(CreateJob),
    Edit(EditJob),
    /// Checksums of files on disk, one [`Event::Checksum`] for each file and algorithm.
    Hash {
        files: Vec<PathBuf>,
        algorithms: Vec<crate::hash::Algorithm>,
    },
}

/// An archive on disk and what is needed to read it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Source {
    pub path: PathBuf,
    #[serde(default)]
    pub password: Option<String>,
    /// Encoding label (WHATWG, or `ibm437`) of entry names that are not UTF-8. `None` guesses.
    #[serde(default)]
    pub encoding: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExtractJob {
    pub archive: Source,
    /// Folder that receives the result. It is created when missing.
    pub dest: PathBuf,
    #[serde(default)]
    pub layout: Layout,
    #[serde(default)]
    pub conflict: Conflict,
    /// `None` extracts everything.
    #[serde(default)]
    pub selection: Option<Selection>,
    /// Create symbolic links that point outside of the extracted folder.
    #[serde(default)]
    pub unsafe_links: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Selection {
    /// Entry paths as listed; a folder selects everything below it.
    pub paths: Vec<String>,
    /// Folder inside the archive that maps to the destination: `a/b` turns `a/b/c.txt` into `c.txt`.
    #[serde(default)]
    pub base: String,
}

/// How the content is laid out in the destination.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// An archive with a single top-level item is extracted as it is, any other gets a folder of its own.
    /// Nothing that exists is touched: a taken name becomes `name (2)`.
    #[default]
    Smart,
    /// Always a new folder named after the archive.
    Folder,
    /// Straight into the destination, merging with folders that exist. [`Conflict`] decides about files.
    Direct,
}

/// What to do with a file that exists, for [`Layout::Direct`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Conflict {
    /// Send [`Event::Conflicts`] once and use the answer for all of them.
    #[default]
    Ask,
    KeepBoth,
    Replace,
    Skip,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateJob {
    /// Files and folders; each becomes a top-level item named after its last component.
    pub sources: Vec<PathBuf>,
    /// Final file name. With volumes the parts are `output.001`, `output.002` and so on.
    pub output: PathBuf,
    /// Replace an existing output instead of failing.
    #[serde(default)]
    pub overwrite: bool,
    pub options: CreateOptions,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CreateOptions {
    pub format: Format,
    pub level: Level,
    pub password: Option<String>,
    /// Hide the names of the entries as well (7z only).
    pub encrypt_names: bool,
    /// ZipCrypto instead of AES-256, for tools that do not know AES (zip only). Weak.
    pub legacy_encryption: bool,
    /// Size of one part in bytes.
    pub volume_size: Option<u64>,
    /// Compression method name as 7-Zip spells it (`LZMA2`, `Deflate`, ...). `None` picks the usual one.
    pub method: Option<String>,
    /// Dictionary size in bytes (7z, zip with LZMA).
    pub dictionary: Option<u64>,
    /// One compressed stream for many files (7z). `None` leaves it to the level.
    pub solid: Option<bool>,
    /// 0 uses every core.
    pub threads: u32,
    /// Glob patterns (`*`, `?`) matched against file names; a match is left out, folders with all their content.
    pub exclude: Vec<String>,
}

/// Formats that can be created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Format {
    #[default]
    #[serde(rename = "zip")]
    Zip,
    #[serde(rename = "7z")]
    SevenZip,
    #[serde(rename = "tar.zst")]
    TarZst,
    #[serde(rename = "tar.xz")]
    TarXz,
    #[serde(rename = "tar.gz")]
    TarGz,
    #[serde(rename = "tar.bz2")]
    TarBz2,
    #[serde(rename = "tar.lz4")]
    TarLz4,
    #[serde(rename = "tar")]
    Tar,
}

impl Format {
    pub const ALL: [Format; 8] = [
        Format::Zip,
        Format::SevenZip,
        Format::TarZst,
        Format::TarXz,
        Format::TarGz,
        Format::TarBz2,
        Format::TarLz4,
        Format::Tar,
    ];

    /// File name extension without the leading dot, also the name of the format.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::SevenZip => "7z",
            Format::TarZst => "tar.zst",
            Format::TarXz => "tar.xz",
            Format::TarGz => "tar.gz",
            Format::TarBz2 => "tar.bz2",
            Format::TarLz4 => "tar.lz4",
            Format::Tar => "tar",
        }
    }

    pub fn from_extension(name: &str) -> Option<Format> {
        let name = name.trim_start_matches('.').to_ascii_lowercase();
        Some(match name.as_str() {
            "tzst" => Format::TarZst,
            "txz" => Format::TarXz,
            "tgz" => Format::TarGz,
            "tbz2" | "tbz" => Format::TarBz2,
            "tlz4" => Format::TarLz4,
            _ => return Format::ALL.into_iter().find(|f| f.extension() == name),
        })
    }

    /// The format a file name asks for: `a.tar.gz`, `b.zip`.
    pub fn from_file_name(name: &str) -> Option<Format> {
        let lower = name.to_ascii_lowercase();
        lower.match_indices('.').find_map(|(dot, _)| Format::from_extension(&lower[dot + 1..]))
    }

    pub fn supports_password(self) -> bool {
        matches!(self, Format::Zip | Format::SevenZip)
    }

    pub fn supports_levels(self) -> bool {
        self != Format::Tar
    }

    /// Methods that can be asked for by name, the usual one first.
    pub fn methods(self) -> &'static [&'static str] {
        match self {
            Format::Zip => &["Deflate", "Deflate64", "BZip2", "LZMA", "PPMd", "XZ"],
            Format::SevenZip => &["LZMA2", "LZMA", "PPMd", "BZip2", "Deflate"],
            _ => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// No compression.
    Store,
    Fast,
    #[default]
    Normal,
    High,
    Maximum,
}

impl Level {
    pub const ALL: [Level; 5] = [Level::Store, Level::Fast, Level::Normal, Level::High, Level::Maximum];
}

/// Change an archive in place: the result is written next to it and replaces it at the end.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EditJob {
    pub archive: Source,
    pub changes: Vec<Change>,
    /// Compression of added files.
    #[serde(default)]
    pub level: Level,
}

/// Paths are entry paths as listed. A folder stands for everything below it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum Change {
    /// Add files and folders from disk into the folder `into` (empty: the top level). Entries with the same
    /// path are replaced.
    Add {
        sources: Vec<PathBuf>,
        into: String,
    },
    Delete {
        paths: Vec<String>,
    },
    /// Rename or move one entry; `to` is the full new path.
    Rename {
        from: String,
        to: String,
    },
    NewFolder {
        path: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Opened(ArchiveInfo),
    Entries {
        entries: Vec<Entry>,
    },
    Progress(Progress),
    /// Answer with [`Reply::Password`]. `wrong` after an attempt that failed.
    NeedPassword {
        wrong: bool,
    },
    /// Files that exist already. Answer with [`Reply::Conflict`].
    Conflicts {
        count: u64,
        sample: Vec<String>,
    },
    /// The content looks like a decompression bomb. Answer with [`Reply::Proceed`].
    Suspicious {
        packed: u64,
        unpacked: u64,
    },
    /// Something was left out or changed; the job goes on.
    Warning(Warning),
    Checksum {
        file: PathBuf,
        algorithm: crate::hash::Algorithm,
        value: String,
    },
    /// Folder that holds the unfinished result, for a cleanup when the worker is killed.
    Staging {
        path: PathBuf,
    },
    Done(Summary),
    Failed {
        kind: ErrorKind,
        message: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ArchiveInfo {
    /// Name for people: `Zip`, `7z`, `tar.zst`, `RAR5`.
    pub format: String,
    /// Compression methods, when the format tells.
    pub method: Option<String>,
    /// Size of all parts on disk.
    pub packed: u64,
    /// `None` when only reading everything would tell.
    pub unpacked: Option<u64>,
    pub encrypted: bool,
    pub names_encrypted: bool,
    pub solid: bool,
    pub volumes: u32,
    pub comment: Option<String>,
    /// [`Job::Edit`] works on this archive.
    pub editable: bool,
    /// Encoding that was used for names that are not UTF-8; `None` when all of them are.
    pub encoding: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// `/` separated, without a leading or trailing slash. Cleaned the same way extraction does.
    pub path: String,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    /// Seconds since 1970, UTC.
    pub modified: Option<i64>,
    pub mode: Option<u32>,
    pub crc: Option<u32>,
    pub method: Option<String>,
    pub encrypted: bool,
    /// Target of a symbolic or hard link.
    pub link: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    #[default]
    File,
    Folder,
    Symlink,
    Hardlink,
    /// Devices, pipes and sockets. Listed, never extracted.
    Special,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// Bytes, of the archive or of the content: only the ratio to `total` has a meaning.
    pub done: u64,
    pub total: Option<u64>,
    pub files: u64,
    pub current: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Warning {
    pub path: String,
    pub kind: WarningKind,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarningKind {
    /// The path would have left the destination.
    UnsafePath,
    /// The link points outside of the extracted folder.
    UnsafeLink,
    /// A device, pipe or socket.
    SpecialFile,
    /// The name had to be changed to be a valid file name.
    Renamed,
    /// Checksum or data error; what could be read was kept.
    Damaged,
    /// Could not be read or written.
    Failed,
    /// Data after the end of the archive, or headers that do not agree.
    Archive,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    /// What to show to the user: the extracted item or folder, the created archive.
    pub output: Option<PathBuf>,
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    /// Files that were left out because they exist.
    pub skipped: u64,
    pub warnings: u64,
    /// Entries that are damaged or could not be written. The result is incomplete when this is not zero.
    pub errors: u64,
    pub millis: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Cancelled,
    NotFound,
    PermissionDenied,
    /// Not an archive, or a format that is not known.
    Unsupported,
    /// The compression method needs a codec that is not installed, `7zip-rar` for RAR.
    MissingCodec,
    Damaged,
    MissingVolume,
    WrongPassword,
    NoSpace,
    /// The output of [`Job::Create`] exists.
    Exists,
    Other,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    /// `None` gives up.
    Password {
        password: Option<String>,
    },
    /// `None` cancels; [`Conflict::Ask`] is not an answer.
    Conflict {
        action: Option<Conflict>,
    },
    Proceed {
        proceed: bool,
    },
    Cancel,
}
