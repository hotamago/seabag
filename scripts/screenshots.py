#!/usr/bin/env -S python3 -B
"""Take the pictures in docs/images in an invisible GNOME session: light and dark side by side.

    scripts/screenshots.py            needs cargo build --release, GNOME Shell and ImageMagick
"""

import random
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests/gui"))
from session import Session  # noqa: E402


def files(s):
    folder = s.dir / "home/Downloads/Holiday"
    data = random.Random(3)
    for name in ("Documents/itinerary.pdf", "Music/song.mp3", "Videos/boat.mp4", "budget.xlsx", "notes.txt",
                 *(f"IMG_{number}.jpg" for number in range(4101, 4124))):
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data.randbytes(data.randint(80_000, 1_400_000)))
    return folder


def take(dark, out):
    with Session(build="release", dark=dark, settings="extract-on-open=false") as s:
        folder = files(s)
        archive = folder.with_suffix(".7z")
        s.cli("create", archive, *sorted(folder.iterdir()))
        s.gui("--open", archive)
        s.wait_window(archive.name)
        time.sleep(0.7)
        s.click(200, 248)
        s.press("Shift_L", "Down")
        s.press("Shift_L", "Down")
        s.picture(out / f"browser-{dark}.png")
        s.press("Control_L", "q")
        time.sleep(0.5)
        s.gui("--compress", folder)
        s.wait_window("Compress")
        time.sleep(0.5)
        s.picture(out / f"compress-{dark}.png")


def main():
    out = ROOT / "target/screenshots"
    out.mkdir(parents=True, exist_ok=True)
    for dark in (False, True):
        take(dark, out)
    for name in ("browser", "compress"):
        subprocess.run(["magick", out / f"{name}-False.png", out / f"{name}-True.png", "-bordercolor", "none", "-border",
                        "12", "+append", "-strip", ROOT / f"docs/images/{name}.png"], check=True)


if __name__ == "__main__":
    main()
