# Security

## Report a problem

Please report vulnerabilities privately through
[GitHub Security Advisories](https://github.com/hotamago/seabag/security/advisories/new), not in a public issue.

Only the latest version gets fixes.

## What Seabag protects against

Archives come from strangers. Seabag treats their content, their names and their structure as hostile:

- **Files outside of the folder**: absolute paths, `..`, links that point outside, and writing through a link of the same
  archive. Names are cleaned, and the kernel refuses to leave the folder (`openat2` with `RESOLVE_BENEATH`).
- **Decompression bombs**: an implausible ratio brings up a question before anything is written, an entry cannot grow
  beyond the size it declares, and the free space is checked.
- **Bugs in the parsers**: 7-Zip and libarchive run in a separate process that can only read the archive and write to the
  destination folder, without network and without the right to start programs (Landlock, seccomp).
- **Surprises**: no device files, no set-user-ID bits, no control characters in the terminal, and existing files are only
  replaced after a question.
- **Passwords** travel through a pipe, never through arguments or the environment, and are not stored.

What remains: a parser that was taken over could replace files below the destination folder. Extracting into an empty
folder avoids that. On a kernel without Landlock the worker runs without its file limits.
