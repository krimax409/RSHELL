#!/usr/bin/env python3
"""Pair timing of first and subsequent real Wayland live-preview frames."""
import argparse
import json
import math
import os
from pathlib import Path
import re
import statistics
import time

import bench_github as bench
from bench_residency import plan
from ui_lab import open_lab, pointer_command
from ui_live_preview import A, B, prepare_source, target_node
from ui_smoke import rgb_count

PAIRS = 8
WARM_REPEATS = 13
CROP = "552,610 48x32"
MATCH_PIXELS = 1200
FRAME_MS = 1000 / 60


def expected(ch):
    return A if ch == "A" else B


def requested_color(path, ch):
    start = bench.monotonic()
    replacement = path.with_suffix(".next")
    replacement.write_text(ch + "\n")
    replacement.replace(path)
    return start


def trial(args, role, number):
    found = {}

    def prepare(lab, mock):
        found["identifier"], found["control"] = prepare_source(lab, mock, args.fixture)

    binary = getattr(args, role)
    with bench.daemon_group() as (group, membership), open_lab(
        binary, size=bench.SIZE, pointer=args.pointer, keyboard=args.keyboard, defer_daemon=True,
        tray_count=0, bar={"autohide": False, "live_preview": "always"},
        artifacts=args.out / "frames" / role / f"pair-{number:02}", prepare_fixture=prepare,
    ) as lab:
        bench.configure_gpu_policy(lab.env, "default")
        daemon, _, boot = bench.gated_launch(lab, group, membership)
        bench.first_frame(lab, "visible bar", bench.BAR, bench.color_plate, boot["exec_observed_ns"])
        log = lab.directory / "daemon.log"
        identifier, control = found["identifier"], found["control"]
        lab.wait("first warm still image", lambda: f"preview: {identifier} ->" in log.read_text())
        bench.first_frame(lab, "preview initially absent", CROP,
                          lambda rows: max(rgb_count(rows, A), rgb_count(rows, B)) < 60,
                          bench.monotonic())
        fifo = lab.directory / "pointer.pipe"
        width, height = lab.size
        sampler = bench.Samples(group, daemon.pid, "software-lavapipe")
        quiet_begin = sampler.sample("quiet:start")
        samples = []
        current = "A"
        sampler.thread.start()
        try:
            time.sleep(1.0)
            quiet_end = sampler.sample("quiet:end")
            for cycle in range(WARM_REPEATS + 1):
                begin = bench.monotonic()
                # With this private one-task fixture, x+23 is the task tile, not START.
                pointer_command(fifo, ("abs", str(width // 2 + 23), str(height - 20)))
                opened = bench.first_frame(lab, "preview visible", CROP,
                                           lambda rows: rgb_count(rows, expected(current)) >= MATCH_PIXELS,
                                           begin)
                if cycle == 0:
                    # Do not gate a latency observation on coarse polling of log output.
                    lab.wait("real capture stream", lambda:
                             f"preview: live {identifier} start (poll false)" in log.read_text())
                    lab.capture(lab.directory / "first-live.png", "371,460 460x272")
                changed = "B" if current == "A" else "A"
                updated = bench.first_frame(lab, "live update visible", CROP,
                                            lambda rows: rgb_count(rows, expected(changed)) >= MATCH_PIXELS
                                            and rgb_count(rows, expected(current)) < 60,
                                            requested_color(control, changed))
                if cycle == 0:
                    lab.capture(lab.directory / "updated-live.png", "371,460 460x272")
                if not (node := target_node(lab)) or not node.get("focused"):
                    raise RuntimeError("live hover stole keyboard focus")
                leave = bench.monotonic()
                pointer_command(fifo, ("abs", "20", "20"))
                closed = bench.first_frame(lab, "preview left", CROP,
                                           lambda rows: max(rgb_count(rows, A), rgb_count(rows, B)) < 60,
                                           leave)
                samples.append({"cycle": cycle, "visible": opened, "updated": updated, "closed": closed})
                current = changed
                time.sleep(0.10)
        finally:
            sampler.close()
        mem = bench.phase_metrics(quiet_begin, quiet_end, sampler.raw)
        if mem["pss_kib_median_sampled"] is None or mem["cpu_tree_ms"] is None:
            raise RuntimeError("incomplete idle tree memory or CPU accounting")
        if file_digest := bench.file_digest(binary):
            return {"pair": number, "role": role, "phases": samples, "quiet_idle": mem,
                    "memory_samples": sampler.raw, "binary_sha256": file_digest,
                    "capture_crop": CROP, "match_pixels": MATCH_PIXELS}
        raise RuntimeError("missing application digest")


def summary(rows):
    sides = ("base", "candidate")

    def pct(data):
        if not data:
            raise ValueError("empty latency data")
        values = sorted(data)
        return {"n": len(values), "p50": statistics.median(values),
                "p95": values[math.ceil(0.95 * len(values)) - 1],
                "p99_observed": values[math.ceil(0.99 * len(values)) - 1]}

    out = {}
    for key in ("visible", "updated", "closed"):
        for stage, cold in (("initial", True), ("repeat", False)):
            def select(record):
                points = [x[key] for x in record["phases"] if (x["cycle"] == 0) == cold]
                return [p["latency_ms"] for p in points]

            stats = {side: pct([t for row in rows if row["role"] == side for t in select(row)])
                     for side in sides}
            pairs = {i: {row["role"]: statistics.median(select(row))
                         for row in rows if row["pair"] == i}
                     for i in {row["pair"] for row in rows}}
            stats["paired_trial_median_delta"] = pct([p["candidate"] - p["base"] for p in pairs.values()])
            stats["observed_p95_delta_ms"] = stats["candidate"]["p95"] - stats["base"]["p95"]
            stats["at_most_one_60hz_frame_observed_at_p95"] = stats["observed_p95_delta_ms"] <= FRAME_MS
            out[f"{stage}_{key}"] = stats

    for key in ("pss_kib_median_sampled", "rss_kib_median_sampled", "cpu_tree_cores"):
        out["idle_" + key] = {
            side: pct([row["quiet_idle"][key] for row in rows if row["role"] == side])
            for side in sides
        }
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "candidate", "pointer", "keyboard", "fixture", "out"):
        parser.add_argument(f"--{name}", type=lambda value: Path(value).resolve(), required=True)
    for name in ("base-sha", "candidate-sha"):
        parser.add_argument(f"--{name}", required=True)
    args = parser.parse_args()
    args.renderer = "software-lavapipe"
    bench.hosted_only()
    if any(not re.fullmatch(r"[a-f0-9]{40}", sha) for sha in (args.base_sha, args.candidate_sha)):
        parser.error("two full immutable revisions required")
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.match("lvp_icd*.json") or not icd.is_file():
        parser.error("set VK_DRIVER_FILES to a Lavapipe ICD")
    args.out.mkdir(parents=True, exist_ok=False)
    bench.write_json(args.out / "metadata.json", {
        "scope": "Focused Wayland SHM timing gate; software Vulkan, no physical GPU or scan-out timestamp.",
        "machine": bench.machine_info(args), "sway_actual": bench.command_text("sway", "--version"),
        "baseline_sha": args.base_sha, "candidate_sha": args.candidate_sha,
        "baseline_sha256": bench.file_digest(args.base), "candidate_sha256": bench.file_digest(args.candidate),
        "repeat_per_arm": WARM_REPEATS, "pairs": PAIRS, "poll_interval_s": bench.PROBE_PERIOD_S,
        "cold_scope": "first hover after still-image prewarm, not executable cold start",
        "update_scope": "fixture file switch through actual compositor to cropped live preview pixels",
        "visual_scope": "color assertions and manual full-crop screenshots; no unrelated screenshot regions",
        "hz": 60, "p99": "nearest rank; descriptive under this one software VM",
    })
    trials = []
    for number, role in plan(PAIRS):
        print(f"Preview first/repeat: pair {number}/{PAIRS} {role}", flush=True)
        result = trial(args, role, number)
        trials.append(result)
        with (args.out / "trials.jsonl").open("a") as out:
            out.write(json.dumps(result, allow_nan=False) + "\n")
    bench.write_json(args.out / "summary.json", summary(trials))


if __name__ == "__main__":
    main()
