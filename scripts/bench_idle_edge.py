#!/usr/bin/env python3
"""Compare warm autohide with true worker teardown, not with a visible bar."""
import argparse
import json
import os
from pathlib import Path
import time

import bench_github as bench
import bench_input
import bench_proc
from bench_residency import plan
from gridlines import read_png
from ui_lab import open_lab, pointer_command

IDLE_S = 4


def move(lab, x, y):
    pointer_command(lab.directory / "pointer.pipe", ("abs", str(x), str(y)))


def visible(lab, want, started, *, output=0):
    width, height = lab.size
    region = f"{width * output + 288},{height - 36} 576x31"
    return bench.first_frame(lab, f"bar output {output+1} {'visible' if want else 'hidden'}",
                             region, lambda rows: bench.color_plate(rows) == want, started)


def verify_hidden(lab, outputs):
    # Don't count a loading / blank capture as idle: assert both a closed
    # launcher and a hidden bar after a proven working menu in this session.
    for index in range(outputs):
        visible(lab, False, bench.monotonic(), output=index)
    bench.first_frame(lab, "launcher closed", bench.MENU_BADGE,
                      lambda rows: not bench.color_plate(rows), bench.monotonic())


def first_click(lab, *, output=0, prefix='steady'):
    width = lab.size[0]
    target_img = lab.directory / f"{prefix}-start-button.png"
    y = lab.size[1] - 46
    lab.capture(target_img, f"{output * width},{y} {width}x46")
    x, y = bench_input.paper_plate(read_png(target_img))
    pointer = lab.directory / "pointer.pipe"
    x += width * output
    move(lab, x, y)
    # This is the first click after wake, with no retry. A screenshot alone
    # cannot prove the overlay let the worker accept it.
    start = bench.monotonic()
    pointer_command(pointer, ("click", "left"))
    # The mock Hyprland focus is set to the first output; only time a click
    # and search there. Second-output edge wake is a separate sanity capture.
    first = bench.first_frame(lab, "first click opened launcher", bench.MENU_BADGE,
                              bench.color_plate, start, timeout=1.5)
    bench_input.key(lab, text="telegram")
    search = bench.first_frame(lab, "first click transferred keyboard focus",
                               bench.SEARCH_ICON, bench.green_icon, start)
    return first, search


def trial(args, pair, role):
    binary = args.worker if role == "base" else args.edge
    outputs = args.outputs
    with bench.daemon_group() as (group, membership), open_lab(
        binary, size=bench.SIZE, fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray, tray_count=8, extra_apps=237,
        defer_daemon=True, bar={"autohide": True}, second_output=outputs == 2,
        artifacts=args.out / "trials" / f"pair-{pair:02}" / role,
    ) as lab:
        lab.env.pop("START_MENU_DEBUG", None)
        bench.configure_gpu_policy(lab.env, "default")
        lab.env["RSHELL_EDGE_TEST_WORKER"] = str(args.worker)
        lab.env.pop("RSHELL_EDGE_TEST_GUARDED", None)
        if role == "candidate" and args.activation == "guarded":
            lab.env["RSHELL_EDGE_TEST_GUARDED"] = "1"
        ctl = lab.directory / "r/edge-control"
        width, height = lab.size
        move(lab, 18, 18)
        daemon, _, boot = bench.gated_launch(lab, group, membership)
        if role == "candidate":
            lab.wait("native SHM strips", lambda: bench.is_socket(ctl) and
                     f"rshell-edge: ready outputs={outputs}" in (lab.directory / "daemon.log").read_text())
        else:
            lab.wait("resident worker IPC", lambda: bench.is_socket(lab.ipc))

        # Confirm both configurations really presented a bar/menu in their
        # own isolated session before comparing hidden, previously-used idle.
        moved = 0

        def warm():
            nonlocal moved
            moved ^= 1
            move(lab, width // 2 + moved * 4, height - 1)
            _, _, image = bench.frame_at(lab, bench.BAR)
            return bench.color_plate(image)

        lab.wait("warm bar from actual Wayland edge", warm)
        time.sleep(0.18)  # Only the untimed preparation, never the wake sample.
        first_click(lab)
        bench_input.key(lab, keys=["Escape", "Escape"])
        move(lab, 18, 18)
        verify_hidden(lab, outputs)
        if role == "candidate":
            bench.require_ack(ctl, "sleep")
            time.sleep(0.10)
        before = bench_proc.sample(group, daemon.pid)
        if role == "candidate" and (before["pids"] != [daemon.pid] or lab.ipc.exists()):
            raise RuntimeError(f"GPU child must be absent in sleeping sample: {before}")
        verify_hidden(lab, outputs)

        time.sleep(IDLE_S)
        after = bench_proc.sample(group, daemon.pid)
        if before["pid_start_ticks"] != after["pid_start_ticks"] or before["pss_kib"] is None or after["pss_kib"] is None:
            raise RuntimeError("idle PID identity or map coverage changed")
        if pair == 1:
            raw = args.out / "proc" / role
            raw.mkdir(parents=True)
            for pid in after["pids"]:
                for filename in ("smaps", "smaps_rollup"):
                    (raw / f"{pid}.{filename}").write_bytes(Path(f"/proc/{pid}/{filename}").read_bytes())

        # Short brush should not reveal or spawn a renderer before the 80 ms dwell.
        move(lab, width // 2, height - 1)
        time.sleep(0.022)
        move(lab, 20, 20)
        time.sleep(0.19)
        verify_hidden(lab, outputs)
        post_brush = bench_proc.sample(group, daemon.pid)
        if role == "candidate" and (post_brush["pids"] != [daemon.pid] or lab.ipc.exists()):
            raise RuntimeError("cancelled edge dwell started a renderer")

        # For dual-output run, prove the second output actually wakes once.
        # Root/position checks still run on both outputs; timings for primary
        # click and secondary reveal are kept distinct.
        secondary_reveal = None
        if outputs == 2:
            start = bench.monotonic()
            move(lab, width + width // 2, height - 1)
            secondary_reveal = visible(lab, True, start, output=1)
            lab.capture(lab.directory / "second-output.png", f"{width},0 {width}x{height}")
            move(lab, 18, 18)
            verify_hidden(lab, outputs)
            if role == "candidate":
                bench.require_ack(ctl, "sleep")
                time.sleep(0.10)

        sampler = bench.Samples(group, daemon.pid, "software-lavapipe")
        sampler.sample("wake:before")
        sampler.thread.start()
        try:
            start = bench.monotonic()
            move(lab, width // 2, height - 1)
            reveal = visible(lab, True, start)
            # Record the early click as its own test. If it lands on another
            # element during layout settlement, retain the miss and its frames.
            # A second click is diagnostic only and never repairs early success.
            miss = None
            try:
                first, focus = first_click(lab, prefix="wake")
                recovery = None
            except RuntimeError as err:
                first = focus = None
                miss = str(err)
                lab.capture(lab.directory / "failed-early-click.png")
                # The warmed bar may have collapsed during the failure wait;
                # reveal it again before the separately reported control click.
                move(lab, width // 2, height - 1)
                visible(lab, True, bench.monotonic())
                fallback_first, fallback_focus = first_click(lab, prefix="recovery")
                recovery = {"first_click": fallback_first, "focus": fallback_focus}
            sampler.sample("wake:after")
        finally:
            sampler.close()
        lab.capture(lab.directory / "after-wake.png")
        return {
            "role": role, "pair": pair, "boot": boot, "idle": bench.phase_metrics(before, after, [before, after]),
            "idle_samples": [before, after], "short_dwell_cancelled": True,
            "wake_start_ns": start, "bar_reveal": reveal, "second_output_reveal": secondary_reveal,
            "first_click": first, "first_search_focus": focus, "early_click_miss": miss,
            "independent_later_control_click": recovery,
            "edge_to_first_click_menu_ms": (first["observed_frame_ns"] - start) / 1e6 if first else None,
            "edge_to_search_accepted_ms": (focus["observed_frame_ns"] - start) / 1e6 if focus else None,
            "wake_samples": sampler.raw,
        }


def summarize(trials):
    cells = {}
    for trial in trials:
        cells.setdefault(trial["pair"], {})[trial["role"]] = trial
    if not cells or any(set(p) != {"base", "candidate"} for p in cells.values()):
        raise RuntimeError("incomplete warm-hidden / sleeping-hidden pair")
    cols = {
        "hidden_pss_mib": lambda t: t["idle"]["pss_kib_median_sampled"] / 1024,
        "hidden_rss_mib": lambda t: t["idle"]["rss_kib_median_sampled"] / 1024,
        "idle_cpu_percent_one_core": lambda t: 100 * t["idle"]["cpu_tree_cores"],
        "edge_to_first_bar_ms": lambda t: t["bar_reveal"]["latency_ms"],
        "first_click_to_menu_ms": lambda t: t["first_click"]["latency_ms"] if t["first_click"] else None,
        "edge_to_click_menu_ms": lambda t: t["edge_to_first_click_menu_ms"],
        "edge_to_search_accepted_ms": lambda t: t["edge_to_search_accepted_ms"],
        "peak_wake_pss_mib": lambda t: max(p["pss_kib"] for p in t["wake_samples"]
                                         if p["pss_kib"] is not None) / 1024,
    }
    out = {"early_clicks": {
        role: {"n": len(cells), "misses": sum(bool(p[role]["early_click_miss"]) for p in cells.values())}
        for role in ("base", "candidate")
    }}
    for name, value in cols.items():
        a = [value(p["base"]) for p in cells.values()]
        b = [value(p["candidate"]) for p in cells.values()]
        out[name] = {"warm_hidden": bench.numeric_summary(a), "sleeping_hidden": bench.numeric_summary(b),
                     "paired_delta": bench.numeric_summary([y - x for x, y in zip(a, b)
                                                             if x is not None and y is not None])}
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("worker", "edge", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--pairs", type=int, choices=range(2, 9), default=4)
    parser.add_argument("--outputs", choices=(1, 2), type=int, default=1)
    parser.add_argument("--activation", choices=("eager", "guarded"), default="guarded")
    args = parser.parse_args()
    args.renderer = "software-lavapipe"
    bench.hosted_only()
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.match("lvp_icd*.json") or not icd.is_file():
        parser.error("set VK_DRIVER_FILES to a private-test single Lavapipe ICD")
    for name in ("worker", "edge", "pointer", "keyboard", "tray", "out"):
        setattr(args, name, getattr(args, name).resolve())
    args.out.mkdir(parents=True)
    bench.write_json(args.out / "metadata.json", {
        "run_id": os.environ.get("GITHUB_RUN_ID"), "sha": os.environ.get("GITHUB_SHA"),
        "machine": bench.machine_info(args), "elf_sha256": {name: bench.file_digest(getattr(args, name))
                                                            for name in ("edge", "worker")},
        "warm_and_sleep_use_same_worker_elf": True, "activation": args.activation, "outputs": args.outputs, "pairs": args.pairs,
        "scope": "experimental fully-hidden bar only; lab orchestrates safe worker sleep; all RSHELL PIDs counted",
        "limitations": [
            "no physical GPU or VRAM; Sway/Pixman + Lavapipe",
            "fixed lab outputs; no hotplug, persistent SNI ownership, offscreen state migration or production key routing",
            "first click immediately after observed bar; misses counted separately from successful latencies",
            "a later diagnostic click never counts as success for the initial press",
            "edge uses Wayland SHM, no cached screenshot or hitbox above mapped worker",
        ],
    })
    trials = []
    for pair, role in plan(args.pairs):
        print(f"hidden edge test: pair {pair}/{args.pairs}, {role}, outputs={args.outputs}", flush=True)
        result = trial(args, pair, role)
        trials.append(result)
        with (args.out / "trials.jsonl").open("a") as out:
            out.write(json.dumps(result, allow_nan=False) + "\n")
    result = summarize(trials)
    bench.write_json(args.out / "summary.json", result)
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
