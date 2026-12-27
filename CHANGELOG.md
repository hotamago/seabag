# Changelog

All notable changes to Seabag are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the version numbers follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-27

First version.

### Added

- Extract zip, 7z, rar, tar with any compression, iso, cab, deb, rpm and dozens more formats, into the folder of the archive with one click.
- Create zip, 7z, tar.zst, tar.xz, tar.gz, tar.bz2, tar.lz4 and tar archives, with compression levels, AES-256 passwords, encrypted file names and volumes.
- Change archives in place: add, delete and rename files.
- Compute checksums and test archives.
- A sandboxed worker process, safe against path traversal, links and decompression bombs.
- Detect file names in old encodings.
