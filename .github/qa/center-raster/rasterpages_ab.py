#!/usr/bin/env python3
"""Held-fixture exact RGB A/B and ordinary/after-focus launcher QA (not early route)."""
import argparse
import hashlib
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


def launcher(lab, cli, ui):
    mark = ui.mark()
    lab.run(cli, "show", "--classic-lab")
    generation, _ = ui.focus(mark)
    ui.wait_present(mark, generation)
    first, full = calibration(lab, ui.field)
    ui.exit_menu()
    results = []
    used_generations = {generation}
    for path in ("START", "F10", "START", "F10"):
        mark = ui.mark()
        fired = ui.f10_count()
        if path == "START":
            ui.move(W//2, H-1)
            ui.click(*ui.button("start"))
        else:
            ui.key("F10")
        generation, focus_ns = ui.focus(mark, tight=True)
        requested = bench.monotonic()
        bench_input.key(lab, text="t")  # sole symbol, before any frame/capture wait
        check(generation not in used_generations, "launcher did not reopen with a fresh generation")
        used_generations.add(generation)
        first_frame, presented, _ = ui.wait_present(mark, generation)
        check(ui.f10_count() == fired + (path == "F10"), "wrong entrypoint or duplicate F10")
        observed(lab, ui.field, first, timeout=1.5)
        symbol_presented = ui.wait("presented nonempty frame for the actual key request",
                                   lambda: typed_present(ui, mark, generation, requested))
        bench_input.key(lab, text="elegram")
        observed(lab, ui.field, full, timeout=1.5)
        observed(lab, ui.result, green, timeout=1.5)
        results.append({"path": path, "fresh_generation": True, "focus": True, "first_symbol": True,
                        "correct_query_result": True, "request_before_first_present": requested < presented,
                        "first_present_nonempty": first_frame.nonempty,
                        "focus_to_key_request_ms": (requested - focus_ns)/1e6,
                        "first_symbol_present_ms_from_request": (symbol_presented-requested)/1e6})
        ui.exit_menu()
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("stock", "candidate", "pointer", "keyboard", "mpris-peer", "out"):
        parser.add_argument("--"+name, type=Path, required=True)
    args = parser.parse_args()
    bench.hosted_only()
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
            def record(lab, cli, ui):
                this["launcher"][role] = launcher(lab, cli, ui)
                ui.move(W//2,H-1)
                ui.show_center(lambda _step:None)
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
                                    launcher=record))
            summary["phase"] = f"{scale}:{role}:rendered"
            bench.write_json(args.out/"result.json", summary)
        this["rgb"] = {
            tab: compare_rows(*(rgb_rows(root / lane / f"{png}.png") for lane in ("stock", "candidate")),
                              (int(560*scale), int(470*scale)))
            for tab, png in GALLERY.items()
        }
        summary["phase"] = f"{scale}:compared"
        bench.write_json(args.out/"result.json", summary)
    summary["phase"] = "complete"
    bench.write_json(args.out/"result.json", summary)
    return int(any(c["different_rgb_pixels"] for s in summary["scale_results"].values()
                   for c in s["rgb"].values()))


if __name__ == "__main__":
    raise SystemExit(main())
