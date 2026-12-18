#!/usr/bin/env python3
"""Exercise independent auto-hide state through real virtual pointer motion."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import time

sys.dont_write_bytecode = True
from gridlines import read_png
from ui_lab import ROOT, open_lab, pointer_command
from ui_smoke import INK, rgb_count


def smoke(lab):
    width, height = lab.size
    names = ("HEADLESS-1", "HEADLESS-2")
    expected = dict(zip(names, ((0, 0, width, height), (width, 0, width, height))))

    def outputs_ready():
        raw = lab.run("swaymsg", "-t", "get_outputs", capture_output=True, text=True)
        return {out["name"]: tuple(out["rect"][k] for k in ("x", "y", "width", "height"))
                for out in json.loads(raw.stdout) if out["active"]} == expected

    lab.wait("two side-by-side active Wayland outputs", outputs_ready)
    fifo = lab.directory / "pointer.pipe"

    def move(x, y):
        pointer_command(fifo, ("abs", str(x), str(y)))

    def verify(label, wanted, x=None):
        next_motion = 0.0
        jitter = 0

        def check():
            nonlocal next_motion, jitter
            # Initial IPC may precede the first layer commit. Reissue real motion
            # within the same edge without resetting an already running dwell.
            now = time.monotonic()
            if x is not None and now >= next_motion:
                move(x + jitter, height - 1)
                jitter ^= 1
                next_motion = now + 0.15
            actual = []
            for name in names:
                path = lab.directory / f"{label}-{name}.png"
                lab.run("grim", "-o", name, path)
                rows = read_png(path)
                actual.append(rgb_count(rows[height - 35:height - 4], INK) > 30)
            return tuple(actual) == wanted

        lab.wait(label, check)

    move(width // 2, 40)
    verify("01-both-hidden", (False, False))
    verify("02-left-only", (True, False), width // 2)
    verify("03-right-only", (False, True), width + width // 2)
    move(width + width // 2, 40)
    verify("04-both-hidden-again", (False, False))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=ROOT / "target")
    parser.add_argument("--artifacts", type=Path, required=True)
    args = parser.parse_args()
    debug = args.target_dir.resolve() / "debug"
    with open_lab(debug / "start-menu", size=(720, 540), bar={"autohide": True},
                  pointer=debug / "examples/vpointer", keyboard=debug / "examples/vkeyboard",
                  tray_count=0, artifacts=args.artifacts.resolve(), two_outputs=True) as lab:
        smoke(lab)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.SubprocessError) as err:
        sys.exit(f"two-output smoke: {err}")
