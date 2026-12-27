use std::path::PathBuf;

use clap::{Args as ClapArgs, Parser, Subcommand, ValueEnum};
use seabag_engine::{
    hash::Algorithm,
    proto::{Conflict, Format, Level},
};

/// Compress, extract and change archives
#[derive(Debug, Parser)]
#[command(name = "seabag", version, propagate_version = true, max_term_width = 100)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
    #[command(flatten)]
    pub global: Global,
}

#[derive(Debug, ClapArgs)]
pub struct Global {
    /// Read the password from the first line of a file, "-" for the standard input
    #[arg(long, value_name = "FILE", global = true)]
    pub password_file: Option<PathBuf>,
    /// Do not ask before extracting an archive that grows to an implausible size
    #[arg(short, long, global = true)]
    pub yes: bool,
    /// Only print errors
    #[arg(short, long, global = true)]
    pub quiet: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Extract archives
    #[command(visible_alias = "x")]
    Extract(Extract),
    /// Show the content of an archive
    #[command(visible_alias = "l")]
    List(List),
    /// Read archives completely and verify the checksums
    #[command(visible_alias = "t")]
    Test {
        #[arg(required = true)]
        archives: Vec<PathBuf>,
    },
    /// Create an archive
    #[command(visible_alias = "c")]
    Create(Create),
    /// Add files to an archive, replacing the ones with the same name
    #[command(visible_alias = "a")]
    Add {
        archive: PathBuf,
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Folder inside the archive
        #[arg(long, value_name = "FOLDER", default_value = "", hide_default_value = true)]
        into: String,
        #[arg(short, long, value_parser = level, default_value = "normal", help = LEVEL_HELP)]
        level: Level,
    },
    /// Delete files and folders from an archive
    #[command(visible_alias = "d")]
    Delete {
        archive: PathBuf,
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Rename or move a file or folder inside an archive
    #[command(visible_alias = "rn")]
    Rename { archive: PathBuf, from: String, to: String },
    /// Create a folder inside an archive
    Mkdir { archive: PathBuf, path: String },
    /// Compute checksums of files
    #[command(visible_alias = "h")]
    Hash {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// crc32, md5, sha1, sha256, sha512 or blake3; several with commas [default: sha256]
        #[arg(short, long = "algorithm", value_delimiter = ',', value_parser = algorithm)]
        algorithms: Vec<Algorithm>,
    },
    /// Print a completion script for a shell
    #[command(hide = true)]
    Completions { shell: clap_complete::Shell },
    /// Write the manual pages into a folder
    #[command(hide = true)]
    Man { folder: PathBuf },
}

#[derive(Debug, ClapArgs)]
pub struct Extract {
    #[arg(required = true)]
    pub archives: Vec<PathBuf>,
    /// Folder to extract into [default: the current folder]
    #[arg(short, long, value_name = "FOLDER")]
    pub output: Option<PathBuf>,
    /// Always put the content into a new folder named after the archive
    #[arg(long, conflicts_with = "direct")]
    pub folder: bool,
    /// Put the content straight into the output folder and merge it with what is there
    #[arg(long)]
    pub direct: bool,
    /// What to do with files that exist, together with --direct
    #[arg(long, value_enum, default_value_t, requires = "direct")]
    pub conflict: OnConflict,
    /// Extract only this file or folder of the archive; can be repeated
    #[arg(long, value_name = "PATH")]
    pub only: Vec<String>,
    /// Encoding of the file names, such as shift_jis or ibm437 [default: guessed]
    #[arg(long, value_name = "NAME")]
    pub encoding: Option<String>,
    /// Create symbolic links that point outside of the extracted folder
    #[arg(long)]
    pub allow_unsafe_links: bool,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
pub enum OnConflict {
    #[default]
    Ask,
    KeepBoth,
    Replace,
    Skip,
}

impl From<OnConflict> for Conflict {
    fn from(value: OnConflict) -> Conflict {
        match value {
            OnConflict::Ask => Conflict::Ask,
            OnConflict::KeepBoth => Conflict::KeepBoth,
            OnConflict::Replace => Conflict::Replace,
            OnConflict::Skip => Conflict::Skip,
        }
    }
}

#[derive(Debug, ClapArgs)]
pub struct List {
    pub archive: PathBuf,
    /// Print everything that is known as JSON
    #[arg(long)]
    pub json: bool,
    /// Encoding of the file names, such as shift_jis or ibm437 [default: guessed]
    #[arg(long, value_name = "NAME")]
    pub encoding: Option<String>,
}

const LEVEL_HELP: &str = "store, fast, normal, high or maximum";

#[derive(Debug, ClapArgs)]
pub struct Create {
    /// The new archive; its name decides the format
    pub output: PathBuf,
    #[arg(required = true)]
    pub files: Vec<PathBuf>,
    /// zip, 7z, tar.zst, tar.xz, tar.gz, tar.bz2, tar.lz4 or tar
    #[arg(short, long, value_parser = format)]
    pub format: Option<Format>,
    #[arg(short, long, value_parser = level, default_value = "normal", help = LEVEL_HELP)]
    pub level: Level,
    /// Ask for a password and encrypt the content with AES-256 (zip, 7z)
    #[arg(short, long)]
    pub encrypt: bool,
    /// Encrypt the names of the files as well (7z)
    #[arg(long)]
    pub encrypt_names: bool,
    /// Use the old, weak ZipCrypto instead of AES-256 (zip)
    #[arg(long)]
    pub zipcrypto: bool,
    /// Cut the archive into parts of this size, such as 100M or 4G
    #[arg(long, value_name = "SIZE", value_parser = size)]
    pub split: Option<u64>,
    /// Compression method, such as LZMA2, PPMd or BZip2 (zip, 7z)
    #[arg(long)]
    pub method: Option<String>,
    /// Dictionary size, such as 64M (7z)
    #[arg(long, value_name = "SIZE", value_parser = size)]
    pub dictionary: Option<u64>,
    /// Compress many files as one block (7z)
    #[arg(long, value_name = "true|false")]
    pub solid: Option<bool>,
    /// Number of threads [default: all cores]
    #[arg(long, default_value_t = 0, hide_default_value = true)]
    pub threads: u32,
    /// Leave out files and folders whose name matches, such as "*.tmp"; can be repeated
    #[arg(short = 'x', long, value_name = "PATTERN")]
    pub exclude: Vec<String>,
    /// Replace the output if it exists
    #[arg(long)]
    pub force: bool,
}

fn format(name: &str) -> Result<Format, String> {
    Format::from_extension(name).ok_or_else(|| "not a format that can be created".into())
}

fn algorithm(name: &str) -> Result<Algorithm, String> {
    Algorithm::parse(name).ok_or_else(|| "not a known algorithm".into())
}

fn level(name: &str) -> Result<Level, String> {
    Ok(match name {
        "store" => Level::Store,
        "fast" => Level::Fast,
        "normal" => Level::Normal,
        "high" => Level::High,
        "maximum" | "max" => Level::Maximum,
        _ => return Err(format!("expected {LEVEL_HELP}")),
    })
}

/// `500`, `64K`, `100M`, `4G`: powers of 1024, like the tools it replaces.
fn size(text: &str) -> Result<u64, String> {
    let digits = text.trim_end_matches(|letter: char| letter.is_ascii_alphabetic());
    let factor: u64 = match text[digits.len()..].to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        unit => return Err(format!("“{unit}” is not a unit, use K, M or G")),
    };
    let number: f64 = digits.trim().parse().map_err(|_| "expected a number and a unit, such as 100M")?;
    let bytes = number * factor as f64;
    if bytes >= 1.0 { Ok(bytes as u64) } else { Err("the size must be positive".into()) }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn command_line_is_consistent() {
        Args::command().debug_assert();
    }

    #[test]
    fn sizes() {
        assert_eq!(size("500"), Ok(500));
        assert_eq!(size("1.5M"), Ok(1_572_864));
        assert_eq!(size("4GiB"), Ok(4 << 30));
        assert!(size("0").is_err());
        assert!(size("4X").is_err());
        assert!(size("").is_err());
    }
}
