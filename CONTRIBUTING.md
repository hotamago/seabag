# Contributing

Bug reports and pull requests are welcome. For a bug, `seabag test ARCHIVE` and `seabag list ARCHIVE` often show what is
going on; attach the archive if it is not private.

## Build

Ubuntu 26.04 or another system with GTK 4.12, libadwaita 1.8, libarchive and the current stable Rust:

```sh
sudo apt install 7zip 7zip-rar libgtk-4-dev libadwaita-1-dev libarchive-dev libnautilus-extension-dev \
  gettext desktop-file-utils appstream
cargo build
target/debug/seabag-gui
```

`docs/ARCHITECTURE.md` explains the parts and why they are separate. `AGENTS.md` has the rules of the code base.

## Before a pull request

```sh
scripts/check.sh      # format, lints, tests, metadata, translations
tests/gui/run         # the windows and the Files menu in an invisible GNOME session (needs gnome-shell)
```

A fix comes with a test that fails without it.

## Translations

Copy `po/seabag.pot` to `po/LANGUAGE.po`, translate it, add the language to `po/LINGUAS`.
