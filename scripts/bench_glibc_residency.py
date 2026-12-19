"""One exact application build, balanced same-runner allocator sensitivity probe."""
import argparse
import hashlib
import itertools
import json
import math
import os
from pathlib import Path
import re
import shutil
import statistics
import tempfile

import bench_github as bench
from gridlines import decode_png

# Isolate one knob each; these are neither new defaults nor a combined arm.
ARMS = {
    "default": "",
    "arenas-2": "glibc.malloc.arena_max=2",
    "mmap-64k": "glibc.malloc.mmap_threshold=65536",
    "no-tcache": "glibc.malloc.tcache_count=0",
}
PLAN = ((0, 1, 3, 2), (1, 2, 0, 3), (2, 3, 1, 0), (3, 0, 2, 1))
IDLE_SETTLE = 0.8
WORKLOAD = dict(mode="quick", gpu_policy="default", renderer="software-lavapipe",
                idle_s=3.0, interactive_cycles=6, stress_cycles=3)


def distribution(values):
    rows = sorted(values)
    if not rows:
        raise RuntimeError("no measurements")
    if any(v is None or not math.isfinite(v) for v in rows):
        raise RuntimeError("incomplete or nonnumeric coverage")
    return {"n": len(rows), "p50": statistics.median(rows),
            "p95": rows[math.ceil(0.95 * len(rows)) - 1],
            "p99_observed": rows[math.ceil(0.99 * len(rows)) - 1]}


def consolidate(blocks):
    def stats_for(rows):
        take = lambda phase, key: [r["phases"][phase][key] for r in rows]
        return {
            "idle_tree_pss_kib": distribution(take("idle", "pss_kib_median_sampled")),
            "idle_tree_rss_kib": distribution(take("idle", "rss_kib_median_sampled")),
            "idle_cpu_percent_of_one_core": distribution(v * 100 for v in
                                                         take("idle", "cpu_tree_cores")),
            "peak_tree_pss_kib": distribution(take("entire_run", "pss_kib_peak_sampled")),
            "exec_to_bar_ms": distribution(r["boot"]["bar"]["latency_ms"] for r in rows),
            "first_open_frame_ms": distribution(r["boot"]["first_menu"]["latency_ms"] for r in rows),
            "warm_open_frame_ms": distribution(x["latency_ms"] for r in rows
                                               for x in r["inputs"]["interactive"] if x["label"] == "show"),
            "warm_search_frame_ms": distribution(x["latency_ms"] for r in rows
                                                 for x in r["inputs"]["interactive"] if x["label"] == "search"),
        }

    output = {}
    kinds = ("brk_heap", "anonymous", "shared_buffer_mappings", "executable",
             "llvm_library", "graphics_driver")
    for arm in ARMS:
        rows = [block[arm] for block in blocks]
        default = [block["default"] for block in blocks]
        paired = list(zip(default, rows, strict=True))
        output[arm] = stats_for(rows)
        output[arm]["paired_idle_pss_delta_kib"] = distribution(
            b["phases"]["idle"]["pss_kib_median_sampled"] - a["phases"]["idle"]["pss_kib_median_sampled"]
            for a, b in paired)
        output[arm]["paired_closed_mapping_pss_delta_kib"] = {
            k: distribution(b["memory_attribution"]["retained_closed"]["by_kind"].get(k, {}).get("pss_kib", 0)
                            - a["memory_attribution"]["retained_closed"]["by_kind"].get(k, {}).get("pss_kib", 0)
                            for a, b in paired)
            for k in kinds
        }
    return output


def pixels(out):
    def captures(name, i, state):
        return [
            decode_png((out / "frames" / name / f"block-{i}" / f"visual-{state}-{j}.png").read_bytes())
            for j in range(3)
        ]

    return [
        {"mode": name, "block": i, "state": state,
         **bench.pixel_difference(captures("default", i, state), captures(name, i, state))}
        for name in tuple(ARMS)[1:] for i in bench.SUSTAINED_PAIRS for state in bench.VISUAL_STATES
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("app-src", "binary", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{key}", type=lambda value: Path(value).resolve(), required=True)
    parser.add_argument("--app-sha", required=True)
    args = parser.parse_args()
    for key, value in WORKLOAD.items():
        setattr(args, key, value)
    bench.hosted_only()
    if not re.fullmatch(r"[a-f0-9]{40}", args.app_sha):
        parser.error("record the immutable exact app commit")
    if bench.command_text("git", "-C", str(args.app_src), "rev-parse", "HEAD") != args.app_sha:
        parser.error("the application checkout does not match the advertised commit")
    if any(name.startswith("MALLOC_") or name in ("GLIBC_TUNABLES", "LD_PRELOAD")
           for name in os.environ):
        parser.error("do not mix runner-provided allocator overrides into any arm")
    # Verify a balanced first-order crossover, no single arm first in every block.
    expected = set(itertools.permutations(range(4), 2))
    if {ab for block in PLAN for ab in itertools.pairwise(block)} != expected:
        raise RuntimeError("unbalanced crossover")
    args.out.mkdir(parents=True, exist_ok=False)
    names = tuple(ARMS)
    digest = bench.file_digest(args.binary)
    machine = bench.machine_info(args)
    machine["libc"] = bench.command_text("getconf", "GNU_LIBC_VERSION")
    if not (machine["libc"] or "").startswith("glibc "):
        parser.error("this experiment is glibc-specific")
    meta = {"app_sha": args.app_sha, "executable_sha256": digest,
            "benchmark_sha": os.environ.get("GITHUB_SHA"), "github_run": os.environ.get("GITHUB_RUN_ID"),
            "machine": machine, "workload": WORKLOAD, "tunables": ARMS, "idle_settle_s": IDLE_SETTLE,
            "order": [[names[arm] for arm in block] for block in PLAN],
            "idle_scope": "visible settled bar, menu opened once before sampling", "live_preview": False,
            "cold_scope": "fresh daemon using an executable already in page cache",
            "visual_scope": "bar, menu and search stable RGB crops, captured outside timed phases",
            "notes": "Software only. Optional tunable set at exec, not in compositor or fixture helpers."}
    meta["machine_fingerprint"] = hashlib.sha256(json.dumps(machine, sort_keys=True).encode()).hexdigest()
    bench.write_json(args.out / "metadata.json", meta)
    blocks = []
    with tempfile.TemporaryDirectory(prefix="rshell-glibc-") as work:
        work = Path(work)
        binary = work / "start-menu"
        shutil.copy2(args.binary, binary)
        for i, block in enumerate(PLAN, 1):
            trials = {}
            for position, arm_index in enumerate(block, 1):
                name = names[arm_index]
                print(f"block {i}/{len(PLAN)} #{position}: {name}", flush=True)
                evidence = args.out / "frames" / name / f"block-{i}"
                row = bench.run_trial(args, binary, "warm_exec", i, name, position, evidence,
                                      malloc_tunables=ARMS[name], diagnostic_maps=True, idle_settle_s=IDLE_SETTLE)
                row["machine_fingerprint"] = meta["machine_fingerprint"]
                for sample in row["memory_attribution"].values():
                    if not sample.get("available", False):
                        raise RuntimeError(f"incomplete process mapping: {sample}")
                with (args.out / "trials.jsonl").open("a") as out:
                    out.write(json.dumps(row, allow_nan=False) + "\n")
                trials[name] = row
            blocks.append(trials)
        report = consolidate(blocks)
        bench.write_json(args.out / "summary.json", report)
        compared = pixels(args.out)
        bench.write_json(args.out / "visual.json", compared)
        probe = bench.build_gpu_probe(args.app_src, args.binary, args.app_sha, work, "single")
        bench.write_json(args.out / "renderer.json",
                         bench.verify_vulkan_presents(args, probe, args.out / "adapter-verification"))
    if bench.file_digest(args.binary) != digest:
        raise RuntimeError("application binary changed")
    if any(result["different_pixels"] for result in compared):
        raise RuntimeError("allocator arm differs from default on stable RGB pixels")


if __name__ == "__main__":
    main()
