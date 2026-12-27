# Seabag

Compress and extract archives in GNOME, without the detours. [Tiếng Việt](README.vi.md)

![An archive opened in Seabag, in the light and the dark style](docs/images/browser.png)

- **Extracts where you are**: a double click unpacks an archive right next to it and selects the result in Files. No
  window, no folder to choose. One folder comes out, never a hundred loose files.
- **Compresses just as quickly**: right click, *Compress to “photos.zip”*, done. *Compress…* has the rest: format, level,
  password, hidden file names, parts of a fixed size, one archive per item, patterns to leave out.
- **Looks inside**: browse, search, open or drag out single files, and add, rename or delete files in zip, 7z and tar.
- **Uses all cores**: many times faster than `zip` and `unzip`, on par or better with everything else.
- **Careful with strangers**: the archive is read in a separate process without network that can only write to the
  destination. Paths that lead outside, tricky links and decompression bombs are caught.
- **Understands old archives**: file names in Shift-JIS, GBK, Windows-1258 and others are recognised, or picked from a
  menu.
- **Also on the command line**: `seabag x`, `seabag c` and friends, with completions and man pages.

## Install

Take the `.deb` from the [releases](https://github.com/hotamago/seabag/releases) (Ubuntu 26.04 or later):

```sh
sudo apt install ./seabag_*_amd64.deb
nautilus -q        # Files loads the menu items when it starts again
```

Then open Seabag, *Preferences*, **Open All Archives with Seabag**. RAR archives need `7zip-rar`, which `apt` installs
along.

From source, with Rust and the packages listed in [CONTRIBUTING.md](CONTRIBUTING.md):

```sh
git clone https://github.com/hotamago/seabag && cd seabag
scripts/install.sh --default
```

`scripts/uninstall.sh` removes it again.

## Formats

| | |
|---|---|
| **Compress, extract and change** | zip, 7z, tar, tar.zst, tar.xz, tar.gz, tar.bz2, tar.lz4 |
| **Extract** | rar, iso, cab, deb, rpm, wim, dmg, squashfs, cpio, lha, arj, xar, vhd, apk, tar.lz, single `.gz` `.xz` `.zst` … files, and more of what 7-Zip and libarchive read |
| **In parts** | `.001`, `.z01`, `.part1.rar`, `.r00`: open any part, the others are found |
| **Encryption** | AES-256 for zip and 7z, hidden file names for 7z, ZipCrypto for old programs |
| **Checksums** | CRC-32, MD5, SHA-1, SHA-256, SHA-512, BLAKE3 |

## Compress

![Creating an archive](docs/images/compress.png)

The dialog starts with what usually fits: a zip, a normal level, a free name next to the files. Press Enter and it is
done. ZIP opens everywhere, 7Z is the smallest, TAR.ZST is the fastest and keeps Linux permissions.

## Speed

2.2 GB of source code and libraries in 57,818 files, 20 threads, median of three runs:

|  | Compress | others | Size | others | Extract | others |
|---|--:|---|--:|--:|--:|---|
| zip | **2.4 s** | `zip` 35 s, `7z` 41 s | 490 MB | 486, 474 MB | **0.9 s** | `unzip` 8.7 s, `7z` 6.1 s |
| 7z | **54 s** | `7z` 53 s | 254 MB | 255 MB | **1.8 s** | `7z` 3.0 s |
| tar.zst | **1.0 s** | `tar`, `zstd -T0` 1.0 s | 405 MB | 425 MB | **1.4 s** | `tar` 1.6 s |
| tar.xz | **38 s** | `tar`, `xz -T0` 39 s | 277 MB | 303 MB | **1.5 s** | `tar` 1.7 s |
| tar.gz | **1.7 s** | `tar` 32 s | 459 MB | 454 MB | **2.3 s** | `tar` 3.8 s |
| tar.bz2 | **9.8 s** | `tar` 99 s | 370 MB | 375 MB | **14 s** | `tar` 29 s |

Times include writing to the disk cache. The other tools run with their default options, zstd and xz with all threads.
`scripts/bench.py FOLDER` measures your own files.

## Command line

```sh
seabag x photos.zip                       # extract here, into one folder
seabag x backup.tar.zst -o /tmp --only backup/etc
seabag c photos.7z photos/ --encrypt --encrypt-names --split 100M
seabag c src.tar.zst src/ -x node_modules -x "*.tmp" -l high
seabag l photos.zip                       # list; --json for scripts
seabag a photos.zip new.jpg               # add; also delete, rename, mkdir
seabag t photos.zip                       # test
seabag hash photos.zip -a sha256 -a blake3
```

## How it works

Seabag stands on [7-Zip](https://www.7-zip.org) and [libarchive](https://www.libarchive.org) for the formats, and adds
what is around them: a sandbox, safe writing, parallel work, and the application. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
has the details, [SECURITY.md](SECURITY.md) what it protects against.

MIT license. 7-Zip and libarchive are used as installed by your distribution, under their own licenses.
