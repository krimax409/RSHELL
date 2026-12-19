#!/usr/bin/env python3
"""Alternating, same-VM physical-input-path regression check (virtual Wayland seat)."""
import argparse
import json
from shlex import quote
import math
from pathlib import Path
import statistics
import time

import bench_github as bench
from bench_residency import plan
from gridlines import read_png
from ui_lab import is_socket, open_lab, pointer_command

BAR_Y = 754
BAR_CROP = f"0,{BAR_Y} 1152x46"
TOGGLE_KEY = "F10"


def paper_plate(rows, scale=1):
    """Find the square 40×28 Start plate in this lab's center task row."""
    height, width = len(rows), len(rows[0])
    plate_width = round(40 * scale)
    paper = (236, 235, 230)
    # Choose the widest solid paper span near the Start tile's top edge.
    # Require exactly one tile-sized connected rectangle in the center band;
    # left workspace plates and right tray cannot match the fixture's center.
    spans = {}
    for y, row in enumerate(rows):
        start = None
        for x in range(width + 1):
            on = x < width and width // 4 < x < 3 * width // 4 and row[x][:3] == paper
            if on and start is None:
                start = x
            elif not on and start is not None:
                if abs(x - start - plate_width) <= 2:
                    spans.setdefault((start, x), []).append(y)
                start = None
    ranked = sorted(spans.items(), key=lambda item: len(item[1]), reverse=True)
    if not ranked:
        raise RuntimeError("Start tile not found in the compositor frame")
    (lo, hi), ys = ranked[0]
    return round((hi + lo) / (2 * scale)), BAR_Y + round((min(ys) + max(ys)) / (2 * scale))


def key(lab, *, keys=None, text=None):
    if (keys is None) == (text is None):
        raise ValueError("exactly one keyboard input is required")
    bench.require_ack(lab.directory / "keyboard.sock",
                      json.dumps({"keys": keys} if keys is not None else {"text": text}))


def install_shortcut(lab):
    # Install after bar startup; the compositor bootstrap config remains
    # identical to the already-proven ordinary benchmark at 1×.
    target = lab.directory / "toggle-menu"
    target.write_text(f"#!/bin/sh\nexec {quote(str(Path(lab.binary).resolve()))} toggle\n")
    target.chmod(0o700)
    response = lab.run("swaymsg", "-r", "bindsym", TOGGLE_KEY, "exec", str(target),
                       capture_output=True, text=True)
    if not all(item.get("success") for item in json.loads(response.stdout)):
        raise RuntimeError(f"Sway did not install the private toggle key: {response.stdout}")


def verify_input_path(lab, kind, pointer, position):
    if kind == "click":
        pointer_command(pointer, ("abs", *map(str, position)))
        time.sleep(0.10)
    started = bench.monotonic()
    if kind == "click":
        pointer_command(pointer, ("click", "left"))
    else:
        key(lab, keys=[TOGGLE_KEY])
    first = bench.first_frame(lab, f"{kind}: first visible launcher frame",
                              bench.MENU_BADGE, bench.color_plate, started)
    # Prove keyboard focus without clicking the search field. The first screen
    # showing the search result is an observed actionable-frame upper bound;
    # it also includes the capture and intentional follow-up input.
    key(lab, text="telegram")
    actionable = bench.first_frame(lab, f"{kind}: search input accepted",
                                   bench.SEARCH_ICON, bench.green_icon, started)
    key(lab, keys=["Escape"])
    bench.first_frame(lab, "escape clears search", bench.SEARCH_ICON,
                      lambda rows: not bench.green_icon(rows), bench.monotonic())
    key(lab, keys=["Escape"])
    bench.first_frame(lab, "escape closes menu", bench.MENU_BADGE,
                      lambda rows: not bench.color_plate(rows), bench.monotonic())
    return {"path": kind, "first_visible": first, "first_actionable_upper_bound": actionable}


def trial(args, role, number):
    size = bench.SIZE
    target = args.out / f"pair-{number:02}" / role
    with open_lab(getattr(args, role), size=size, fixture="bar-worst", extra_apps=args.apps,
                  pointer=args.pointer, keyboard=args.keyboard, tray=args.tray,
                  tray_count=8, artifacts=target,
                  output_scale=args.scale, second_output=args.second_output, defer_daemon=True,
                  bar={"autohide": False}) as lab:
        raw = lab.run("swaymsg", "-t", "get_outputs", "-r", capture_output=True, text=True)
        (lab.directory / "outputs.log").write_text(raw.stdout)
        active = sorted((o for o in json.loads(raw.stdout) if o["active"]), key=lambda o: o["rect"]["x"])
        bench.configure_gpu_policy(lab.env, "default")
        lab.env.pop("START_MENU_DEBUG", None)
        lab.spawn("daemon", lab.binary, "daemon")
        lab.wait("RSHELL socket", lambda: is_socket(lab.ipc))
        if args.second_output or args.scale != 1:
            if len(active) != 1 + args.second_output or any(o["scale"] != args.scale for o in active):
                raise RuntimeError(f"compositor output count/scale does not match fixture: {active}")
            for i, out in enumerate(active):
                rect = out["rect"]
                region = f'{rect["x"]},{rect["y"] + size[1] - 46} {size[0]}x46'
                bench.first_frame(lab, f"bar output {i + 1}", region, bench.color_plate, bench.monotonic())
                lab.capture(lab.directory / f"output-{i + 1}.png", region)
            # Topology captures can be the sole check, or run the input paths
            # on their primary output (reported under this different profile).
            if not args.topology_input:
                return {"pair": number, "role": role, "outputs": active, "events": []}
        bench.first_frame(lab, "bar visible", BAR_CROP, bench.color_plate, bench.monotonic())
        install_shortcut(lab)
        # Warm the application by its real tray/bar path. RPC is never the
        # opening stimulus and cannot make a visual/input failure pass.
        target_img = lab.directory / "bar-before.png"
        lab.capture(target_img, BAR_CROP)
        position = paper_plate(read_png(target_img), args.scale)
        pointer = lab.directory / "pointer.pipe"
        if args.second_output:
            lab.run("swaymsg", "focus", "output", active[0]["name"], capture_output=True)
            pointer_command(pointer, ("abs", str(position[0]), "40"))
        events = []
        order = ("click", "key") if number % 2 else ("key", "click")
        for repeat in range(args.repeats + 1):
            kinds = order if repeat % 2 == 0 else order[::-1]
            for index, kind in enumerate(kinds):
                time.sleep(args.pause)
                result = verify_input_path(lab, kind, pointer, position)
                if repeat:
                    events.append(result | {"menu_state": "reopen"})
                elif index == 0:
                    events.append(result | {"menu_state": "first-with-visible-bar"})
        return {"pair": number, "role": role, "start_position": position,
                "outputs": active, "events": events}


def summarize(trials):
    report = {}
    for role in ("base", "candidate"):
        for path in ("click", "key"):
            found = [e for t in trials if t["role"] == role for e in t["events"] if e["path"] == path]
            for state in ("reopen", "first-with-visible-bar"):
                prefix = "" if state == "reopen" else f"{state}:"
                for metric in ("first_visible", "first_actionable_upper_bound"):
                    xs = sorted(e[metric]["latency_ms"] for e in found
                                if e.get("menu_state", "reopen") == state)
                    if xs:
                        report[f"{prefix}{role}:{path}:{metric}"] = {
                            "n": len(xs), "p50": statistics.median(xs),
                            "p95": xs[math.ceil(0.95 * len(xs)) - 1],
                            "p99": xs[math.ceil(0.99 * len(xs)) - 1],
                            "p99_tail_supported": len(xs) >= 100,
                        }
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "candidate", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{name}", type=Path, required=name != "tray")
    parser.add_argument("--pairs", type=int, default=4)
    parser.add_argument("--repeats", type=int, default=4, help="sample count per input and trial after warm-up")
    parser.add_argument("--apps", type=int, default=237)
    parser.add_argument("--pause", type=float, default=1)
    parser.add_argument("--scale", type=float, choices=(1, 1.25), default=1)
    parser.add_argument("--second-output", action="store_true")
    parser.add_argument("--topology-input", action="store_true",
                        help="also exercise click and keyboard on the primary output")
    args = parser.parse_args()
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    bench.hosted_only()
    trials = []
    for pair, role in plan(args.pairs):
        trials.append(trial(args, role, pair))
        (args.out / "input.json").write_text(json.dumps({
            "scale": args.scale, "second_output": args.second_output, "pause_s": args.pause,
            "binaries_sha256": {r: bench.file_digest(getattr(args, r)) for r in ("base", "candidate")},
            "trials": trials, "summary_ms": summarize(trials),
        }, indent=2) + "\n")
    print(json.dumps(summarize(trials), indent=2))


if __name__ == "__main__":
    main()
