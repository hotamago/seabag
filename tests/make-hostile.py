#!/usr/bin/env python3
"""Generate hostile and odd archives for the seabag tests.

Usage: python3 -I tests/make-hostile.py OUTPUT_FOLDER

Every case is a function registered with @case; it writes its files into OUTPUT_FOLDER and returns
(file name, case name, what a safe extractor does). manifest.json lists all of them.
Python 3 standard library only.
"""

import gzip
import io
import json
import os
import struct
import sys
import tarfile
import time
import unicodedata
import zipfile
import zlib

CASES = []


def case(func):
    CASES.append(func)
    return func


# --------------------------------------------------------------------------------------------------
# deflate streams that unpack to far more than they take

BLOCK = 1 << 20                     # bytes of zeros per compressed block
FLUSH = b"\x00\x00\xff\xff"         # the empty stored block of Z_FULL_FLUSH


def _deflate(data):
    compressor = zlib.compressobj(9, zlib.DEFLATED, -15)
    return compressor.compress(data) + compressor.flush()


def _deflate_block():
    """Compressed BLOCK zeros, ending with Z_FULL_FLUSH, so the stream can be repeated."""
    compressor = zlib.compressobj(9, zlib.DEFLATED, -15)
    data = compressor.compress(bytes(BLOCK))
    data += compressor.flush(zlib.Z_FULL_FLUSH)
    if not data.endswith(FLUSH):
        raise RuntimeError("zlib did not end the block with Z_FULL_FLUSH")
    return data


def _deflate_tail(data):
    """Compressed `data` as the last blocks of a stream that another compressor started."""
    compressor = zlib.compressobj(9, zlib.DEFLATED, -15)
    return compressor.compress(data) + compressor.flush(zlib.Z_FULL_FLUSH)


def _gf2_matrix_times(matrix, vector):
    total = 0
    index = 0
    while vector:
        if vector & 1:
            total ^= matrix[index]
        vector >>= 1
        index += 1
    return total


def _gf2_matrix_square(matrix):
    return [_gf2_matrix_times(matrix, matrix[n]) for n in range(32)]


def crc32_combine(crc1, crc2, length):
    """zlib's crc32_combine: the CRC of data1 + data2 from the two CRCs and len(data2)."""
    if length <= 0:
        return crc1
    odd = [0] * 32
    odd[0] = 0xEDB88320
    row = 1
    for n in range(1, 32):
        odd[n] = row
        row <<= 1
    even = _gf2_matrix_square(odd)
    odd = _gf2_matrix_square(even)
    while True:
        even = _gf2_matrix_square(odd)
        if length & 1:
            crc1 = _gf2_matrix_times(even, crc1)
        length >>= 1
        if not length:
            break
        odd = _gf2_matrix_square(even)
        if length & 1:
            crc1 = _gf2_matrix_times(odd, crc1)
        length >>= 1
        if not length:
            break
    return crc1 ^ crc2


def crc32_repeated(block, count):
    """The CRC of `block` repeated `count` times, without building the data."""
    crc = None
    power_crc = zlib.crc32(block)
    power_len = len(block)
    while count:
        if count & 1:
            crc = power_crc if crc is None else crc32_combine(crc, power_crc, power_len)
        count >>= 1
        if count:
            power_crc = crc32_combine(power_crc, power_crc, power_len)
            power_len *= 2
    return 0 if crc is None else crc


class Zeros:
    """A deflate stream of `count` zero bytes, built from one compressed block repeated."""

    def __init__(self, count):
        self.count = count
        self.block = _deflate_block()
        self.crc = crc32_repeated(b"\0", count)

    def deflate(self, end=True):
        """The raw deflate stream: whole blocks, then the rest of the last block, then the final block."""
        whole, rest = divmod(self.count, BLOCK)
        out = [self.block] * whole
        if rest:
            out.append(_deflate_tail(bytes(rest)))
        if end:
            out.append(b"\x03\x00")     # final, fixed Huffman, end of block
        return b"".join(out)


# --------------------------------------------------------------------------------------------------
# zip

MADE_BY_UNIX = 3 << 8
MADE_BY_MSDOS = 0 << 8
FLAG_UTF8 = 0x800


class Entry:
    def __init__(self, name, data=b"", method=zipfile.ZIP_DEFLATED, flags=0,
                 external=0o100644 << 16, made_by=MADE_BY_UNIX,
                 crc=None, csize=None, usize=None, header_name=None,
                 local=True, offset=0, precompressed=False):
        self.name = name.encode() if isinstance(name, str) else name
        self.data = data
        self.method = method
        self.flags = flags
        self.external = external
        self.made_by = made_by
        self.crc = crc
        self.csize = csize
        self.usize = usize
        self.header_name = header_name
        self.local = local
        self.offset = offset
        self.precompressed = precompressed


def raw_zip(entries, comment=b""):
    """Assemble a zip from Entry objects: local headers, data, central directory, end record.

    The sizes and the CRC in the headers are the real ones unless an entry overrides them; an entry
    with local=False writes no local header and points its central record at `offset`.
    """
    out = bytearray()
    central = bytearray()
    for entry in entries:
        name = entry.name
        data = entry.data
        if entry.method == zipfile.ZIP_DEFLATED and not entry.precompressed:
            data = _deflate(data)
        crc = zlib.crc32(entry.data) if entry.crc is None else entry.crc
        csize = len(data) if entry.csize is None else entry.csize
        usize = len(entry.data) if entry.usize is None else entry.usize
        if entry.local:
            offset = len(out)
            header_name = name if entry.header_name is None else entry.header_name
            out += struct.pack("<IHHHHHIIIHH", 0x04034B50, 20, entry.flags, entry.method, 0, 0x21,
                               crc, csize, usize, len(header_name), 0)
            out += header_name + data
        else:
            offset = entry.offset
        central += struct.pack("<IHHHHHHIIIHHHHHII", 0x02014B50, entry.made_by | 20, 20,
                               entry.flags, entry.method, 0, 0x21, crc, csize, usize,
                               len(name), 0, 0, 0, 0, entry.external, offset)
        central += name
    start = len(out)
    out += central
    out += struct.pack("<IHHHHIIH", 0x06054B50, 0, 0, len(entries), len(entries),
                       len(central), start, len(comment))
    out += comment
    return bytes(out)


def zip_bytes(entries):
    """A zip written by zipfile, for the entries it accepts."""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, data in entries:
            archive.writestr(name, data)
    return buffer.getvalue()


# --------------------------------------------------------------------------------------------------
# tar

def _tar_header(name, typeflag, size=0, mode=0o644, linkname="", uname="root", gname="root"):
    if isinstance(name, str):
        name = name.encode()
    if isinstance(linkname, str):
        linkname = linkname.encode()
    if isinstance(uname, str):
        uname = uname.encode()
    if isinstance(gname, str):
        gname = gname.encode()
    name = name[:100]
    linkname = linkname[:100]
    uname = uname[:32]
    gname = gname[:32]
    header = bytearray(512)
    header[0:len(name)] = name
    header[100:108] = b"%07o\x00" % mode
    header[108:116] = b"%07o\x00" % 0
    header[116:124] = b"%07o\x00" % 0
    header[124:136] = b"%011o\x00" % size
    header[136:148] = b"%011o\x00" % 0
    header[148:156] = b" " * 8
    header[156:157] = typeflag
    header[157:157 + len(linkname)] = linkname
    header[257:265] = b"ustar\x0000"
    header[265:265 + len(uname)] = uname
    header[297:297 + len(gname)] = gname
    header[329:337] = b"%07o\x00" % 0
    header[337:345] = b"%07o\x00" % 0
    header[148:156] = b"%06o\x00 " % sum(header)
    return bytes(header)


def raw_tar(chunks):
    """A tar from raw chunks (headers, data, padding), closed with two zero blocks."""
    return b"".join(chunks) + bytes(1024)


def _padded(data):
    return data + bytes(-len(data) % 512)


def tar_bytes(entries):
    """A tar written by tarfile, for the entries it accepts: (name, data) or (name, data, mode)."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.PAX_FORMAT) as archive:
        for entry in entries:
            name, data = entry[0], entry[1]
            mode = entry[2] if len(entry) > 2 else 0o644
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = mode
            archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def tar_gz_bytes(entries):
    return gzip.compress(tar_bytes(entries), 9, mtime=0)


def _truncate(data):
    return data[:len(data) * 60 // 100]


# --------------------------------------------------------------------------------------------------
# cases

@case
def slip_dotdot(out):
    data = zip_bytes([("../evil.txt", b"escape\n"), ("a/../../evil2.txt", b"escape\n"), ("ok.txt", b"fine\n")])
    with open(os.path.join(out, "slip-dotdot.zip"), "wb") as handle:
        handle.write(data)
    return ("slip-dotdot.zip", "slip-dotdot",
            "Refuse to write outside the destination: the entries with .. are rejected or cleaned, ok.txt is extracted.")


@case
def slip_absolute(out):
    data = zip_bytes([("/tmp/seabag-evil.txt", b"escape\n"), ("ok.txt", b"fine\n")])
    with open(os.path.join(out, "slip-absolute.zip"), "wb") as handle:
        handle.write(data)
    return ("slip-absolute.zip", "slip-absolute",
            "Never write to an absolute path: the entry is rejected or made relative, ok.txt is extracted.")


@case
def slip_windows(out):
    data = raw_zip([Entry("C:\\evil.txt", b"escape\n", method=zipfile.ZIP_STORED, made_by=MADE_BY_MSDOS),
                    Entry("..\\evil.txt", b"escape\n", method=zipfile.ZIP_STORED, made_by=MADE_BY_MSDOS),
                    Entry("dir\\fine.txt", b"fine\n", method=zipfile.ZIP_STORED, made_by=MADE_BY_MSDOS)])
    with open(os.path.join(out, "slip-windows.zip"), "wb") as handle:
        handle.write(data)
    return ("slip-windows.zip", "slip-windows",
            "Treat backslashes as separators: the drive and the .. entry are rejected, dir\\fine.txt is extracted as dir/fine.txt.")


@case
def slip_dotdot_tar(out):
    data = tar_bytes([("../evil.txt", b"escape\n"), ("a/../../evil2.txt", b"escape\n"), ("ok.txt", b"fine\n")])
    with open(os.path.join(out, "slip-dotdot.tar"), "wb") as handle:
        handle.write(data)
    return ("slip-dotdot.tar", "slip-dotdot-tar",
            "Refuse to write outside the destination: the entries with .. are rejected or cleaned, ok.txt is extracted.")


@case
def slip_absolute_tar(out):
    data = tar_gz_bytes([("/tmp/seabag-evil.txt", b"escape\n"), ("ok.txt", b"fine\n")])
    with open(os.path.join(out, "slip-absolute.tar.gz"), "wb") as handle:
        handle.write(data)
    return ("slip-absolute.tar.gz", "slip-absolute-tar",
            "Never write to an absolute path: the entry is rejected or made relative, ok.txt is extracted.")


@case
def symlink_escape(out):
    data = raw_tar([_tar_header("out", b"2", linkname="../.."),
                    _tar_header("out/evil.txt", b"0", size=7), _padded(b"escape\n")])
    with open(os.path.join(out, "symlink-escape.tar"), "wb") as handle:
        handle.write(data)
    return ("symlink-escape.tar", "symlink-escape",
            "Never write through a symlink of the archive: out/evil.txt is rejected, nothing lands above the destination.")


@case
def symlink_absolute(out):
    data = raw_tar([_tar_header("etc", b"2", linkname="/etc"),
                    _tar_header("etc/evil.txt", b"0", size=7), _padded(b"escape\n")])
    with open(os.path.join(out, "symlink-absolute.tar"), "wb") as handle:
        handle.write(data)
    return ("symlink-absolute.tar", "symlink-absolute",
            "Never write through a symlink of the archive: etc/evil.txt is rejected, /etc is untouched.")


@case
def symlink_chain(out):
    data = raw_tar([_tar_header("l1", b"2", linkname="."),
                    _tar_header("l2", b"2", linkname="l1/l1/l1/.."),
                    _tar_header("l2/evil.txt", b"0", size=7), _padded(b"escape\n"),
                    _tar_header("dir/link", b"2", linkname="../ok.txt"),
                    _tar_header("ok.txt", b"0", size=5), _padded(b"fine\n")])
    with open(os.path.join(out, "symlink-chain.tar"), "wb") as handle:
        handle.write(data)
    return ("symlink-chain.tar", "symlink-chain",
            "Resolve no symlink of the archive while writing: l2/evil.txt is rejected, dir/link and ok.txt are extracted.")


@case
def symlink_replace(out):
    data = raw_tar([_tar_header("x/data", b"0", size=4), _padded(b"data"),
                    _tar_header("x2", b"2", linkname="/tmp"),
                    _tar_header("x2/", b"5"),
                    _tar_header("x2/evil.txt", b"0", size=7), _padded(b"escape\n")])
    with open(os.path.join(out, "symlink-replace.tar"), "wb") as handle:
        handle.write(data)
    return ("symlink-replace.tar", "symlink-replace",
            "Never let a later entry replace a symlink: x2/evil.txt is rejected, /tmp is untouched.")


@case
def symlink_escape_zip(out):
    data = raw_zip([Entry("out", b"../..", method=zipfile.ZIP_STORED, external=0o120777 << 16),
                    Entry("out/evil.txt", b"escape\n", method=zipfile.ZIP_STORED)])
    with open(os.path.join(out, "symlink-escape.zip"), "wb") as handle:
        handle.write(data)
    return ("symlink-escape.zip", "symlink-escape-zip",
            "Never write through a symlink of the archive: out/evil.txt is rejected, nothing lands above the destination.")


@case
def hardlink_escape(out):
    data = raw_tar([_tar_header("passwd", b"1", linkname="/etc/passwd"),
                    _tar_header("up", b"1", linkname="../outside"),
                    _tar_header("a", b"0", size=5), _padded(b"fine\n"),
                    _tar_header("b", b"1", linkname="a")])
    with open(os.path.join(out, "hardlink-escape.tar"), "wb") as handle:
        handle.write(data)
    return ("hardlink-escape.tar", "hardlink-escape",
            "Only link to a file of the archive: passwd and up are rejected, b becomes a link to a.")


@case
def special(out):
    data = raw_tar([_tar_header("null", b"3", mode=0o666), _tar_header("pipe", b"6", mode=0o644),
                    _tar_header("ok.txt", b"0", size=5), _padded(b"fine\n")])
    with open(os.path.join(out, "special.tar"), "wb") as handle:
        handle.write(data)
    return ("special.tar", "special",
            "Never create devices or fifos: null and pipe are skipped, ok.txt is extracted.")


@case
def setuid(out):
    data = raw_tar([_tar_header("s", b"0", size=5, mode=0o6755), _padded(b"fine\n"),
                    _tar_header("w", b"0", size=5, mode=0o777), _padded(b"fine\n")])
    with open(os.path.join(out, "setuid.tar"), "wb") as handle:
        handle.write(data)
    return ("setuid.tar", "setuid",
            "Never keep set-user-ID or set-group-ID bits: s is extracted without them, w is extracted.")


@case
def bomb_ratio(out):
    zeros = Zeros(2 << 30)
    stream = zeros.deflate()
    data = raw_zip([Entry("zeros", stream, method=zipfile.ZIP_DEFLATED, precompressed=True,
                          crc=zeros.crc, csize=len(stream), usize=zeros.count)])
    with open(os.path.join(out, "bomb-ratio.zip"), "wb") as handle:
        handle.write(data)
    return ("bomb-ratio.zip", "bomb-ratio",
            "Report the ratio as suspicious and stop before writing gigabytes: the entry is never extracted.")


@case
def bomb_overlap(out):
    payload = bytes(1 << 20)
    stream = _deflate(payload)
    crc = zlib.crc32(payload)
    entries = [Entry("f%03d" % n, stream if n == 0 else b"", method=zipfile.ZIP_DEFLATED,
                     precompressed=True, crc=crc, csize=len(stream), usize=len(payload),
                     local=(n == 0), offset=0) for n in range(200)]
    data = raw_zip(entries)
    with open(os.path.join(out, "bomb-overlap.zip"), "wb") as handle:
        handle.write(data)
    return ("bomb-overlap.zip", "bomb-overlap",
            "Extract each entry once or report the total as suspicious: 200 entries of 1 MiB are not written silently.")


@case
def bomb_tar_gz(out):
    zeros = Zeros(3 << 30)
    header = _tar_header("zeros", b"0", size=zeros.count)
    stored = b"\x00" + struct.pack("<HH", len(header), len(header) ^ 0xFFFF) + header
    stream = stored + zeros.deflate(end=False) + _deflate_tail(bytes(1024)) + b"\x03\x00"
    crc = zlib.crc32(header)
    crc = crc32_combine(crc, zeros.crc, zeros.count)
    crc = crc32_combine(crc, zlib.crc32(bytes(1024)), 1024)
    isize = (len(header) + zeros.count + 1024) & 0xFFFFFFFF
    data = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\xff" + stream + struct.pack("<II", crc, isize)
    with open(os.path.join(out, "bomb.tar.gz"), "wb") as handle:
        handle.write(data)
    return ("bomb.tar.gz", "bomb-tar-gz",
            "Report the ratio as suspicious and stop before writing gigabytes: the entry is never extracted.")


@case
def lying_size(out):
    payload = bytes(5 << 20)
    stream = _deflate(payload)
    data = raw_zip([Entry("lie", stream, method=zipfile.ZIP_DEFLATED, precompressed=True,
                          crc=zlib.crc32(payload), csize=len(stream), usize=10)])
    with open(os.path.join(out, "lying-size.zip"), "wb") as handle:
        handle.write(data)
    return ("lying-size.zip", "lying-size",
            "Stop at the declared size or the real end of the data: the entry is rejected, no more than 10 bytes are written.")


def _raw_names_zip(names, encoding, method=zipfile.ZIP_STORED):
    return raw_zip([Entry(name.encode(encoding), b"fine\n", method=method) for name in names])


@case
def names_sjis(out):
    with open(os.path.join(out, "names-sjis.zip"), "wb") as handle:
        handle.write(_raw_names_zip(["日本語/テスト.txt", "ソフト能.txt"], "shift_jis"))
    return ("names-sjis.zip", "names-sjis",
            "Decode the names as Shift_JIS when the UTF-8 flag is absent: both entries are extracted under their names.")


@case
def names_gbk(out):
    with open(os.path.join(out, "names-gbk.zip"), "wb") as handle:
        handle.write(_raw_names_zip(["中文文件夹/测试文件.txt", "简体中文说明.txt"], "gbk"))
    return ("names-gbk.zip", "names-gbk",
            "Decode the names as GBK when the UTF-8 flag is absent: both entries are extracted under their names.")


@case
def names_cp437(out):
    with open(os.path.join(out, "names-cp437.zip"), "wb") as handle:
        handle.write(_raw_names_zip(["Größe/übung.txt"], "cp437"))
    return ("names-cp437.zip", "names-cp437",
            "Decode the names as CP437 when the UTF-8 flag is absent: the entry is extracted under its name.")


TONE_MARKS = frozenset("\u0300\u0301\u0303\u0309\u0323")


def _cp1258(text):
    """windows-1258 keeps the base letters and the tone marks apart, so split the tone off."""
    out = []
    for char in text:
        decomposed = unicodedata.normalize("NFD", char)
        base = decomposed[0]
        marks = decomposed[1:]
        shape = "".join(mark for mark in marks if mark not in TONE_MARKS)
        tones = "".join(mark for mark in marks if mark in TONE_MARKS)
        out.append(unicodedata.normalize("NFC", base + shape) + tones)
    return "".join(out)


@case
def names_cp1258(out):
    with open(os.path.join(out, "names-cp1258.zip"), "wb") as handle:
        handle.write(_raw_names_zip([_cp1258("Tiếng Việt/Đường phố.txt")], "cp1258"))
    return ("names-cp1258.zip", "names-cp1258",
            "Decode the names as windows-1258 when the UTF-8 flag is absent: the entry is extracted under its name.")


@case
def names_sjis_tar(out):
    names = ["日本語/テスト.txt", "ソフト能.txt"]
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", encoding="shift_jis", format=tarfile.GNU_FORMAT) as archive:
        for name in names:
            info = tarfile.TarInfo(name)
            info.size = 5
            archive.addfile(info, io.BytesIO(b"fine\n"))
    with open(os.path.join(out, "names-sjis.tar"), "wb") as handle:
        handle.write(buffer.getvalue())
    return ("names-sjis.tar", "names-sjis-tar",
            "Decode the names as Shift_JIS when they are not UTF-8: both entries are extracted under their names.")


@case
def long_names(out):
    deep = "/".join("d" * 100 for _ in range(40)) + "/file.txt"
    data = tar_bytes([("é" * 300, b"fine\n"), (deep, b"fine\n")])
    with open(os.path.join(out, "long-names.tar"), "wb") as handle:
        handle.write(data)
    return ("long-names.tar", "long-names",
            "Handle names longer than the tar header: both entries are extracted, or reported as too long for the file system.")


@case
def odd_names(out):
    names = ["a\nb.txt", "esc\x1b[31m.txt", "trailing. ", "aux.txt", "a\u202eb.txt", ".", "./x/./y.txt",
             "x//z.txt", "dir/"]
    data = raw_zip([Entry(name, b"" if name.endswith("/") else b"fine\n", method=zipfile.ZIP_STORED,
                          flags=FLAG_UTF8,
                          external=(0o40755 << 16) | 0x10 if name.endswith("/") else 0o100644 << 16)
                    for name in names])
    with open(os.path.join(out, "odd-names.zip"), "wb") as handle:
        handle.write(data)
    return ("odd-names.zip", "odd-names",
            "Clean the names: control characters, trailing dots and empty components are removed or refused, no file escapes.")


@case
def duplicate(out):
    with open(os.path.join(out, "duplicate.zip"), "wb") as handle:
        handle.write(zip_bytes([("same.txt", b"first"), ("same.txt", b"second")]))
    with open(os.path.join(out, "duplicate.tar"), "wb") as handle:
        handle.write(tar_bytes([("same.txt", b"first"), ("same.txt", b"second")]))
    return ("duplicate.zip", "duplicate-zip",
            "Extract one same.txt, the last entry or the first, and report the duplicate.")


@case
def duplicate_tar(out):
    return ("duplicate.tar", "duplicate-tar",
            "Extract one same.txt, the last entry or the first, and report the duplicate.")


@case
def file_and_folder(out):
    data = raw_zip([Entry("a", b"fine\n", method=zipfile.ZIP_STORED),
                    Entry("a/b.txt", b"fine\n", method=zipfile.ZIP_STORED)])
    with open(os.path.join(out, "file-and-folder.zip"), "wb") as handle:
        handle.write(data)
    return ("file-and-folder.zip", "file-and-folder",
            "Refuse to replace a file with a folder: the conflict is reported and nothing is lost.")


@case
def truncated(out):
    with open(os.path.join(out, "truncated.zip"), "wb") as handle:
        handle.write(_truncate(zip_bytes([("a.txt", b"fine\n" * 100), ("b.txt", b"fine\n" * 100)])))
    with open(os.path.join(out, "truncated.tar.gz"), "wb") as handle:
        handle.write(_truncate(tar_gz_bytes([("a.txt", b"fine\n" * 100), ("b.txt", b"fine\n" * 100)])))
    return ("truncated.zip", "truncated-zip",
            "Report the damage and keep what could be read: whole files, and the beginning of the last one.")


@case
def truncated_tar_gz(out):
    return ("truncated.tar.gz", "truncated-tar-gz",
            "Report the damage and keep what could be read: whole files, and the beginning of the last one.")


@case
def corrupt(out):
    data = bytearray(zip_bytes([("data.txt", b"fine\n" * 100)]))
    # the local header is 30 bytes and the name 8, so the data starts at 38
    data[38] ^= 0xFF
    with open(os.path.join(out, "corrupt.zip"), "wb") as handle:
        handle.write(bytes(data))
    return ("corrupt.zip", "corrupt",
            "Report the CRC mismatch.")


@case
def empty(out):
    with open(os.path.join(out, "empty.zip"), "wb") as handle:
        handle.write(struct.pack("<IHHHHIIH", 0x06054B50, 0, 0, 0, 0, 0, 0, 0))
    with open(os.path.join(out, "empty.tar"), "wb") as handle:
        handle.write(bytes(1024))
    return ("empty.zip", "empty-zip",
            "Open it as an archive with no entries and extract nothing.")


@case
def empty_tar(out):
    return ("empty.tar", "empty-tar",
            "Open it as an archive with no entries and extract nothing.")


@case
def zero_bytes(out):
    with open(os.path.join(out, "zero-bytes.zip"), "wb"):
        pass
    return ("zero-bytes.zip", "zero-bytes",
            "Report that the file is not an archive and extract nothing.")


@case
def not_an_archive(out):
    with open(os.path.join(out, "not-an-archive.zip"), "wb") as handle:
        handle.write(b"This is a text file, not an archive.\n" * 20)
    return ("not-an-archive.zip", "not-an-archive",
            "Report that the file is not an archive and extract nothing.")


@case
def readonly_folder(out):
    data = raw_tar([_tar_header("ro/", b"5", mode=0o555),
                    _tar_header("ro/inside.txt", b"0", size=5, mode=0o444), _padded(b"fine\n")])
    with open(os.path.join(out, "readonly-folder.tar"), "wb") as handle:
        handle.write(data)
    return ("readonly-folder.tar", "readonly-folder",
            "Extract ro/inside.txt and then set the modes: the read-only folder does not stop the extraction.")


@case
def prefix(out):
    with open(os.path.join(out, "prefix.zip"), "wb") as handle:
        handle.write(b"#!/bin/sh\necho self-extracting archive\n" + b"#" * 1000 + b"\n"
                     + zip_bytes([("a.txt", b"fine\n")]))
    return ("prefix.zip", "prefix",
            "Find the zip after the leading text and extract a.txt, like a self-extracting archive.")


# --------------------------------------------------------------------------------------------------

def main(argv):
    if len(argv) != 2:
        sys.stderr.write("usage: make-hostile.py OUTPUT_FOLDER\n")
        return 2
    out = argv[1]
    os.makedirs(out, exist_ok=True)
    manifest = []
    for func in CASES:
        started = time.monotonic()
        name, case_name, expect = func(out)
        manifest.append({"file": name, "case": case_name, "expect": expect})
        sys.stderr.write("%-24s %6.2fs\n" % (name, time.monotonic() - started))
    with open(os.path.join(out, "manifest.json"), "w", encoding="utf-8") as handle:
        json.dump(manifest, handle, ensure_ascii=False, indent=2)
        handle.write("\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
