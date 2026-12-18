#!/usr/bin/env python3
"""Partition the RSHELL driver/pool factors on one GitHub-hosted software VM."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import gzip
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import tempfile
import time
from types import SimpleNamespace

import bench_github as bench
import bench_maps
import bench_proc
from ui_lab import open_lab

RENDERER = "software-lavapipe"
PRESENT = "RSHELL-RESEARCH-PRESENT: "
ROUTE = "RSHELL-RESEARCH-ROUTE: "
ARMS = {
    "std": {},
    "vk-default-pool": {"RSHELL_GPU_POLICY": "vulkan-preferred",
                        "RSHELL_RESEARCH_FORCE_STANDARD_POOL": "1"},
    "mixed-small-pool": {"RSHELL_RESEARCH_COMPACT_MIXED": "1"},
    "vk-small-pool": {"RSHELL_GPU_POLICY": "vulkan-preferred"},
    "arena2": {"GLIBC_TUNABLES": "glibc.malloc.arena_max=2"},
}
ARM_KEYS = set().union(*ARMS.values())
CLEAN_KEYS = ARM_KEYS | {
    "LD_PRELOAD", "LD_AUDIT", "MALLOC_ARENA_MAX", "MALLOC_ARENA_TEST",
    "MALLOC_TRIM_THRESHOLD_", "MALLOC_MMAP_THRESHOLD_", "MALLOC_MMAP_MAX_",
    "MALLOC_TOP_PAD_", "MALLOC_PERTURB_", "MALLOC_CHECK_", "MESA_LOADER_DRIVER_OVERRIDE",
    "GALLIUM_DRIVER", "DRI_PRIME", "GPU_DEVICE_ORDINAL", "VK_ICD_FILENAMES",
    "VK_ADD_DRIVER_FILES", "VK_LOADER_DRIVERS_SELECT", "VK_LOADER_DRIVERS_DISABLE",
    "VK_LAYER_PATH", "VK_ADD_LAYER_PATH", "VK_INSTANCE_LAYERS", "VK_LOADER_LAYERS_ENABLE",
    "VK_LOADER_LAYERS_DISABLE", "VK_LAYER_MESA_OVERLAY_CONFIG", "EGL_PLATFORM",
    "WGPU_BACKEND", "WGPU_POWER_PREF", "ZED_DEVICE_ID", "START_MENU_DEBUG",
    "__EGL_VENDOR_LIBRARY_FILENAMES", "__EGL_VENDOR_LIBRARY_DIRS", "__GLX_VENDOR_LIBRARY_NAME",
    "LIBGL_DRIVERS_PATH", "MESA_VK_DEVICE_SELECT", "MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE",
    "RUST_LOG",
}
STAGES = ("fresh_bar", "menu_open", "retained_closed")
QUIET_S = 2.0
SETTLE_S = {"fresh_bar": 2.0, "menu_open": 2.0, "retained_closed": 5.0}


def block_order(count):
    # Each rotated row is immediately reversed. Every pair occurs in both orders,
    # and effects are computed within the complete five-arm block.
    arms = tuple(ARMS)
    for rotation in range(count // 2):
        row = tuple(arms[(i + rotation) % len(arms)] for i in (0, 1, 4, 2, 3))
        yield row
        yield row[::-1]


def present_adapter(log):
    records = []
    for line in log.splitlines():
        if not line.startswith(PRESENT):
            continue
        values = dict(piece.split("=", 1) for piece in shlex.split(line[len(PRESENT):]))
        if (values.get("backend") != "Vulkan" or values.get("type") != "Cpu"
                or values.get("driver", "").lower() != "llvmpipe"
                or not values.get("name", "").lower().startswith("llvmpipe")):
            raise RuntimeError(f"expected a presented Vulkan/llvmpipe CPU frame; got {values}")
        records.append(values)
    if not records:
        raise RuntimeError("no post-present adapter marker")
    return records


def check_route(log, arm):
    wanted = "vulkan-only" if arm.startswith("vk-") else "mixed"
    observed = [line[len(ROUTE):].strip() for line in log.splitlines() if line.startswith(ROUTE)]
    if not observed or any(row != wanted for row in observed):
        raise RuntimeError(f"unexpected initialization route for {arm}: {observed}, need {wanted}")
    return wanted


def configure(env, arm, icd):
    for key in CLEAN_KEYS:
        env.pop(key, None)
    env["VK_DRIVER_FILES"] = str(icd)
    env["LIBGL_ALWAYS_SOFTWARE"] = "1"
    env.update(ARMS[arm])


def checked_sample(group, pid, identity):
    row = bench_proc.sample(group, pid)
    if (row["daemon_start_ticks"] != identity or row["pss_kib"] is None
            or row["rss_kib"] is None or row["cpu_usage_usec"] is None):
        raise RuntimeError(f"unusable tree sample: {row['reasons']}")
    return row


def save_maps(group, pid, identity, destination, *, proc=Path("/proc")):
    """Capture only this trial cgroup; reject membership/PID reuse during collection."""
    destination.mkdir(mode=0o700)
    before = bench_proc.sample(group, pid, proc=proc)
    if before["daemon_start_ticks"] != identity or before["pss_kib"] is None:
        raise RuntimeError("cannot start a complete cgroup maps snapshot")
    by_kind = {}
    processes = {}
    captured = {}
    for member, ticks in before["pid_start_ticks"].items():
        process = proc / str(member)
        if bench_proc._stat(proc, member)[0] != ticks:
            raise RuntimeError("PID changed before maps capture")
        executable = os.readlink(process / "exe").removesuffix(" (deleted)")
        maps = (process / "smaps").read_bytes()
        rollup = (process / "smaps_rollup").read_bytes()
        if bench_proc._stat(proc, member)[0] != ticks:
            raise RuntimeError("PID changed during maps capture")
        captured[member] = (maps, rollup)
        record = bench_maps.parse(maps.decode(errors="replace").splitlines(), executable)
        record["threads_by_name"] = bench_maps.thread_names(process)
        processes[member] = record
        for kind, values in record["by_kind"].items():
            by_kind.setdefault(kind, Counter()).update(values)
    after = bench_proc.sample(group, pid, proc=proc)
    if after["pss_kib"] is None or before["pid_start_ticks"] != after["pid_start_ticks"]:
        raise RuntimeError("cgroup membership changed during maps capture")
    for member, pair in captured.items():
        for name, data in zip(("smaps", "smaps_rollup"), pair, strict=True):
            with gzip.open(destination / f"{member}.{name}.gz", "wb") as output:
                output.write(data)
    return {"before": before, "after": after, "by_kind": by_kind, "processes": processes}


def quiet_phase(group, pid, identity):
    points = [checked_sample(group, pid, identity)]
    deadline = time.monotonic() + QUIET_S
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        time.sleep(min(remaining, bench.PERIOD_S))
        row = bench_proc.sample(group, pid)
        if row["daemon_start_ticks"] != identity:
            raise RuntimeError("daemon identity changed during quiet window")
        points.append(row)
    points.append(checked_sample(group, pid, identity))
    return {"metrics": bench.phase_metrics(points[0], points[-1], points), "samples": points}


def first_bar(lab, started):
    with ThreadPoolExecutor(max_workers=1) as pool:
        ipc = pool.submit(bench.observe_ipc, lab)
        bar = bench.first_frame(lab, "first-bar", bench.BAR, bench.color_plate, started)
        ipc.result()
    return bar


def run_session(args, binary, arm, mode, output):
    with bench.daemon_group() as (group, membership), open_lab(
        binary, size=bench.SIZE, fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray, tray_count=8,
        defer_daemon=True, extra_apps=237, artifacts=output,
    ) as lab:
        configure(lab.env, arm, args.icd)
        cache = bench.condition_executable(binary,
                                           "evict_exec_only" if mode == "latency" else "warm_exec")
        daemon, before, boot = bench.gated_launch(lab, group, membership)
        bar = first_bar(lab, boot["exec_observed_ns"])
        if mode == "latency":
            first = bench.user_action(lab, "show")
            bench.user_action(lab, "hide")
            reopens = []
            for _ in range(args.reopens):
                time.sleep(0.3)
                reopens.append(bench.user_action(lab, "show"))
                bench.user_action(lab, "hide")
            result = {"first_bar": bar, "first_menu": first,
                      "exec_to_first_menu_ms": (first["observed_frame_ns"]
                                               - boot["exec_observed_ns"]) / 1e6,
                      "warm_reopens": reopens}
        else:
            identity = before["daemon_start_ticks"]
            result = {}
            for stage in STAGES:
                if stage != "fresh_bar":
                    bench.user_action(lab, "show" if stage == "menu_open" else "hide")
                time.sleep(SETTLE_S[stage])
                value = quiet_phase(group, daemon.pid, identity)
                value["maps"] = save_maps(group, daemon.pid, identity, output / stage)
                lab.capture(lab.directory / f"{stage}.png")
                result[stage] = value
        log = (lab.directory / "daemon.log").read_text(errors="replace")
        return {"cache": cache, "adapter": present_adapter(log),
                "initialization_route": check_route(log, arm), **result}


def scalar_metrics(trial):
    result = {}
    latency = trial["latency"]
    result["exec_to_first_bar_ms"] = latency["first_bar"]["latency_ms"]
    result["exec_to_first_menu_ms"] = latency["exec_to_first_menu_ms"]
    result["first_show_to_menu_ms"] = latency["first_menu"]["latency_ms"]
    warm = [row["latency_ms"] for row in latency["warm_reopens"]]
    result["warm_reopen_session_p50_ms"] = bench.numeric_summary(warm)["p50"]
    for stage in STAGES:
        snapshot = trial["memory"][stage]
        for key in ("cpu_tree_cores", "pss_kib_peak_sampled", "pss_kib_median_sampled",
                    "rss_kib_peak_sampled", "rss_kib_median_sampled"):
            result[f"{stage}.{key}"] = snapshot["metrics"][key]
        for kind, values in snapshot["maps"]["by_kind"].items():
            for metric in ("pss_kib", "rss_kib"):
                result[f"{stage}.maps.{kind}.{metric}"] = values[metric]
    return result


def summarize(blocks):
    report = {}
    for arm in ARMS:
        rows = [scalar_metrics(block[arm]) for block in blocks]
        keys = set().union(*(row.keys() for row in rows))
        if arm != "std":
            keys |= set(report["std"]["scalars"])
        values = {key: [row.get(key, 0 if ".maps." in key else None) for row in rows]
                  for key in sorted(keys)}
        controls = [scalar_metrics(block["std"]) for block in blocks]
        paired = {}
        if arm != "std":
            for key, vv in values.items():
                bb = [row.get(key, 0 if ".maps." in key else None) for row in controls]
                paired[key] = bench.numeric_summary(
                    [a - b for a, b in zip(vv, bb, strict=True) if a is not None and b is not None])
        warm = [row["latency_ms"] for block in blocks
                for row in block[arm]["latency"]["warm_reopens"]]
        report[arm] = {
            "scalars": {key: bench.numeric_summary(vv) for key, vv in values.items()},
            "paired_delta_from_std": paired,
            "warm_reopen_all_observations_ms": bench.numeric_summary(warm),
            "warm_reopen_independent_sessions": len(blocks),
        }
    return report


def paired_contrast(blocks, before, after):
    pairs = [(scalar_metrics(block[before]), scalar_metrics(block[after])) for block in blocks]
    keys = sorted(set().union(*(a.keys() | b.keys() for a, b in pairs)))
    report = {}
    for key in keys:
        missing = 0 if ".maps." in key else None
        inputs = [(a.get(key, missing), b.get(key, missing)) for a, b in pairs]
        report[key] = bench.numeric_summary([y - x for x, y in inputs
                                             if x is not None and y is not None])
    return report


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--source-sha", required=True)
    parser.add_argument("--blocks", type=int, choices=(4, 6, 8, 10), default=6)
    parser.add_argument("--reopens", type=int, choices=range(4, 9), default=4)
    args = parser.parse_args(argv)
    if not re.fullmatch(r"[a-f0-9]{40}", args.source_sha):
        parser.error("provide the full commit ID of the instrumented worktree")
    for name in ("binary", "pointer", "keyboard", "tray"):
        path = getattr(args, name).resolve()
        if not path.is_file() or not os.access(path, os.X_OK):
            parser.error(f"--{name} must name a built executable")
        setattr(args, name, path)
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not re.fullmatch(r"lvp_icd.*\.json", icd.name) or not icd.is_file():
        parser.error("set VK_DRIVER_FILES to one absolute lvp_icd*.json manifest")
    args.icd = icd
    return args


def main():
    bench.hosted_only()
    args = parse_args()
    args.out.mkdir(parents=True, mode=0o700)
    original_hash = bench.file_digest(args.binary)
    order = list(block_order(args.blocks))
    bench.write_json(args.out / "metadata.json", {
        "source_sha": args.source_sha, "binary_sha256": original_hash,
        "machine": bench.machine_info(SimpleNamespace(renderer=RENDERER)),
        "run": {key: os.environ.get(key) for key in
                ("GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT", "GITHUB_JOB", "GITHUB_SHA")},
        "arms": ARMS, "order": order, "reopens_per_session": args.reopens,
        "fixture": {"name": "bar-worst", "visible": True, "tray_items": 8, "extra_apps": 237},
        "memory_scope": "RSHELL process tree only; cgroup CPU, sampled PSS/RSS; no hardware VRAM",
        "quiet_s": QUIET_S, "settle_s": SETTLE_S,
        "counts": "p50 median; p95 nearest-rank; warm events within a session are correlated",
        "latency_scope": "separate private sessions with no periodic memory profiler; "
                         "evicts only a private executable copy, not kernel/driver/shader caches; "
                         "timestamps completion of grim observation (up to one probe period+overhead), "
                         "not actual scanout; all arms include one post-present marker",
        "memory_sampling_scope": "periodic rollup during steady phases only; "
                                 "sampled peak is not a transient or startup peak; full maps after window",
    })
    blocks = []
    for index, row in enumerate(order, 1):
        block = {}
        for position, arm in enumerate(row, 1):
            for mode in (("latency", "memory") if index % 2 else ("memory", "latency")):
                print(f"block {index}/{args.blocks} position {position}: {arm} {mode}", flush=True)
                output = args.out / f"block-{index:02d}" / arm / mode
                output.mkdir(parents=True, mode=0o700)
                # Copy separately for each trial; page-cache advice never touches the built binary.
                with tempfile.TemporaryDirectory(prefix="rshell-memory-exe-") as scratch:
                    binary = Path(scratch) / "start-menu"
                    shutil.copy2(args.binary, binary)
                    if bench.file_digest(binary) != original_hash:
                        raise RuntimeError("private executable differs from the measured binary")
                    result = run_session(args, binary, arm, mode, output)
                bench.write_json(output / "result.json", result)
                block.setdefault(arm, {})[mode] = result
        blocks.append(block)
    bench.write_json(args.out / "summary.json", summarize(blocks))
    contrasts = {
        "vulkan_only_standard_pool": ("std", "vk-default-pool"),
        "vulkan_only_small_pool": ("mixed-small-pool", "vk-small-pool"),
        "smaller_pool_mixed_route": ("std", "mixed-small-pool"),
        "smaller_pool_vulkan_only": ("vk-default-pool", "vk-small-pool"),
    }
    bench.write_json(args.out / "factorial-deltas.json", {
        name: paired_contrast(blocks, *arms) for name, arms in contrasts.items()
    })


if __name__ == "__main__":
    main()
