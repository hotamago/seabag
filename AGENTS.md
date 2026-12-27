# Seabag: notes for agents

Archive manager for GNOME: compress and extract, both first class. Rust, GTK 4, libadwaita. Read
`docs/ARCHITECTURE.md` before changing anything: it is the contract between the parts.

## Layout

| Path | What it is |
|---|---|
| `crates/seabag-engine` | Library: formats, extraction, creation, editing, sandbox, the worker protocol (`src/proto.rs`) |
| `crates/seabag` | Binary `seabag`: command line, and the worker process (`seabag --worker`) |
| `crates/seabag-gui` | Binary `seabag-gui`: GTK 4 and libadwaita application |
| `crates/seabag-nautilus` | `libseabag-nautilus.so`: menu items in GNOME Files |
| `data/` | Desktop file, AppStream metadata, GSettings schema, icons |
| `po/` | Translations. English in the sources, Vietnamese in `po/vi.po` |
| `tests/` | End-to-end tests: comparison with the original tools, hostile archives, invisible GUI session |
| `scripts/` | Check, package, install, benchmark |

## Commands

```sh
scripts/check.sh                 # everything CI runs
cargo test -p seabag-engine      # engine only
tests/gui/run                    # the application in an invisible GNOME session, after cargo build
cargo run -p seabag -- x a.zip   # command line
scripts/install.sh               # build the .deb and install it
```

## Rules

- **Only the worker touches archives.** The GUI and the CLI talk to it through `proto.rs`. A change of a message
  updates `docs/ARCHITECTURE.md` in the same commit.
- **Every write of an extraction goes through `sink.rs`.** No backend creates files by itself.
- **No codec of our own.** Formats come from 7-Zip (`7z.so`) and libarchive, deflate from zlib-rs, bzip2
  from libbz2-rs. The only container we write is the ordinary zip (`zip.rs`), because 7-Zip is many times slower there.
- **Text in windows and menus is translatable** (`tr`, `trf`, `trn`), in English in the source, with the Vietnamese catalog
  updated in the same commit: `scripts/update-po.sh`, then `po/vi.po`. The command line is English only.
- **Names from archives are hostile text**: `visible()` before they reach a terminal, no markup in the GUI.
- Comments say why, not what. No dead code, no placeholder.
- Commits carry no AI attribution.
