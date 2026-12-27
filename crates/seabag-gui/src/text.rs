//! Translation, and the texts that several places need.

use std::path::Path;

use gtk::glib;
use seabag_engine::proto::{ErrorKind, Format, Level, Summary, Warning, WarningKind};

use crate::job::Failure;

/// Translate. `scripts/update-po.sh` collects the literals of `tr`, `trf` and `trn`.
pub fn tr(message: &str) -> String {
    gettextrs::gettext(message)
}

/// Translate and fill in `{name}` placeholders.
pub fn trf(message: &str, values: &[(&str, &str)]) -> String {
    fill(&gettextrs::gettext(message), values)
}

/// Like [`trf`] with a plural; `{n}` is the number.
pub fn trn(one: &str, many: &str, number: u64, values: &[(&str, &str)]) -> String {
    let text = gettextrs::ngettext(one, many, u32::try_from(number).unwrap_or(u32::MAX));
    fill(&text.replace("{n}", &number.to_string()), values)
}

/// In one pass, so a file name that looks like a placeholder stays as it is.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let (before, tail) = rest.split_at(start);
        out.push_str(before);
        let value = tail.find('}').and_then(|end| {
            let (_, value) = values.iter().find(|(name, _)| *name == &tail[1..end])?;
            Some((*value, end + 1))
        });
        let (text, length) = value.unwrap_or(("{", 1));
        out.push_str(text);
        rest = &tail[length..];
    }
    out + rest
}

pub fn size(bytes: u64) -> String {
    glib::format_size(bytes).into()
}

/// Seconds since 1970 as local date and time.
pub fn date(seconds: i64) -> String {
    glib::DateTime::from_unix_local(seconds)
        .and_then(|time| time.format("%x  %H:%M"))
        .map(Into::into)
        .unwrap_or_default()
}

pub fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// A folder the way people know it: `Downloads`, `Home`, or its name.
pub fn folder_name(path: &Path) -> String {
    if path == glib::home_dir() {
        return tr("Home");
    }
    file_name(path)
}

pub fn failure(failure: &Failure) -> String {
    match failure.kind {
        ErrorKind::Cancelled => tr("Cancelled"),
        ErrorKind::NotFound => tr("The file does not exist any more."),
        ErrorKind::PermissionDenied => tr("You do not have the permission to do this here."),
        ErrorKind::Unsupported => tr("This is not an archive, or a format that is not supported."),
        ErrorKind::MissingCodec => {
            tr("This archive needs an additional package. Install “7zip-rar” to extract RAR archives.")
        }
        ErrorKind::Damaged => tr("The archive is damaged."),
        ErrorKind::MissingVolume => {
            tr("A part of the archive is missing. All parts must be in the same folder.")
        }
        ErrorKind::WrongPassword => tr("The password is wrong."),
        ErrorKind::NoSpace => tr("There is not enough free space."),
        ErrorKind::Exists => tr("A file with this name exists already."),
        ErrorKind::Other => failure.message.clone(),
    }
}

pub fn warning(warning: &Warning) -> String {
    match warning.kind {
        WarningKind::UnsafePath => tr("Left out: it would be placed outside of the folder."),
        WarningKind::UnsafeLink => trf(
            "Left out: a link that points outside of the folder, to “{target}”.",
            &[("target", &warning.detail)],
        ),
        WarningKind::SpecialFile => tr("Left out: a device or pipe, not a file."),
        WarningKind::Renamed => tr("Renamed: the stored name is not a valid file name."),
        WarningKind::Damaged => trf("Damaged: {detail}", &[("detail", &warning.detail)]),
        WarningKind::Failed => trf("Failed: {detail}", &[("detail", &warning.detail)]),
        WarningKind::Archive => trf("The archive is unusual: {detail}", &[("detail", &warning.detail)]),
    }
}

pub fn format_name(format: Format) -> String {
    format.extension().to_uppercase()
}

pub fn format_hint(format: Format) -> String {
    match format {
        Format::Zip => tr("Opens everywhere"),
        Format::SevenZip => tr("Smallest, can hide the file names"),
        Format::TarZst => tr("Fastest, keeps Linux permissions"),
        Format::TarXz => tr("Small, keeps Linux permissions"),
        Format::TarGz => tr("The classic on Linux"),
        Format::TarBz2 => tr("For old systems"),
        Format::TarLz4 => tr("Barely compressed, instantly there"),
        Format::Tar => tr("Bundled without compression"),
    }
}

pub fn level_name(level: Level) -> String {
    match level {
        Level::Store => tr("None"),
        Level::Fast => tr("Fast"),
        Level::Normal => tr("Normal"),
        Level::High => tr("High"),
        Level::Maximum => tr("Maximum"),
    }
}

/// `12 files, 3.4 MB`
pub fn amount(summary: &Summary) -> String {
    trn("{n} file, {size}", "{n} files, {size}", summary.files, &[("size", &size(summary.bytes))])
}

/// Time that is left, or `None` when a guess would be silly.
pub fn time_left(seconds: f64) -> Option<String> {
    Some(match seconds {
        ..2.0 => return None,
        ..60.0 => trn("{n} second left", "{n} seconds left", seconds as u64, &[]),
        ..3600.0 => trn("{n} minute left", "{n} minutes left", (seconds / 60.0).round() as u64, &[]),
        _ => trn("{n} hour left", "{n} hours left", (seconds / 3600.0).round() as u64, &[]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_filled_once() {
        assert_eq!(fill("“{name}” to {folder}", &[("name", "{folder}"), ("folder", "x")]), "“{folder}” to x");
        assert_eq!(fill("{unknown} {", &[]), "{unknown} {");
        assert_eq!(fill("ß{a}ß", &[("a", "ü")]), "ßüß");
    }
}
