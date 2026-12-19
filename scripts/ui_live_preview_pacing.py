"""One-VM A/B of actual changing preview frames and the capture worker's scheduling."""
import argparse
import json
import os
from pathlib import Path
import time

import bench_github as bench
from bench_residency import plan
from ui_lab import open_lab, pointer_command
from ui_live_preview import A, B, prepare_source, target_node
from ui_smoke import rgb_count

PAIRS = 6
UPDATES = 20
CROP = "552,610 48x32"


def worker_tid(proc):
    matches = []
    for thread in (proc / "task").iterdir():
        try:
            if (thread / "comm").read_text().strip() == "rshell-live-capture"[:15]:
                matches.append(int(thread.name))
        except FileNotFoundError:
            pass
    if len(matches) > 1:
        raise RuntimeError("two capture workers in a one-hover trial")
    return matches[0] if matches else None


def thread_accounting(proc, tid):
    root = proc / "task" / str(tid)
    status = {line.partition(":")[0]: line.partition(":")[2].strip()
              for line in (root / "status").read_text().splitlines()}
    return {name: int(status[name]) for name in
            ("voluntary_ctxt_switches", "nonvoluntary_ctxt_switches")}


def color_seen(lab, color, start):
    return bench.first_frame(lab, "requested preview pixels", CROP,
                             lambda rows: rgb_count(rows, color) >= 1200, start)


def trial(args, role, number):
    prepared = {}

    def prepare(lab, mock):
        prepared["identifier"], prepared["control"] = prepare_source(lab, mock, args.fixture)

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
        identifier, control = prepared["identifier"], prepared["control"]
        lab.wait("first warm still image", lambda: f"preview: {identifier} ->" in log.read_text())
        absent = lambda rows: max(rgb_count(rows, A), rgb_count(rows, B)) < 60
        bench.first_frame(lab, "preview initially absent", CROP, absent, bench.monotonic())
        fifo = lab.directory / "pointer.pipe"
        x, y = lab.size[0] // 2 + 23, lab.size[1] - 20
        first_begin = bench.monotonic()
        pointer_command(fifo, ("abs", str(x), str(y)))
        first = color_seen(lab, A, first_begin)
        lab.wait("real live stream started", lambda:
                 f"preview: live {identifier} start (poll false)" in log.read_text())
        proc = Path("/proc") / str(daemon.pid)
        tid = lab.wait("live-preview worker", lambda: worker_tid(proc))
        lab.capture(lab.directory / "first-live.png", "371,460 460x272")

        sampler = bench.Samples(group, daemon.pid, "software-lavapipe")
        sampler.thread.start()
        updates = []
        try:
            switches_before = thread_accounting(proc, tid)
            start = sampler.sample("changing:start")
            pending = control.with_suffix(".next")
            for i in range(UPDATES):
                selected, rgb = ("B", B) if i % 2 == 0 else ("A", A)
                wake = bench.monotonic()
                pending.write_text(selected + "\n")
                pending.replace(control)
                updates.append(color_seen(lab, rgb, wake))
                # Match the workload on both arms; give the stream enough time to
                # pace on ordinary unchanged frames between real content updates.
                time.sleep(0.18)
            end = sampler.sample("changing:end")
            switches_after = thread_accounting(proc, tid)
            if worker_tid(proc) != tid:
                raise RuntimeError("worker changed during sustained live frames")
        finally:
            sampler.close()
        if not (node := target_node(lab)) or not node.get("focused"):
            raise RuntimeError("preview stole keyboard focus")
        lab.capture(lab.directory / "changed-live.png", "371,460 460x272")
        leave = bench.monotonic()
        pointer_command(fifo, ("abs", "20", "20"))
        closed = bench.first_frame(lab, "preview gone", CROP, absent, leave)
        lab.wait("worker terminated after card closure", lambda: worker_tid(proc) is None)
        worker_stop_observed_ms = (bench.monotonic() - leave) / 1e6
        phase = bench.phase_metrics(start, end, sampler.raw)
        if phase["pss_kib_median_sampled"] is None or phase["cpu_tree_ms"] is None:
            raise RuntimeError("incomplete preview process tree accounting")
        elapsed_s = (end["t_ns"] - start["t_ns"]) / 1e9
        switches = {name: (switches_after[name] - value) / elapsed_s
                    for name, value in switches_before.items()}
        return {
            "role": role, "pair": number, "first": first, "updates": updates, "closed": closed,
            "worker_stop_observed_ms": worker_stop_observed_ms, "phase": phase, "samples": sampler.raw,
            "thread_switches_per_s": switches, "binary_sha256": bench.file_digest(binary),
        }


def setup(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "candidate", "pointer", "keyboard", "fixture", "out"):
        parser.add_argument(f"--{name}", type=lambda value: Path(value).resolve(), required=True)
    for name in ("base-sha", "candidate-sha"):
        parser.add_argument(f"--{name}", required=True)
    args = parser.parse_args(argv)
    args.renderer = "software-lavapipe"
    return args


def main():
    args = setup()
    bench.hosted_only()
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.match("lvp_icd*.json") or not icd.is_file():
        raise RuntimeError("set VK_DRIVER_FILES to a Lavapipe ICD")
    args.out.mkdir(parents=True, exist_ok=False)
    digests = {role: bench.file_digest(getattr(args, role)) for role in ("base", "candidate")}
    if len(set(digests.values())) != 2:
        raise RuntimeError("release ELFs must differ in this code-change A/B")
    bench.write_json(args.out / "metadata.json", {
        "scope": "Actual per-window software SHM live preview, no physical GPU or scan-out data",
        "machine": bench.machine_info(args), "sway_actual": bench.command_text("sway", "--version"),
        "baseline_sha": args.base_sha, "candidate_sha": args.candidate_sha,
        "binary_sha256": digests, "pairs": PAIRS, "updates_per_session": UPDATES,
        "switches": "Capture-thread voluntary/involuntary context switches per second: a scheduling proxy, not actual wakeups.",
        "target_fps": 30, "latency_scope": "Fixture file to exact changed pixels, plus first warm hover and close",
    })
    all_rows = []
    for number, role in plan(PAIRS):
        print(f"Preview pacing pair {number}/{PAIRS} {role}", flush=True)
        result = trial(args, role, number)
        all_rows.append(result)
        with (args.out / "trials.jsonl").open("a") as out:
            out.write(json.dumps(result, allow_nan=False) + "\n")
    output = {}
    for role in ("base", "candidate"):
        rows = [r for r in all_rows if r["role"] == role]
        output[role] = {
            "tree_cpu_percent_one_core": bench.numeric_summary(r["phase"]["cpu_tree_cores"] * 100 for r in rows),
            "pss_kib": bench.numeric_summary(r["phase"]["pss_kib_median_sampled"] for r in rows),
            "rss_kib": bench.numeric_summary(r["phase"]["rss_kib_median_sampled"] for r in rows),
            "first_hover_ms": bench.numeric_summary(r["first"]["latency_ms"] for r in rows),
            "update_ms": bench.numeric_summary(u["latency_ms"] for r in rows for u in r["updates"]),
            "close_ms": bench.numeric_summary(r["closed"]["latency_ms"] for r in rows),
            "stop_ms": bench.numeric_summary(r["worker_stop_observed_ms"] for r in rows),
            "worker_voluntary_switches_per_s": bench.numeric_summary(
                r["thread_switches_per_s"]["voluntary_ctxt_switches"] for r in rows),
            "worker_involuntary_switches_per_s": bench.numeric_summary(
                r["thread_switches_per_s"]["nonvoluntary_ctxt_switches"] for r in rows),
        }
    bench.write_json(args.out / "summary.json", output)


if __name__ == "__main__":
    main()
