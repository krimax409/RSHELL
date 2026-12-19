#!/usr/bin/env python3
"""Measure one scenario × pause A/B cell on a private GitHub-hosted VM."""
import argparse
import json
import os
from pathlib import Path
import shlex
import time
from ui_lab import SIGNATURE

import bench_github as bench
import bench_proc
from ui_lab import open_lab, pointer_command

SCENARIOS = ("visible-bar", "hidden-autohide", "fresh-no-bar", "closed-no-bar")
PAUSES = (1, 10, 60, 300)


def plan(pairs):
    for pair in range(1, pairs + 1):
        for role in (("base", "candidate") if pair % 2 else ("candidate", "base")):
            yield pair, role


def prepare(lab, scenario, started):
    bar_visible = lambda: bench.first_frame(lab, "bar visible", bench.BAR, bench.color_plate, started)
    if scenario == "hidden-autohide":
        width, height = lab.size
        side = 0

        def reveal():
            nonlocal side
            # IPC can be ready before Wayland has mapped the 2px hit area.
            # Retry motion only in this untimed warm-up, not in the timed reveal.
            side ^= 1
            pointer_command(lab.directory / "pointer.pipe",
                            ("abs", str(width // 2 + side * 4), str(height - 1)))
            return bench.color_plate(bench.frame_at(lab, bench.BAR)[2])

        lab.wait("bar revealed by edge input", reveal)
        pointer_command(lab.directory / "pointer.pipe", ("abs", "20", "20"))
    elif scenario == "visible-bar":
        bar_visible()
    if scenario != "fresh-no-bar":
        # These cells are true reopen tests: close one visible menu before the pause.
        bench.user_action(lab, "show")
        bench.user_action(lab, "hide")

    bench.first_frame(lab, "menu closed", bench.MENU_BADGE,
                      lambda rows: not bench.color_plate(rows), started)
    if scenario != "visible-bar":
        bench.first_frame(lab, "bar hidden", bench.BAR,
                          lambda rows: not bench.color_plate(rows), started)


def verify_idle_frame(lab, scenario):
    _, _, menu = bench.frame_at(lab, bench.MENU_BADGE)
    _, _, bar = bench.frame_at(lab, bench.BAR)
    if bench.color_plate(menu) or bench.color_plate(bar) != (scenario == "visible-bar"):
        lab.capture(lab.directory / "unexpected-idle.png")
        raise RuntimeError(f"idle frame no longer matches scenario {scenario}")


def hidden_replay(lab, group, pid):
    """Replay Hyprland events while the bar stays hidden and the pointer stays away."""
    hypr = lab.directory / "r" / "hypr" / SIGNATURE / ".socket.sock"
    def status():
        return json.loads(bench.ready_request(hypr, "bench/status"))
    lab.wait("mock Hyprland event listener", lambda: status()["listeners"] > 0)

    sampler = bench.Samples(group, pid, "software-lavapipe")
    start = sampler.sample("hidden_replay:start")
    sampler.thread.start()
    try:
        bench.require_ack(hypr, "bench/start")
        lab.wait("all hidden-bar events replayed", lambda: (
            (s := status())["sent"] == len(bench.EVENTS) and not s["running"] and s["snapshot_after_burst"]
        ))
        end = sampler.sample("hidden_replay:end")
    finally:
        sampler.close()
    verify_idle_frame(lab, "hidden-autohide")
    return bench.phase_metrics(start, end, sampler.raw)


def replay_events(scenario, pause):
    return bench.EVENTS if scenario == "hidden-autohide" and pause == 1 else None


def run(args, binary, pair, role):
    with bench.daemon_group() as (group, membership), open_lab(
        binary, size=bench.SIZE, fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray, tray_count=8,
        bar={"autohide": args.scenario == "hidden-autohide"}, defer_daemon=True,
        extra_apps=237, artifacts=args.out / "frames" / role / f"pair-{pair:02}",
        events=replay_events(args.scenario, args.pause),
    ) as lab:
        bench.configure_gpu_policy(lab.env, args.gpu_policy)
        lab.env.pop("START_MENU_DEBUG", None)
        if args.scenario.endswith("no-bar"):
            # Enter the cgroup via the same gated exec; the wrapper replaces
            # itself and only adds --no-bar to the daemon invocation.
            wrapper = lab.directory / "no-bar"
            quote = shlex.quote(str(binary))
            wrapper.write_text(f'#!/bin/sh\nif [ "$1" = daemon ]; then exec {quote} "$@" --no-bar; fi\n'
                               f'exec {quote} "$@"\n')
            wrapper.chmod(0o700)
            lab.binary = wrapper
        daemon, _, boot = bench.gated_launch(lab, group, membership)
        lab.wait("RSHELL socket", lambda: bench.is_socket(lab.ipc))
        prepare(lab, args.scenario, boot["exec_observed_ns"])
        before = bench_proc.sample(group, daemon.pid)
        deadline = time.monotonic() + args.pause
        samples = [before]
        # Fixed sleeping measurement, not continuous frame capture or artificial
        # input. The one post-idle compositor validation is outside CPU sampling.
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            time.sleep(min(1.0, remaining))
            if daemon.poll() is not None:
                raise RuntimeError("RSHELL exited during residency pause")
            samples.append(bench_proc.sample(group, daemon.pid))
        after = bench_proc.sample(group, daemon.pid)
        samples.append(after)
        metrics = bench.phase_metrics(before, after, samples)
        if (before["daemon_start_ticks"] is None or
                before["daemon_start_ticks"] != after["daemon_start_ticks"] or
                metrics["cpu_tree_ms"] is None or metrics["pss_kib_median_sampled"] is None):
            raise RuntimeError("missing or changed daemon accounting during idle")
        verify_idle_frame(lab, args.scenario)
        reopen = bench.user_action(lab, "show")
        lab.capture(lab.directory / "reopened.png")
        result = {"role": role, "pair": pair, "pause_requested_s": args.pause,
                  "pause_to_show_request_ms": (reopen["request_ns"] - before["t_ns"]) / 1e6,
                  "reopen": reopen, "idle": metrics, "samples": samples}
        if args.scenario == "hidden-autohide" and args.pause == 1:
            bench.user_action(lab, "hide")
            bench.first_frame(lab, "bar rehidden", bench.BAR,
                              lambda rows: not bench.color_plate(rows), time.monotonic_ns())
            result["hidden_replay"] = hidden_replay(lab, group, daemon.pid)
            width, height = lab.size
            start_edge = time.monotonic_ns()
            pointer_command(lab.directory / "pointer.pipe", ("abs", str(width // 2), str(height - 1)))
            result["edge_reveal"] = bench.first_frame(lab, "bar revealed after event burst", bench.BAR,
                                                       bench.color_plate, start_edge)
        return result


def paired_summary(trials):
    pairs = {}
    for trial in trials:
        by_role = pairs.setdefault(trial["pair"], {})
        if trial["role"] in by_role:
            raise ValueError("duplicate role in residency pair")
        by_role[trial["role"]] = trial
    if not pairs or any(set(by_role) != {"base", "candidate"} for by_role in pairs.values()):
        raise ValueError("incomplete residency A/B pairing")
    fields = {
        "open_to_visible_ms": lambda t: t["reopen"]["latency_ms"],
        **{key: lambda t, key=key: t["idle"].get(key)
           for key in ("cpu_tree_ms", "cpu_tree_cores", "rss_kib_peak_sampled", "rss_kib_median_sampled",
                       "pss_kib_peak_sampled", "pss_kib_median_sampled")},
    }
    if any("hidden_replay" in trial for trial in trials):
        fields.update({
            "hidden_replay_cpu_tree_ms": lambda t: t["hidden_replay"]["cpu_tree_ms"],
            "hidden_replay_pss_kib_median": lambda t: t["hidden_replay"]["pss_kib_median_sampled"],
            "edge_to_visible_ms": lambda t: t["edge_reveal"]["latency_ms"],
        })
    result = {}
    for key, value in fields.items():
        a = [value(p["base"]) for p in pairs.values()]
        b = [value(p["candidate"]) for p in pairs.values()]
        result[key] = {"base": bench.numeric_summary(a), "candidate": bench.numeric_summary(b),
                       "paired_delta": bench.numeric_summary(
                           [y - x for x, y in zip(a, b) if x is not None and y is not None])}
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "candidate", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    for name in ("base-sha", "candidate-sha"):
        parser.add_argument(f"--{name}", required=True)
    parser.add_argument("--scenario", choices=SCENARIOS, required=True)
    parser.add_argument("--pause", type=int, choices=PAUSES, required=True)
    parser.add_argument("--pairs", type=int, choices=range(2, 9), default=2)
    parser.add_argument("--gpu-policy", choices=("default", "vulkan-preferred"), default="default")
    args = parser.parse_args()
    args.renderer = "software-lavapipe"
    bench.hosted_only()
    vk = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not vk.is_absolute() or not vk.match("lvp_icd*.json") or not vk.is_file():
        parser.error("set VK_DRIVER_FILES to the absolute path of a single Lavapipe ICD")
    for key in ("base", "candidate", "pointer", "keyboard", "tray"):
        p = getattr(args, key).resolve()
        if not p.is_file() or not os.access(p, os.X_OK):
            parser.error(f"{key} must name a built executable")
        setattr(args, key, p)
    args.out.mkdir(parents=True, exist_ok=False)
    bench.write_json(args.out / "metadata.json", {
        "scope": "Residency diagnostic; Sway/Pixman with mock Hyprland, not a physical GPU test",
        "machine": bench.machine_info(args), "scenario": args.scenario,
        "pause_s": args.pause, "pairs": args.pairs, "gpu_policy": args.gpu_policy,
        "run_id": os.environ.get("GITHUB_RUN_ID"), "job": os.environ.get("GITHUB_JOB"),
        "arms": {role: {"sha": getattr(args, role + "_sha"), "sha256": bench.file_digest(getattr(args, role))}
                 for role in ("base", "candidate")},
    })
    trials = []
    for pair, role in plan(args.pairs):
        print(f"{args.scenario} {args.pause}s: pair {pair}/{args.pairs} {role}", flush=True)
        trial = run(args, getattr(args, role), pair, role)
        trials.append(trial)
        with (args.out / "trials.jsonl").open("a") as out:
            out.write(json.dumps(trial, allow_nan=False) + "\n")
    summary = paired_summary(trials)
    bench.write_json(args.out / "summary.json", summary)
    def cell(value):
        return "n/a" if not value["n"] else f'{value["p50"]:.2f} / {value["p95"]:.2f} (n={value["n"]})'
    lines = [f"### Residency diagnostic: {args.scenario}, {args.pause} s", "",
             "One VM, alternating paired roles. Values are p50 / nearest-rank p95; p95 can be the maximum.",
             "Software fixture; no VRAM measurement or native Hyprland preview validation.", "",
             "| Metric | Base | Candidate | Paired candidate − base |", "| --- | ---: | ---: | ---: |"]
    for key, row in summary.items():
        lines.append("| " + " | ".join([key, *(cell(row[k]) for k in ("base", "candidate", "paired_delta"))]) + " |")
    report = "\n".join(lines) + "\n"
    (args.out / "report.md").write_text(report)
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(path).open("a") as out:
            out.write(report)


if __name__ == "__main__":
    main()
