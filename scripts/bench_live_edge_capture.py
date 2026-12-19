"""Composable Wayland screen and first-search-glyph observers."""
import subprocess
import time

import bench_github as bench
import bench_input
from gridlines import decode_png, read_png
from ui_lab import pointer_command


def move(lab, x, y):
    pointer_command(lab.directory / "pointer.pipe", ("abs", str(x), str(y)))


def wait_frame(lab, region, expected, *, timeout=4, evidence=None):
    misses = []
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        start = bench.monotonic()
        raw = subprocess.run(("grim", "-g", region, "-"), env=lab.env, check=True,
                             capture_output=True, timeout=4).stdout
        end = bench.monotonic()
        rows = decode_png(raw)
        decoded = bench.monotonic()
        if expected(rows):
            if evidence is not None:
                evidence.append(raw)
            return {"capture_begin_ns": start, "capture_end_ns": end, "decoded_ns": decoded,
                    "last_absent_capture": misses[-1] if misses else None,
                    "attempts": len(misses) + 1}
        misses.append([start, end])
    raise RuntimeError(f"expected frame not observed in {region}; {len(misses)} captures")


def capture(lab, name, region):
    path = lab.directory / f"{name}.png"
    lab.capture(path, region)
    return read_png(path)


def text_samples_match(samples, wanted, rejected):
    """Learn stable RGB differences against each negative, omitting blinking pixels."""
    normalized = {tag: [tuple(px[:3] for row in frame for px in row) for frame in frames]
                  for tag, frames in samples.items()}
    positive = normalized[wanted]
    masks = []
    for tag in rejected:
        negative = normalized[tag]
        mask = [(i, color) for i, color in enumerate(positive[0])
                if all(frame[i] == color for frame in positive[1:])
                and all(frame[i] != color for frame in negative)]
        if len(mask) < 12:
            raise RuntimeError(f"search-field calibration cannot distinguish {wanted!r} from {tag!r}")
        masks.append(mask)

    def matches(rows):
        fmt = tuple(px[:3] for row in rows for px in row)
        return len(fmt) == len(positive[0]) and all(
            10 * sum(fmt[i] == rgb for i, rgb in mask) >= 9 * len(mask) for mask in masks)

    if any(matches(frame) != (tag == wanted) for tag, frames in samples.items() for frame in frames):
        raise RuntimeError(f"search-field calibration yielded a false match for {wanted!r}")
    return matches


def calibrate_text(lab, region):
    # Fixed crop of the Classic preset label, not the caret or result count.
    # Calibration is untimed. Capture multiple phases of the caret blink.
    samples = {}
    for q in ("", "r", "t", "telegrm", "telegram"):
        if q:
            bench_input.key(lab, text=q)
        time.sleep(.17)
        frames = []
        for i in range(3):
            frames.append(capture(lab, f"field-{q or 'empty'}-{i}", region))
            if i < 2:
                time.sleep(.28)
        samples[q] = frames
        if q:
            bench_input.key(lab, keys=["Escape"])
            time.sleep(.14)
    # Naively matching only Telegram's green icon could accept a typo.
    return (text_samples_match(samples, "t", ("", "r", "telegrm", "telegram")),
            text_samples_match(samples, "telegram", ("", "r", "t", "telegrm")))
