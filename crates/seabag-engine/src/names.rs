//! Names of entries: guess their encoding, and make them safe to use as paths below a folder.

use std::{
    borrow::Cow,
    ffi::OsString,
    path::{Path, PathBuf},
};

use encoding_rs::Encoding;
use unicode_normalization::UnicodeNormalization;

/// Most bytes a file name has on Linux file systems.
const NAME_MAX: usize = 255;

/// Longest path of an entry. The system takes 4096 bytes, and the destination comes first.
const PATH_MAX: usize = 3800;

/// Most components of a path. Nobody nests this deep, except to use up the memory of whoever looks at it.
const DEPTH_MAX: usize = 256;

/// An encoding for names that are not UTF-8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charset {
    Web(&'static Encoding),
    /// The character set of the first PC, which the zip format prescribes. Not part of the web encodings.
    Cp437,
}

impl Charset {
    /// Encodings worth offering for a manual choice.
    pub const CHOICES: [&'static str; 14] = [
        "shift_jis",
        "euc-jp",
        "gb18030",
        "big5",
        "euc-kr",
        "windows-1258",
        "windows-874",
        "windows-1251",
        "ibm866",
        "koi8-r",
        "windows-1250",
        "windows-1252",
        "windows-1256",
        "ibm437",
    ];

    pub fn from_label(label: &str) -> Option<Charset> {
        match label.trim().to_ascii_lowercase().as_str() {
            "ibm437" | "cp437" | "437" => Some(Charset::Cp437),
            label => Encoding::for_label(label.as_bytes()).map(Charset::Web),
        }
    }

    pub fn label(self) -> String {
        match self {
            Charset::Web(encoding) => encoding.name().to_ascii_lowercase(),
            Charset::Cp437 => "ibm437".into(),
        }
    }

    fn decode(self, bytes: &[u8]) -> String {
        match self {
            Charset::Web(encoding) => {
                let text = encoding.decode_without_bom_handling(bytes).0;
                // This one stores most Vietnamese tone marks as letters of their own. Nobody types names like that.
                if encoding == encoding_rs::WINDOWS_1258 { text.nfc().collect() } else { text.into_owned() }
            }
            Charset::Cp437 => bytes.iter().map(|&byte| cp437(byte)).collect(),
        }
    }
}

fn cp437(byte: u8) -> char {
    const HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀\
                        αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";
    match byte {
        0..0x80 => byte.into(),
        _ => HIGH.chars().nth(usize::from(byte) - 0x80).unwrap_or(char::REPLACEMENT_CHARACTER),
    }
}

/// Turns raw names into text. Names that are valid UTF-8 are taken as they are, the others share one encoding.
#[derive(Default)]
pub struct NameDecoder {
    charset: Option<Charset>,
    forced: bool,
    samples: Vec<u8>,
}

impl NameDecoder {
    /// `label` comes from the user; without one the encoding is guessed.
    pub fn new(label: Option<&str>) -> NameDecoder {
        let charset = label.and_then(Charset::from_label);
        NameDecoder { charset, forced: charset.is_some(), samples: Vec::new() }
    }

    /// Look at a name before anything is decoded. The more names, the better the guess.
    pub fn learn(&mut self, raw: &[u8]) {
        const ENOUGH: usize = 64 * 1024;
        if self.forced || self.samples.len() > ENOUGH || std::str::from_utf8(raw).is_ok() {
            return;
        }
        self.samples.extend_from_slice(raw);
        self.samples.push(b'\n');
        self.charset = None;
    }

    pub fn decode(&mut self, raw: &[u8]) -> String {
        if let Ok(text) = std::str::from_utf8(raw) {
            return text.to_owned();
        }
        let charset = match self.charset {
            Some(charset) => charset,
            None => {
                if self.samples.is_empty() {
                    self.learn(raw);
                }
                *self.charset.insert(guess(&self.samples))
            }
        };
        charset.decode(raw)
    }

    /// The encoding in use; `None` as long as every name was UTF-8.
    pub fn label(&self) -> Option<String> {
        self.charset.map(Charset::label)
    }
}

fn guess(samples: &[u8]) -> Charset {
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    detector.feed(samples, true);
    let encoding = detector.guess(None, chardetng::Utf8Detection::Deny);
    let multi_byte = !encoding.is_single_byte();
    // Zip programs of DOS and Windows write Western names in code page 437 or 850. Its accented letters lie where the
    // Windows encodings have quotation marks and control characters, so bytes from there alone settle it.
    let accented = |byte: u8| matches!(byte, 0x80..=0x9A | 0xA0..=0xA5 | 0xE1);
    let western = samples.iter().filter(|byte| !byte.is_ascii()).all(|&byte| accented(byte));
    if !multi_byte && western && encoding != encoding_rs::IBM866 {
        Charset::Cp437
    } else {
        Charset::Web(encoding)
    }
}

/// A name that is safe below any folder.
#[derive(Debug, PartialEq, Eq)]
pub enum Clean {
    /// `/` separated, relative, without `.` and `..`. `changed` when a component had to be altered.
    Path { path: String, changed: bool },
    /// Names the folder itself (`./`): nothing to do.
    Nothing,
    /// Would leave the folder.
    Unsafe,
}

/// Make an entry name safe. `backslash` treats `\` as a separator as well, for formats that come from Windows.
pub fn clean(name: &str, backslash: bool) -> Clean {
    // 7-Zip shows a backslash inside of a name as this character.
    let name: Cow<str> =
        if name.contains('\u{F05C}') { name.replace('\u{F05C}', "\\").into() } else { name.into() };
    let mut path = String::with_capacity(name.len());
    let mut changed = false;
    let mut depth = 0;
    let separator = |char: char| char == '/' || (backslash && char == '\\');
    for (position, component) in name.split(separator).enumerate() {
        let drive =
            backslash && position == 0 && matches!(component.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':']);
        if component.is_empty() || component == "." || drive {
            continue;
        }
        if component == ".." {
            return Clean::Unsafe;
        }
        let safe = clean_component(component);
        changed |= matches!(safe, Cow::Owned(_));
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(&safe);
        depth += 1;
    }
    if path.len() > PATH_MAX || depth > DEPTH_MAX {
        path = flatten(&path);
        changed = true;
    }
    if path.is_empty() { Clean::Nothing } else { Clean::Path { path, changed } }
}

fn clean_component(component: &str) -> Cow<'_, str> {
    // Control characters break terminals and lists; the direction overrides make `exe.txt` out of `txt.exe`.
    let hidden =
        |char: char| char.is_control() || matches!(char, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
    let mut name: Cow<str> =
        if component.contains(hidden) { component.replace(hidden, "_").into() } else { component.into() };
    if name.len() > NAME_MAX {
        name = shorten(&name).into();
    }
    name
}

/// Replace the folders in the middle of a path by a checksum of all folders, so that files stay together.
fn flatten(path: &str) -> String {
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    let mark = format!("~{:08x}", crc32fast::hash(folders.as_bytes()));
    let room = PATH_MAX - name.len() - mark.len() - 2;
    let cut = folders
        .match_indices('/')
        .map(|(slash, _)| slash)
        .take(DEPTH_MAX - 2)
        .take_while(|slash| *slash <= room)
        .last()
        .unwrap_or(0);
    format!("{}/{mark}/{name}", &folders[..cut])
}

/// Cut a name that is too long. A checksum keeps two long names with the same beginning apart.
fn shorten(name: &str) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= 16 => name.split_at(dot),
        _ => (name, ""),
    };
    let mark = format!("~{:08x}", crc32fast::hash(name.as_bytes()));
    let mut end = NAME_MAX - extension.len() - mark.len();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{mark}{extension}", &stem[..end])
}

/// Extensions that belong together with the one before them.
const COMPRESSIONS: [&str; 10] = ["gz", "bz2", "xz", "zst", "lz4", "lz", "lzma", "lzo", "z", "br"];

/// Archive name without its extensions: the name for a folder with its content.
/// `a.tar.gz`, `a.7z.001`, `a.part1.rar` and `a.zip` all give `a`.
pub fn archive_stem(name: &str) -> &str {
    let extension = |name: &str| -> Option<(usize, String)> {
        let dot = name.rfind('.').filter(|dot| *dot > 0)?;
        Some((dot, name[dot + 1..].to_ascii_lowercase()))
    };
    let mut stem = name;
    if let Some((dot, last)) = extension(stem)
        && last.len() == 3
        && last.bytes().all(|byte| byte.is_ascii_digit())
    {
        stem = &stem[..dot];
    }
    let Some((dot, last)) = extension(stem) else { return stem };
    // A version number is not an extension: `app-1.2` stays.
    if last.is_empty() || last.len() > 8 || last.bytes().all(|byte| byte.is_ascii_digit()) {
        return stem;
    }
    stem = &stem[..dot];
    if let Some((dot, before)) = extension(stem) {
        let part =
            before.strip_prefix("part").is_some_and(|rest| rest.bytes().all(|byte| byte.is_ascii_digit()));
        if (COMPRESSIONS.contains(&last.as_str()) && matches!(before.as_str(), "tar" | "cpio"))
            || (last == "rar" && part)
        {
            stem = &stem[..dot];
        }
    }
    stem
}

/// `name (2).ext` and so on. Folders and double extensions keep what belongs together.
pub fn numbered(name: &str, number: u32, folder: bool) -> String {
    let stem = if folder { name } else { archive_stem_of_file(name) };
    let rest = format!(" ({number}){}", &name[stem.len()..]);
    let mut end = stem.len().min(NAME_MAX.saturating_sub(rest.len()));
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{rest}", &stem[..end])
}

/// Name of a part of the archive `output`.
pub fn part_path(output: &Path, number: usize) -> PathBuf {
    let mut name = OsString::from(output);
    name.push(format!(".{number:03}"));
    name.into()
}

fn archive_stem_of_file(name: &str) -> &str {
    match name.rfind('.').filter(|dot| *dot > 0) {
        Some(dot) if name.len() - dot <= 9 && !name[dot..].contains(' ') => {
            let stem = &name[..dot];
            stem.strip_suffix(".tar").filter(|stem| !stem.is_empty()).unwrap_or(stem)
        }
        _ => name,
    }
}

/// Whether the link `target` of the entry `path` stays inside of the folder that holds all entries.
///
/// `..` is accepted at the start only. There it climbs up from the real folder of the link. Behind another component it
/// may climb up from the target of a second link, which can end anywhere.
pub fn link_stays_inside(path: &str, target: &str) -> bool {
    if target.is_empty() || target.starts_with('/') {
        return false;
    }
    let depth = path.split('/').count() - 1;
    let mut components = target.split('/').filter(|part| !part.is_empty() && *part != ".").peekable();
    let mut climbs = 0;
    while components.next_if_eq(&"..").is_some() {
        climbs += 1;
    }
    climbs <= depth && components.all(|part| part != "..")
}

/// `*` and `?` as in a shell, without regard to case.
pub fn matches_glob(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if let Some((star_p, star_n)) = star {
            p = star_p + 1;
            n = star_n + 1;
            star = Some((star_p, star_n + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|char| *char == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> Clean {
        Clean::Path { path: text.into(), changed: false }
    }

    #[test]
    fn keeps_ordinary_paths() {
        assert_eq!(clean("a/b.txt", true), path("a/b.txt"));
        assert_eq!(clean("./x//./y/", true), path("x/y"));
        assert_eq!(clean("...", true), path("..."));
        assert_eq!(clean("./", true), Clean::Nothing);
    }

    #[test]
    fn absolute_paths_become_relative() {
        assert_eq!(clean("/etc/passwd", false), path("etc/passwd"));
        assert_eq!(clean("C:\\Windows\\a.txt", true), path("Windows/a.txt"));
        assert_eq!(clean("a\\b", false), path("a\\b"));
        assert_eq!(clean("a\u{F05C}b", true), path("a/b"));
    }

    #[test]
    fn keeps_paths_usable() {
        let Clean::Path { path, changed: true } = clean(&format!("{}file.txt", "d/".repeat(200_000)), false)
        else {
            panic!()
        };
        assert_eq!(path.split('/').count(), DEPTH_MAX);
        assert!(path.ends_with("/file.txt") && path.starts_with("d/d/"));
        let long = format!("{}/", "é".repeat(120)).repeat(40);
        let Clean::Path { path: a, changed: true } = clean(&format!("{long}a"), false) else { panic!() };
        let Clean::Path { path: b, changed: true } = clean(&format!("{long}b"), false) else { panic!() };
        assert!(a.len() <= PATH_MAX);
        assert_eq!(parent(&a), parent(&b));
        let fits = "d/".repeat(DEPTH_MAX - 1) + "f";
        assert_eq!(clean(&fits, false), Clean::Path { path: fits, changed: false });
    }

    fn parent(path: &str) -> &str {
        path.rsplit_once('/').unwrap().0
    }

    #[test]
    fn numbered_names_still_fit() {
        for (name, folder) in [("é".repeat(127), true), (format!("{}.txt", "a".repeat(251)), false)] {
            let next = numbered(&name, 2, folder);
            assert!(next.len() <= NAME_MAX && next.contains(" (2)"), "{next}");
        }
        assert!(numbered(&format!("{}.txt", "a".repeat(251)), 2, false).ends_with(" (2).txt"));
    }

    #[test]
    fn refuses_to_climb() {
        for name in ["..", "../a", "a/../../b", "a/..", "..\\a", "a\\..\\..\\b"] {
            assert_eq!(clean(name, true), Clean::Unsafe, "{name}");
        }
    }

    #[test]
    fn replaces_what_would_deceive() {
        assert_eq!(clean("a\nb", true), Clean::Path { path: "a_b".into(), changed: true });
        assert_eq!(
            clean("cod\u{202E}txt.exe", true),
            Clean::Path { path: "cod_txt.exe".into(), changed: true }
        );
    }

    #[test]
    fn shortens_long_names() {
        let Clean::Path { path: name, changed } = clean(&format!("{}.txt", "é".repeat(300)), true) else {
            panic!()
        };
        assert!(changed && name.len() <= 255 && name.ends_with(".txt"), "{name}");
        assert_ne!(shorten(&"a".repeat(300)), shorten(&"a".repeat(301)));
    }

    #[test]
    fn guesses_encodings() {
        let japanese = encoding_rs::SHIFT_JIS.encode("日本語/テスト資料.txt").0;
        let mut decoder = NameDecoder::new(None);
        decoder.learn(&japanese);
        assert_eq!(decoder.decode(&japanese), "日本語/テスト資料.txt");
        assert_eq!(decoder.label().as_deref(), Some("shift_jis"));

        let chinese = encoding_rs::GBK.encode("中文文件夹/测试文件说明.txt").0;
        assert_eq!(NameDecoder::new(None).decode(&chinese), "中文文件夹/测试文件说明.txt");

        let russian = encoding_rs::IBM866.encode("Документы/Отчёт за год.txt").0;
        assert_eq!(NameDecoder::new(None).decode(&russian), "Документы/Отчёт за год.txt");

        assert_eq!(NameDecoder::new(None).decode(b"Gr\x94\xE1e \x81bung.txt"), "Größe übung.txt");
        assert_eq!(NameDecoder::new(None).decode("Tiếng Việt".as_bytes()), "Tiếng Việt");
    }

    #[test]
    fn a_choice_of_the_user_wins() {
        let bytes = encoding_rs::EUC_KR.encode("한국어").0;
        let mut decoder = NameDecoder::new(Some("EUC-KR"));
        assert_eq!(decoder.decode(&bytes), "한국어");
    }

    #[test]
    fn stems() {
        for (name, stem) in [
            ("a.zip", "a"),
            ("a.tar.gz", "a"),
            ("a.tgz", "a"),
            ("photos.7z.001", "photos"),
            ("film.part01.rar", "film"),
            ("notes.txt.gz", "notes.txt"),
            ("app-1.2", "app-1.2"),
            ("app-1.2.tar.xz", "app-1.2"),
            (".zip", ".zip"),
            ("README", "README"),
        ] {
            assert_eq!(archive_stem(name), stem, "{name}");
        }
    }

    #[test]
    fn numbers_go_before_the_extension() {
        assert_eq!(numbered("a.txt", 2, false), "a (2).txt");
        assert_eq!(numbered("a.tar.gz", 3, false), "a (3).tar.gz");
        assert_eq!(numbered("v1.2", 2, true), "v1.2 (2)");
        assert_eq!(numbered(".bashrc", 2, false), ".bashrc (2)");
    }

    #[test]
    fn links() {
        assert!(link_stays_inside("dir/link", "../ok.txt"));
        assert!(link_stays_inside("lib/libz.so", "libz.so.1"));
        assert!(!link_stays_inside("link", "../x"));
        assert!(!link_stays_inside("a/link", "../../x"));
        assert!(!link_stays_inside("link", "/etc/passwd"));
        assert!(!link_stays_inside("a/b/link", "l1/l1/.."));
        assert!(!link_stays_inside("link", ""));
    }

    #[test]
    fn globs() {
        assert!(matches_glob("*.TMP", "a.tmp"));
        assert!(matches_glob("node_modules", "node_modules"));
        assert!(matches_glob("a*b?d", "aXXbcd"));
        assert!(!matches_glob("*.tmp", "a.tmp.txt"));
        assert!(matches_glob("*", ""));
    }
}
