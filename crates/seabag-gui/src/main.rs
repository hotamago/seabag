//! Seabag, the archive manager for GNOME.

mod app;
mod checksums;
mod compress;
mod drag;
mod flows;
mod job;
mod list;
mod preferences;
mod progress;
mod questions;
mod report;
mod settings;
mod text;
mod tree;
mod widgets;
mod window;

use gtk::glib;

const APP_ID: &str = "io.github.hotamago.Seabag";
const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
Usage: seabag-gui [ACTION] [FILE]...

Without an action archives are extracted or shown, as chosen in the preferences.

  --open                   Show the content of archives
  --extract-here           Extract next to the archive
  --extract-folder         Extract into a new folder next to the archive
  --extract-to             Ask for a folder and extract into it
  --compress               Choose how to compress files
  --quick-compress FORMAT  Compress files right away: zip, 7z, tar.zst, ...
  --test                   Check archives for damage
  --checksums              Compute checksums of files
  --make-default           Make Seabag the application that opens archives
  --version                Print the version

The command line program is “seabag”.";

fn main() -> glib::ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("seabag-gui {VERSION}");
            return glib::ExitCode::SUCCESS;
        }
        Some("--help" | "-h") => {
            println!("{USAGE}");
            return glib::ExitCode::SUCCESS;
        }
        Some("--make-default") => {
            return if preferences::make_default() {
                glib::ExitCode::SUCCESS
            } else {
                eprintln!("seabag-gui: cannot change the default applications");
                glib::ExitCode::FAILURE
            };
        }
        _ => {}
    }
    // SAFETY: nothing else runs yet.
    unsafe { gettextrs::setlocale(gettextrs::LocaleCategory::LcAll, "") };
    // A build that runs from the source tree finds its catalogs elsewhere.
    let catalogs = std::env::var("SEABAG_LOCALE_DIR").unwrap_or_else(|_| "/usr/share/locale".into());
    let _ = gettextrs::bindtextdomain("seabag", catalogs);
    let _ = gettextrs::bind_textdomain_codeset("seabag", "UTF-8");
    let _ = gettextrs::textdomain("seabag");
    app::run()
}
