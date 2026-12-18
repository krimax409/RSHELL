#!/usr/bin/env python3
"""Exercise the RSHELL binary in private Wayland and D-Bus sessions."""

import argparse
from pathlib import Path
import subprocess
import sys

sys.dont_write_bytecode = True
from gridlines import read_png
from ui_lab import ROOT, open_lab

GREEN = (8, 245, 130)
INK = (236, 235, 230)


def rgb_count(rows, color, tolerance=12):
    r, g, b = color
    return sum(abs(px[0] - r) <= tolerance and abs(px[1] - g) <= tolerance and
               abs(px[2] - b) <= tolerance for row in rows for px in row)


def smoke(lab, *, autohide=False, test_controls=False, tray_count=0):
    width, height = lab.size

    def picture(label, region):
        output = lab.directory / f"{label}.png"
        lab.capture(output, region)
        return read_png(output)

    def verify(label, predicate, region):
        lab.wait(label, lambda: predicate(picture(label, region)))

    # Avoid the cursor, clock and physical strip at the very bottom.
    bar = f"0,{height - 35} 240x31"
    ink = lambda rows: rgb_count(rows, INK) > 30
    if autohide:
        verify("bar-hidden", lambda rows: not ink(rows), bar)
        lab.run("ui-lab", "ptr", "abs", str(width // 2), str(height - 1))
    verify("bar", ink, bar)
    if autohide:
        lab.run("ui-lab", "ptr", "abs", "20", "20")
        verify("bar-returned-to-edge", lambda rows: not ink(rows), bar)

    if tray_count:
        lab.wait("synthetic tray items", lambda: f"tray: {tray_count} item(s)" in lab.run(
            "ui-lab", "menu", "tray-dump", capture_output=True, text=True).stdout)

    menu = f"{width // 4},35 {width // 2}x{height - 105}"
    dossier = f"{width // 2},75 {width * 3 // 8}x{height - 135}"
    lab.capture(lab.directory / "desktop.png")
    blank = picture("closed", menu)

    def visible(rows):
        return rgb_count(rows, INK) > rgb_count(blank, INK) + 60

    lab.run(lab.binary, "show")
    verify("shown", visible, menu)
    lab.capture(lab.directory / "home.png")
    # Keep the virtual keyboard connected until the frame is inspected.
    keyboard = subprocess.Popen(
        ["wtype", "-s", "150", "telegram", "-s", "10000"], env=lab.env)
    try:
        verify("search-crop", lambda rows: rgb_count(rows, GREEN) > 60, dossier)
        lab.capture(lab.directory / "search.png")
        if test_controls:
            # Exercise the same shell commands used by an agent or developer.
            lab.run("ui-lab", "status")
            lab.run("ui-lab", "key", "Escape")
            verify("search-cleared", lambda rows: rgb_count(rows, GREEN) < 60, dossier)
            lab.run("ui-lab", "type", "telegram")
            verify("search-restored", lambda rows: rgb_count(rows, GREEN) > 60, dossier)
            lab.run("ui-lab", "shot", lab.directory / "controls.png")
    finally:
        if keyboard.poll() is None:
            keyboard.terminate()
            keyboard.wait(timeout=3)
    lab.run(lab.binary, "hide")
    verify("hidden", lambda rows: rows == blank, menu)
    lab.run(lab.binary, "toggle")
    verify("toggled", visible, menu)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/debug/start-menu")
    args = parser.parse_args()
    try:
        with open_lab(args.bin.resolve()) as lab:
            smoke(lab)
    except (OSError, RuntimeError, subprocess.SubprocessError, AssertionError) as err:
        print(f"headless smoke: {err}", file=sys.stderr)
        return 1
    print("headless smoke passed: bar, show, keyboard search, hide, toggle, quit")
    return 0


if __name__ == "__main__":
    sys.exit(main())
