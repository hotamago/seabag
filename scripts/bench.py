#!/usr/bin/env python3
"""Compare the speed of Seabag with the original tools, in both directions.

    scripts/bench.py FOLDER [--runs 3] [--seabag target/release/seabag] [--work DIR] [--only zip,tar.zst]

FOLDER is what gets compressed. Everything is written below a new folder in --work (default: next to FOLDER) and removed
at the end. Each number is the median of the runs, with the files in the page cache; the disk is flushed between runs.
"""

import argparse
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# format: (seabag options, [(tool, create, extract)]); {a} archive, {s} name of the folder that is compressed.
CASES = {
    "zip": ([], [
        ("zip / unzip", "zip -q -r {a} {s}", "unzip -q {a}"),
        ("7z", "7z a -bso0 -bsp0 {a} {s}", "7z x -bso0 -bsp0 {a}"),
    ]),
    "7z": ([], [("7z", "7z a -bso0 -bsp0 {a} {s}", "7z x -bso0 -bsp0 {a}")]),
    "tar.zst": ([], [("tar + zstd -T0", "tar -I 'zstd -T0' -cf {a} {s}", "tar -xf {a}")]),
    "tar.xz": ([], [("tar + xz -T0", "tar -I 'xz -T0' -cf {a} {s}", "tar -xf {a}")]),
    "tar.gz": ([], [("tar + gzip", "tar -czf {a} {s}", "tar -xf {a}")]),
    "tar.bz2": ([], [("tar + bzip2", "tar -cjf {a} {s}", "tar -xf {a}")]),
}


def run(command, folder):
    os.sync()
    start = time.monotonic()
    subprocess.run(command, shell=isinstance(command, str), cwd=folder, check=True, stdout=subprocess.DEVNULL)
    return time.monotonic() - start


def measure(runs, command, folder, prepare):
    times = []
    for _ in range(runs):
        prepare()
        times.append(run(command, folder))
    return statistics.median(times)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("folder")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--seabag", default=os.path.join(ROOT, "target/release/seabag"))
    parser.add_argument("--work")
    parser.add_argument("--only", help="formats, separated by commas")
    options = parser.parse_args()

    source = os.path.realpath(options.folder)
    seabag = os.path.realpath(options.seabag)
    base, name = os.path.split(source)
    cases = {key: CASES[key] for key in (options.only.split(",") if options.only else CASES)}
    size = sum(os.lstat(os.path.join(at, file)).st_size for at, _, files in os.walk(source) for file in files)
    count = sum(len(files) for _, _, files in os.walk(source))
    print(f"{count} files, {size / 1e6:.0f} MB, {os.cpu_count()} threads, median of {options.runs}\n")
    print("| Format | Tool | Compress | Size | Extract |")
    print("|---|---|--:|--:|--:|")

    with tempfile.TemporaryDirectory(prefix="seabag-bench-", dir=options.work or base) as work:
        out = os.path.join(work, "out")

        def clean():
            shutil.rmtree(out, ignore_errors=True)
            os.mkdir(out)

        for format, (extra, tools) in cases.items():
            rows = [("**Seabag**", [seabag, "-q", "create", "{a}", name, *extra], [seabag, "-q", "extract", "{a}"])]
            rows += tools
            for index, (tool, create, extract) in enumerate(rows):
                archive = os.path.join(work, f"{index}.{format}")

                def fill(command):
                    if isinstance(command, str):
                        return command.format(a=archive, s=name)
                    return [part.replace("{a}", archive) for part in command]

                def remove():
                    if os.path.exists(archive):
                        os.remove(archive)

                packing = measure(options.runs, fill(create), base, remove)
                packed = os.path.getsize(archive)
                unpacking = measure(options.runs, fill(extract), out, clean)
                clean()
                remove()
                print(f"| {format} | {tool} | {packing:.2f} s | {packed / 1e6:.1f} MB | {unpacking:.2f} s |")
                sys.stdout.flush()


if __name__ == "__main__":
    main()
