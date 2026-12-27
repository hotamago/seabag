# Architecture

## Processes

```
GNOME Files ──(libseabag-nautilus.so)──> seabag-gui ──┐  JSON lines   ┌─ seabag --worker ─ 7z.so, libarchive
                                         seabag (CLI) ┴──────────────>│  Landlock + seccomp
```

The parsers for archive formats are large C and C++ libraries that read files from strangers. They run in a
separate process, `seabag --worker`, one process for one job:

- a crash in a parser is an error message, not a lost window;
- the worker can only read the archive (and the files whose names make them its other parts) and write below the
  destination folder (Landlock), has no network and cannot start programs (seccomp);
- cancelling is reliable, pausing is `SIGSTOP`, and memory goes back to the system when the job ends.

The application writes one `Job` to the standard input of the worker and reads `Event`s from its standard output.
`crates/seabag-engine/src/proto.rs` defines both. `client.rs` starts a worker and offers it as an iterator of events. It
does not trust the worker: a line that makes no sense ends it, and when a worker dies the only folder that is cleaned up
is one that can be its staging folder.

What the sandbox does not stop: a parser that was taken over can still replace files below the destination folder. The
rules below are followed by the worker itself; the kernel only enforces the folder.

## Reading

`open.rs` looks at the content, not at the name, and picks one of two backends:

| Backend | Formats | Why |
|---|---|---|
| `sevenzip/` | zip, 7z, rar, cab, iso, wim, dmg, rpm, deb, vhd, squashfs, ... and single files in gz, bz2, xz, zst | Random access to the entries, encryption, volumes, the widest format support there is |
| `stream/` | tar with any compression, cpio, and what 7-Zip does not know (lz4, lzip, lha, warc) | One pass from start to end; libarchive knows every tar dialect |

`sevenzip/` calls `7z.so` from the distribution package `7zip` through its COM-like interface, in process, without
starting `7z`. RAR decompression needs `Rar.so` from `7zip-rar`; without it libarchive reads what it can.

`stream/` decompresses in one thread and reads the tar in another. xz and bzip2 go through the multi-threaded decoders of
7-Zip.

A tar without a valid header at its start (an empty one, or a disk image that begins with zeros) is only taken for a tar
when its name says so.

## Extracting

1. **Open and check.** Entry names are decoded and cleaned (`names.rs`). Totals are compared with the free space; an
   implausible ratio is reported as `Suspicious`. The password is tried on one small entry before anything is written.
2. **Write into a staging folder** `.seabag-XXXXXXXX` inside the destination (`sink.rs`), readable by the user only.
   Files are opened with `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`. Links are created last, so no entry can be
   written through a link of the same archive. Device files are never created, set-user-ID bits never kept, and folders
   always stay writable for their owner. An entry never gets more bytes than the archive declares. Paths longer than
   the system allows are shortened in the middle.
3. **Move into place** (`commit.rs`) with `renameat2(RENAME_NOREPLACE)`. A cancelled or failed job leaves nothing
   behind. A damaged archive keeps what could be read and ends with warnings.

Zip archives and 7z archives with several blocks are extracted by several threads, each with its own `IInArchive`.
Small files of all other archives are written by a pool of threads, because creating files is the slow part there.

## Creating

| Format | Written by |
|---|---|
| zip, ordinary | `zip.rs`: the container is ours, zlib-rs compresses, large files in blocks on all cores |
| zip with a password, another method or the maximum level; 7z | `7z.so` |
| tar | libarchive, compressed by `gzip.rs`, `bzip2.rs` (both in blocks on all cores) or its own xz, zstd and lz4 filters |

7-Zip compresses each file of a zip with one thread and its deflate encoder is slow; that is the only reason for
`zip.rs`. Everything goes into a hidden file next to the output which is renamed at the end. `output.rs` cuts any format
into `.001`, `.002`, ... and removes parts that are left over from an older, longer archive.

## Editing

zip and 7z are changed by `IOutArchive::UpdateItems`, which copies untouched entries without compressing them again. tar
in all its forms is streamed through a reader and a writer. The original is replaced at the very end.

## Application

One process for all windows (`app.rs`). Work that was started from GNOME Files has no window: when it takes longer than a
moment, `progress.rs` shows one, and at the end the result is selected in Files (`flows.rs`). `job.rs` runs a job and asks
the questions of the worker in dialogs. `tree.rs` turns the flat list of entries into folders.

The menu items (`crates/seabag-nautilus`) only start `seabag-gui` with arguments; no archive is ever read inside Files.

## Tests

| Where | What |
|---|---|
| `crates/seabag/tests/roundtrip.rs`, `edit.rs`, `cli.rs` | Every format and option through the command line |
| `crates/seabag/tests/compare.rs` | The same result as unzip, 7z, tar and others, in both directions |
| `crates/seabag/tests/hostile.rs`, `tests/make-hostile.py` | Archives made to escape, to follow links, to fill the disk, and damaged ones |
| `tests/gui/run` | The application and the Files extension in an invisible GNOME session, with real key presses |
| `scripts/bench.py` | Speed and size next to the original tools |
