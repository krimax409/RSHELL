#!/usr/bin/env python3
"""Held-fixture exact RGB A/B and ordinary/after-focus launcher QA (not early route)."""
import argparse
import hashlib
import json
import os
import re
import subprocess
from pathlib import Path
from types import SimpleNamespace

import bench_github as bench
import bench_input
from bench_classic_parity import H, W, calibration, green, observed
from gridlines import decode_png
from ui_classic_center_secondary import PRESENT, DISCARDED, MENU_CLOCK, menu_frames, check
from ui_classic_center_smoke import installed_cli
from ui_classic_center_gallery import capture

GALLERY = {
    "System": "01-system", "Tasks": "02-tasks", "Audio": "03-audio",
    "Media": "04-media", "Power": "05-power",
}


def rgb_rows(path):
    return [bytes(c for pixel in row for c in pixel[:3]) for row in decode_png(path.read_bytes())]


def compare_rows(left, right, dimensions):
    width, height = dimensions
    check(all(len(rows) == height and all(len(row) == width * 3 for row in rows)
              for rows in (left, right)), f"Unexpected cropped frame geometry: expected {width}x{height}")
    n = sum(l[i:i+3] != r[i:i+3] for l, r in zip(left, right) for i in range(0, width*3, 3))
    return {"size_px": [width, height], "different_rgb_pixels": n,
            "stock_rgb_sha256": hashlib.sha256(b"".join(left)).hexdigest(),
            "candidate_rgb_sha256": hashlib.sha256(b"".join(right)).hexdigest()}


def typed_present(ui, mark, generation, request_ns):
    data = ui.read(mark).rpartition("\n")[0]
    gone = set(map(int, DISCARDED.findall(data)))
    clock = {(int(g), int(t)) for g, t in MENU_CLOCK.findall(data)}
    frames = menu_frames(data)
    for seq, ts in ((int(s), int(t)) for s,t in PRESENT.findall(data)):
        f = frames.get(seq)
        if f and f.generation == generation and f.nonempty and f.caret and (generation, ts) in clock:
            check(f.output == ui.out_name and seq not in gone and request_ns <= f.stamp <= ts,
                  "first-symbol frame not scoped to the expected presented menu")
            return ts


def launcher(lab, cli, ui, step):
    step("launcher-calibration-open")
    mark = ui.mark()
    lab.run(cli, "show", "--classic-lab")
    generation, _ = ui.focus(mark)
    ui.wait_present(mark, generation)
    step("launcher-calibration-glyphs")
    first, full = calibration(lab, ui.field)
    ui.exit_menu()
    results = []
    used_generations = {generation}
    for attempt, path in enumerate(("START", "F10", "START", "F10"), 1):
        prefix = f"launcher-{path.lower()}-{attempt}"
        step(prefix+"-request")
        mark = ui.mark()
        fired = ui.f10_count()
        if path == "START":
            ui.move(W//2, H-1)
            ui.click(*ui.button("start"))
        else:
            ui.key("F10")
        step(prefix+"-focus")
        generation, focus_ns = ui.focus(mark, tight=True)
        step(prefix+"-key")
        requested = bench.monotonic()
        bench_input.key(lab, text="t")  # sole symbol, before any frame/capture wait
        check(generation not in used_generations, "launcher did not reopen with a fresh generation")
        used_generations.add(generation)
        step(prefix+"-first-present")
        first_frame, presented, _ = ui.wait_present(mark, generation)
        check(ui.f10_count() == fired + (path == "F10"), "wrong entrypoint or duplicate F10")
        step(prefix+"-first-glyph")
        observed(lab, ui.field, first, timeout=1.5)
        step(prefix+"-glyph-present")
        symbol_presented = ui.wait("presented nonempty frame for the actual key request",
                                   lambda: typed_present(ui, mark, generation, requested))
        step(prefix+"-query")
        bench_input.key(lab, text="elegram")
        observed(lab, ui.field, full, timeout=1.5)
        observed(lab, ui.result, green, timeout=1.5)
        results.append({"path": path, "fresh_generation": True, "focus": True, "first_symbol": True,
                        "correct_query_result": True, "request_before_first_present": requested < presented,
                        "first_present_nonempty": first_frame.nonempty,
                        "focus_to_key_request_ms": (requested - focus_ns)/1e6,
                        "first_symbol_present_ms_from_request": (symbol_presented-requested)/1e6})
        step(prefix+"-close")
        ui.exit_menu()
    return results


STAGE = re.compile(
    r"preflight|ready|complete|lab-open|lab-ready|mpris-ready|f10-bind|daemon-ipc|"
    r"center-(?:open|placement|close|quit|(?:initial|reopen|reopen-quit)-(?:bar-hitbox|center-focus-present|close))|"
    r"system-(?:initial-present|baseline|sample-[1-6]|present-[1-6])|"
    r"tasks-(?:baseline|baseline-present|next-sample|next-present)|"
    r"(?:tasks|audio|media|power)-tab-(?:hit|present)|"
    r"(?:audio|media)-fixture-ready|power-(?:choose-hit|confirm-hit|cancel)|"
    r"0[1-6]-(?:system|tasks|audio|media|power|power-confirm)-snapshot-(?:present|grim|verified)|"
    r"launcher-calibration-(?:open|glyphs)|"
    r"launcher-(?:start|f10)-[1-4]-(?:request|focus|key|first-present|first-glyph|glyph-present|query|close)|"
    r"rgb-(?:system|tasks|audio|media|power)|arm-complete"
)


def failure_code(exc):
    if isinstance(exc, (TimeoutError, subprocess.TimeoutExpired)):
        return "timeout"
    if isinstance(exc, subprocess.CalledProcessError):
        return "fixture-command-failed"
    if isinstance(exc, (AssertionError, ValueError)):
        return "invalid-evidence"
    if isinstance(exc, OSError):
        return "io-failure"
    if isinstance(exc, RuntimeError):
        detail = str(exc)
        if detail.startswith("timed out waiting for "):
            return "timeout"
        if detail.endswith(": missed exact fixture sample ordinal"):
            return "fixture-ordinal-missed"
        if detail.endswith(": capture raced a new frame/sample"):
            return "capture-raced-new-frame"
        return "missing-or-invalid-receipt"
    return "unexpected-test-error"


class Receipts:
    def __init__(self, path):
        self.path = path
        self.last = ("-", "-", "preflight")
        # No overwrite: workflow must provide a fresh public receipts path.
        with path.open("x"):
            pass

    def write(self, scale, role, stage, error=None):
        if scale not in ("-", "1.0", "1.25") or role not in ("-", "stock", "candidate", "pair") or not STAGE.fullmatch(stage):
            raise ValueError("unapproved receipt labels")
        row = dict(scale=scale, role=role, stage=stage, state="failed" if error else "reached")
        if error is not None:
            row["failure_code"] = failure_code(error)
        line = json.dumps(row, separators=(",", ":"))
        with self.path.open("a", encoding="utf-8") as file:
            file.write(line + "\n")
            file.flush()
            os.fsync(file.fileno())
        self.last = (scale, role, stage)
        print("raster-visual " + line, flush=True)

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("stock", "candidate", "pointer", "keyboard", "mpris-peer", "out"):
        parser.add_argument("--"+name, type=Path, required=True)
    parser.add_argument("--receipts", type=Path, required=True)
    args = parser.parse_args()
    bench.hosted_only()
    r = Receipts(args.receipts)
    r.write("-", "-", "preflight")
    try:
        return run(args, r)
    except Exception as exc:
        r.write(*r.last, error=exc)
        raise


def run(args, r):
    packages = {"stock": args.stock, "candidate": args.candidate}
    for path in packages.values():
        installed_cli(path)
    check(args.stock.resolve() != args.candidate.resolve() and
          not args.stock.samefile(args.candidate), "Use two different installed aliases")
    binaries = {role: hashlib.sha256(path.read_bytes()).hexdigest() for role, path in packages.items()}
    check(binaries["stock"] != binaries["candidate"], "A/B aliases resolve to identical binary bytes")
    # Keep raw private logs and calibration images in subdirectories; publish
    # only explicitly selected Gallery PNGs and the sanitized result JSON.
    args.out.mkdir(exist_ok=False, parents=True)
    summary = {"policy": "exact RGB; separate after-focus first-symbol smoke, no early routing claim",
               "elf_sha256": binaries, "scale_results": {}}
    for scale, order in ((1.0, ("stock", "candidate")), (1.25, ("candidate", "stock"))):
        root = args.out / str(scale)
        this = summary["scale_results"][str(scale)] = {"order": order, "launcher": {}}
        for role in order:
            def step(label):
                r.write(str(scale), role, label)
            def record(lab, cli, ui):
                this["launcher"][role] = launcher(lab, cli, ui, step)
                ui.move(W//2,H-1)
                ui.show_center(lambda sub: step("center-reopen-quit-"+sub))
                step("center-quit")
                lab.shutdown()  # quit the actual installed daemon while Center is still mapped
                lab.services.pop("daemon")
                this.setdefault("quit_with_center_open",{})[role] = True
            target = root / role
            target.mkdir(parents=True)
            summary["phase"] = f"{scale}:{role}:capture"
            bench.write_json(args.out/"result.json", summary)
            capture(SimpleNamespace(cli=packages[role], out=target, scale=scale,
                                    pointer=args.pointer, keyboard=args.keyboard,
                                    mpris_peer=args.mpris_peer, fast=True, tasks_proof=False,
                                    launcher=record, step=step))
            step("arm-complete")
            summary["phase"] = f"{scale}:{role}:rendered"
            bench.write_json(args.out/"result.json", summary)
        this["rgb"] = {}
        for tab, png in GALLERY.items():
            r.write(str(scale), "pair", "rgb-"+tab.lower())
            result = compare_rows(*(rgb_rows(root / lane / f"{png}.png") for lane in ("stock", "candidate")),
                                  (int(560*scale), int(470*scale)))
            this["rgb"][tab] = result
            bench.write_json(args.out/"result.json", summary)
        summary["phase"] = f"{scale}:compared"
        bench.write_json(args.out/"result.json", summary)
    r.write("-", "-", "complete")
    summary["phase"] = "complete"
    bench.write_json(args.out/"result.json", summary)
    return int(any(c["different_rgb_pixels"] for s in summary["scale_results"].values()
                   for c in s["rgb"].values()))


if __name__ == "__main__":
    raise SystemExit(main())
