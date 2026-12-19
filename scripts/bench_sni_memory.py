#!/usr/bin/env python3
"""Paired private-bus SNI storage A/B diagnostic, not a normal desktop workload."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import time

import bench_github as bench
import bench_maps
import bench_proc
from gridlines import decode_png, write_png
from ui_lab import is_socket, open_lab

SIZE = (1600, 800)
TRAY_REGION = "800,760 800x40"
WAITER = "org.kde.StatusNotifierWatcher"
ITEM = "org.kde.StatusNotifierItem"
COLORS = ((201, 63, 142), (227, 91, 55), (72, 199, 106), (54, 153, 239),
          (245, 200, 56), (133, 95, 222), (58, 211, 217), (220, 121, 179))
CHANGED = (238, 40, 250)


def icon_digest(rows, colors):
    """Each marker is one opaque 16 px square; hash actual captured pixels."""
    bounds = {color: [len(rows[0]), len(rows), -1, -1, 0] for color in colors}
    for y, row in enumerate(rows):
        for x, rgb in enumerate(row):
            if rgb in bounds:
                a = bounds[rgb]
                a[:] = [min(a[0], x), min(a[1], y), max(a[2], x), max(a[3], y), a[4] + 1]
    tiles = []
    for left, top, right, bottom, count in bounds.values():
        if min(right - left + 1, bottom - top + 1) < 14 or not 100 <= count <= 256:
            return None
        if right - left + 1 > 16 or bottom - top + 1 > 16:
            return None
        if left == 0 or top == 0 or right + 1 >= len(rows[0]) or bottom + 1 >= len(rows):
            return None
        # Include one pixel of border to check the entire glyph and its edges.
        tiles.append([left, top, right, bottom,
                      [row[left - 1:right + 2] for row in rows[top - 1:bottom + 2]]])
    return hashlib.sha256(json.dumps(tiles, separators=(",", ":")).encode()).hexdigest()


def wait_icons(lab, colors, png, timeout=18):
    last_rows = None
    def capture():
        nonlocal last_rows
        p = lab.run("grim", "-g", TRAY_REGION, "-", capture_output=True, timeout=4)
        last_rows = decode_png(p.stdout)
        digest = icon_digest(last_rows, colors)
        if digest:
            write_png(png, last_rows)
        return digest
    try:
        return lab.wait("eight visible SNI markers", capture, timeout=timeout)
    except RuntimeError:
        if last_rows is not None:
            write_png(png.with_name(png.stem + "-failed.png"), last_rows)
        raise


def save_memory(group, pid, directory, label):
    """Save raw and parsed maps, reject samples with PID churn."""
    start = bench_proc.sample(group, pid)
    if start["pss_kib"] is None or start["rss_kib"] is None:
        raise RuntimeError("cannot account for complete RSHELL tree")
    records = {}
    for member in start["pids"]:
        process = Path("/proc") / str(member)
        maps = (process / "smaps").read_text(errors="replace")
        (directory / f"{label}-{member}.smaps").write_text(maps)
        (directory / f"{label}-{member}.smaps_rollup").write_text(
            (process / "smaps_rollup").read_text())
        records[str(member)] = bench_maps.parse(maps.splitlines(), os.readlink(process / "exe"))
    end = bench_proc.sample(group, pid)
    if (start["pid_start_ticks"] != end["pid_start_ticks"]
            or end["pss_kib"] is None or end["rss_kib"] is None):
        raise RuntimeError("RSHELL tree changed during accounting")
    return {"sample": end, "maps": records}


def one(args, root, binary, pattern):
    root.mkdir()
    with bench.daemon_group() as (group, membership), open_lab(
        binary, size=SIZE, bar={"autohide": False}, fixture="bar-normal",
        pointer=None, keyboard=args.keyboard, tray=None, artifacts=root, defer_daemon=True,
    ) as lab:
        bench.configure_gpu_policy(lab.env, "default")
        lab.env.pop("RSHELL_RESEARCH_SNI_SIZE", None)
        lab.env.pop("START_MENU_DEBUG", None)
        lab.env["RSHELL_RESEARCH_SNI_SIZE"] = "512"
        lab.env["RSHELL_RESEARCH_SNI_PATTERN"] = pattern
        try:
            lab.spawn("tray", args.tray, "8", "--serve")
        finally:
            # The stock daemon and all measured processes get the same env.
            del lab.env["RSHELL_RESEARCH_SNI_SIZE"]
            del lab.env["RSHELL_RESEARCH_SNI_PATTERN"]
        address = "--address=" + lab.env["DBUS_SESSION_BUS_ADDRESS"]

        def watcher_ready():
            p = subprocess.run(
                            ("busctl", address, "--timeout=2s", "get-property", WAITER,
                             "/StatusNotifierWatcher", WAITER, "RegisteredStatusNotifierItems"),
                            env=lab.env, capture_output=True, timeout=3)
            return p.returncode == 0 and p.stdout.startswith(b"as 8 ")

        lab.wait("private watcher with all eight items", watcher_ready)
        daemon, _, boot = bench.gated_launch(lab, group, membership)
        lab.wait("stock daemon's private socket", lambda: is_socket(lab.ipc))
        before = wait_icons(lab, COLORS, lab.directory / "tray-all.png")
        # At least 2 s after both the startup trim deadline and visible publication.
        time.sleep(2)
        memory = save_memory(group, daemon.pid, root, "stable")
        begin = bench.monotonic()
        lab.run("busctl", address, "--timeout=4s", "call", WAITER, "/Item0",
                ITEM, "BenchSetIcon", "b", "true")
        after = wait_icons(lab, (CHANGED, *COLORS[1:]), lab.directory / "tray-changed.png")
        observed_ms = (bench.monotonic() - begin) / 1e6
        time.sleep(2)
        updated = save_memory(group, daemon.pid, root, "updated")
        return {"pattern": pattern, "boot": boot, "icon_hash": before, "updated_icon_hash": after,
                "update_observed_ms_including_ipc_grim_decode": observed_ms,
                "stable": memory, "updated": updated}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("baseline", "candidate", "keyboard", "tray", "out"):
        p.add_argument(f"--{key}", type=Path, required=True)
    p.add_argument("--pairs", type=int, choices=range(4, 7), default=4)
    args = p.parse_args()
    bench.hosted_only()
    icd = os.environ.get("VK_DRIVER_FILES", "")
    if not re.fullmatch(r"/[^:]+/lvp_icd[^/]*\.json", icd) or not Path(icd).is_file():
        p.error("point VK_DRIVER_FILES at the single Lavapipe ICD")
    for name in ("baseline", "candidate", "keyboard", "tray", "out"):
        setattr(args, name, getattr(args, name).resolve())
    args.out.mkdir(parents=True, exist_ok=False)
    args.renderer = "software-lavapipe"
    machine = bench.machine_info(args) | {"resolution": list(SIZE)}
    bench.write_json(args.out / "metadata.json", {
        "machine": machine,
        "baseline_sha": "dafbc3c27513a9fb25369c038fd1c8df444c4eb5",
        "candidate_sha": "6f9f6916dc34d6ddeffa2ccc473d1e75149c3a7c",
        "binary_sha256": {arm: bench.file_digest(getattr(args, arm)) for arm in ("baseline", "candidate")},
        "scope": "8 synthetic 512x512 service pixmaps; no VRAM; headless Sway; subprocess excluded",
        "settled_after_visible_s": 2,
    })
    summary = {}
    for pattern in ("solid", "alpha"):
        pairs = []
        reference = None
        for i in range(args.pairs):
            trials = {}
            order = ("baseline", "candidate") if i % 2 == 0 else ("candidate", "baseline")
            for arm in order:
                print(f"{pattern} pair {i+1}: {arm}", flush=True)
                root = args.out / f"{pattern}-pair-{i+1}-{arm}"
                row = one(args, root, getattr(args, arm), pattern)
                bench.write_json(root / "trial.json", row)
                signatures = (row["icon_hash"], row["updated_icon_hash"])
                if reference is None:
                    reference = signatures
                if signatures != reference:
                    raise RuntimeError(f"visible {pattern} SNI crops differ across arms")
                trials[arm] = row
            pairs.append(trials)
        results = summary[pattern] = {}
        for phase in ("stable", "updated"):
            results[phase] = {}
            for key in ("pss_kib", "rss_kib"):
                low = [p["baseline"][phase]["sample"][key] for p in pairs]
                high = [p["candidate"][phase]["sample"][key] for p in pairs]
                results[phase][key] = {
                    "baseline": bench.numeric_summary(low),
                    "candidate": bench.numeric_summary(high),
                    "paired_candidate_minus_baseline": bench.numeric_summary(
                        [h - l for h, l in zip(high, low)]),
                }
        key = "update_observed_ms_including_ipc_grim_decode"
        results[key] = {arm: bench.numeric_summary([p[arm][key] for p in pairs])
                        for arm in ("baseline", "candidate")}
        bench.write_json(args.out / "summary.json", summary)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
