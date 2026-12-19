#!/usr/bin/env python3
"""Same-VM A/B for expiring secondary menu icons; the renderer never sleeps."""
import argparse
import json
import math
import os
from pathlib import Path
import statistics
import time

import bench_github as bench
import bench_maps
import bench_proc
from bench_residency import plan
from ui_lab import open_lab
from ui_smoke import rgb_count

TTL_MS = 3000
PAUSE_S = 7
GROUPS = 12
ICONS_PER_GROUP = 12
GROUP_COLORS = [(248, 36 + 15 * i, 19 + 17 * (11 - i)) for i in range(GROUPS)]


def instrument_fixture(lab):
    apps = lab.directory / "data/applications"
    icons = lab.directory / "research-icons"
    icons.mkdir()
    for group, color in enumerate(GROUP_COLORS):
        fill = "#%02x%02x%02x" % color
        for index in range(ICONS_PER_GROUP):
            ident = f"cache-study-{group:02}-{index:02}"
            icon = icons / f"{ident}.svg"
            icon.write_text(
                '<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">'
                f'<rect x="4" y="4" width="56" height="56" rx="8" fill="{fill}"/>'
                f'<circle cx="{12 + index}" cy="32" r="3" fill="#ffffff"/></svg>\n'
            )
            (apps / f"{ident}.desktop").write_text(
                f"[Desktop Entry]\nType=Application\nName=cachegroup{group:02} Item {index:02}\n"
                f"Exec=/bin/true\nIcon={icon}\n"
            )


def send_keyboard(lab, payload):
    bench.require_ack(lab.directory / "keyboard.sock", json.dumps(payload))


def search(lab, group):
    started = bench.monotonic()
    send_keyboard(lab, {"text": f"cachegroup{group:02}"})
    distinct_icon = lambda rows: rgb_count(rows, GROUP_COLORS[group]) > 120  # noqa: E731
    return bench.first_frame(lab, "search result icon", bench.SEARCH_ICON, distinct_icon, started)


def complete_tree(group, root_pid):
    point = bench_proc.sample(group, root_pid)
    if point["pss_kib"] is None or point["rss_kib"] is None:
        raise RuntimeError(f"unable to sample the whole process tree: {point}")
    return point


def switches(pids):
    # These are observed context switches per thread, not kernel scheduler
    # wakeup events. Don't silently subtract across different thread sets.
    results = {}
    for pid in pids:
        for thread in Path(f"/proc/{pid}/task").iterdir():
            try:
                tid = int(thread.name)
                identity, _, _ = bench_proc._stat(thread.parent, tid)
                rows = (thread / "status").read_text().splitlines()
            except FileNotFoundError:
                continue
            counts = {name: int(value.strip()) for row in rows
                      for name, sep, value in [row.partition(":")] if sep and name in
                      ("voluntary_ctxt_switches", "nonvoluntary_ctxt_switches")}
            if len(counts) != 2:
                raise RuntimeError("thread context-switch counters unavailable")
            results[(pid, tid, identity)] = counts
    return results


def saved_maps(directory, label, group, pid):
    report = bench_maps.sample(group, pid)
    if not report["available"]:
        raise RuntimeError(f"missing stage mapping attribution: {report}")
    target = directory / "proc" / label
    target.mkdir(parents=True)
    for name in report["processes"]:
        proc = Path("/proc") / str(name)
        for file in ("smaps", "smaps_rollup"):
            (target / f"{name}.{file}").write_bytes((proc / file).read_bytes())
    bench.write_json(target / "maps.json", report)


def trial(args, role, number):
    directory = args.out / "trials" / f"pair-{number:02}" / role
    with bench.daemon_group() as (group, membership), open_lab(
        args.binary, size=bench.SIZE, fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray, tray_count=8, extra_apps=237,
        artifacts=directory, defer_daemon=True,
    ) as lab:
        # Everything apart from the one policy bit is identical.
        lab.env.pop("RSHELL_RESEARCH_IDLE_ICON_TTL_MS", None)
        lab.env.pop("START_MENU_DEBUG", None)
        bench.configure_gpu_policy(lab.env, "default")
        if role == "candidate":
            lab.env["RSHELL_RESEARCH_IDLE_ICON_TTL_MS"] = str(TTL_MS)
        instrument_fixture(lab)
        daemon, _, boot = bench.gated_launch(lab, group, membership)
        lab.wait("RSHELL socket", lambda: bench.is_socket(lab.ipc))
        first_bar = bench.first_frame(lab, "first bar", bench.BAR, bench.color_plate,
                                      boot["exec_observed_ns"])
        first = bench.user_action(lab, "show")
        for group_no in range(GROUPS):
            search(lab, group_no)
            send_keyboard(lab, {"keys": ["Escape"]})
        opened = complete_tree(group, daemon.pid)
        if number == 1:
            saved_maps(directory, "menu_open_after_searches", group, daemon.pid)
        bench.user_action(lab, "hide")
        lab.capture(lab.directory / "bar-ready.png", bench.VISUAL_STATES["bar"])
        start = complete_tree(group, daemon.pid)
        before_switches = switches(start["pids"])
        deadline = time.monotonic() + PAUSE_S
        samples = [start]
        while residual := max(0, deadline - time.monotonic()):
            time.sleep(min(residual, 0.25))
            samples.append(complete_tree(group, daemon.pid))
        end = samples[-1]
        after_switches = switches(end["pids"])
        if start["pid_start_ticks"] != end["pid_start_ticks"]:
            raise RuntimeError("daemon tree changed while expiring caches")
        events = None
        if before_switches.keys() == after_switches.keys():
            events = {key: sum(after_switches[t][key] - before_switches[t][key]
                               for t in before_switches) for key in
                      ("voluntary_ctxt_switches", "nonvoluntary_ctxt_switches")}
            if any(value < 0 for value in events.values()):
                events = None
        logs = (lab.directory / "daemon.log").read_text().splitlines()
        marker = "rshell-research: released secondary raster entries="
        released = [int(x.removeprefix(marker)) for x in logs if x.startswith(marker)]
        if (role == "base" and released) or (role == "candidate" and
                                             (len(released) != 1 or released[0] < GROUPS)):
            raise RuntimeError(f"unexpected expiry marker: {role} {released}")
        if number == 1:
            saved_maps(directory, "visible_ready_idle", group, daemon.pid)
        reopen = bench.user_action(lab, "show")
        lab.capture(lab.directory / "reopened.png", bench.VISUAL_STATES["menu"])
        first_research_result = search(lab, 0)
        return {"role": role, "pair": number, "boot": boot, "first_bar": first_bar,
                "first_menu": first, "opened": opened, "idle": bench.phase_metrics(start, end, samples),
                "samples": samples, "end": end, "context_switches": events, "released": released,
                "reopen": reopen, "first_search_result_after_reopen": first_research_result}


def quantiles(values):
    data = sorted(v for v in values if v is not None)
    if not data:
        return None
    return {"n": len(data), "p50": statistics.median(data),
            "p95": data[math.ceil(0.95 * len(data)) - 1],
            "p99_observed": data[math.ceil(0.99 * len(data)) - 1],
            "p99_adequate_sample": len(data) >= 100}


def summarize(trials):
    cells = {}
    for trial in trials:
        pair = cells.setdefault(trial["pair"], {})
        if trial["role"] in pair:
            raise ValueError("duplicate role in pair")
        pair[trial["role"]] = trial
    if not cells or any(set(pair) != {"base", "candidate"} for pair in cells.values()):
        raise ValueError("benchmark must include both arms for every pair")
    names = {
        "ready_end_pss_mib": lambda t: t["end"]["pss_kib"] / 1024,
        "ready_end_rss_mib": lambda t: t["end"]["rss_kib"] / 1024,
        "open_pss_mib": lambda t: t["opened"]["pss_kib"] / 1024,
        "idle_cpu_percent_one_core": lambda t: 100 * t["idle"]["cpu_tree_cores"],
        "voluntary_switches_per_sec": lambda t: None if t["context_switches"] is None else
        1000 * t["context_switches"]["voluntary_ctxt_switches"] / t["idle"]["elapsed_ms"],
        "first_bar_ms": lambda t: t["first_bar"]["latency_ms"],
        "first_menu_after_bar_ms": lambda t: t["first_menu"]["latency_ms"],
        "reopen_ms": lambda t: t["reopen"]["latency_ms"],
        "search_icon_ms": lambda t: t["first_search_result_after_reopen"]["latency_ms"],
    }
    out = {}
    for name, getter in names.items():
        a = [getter(pair["base"]) for pair in cells.values()]
        b = [getter(pair["candidate"]) for pair in cells.values()]
        out[name] = {"base": quantiles(a), "candidate": quantiles(b),
                     "paired_delta": quantiles([y - x for x, y in zip(a, b)
                                                if x is not None and y is not None])}
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--pairs", type=int, choices=range(2, 9), default=4)
    args = parser.parse_args()
    args.renderer = "software-lavapipe"
    bench.hosted_only()
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.match("lvp_icd*.json") or not icd.is_file():
        parser.error("set VK_DRIVER_FILES to a private-test single Lavapipe ICD")
    for name in ("binary", "pointer", "keyboard", "tray", "out"):
        setattr(args, name, getattr(args, name).resolve())
    args.out.mkdir(parents=True)
    bench.write_json(args.out / "metadata.json", {
        "run_id": os.environ.get("GITHUB_RUN_ID"), "sha": os.environ.get("GITHUB_SHA"),
        "machine": bench.machine_info(args), "elf_sha256": bench.file_digest(args.binary),
        "memory_scope": "dedicated application tree cgroup with PSS/RSS rollups",
        "gpu_scope": "no physical GPU or VRAM; software compositing and rendering",
        "workload": {"groups": GROUPS, "icons_per_group": ICONS_PER_GROUP, "pairs": args.pairs,
                     "icon_ttl_ms": TTL_MS, "measurement_pause_s": PAUSE_S,
                     "fixed_fixture": "bar-worst, default GPU policy, 8 tray items"},
    })
    trials = []
    for number, role in plan(args.pairs):
        print(f"staged idle: pair {number}/{args.pairs}, {role}", flush=True)
        result = trial(args, role, number)
        trials.append(result)
        with (args.out / "trials.jsonl").open("a") as out:
            out.write(json.dumps(result, allow_nan=False) + "\n")
    result = summarize(trials)
    bench.write_json(args.out / "summary.json", result)
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
