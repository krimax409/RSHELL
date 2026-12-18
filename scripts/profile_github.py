#!/usr/bin/env python3
"""Attribution on an instrumented RSHELL build; not an official performance result."""

import argparse
from collections import Counter, defaultdict
import os
from pathlib import Path
import re
import shutil
import statistics
import tempfile
import time

import bench_github as bench
import bench_maps
import bench_proc

PHASE_RE = re.compile(r"^RSHELL-PHASE: (\d+) ([\w.]+)$")
SPAN_RE = re.compile(r"^RSHELL-SPAN: (\d+) (\d+) ([\w.]+)$")
NEEDED = ("main.enter", "ipc.bind.end", "gpui.app.ready", "bar.fonts.end",
          "bar.open.begin", "wgpu.first_present.requested")
INTERVALS = {
    "ipc_bind": ("ipc.bind.begin", "ipc.bind.end"),
    "gpui_until_ready": ("gpui.init.begin", "gpui.app.ready"),
    "shell_state": ("shell.state.begin", "shell.state.end"),
    "fonts": ("bar.fonts.begin", "bar.fonts.end"),
    "bar_window_ready": ("bar.open.begin", "bar.view.construct"),
    "default_adapter_device_surface": ("wgpu.default.setup.begin", "wgpu.default.setup.end"),
    "preferred_adapter_device_surface": ("wgpu.preferred.check.begin", "wgpu.preferred.setup.end"),
    "wgpu_core": ("wgpu.core.begin", "wgpu.core.end"),
    "initial_pipelines": ("wgpu.pipelines.build.begin", "wgpu.pipelines.build.end"),
    "first_cpu_encode": ("wgpu.acquire.ok", "wgpu.encode.ok"),
    "main_to_present_request": ("main.enter", "wgpu.first_present.requested"),
}


def read_trace(lines):
    marks, spans = defaultdict(list), []
    for line in lines:
        if m := PHASE_RE.fullmatch(line):
            stamp, key = m.groups()
            marks[key].append(int(stamp))
        elif m := SPAN_RE.fullmatch(line):
            stamp, ns, key = m.groups()
            spans.append({"span": key, "unix_end_ns": int(stamp), "elapsed_ns": int(ns)})
    if missing := [key for key in NEEDED if not marks[key]]:
        raise RuntimeError(f"incomplete startup trace: {missing}")
    intervals = {}
    for key, (begin, end) in INTERVALS.items():
        starts, ends = sorted(marks.get(begin, ())), sorted(marks.get(end, ()))
        if starts and ends:
            result = ends[0] - starts[0]
            if result >= 0:
                intervals[key] = result / 1e6
    return {"startup_ms": intervals, "startup_marks_ns": marks, "spans": spans}


def daemon_threads(pid, proc=Path("/proc")):
    """Linux per-thread CPU runtime. Tasks that die between samples are not attributed."""
    rows = {}
    path = proc / str(pid) / "task"
    try:
        for thread in path.iterdir():
            try:
                tid = int(thread.name)
                identity, state, _ticks = bench_proc._stat(path, tid)
                if state in bench_proc._DEAD:
                    continue
                runtime = int((thread / "schedstat").read_text().split()[0])
                name = (thread / "comm").read_text(errors="replace").strip()
                end_identity, end_state, _ticks = bench_proc._stat(path, tid)
                if identity == end_identity and end_state not in bench_proc._DEAD:
                    rows[tid] = {"start_ticks": identity,
                                 "name": "main" if tid == pid else name, "runtime_ns": runtime}
            except (OSError, ValueError, IndexError):
                continue
    except (OSError, ValueError):
        return None
    return rows or None


def thread_delta(a, b):
    if a is None or b is None:
        return None
    delta = Counter()
    retained = 0
    for tid, sample in b.items():
        before = a.get(tid)
        if before is None or before["start_ticks"] != sample["start_ticks"]:
            continue
        change = sample["runtime_ns"] - before["runtime_ns"]
        if change < 0:
            continue
        name = sample["name"]
        if name.startswith("llvmpipe"):
            name = "llvmpipe workers"
        delta[name] += change
        retained += 1
    if not retained:
        return None
    return {"threads_start": len(a), "threads_end": len(b), "stable_threads": retained,
            "cpu_ms_by_thread_name": {name: ns / 1e6 for name, ns in delta.most_common()}}


def faults(pid):
    try:
        fields = (Path("/proc") / str(pid) / "stat").read_bytes().rpartition(b")")[2].split()
        return {"minor": int(fields[7]), "major": int(fields[9])}
    except (OSError, ValueError, IndexError):
        return None


class Observer:
    def __init__(self):
        self.snapshots = {}

    def configure(self, env):
        env["RSHELL_STARTUP_PROBE"] = "1"

    def snapshot(self, label, group, pid, maps=False):
        self.snapshots[label] = {"unix_ns": time.time_ns(), "threads": daemon_threads(pid),
                                 "page_faults": faults(pid)}
        if maps:
            self.snapshots[label]["maps"] = bench_maps.sample(group, pid)

    def thread_phases(self):
        phases = {}
        for label in ("idle", "interactive", "stress"):
            a, b = [self.snapshots[f"{label}:{p}"]["threads"] for p in ("start", "end")]
            phases[label] = thread_delta(a, b)
        return phases


def median(values, places=1):
    values = [value for value in values if value is not None]
    return "unavailable" if not values else f"{statistics.median(values):.{places}f}"


def fmt_summaries(rows):
    title = ["# RSHELL bottleneck diagnostics (instrumented; not an official A/B)", "",
             "Lavapipe CPU software rendering. Physical GPU/VRAM unavailable. UI capture observes",
             "compositor frames; the present request timestamp alone is not visibility.",
             "Thread deltas use stable daemon tasks only; tree CPU includes all descendants.",
             "Span times include waits and can overlap; do not sum nested spans as CPU time.",
             "First-bar, first-menu and retained-idle maps are not peak allocation backtraces.", ""]
    for policy in bench.GPU_POLICIES:
        title += [f"## {policy}", ""]
        for cache in bench.CACHE_MODES:
            subset = [r for r in rows if r["trial"]["cache"]["mode"] == cache and r["policy"] == policy]
            title += [f"### {cache} ({len(subset)} fresh daemon runs, medians)", "",
                      "| Executable startup and phases | ms |", "| --- | ---: |"]
            for name, key in (("Exec → visible bar", "bar"), ("Show → first visible menu", "first_menu")):
                title += [f"| {name} | {median(r['trial']['boot'][key]['latency_ms'] for r in subset)} |"]
            for k in INTERVALS:
                title += [f"| {k} | {median(r['trace']['startup_ms'].get(k) for r in subset)} |"]
            def boot_faults(row, kind):
                a, b = [row["snapshots"][point]["page_faults"] for point in ("pre_exec", "first_bar")]
                return b[kind] - a[kind] if a is not None and b is not None and b[kind] >= a[kind] else None
            title += ["", f"Exec → bar minor / major faults: "
                      f"{median((boot_faults(r, 'minor') for r in subset), places=0)} / "
                      f"{median((boot_faults(r, 'major') for r in subset), places=0)}."]
            title += ["", "| Phase | Tree CPU (ms) | Main thread (ms) | llvmpipe (ms) | Peak PSS (MiB) |",
                      "| --- | ---: | ---: | ---: | ---: |"]
            for phase in ("startup_bar", "first_menu", "idle", "interactive", "stress"):
                get = lambda r, p=phase: r["trial"]["phases"][p]
                def threads(name):
                    return median((r["thread_phases"].get(phase) or {}).get(
                        "cpu_ms_by_thread_name", {}).get(name) for r in subset)
                title += [f"| {phase} | {median(get(r)['cpu_tree_ms'] for r in subset)} | {threads('main')} | "
                          f"{threads('llvmpipe workers')} | "
                          f"{median(get(r)['pss_kib_peak_sampled'] / 1024 if get(r)['pss_kib_peak_sampled'] is not None else None for r in subset)} |"]
            title += ["", "| PSS by mapping (MiB) | First bar | First menu | Retained idle |",
                      "| --- | ---: | ---: | ---: |"]
            for kind in ("brk_heap", "anonymous", "shared_buffer_mappings", "graphics_driver",
                         "llvm_library", "executable", "font_files", "other_libraries"):
                cells = []
                for snapshot in ("first_bar", "first_menu", "idle:end"):
                    def mapping(row):
                        data = row["snapshots"][snapshot]["maps"]
                        return data["by_kind"].get(kind, {}).get("pss_kib", 0) / 1024 if data["available"] else None
                    cells.append(median(map(mapping, subset)))
                title += [f"| {kind} | " + " | ".join(cells) + " |"]
            title += ["", "| Synchronous instrumented scopes | Median count/run | Median total wall ms/run |",
                      "| --- | ---: | ---: |"]
            scopes = sorted({span["span"] for row in subset for span in row["trace"]["spans"]})
            for scope in scopes:
                per = [[span["elapsed_ns"] / 1e6 for span in r["trace"]["spans"] if span["span"] == scope]
                       for r in subset]
                title += [f"| {scope} | {median(map(len, per))} | {median(map(sum, per), 2)} |"]
            title += [""]
    return "\n".join(title)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    opt = parser.parse_args()
    bench.hosted_only()
    icd = os.environ.get("VK_DRIVER_FILES", "")
    if not re.fullmatch(r"/[^:]+/lvp_icd[^/]*\.json", icd) or not Path(icd).is_file():
        parser.error("diagnostics require VK_DRIVER_FILES pointing only to Lavapipe's ICD")
    for key in ("binary", "pointer", "keyboard", "tray"):
        path = getattr(opt, key).resolve()
        if not path.is_file() or not os.access(path, os.X_OK):
            parser.error(f"{key} must name a built executable")
        setattr(opt, key, path)
    opt.renderer = "software-lavapipe"
    opt.mode = "full"
    opt.idle_s, opt.interactive_cycles, opt.stress_cycles = 2.0, 4, 6
    opt.out.mkdir(parents=True, exist_ok=False)
    bench.write_json(opt.out / "metadata.json", {
        "machine": bench.machine_info(opt), "scope": "instrumented build only, not A/B",
        "sha": os.environ.get("GITHUB_SHA"), "binary_sha256": bench.file_digest(opt.binary),
        "gpu_vram": None, "gpu_vram_reason": "no physical GPU is available",
    })
    rows = []
    with tempfile.TemporaryDirectory(prefix="rshell-profile-binary-") as work:
        binary = Path(work) / "start-menu"
        shutil.copy2(opt.binary, binary)
        for rep in range(2):
            policies = bench.GPU_POLICIES if not rep else bench.GPU_POLICIES[::-1]
            cache_modes = bench.CACHE_MODES if not rep else bench.CACHE_MODES[::-1]
            for opt.gpu_policy in policies:
                for cache in cache_modes:
                    print(f"Diagnostic {opt.gpu_policy}/{cache}, repetition {rep + 1}", flush=True)
                    output = opt.out / opt.gpu_policy / cache / str(rep + 1)
                    observer = Observer()
                    # Pair 3/4 intentionally skips A/B-only exact RGB and sustained tails.
                    trial = bench.run_trial(opt, binary, cache, rep + 3, "diagnostic", 1, output,
                                            observer=observer)
                    lines = (output / "daemon.log").read_text().splitlines()
                    adapter = bench.probe_adapters("\n".join(lines), "llvmpipe")
                    row = {"policy": opt.gpu_policy, "trial": trial,
                           "adapter": adapter, "trace": read_trace(lines),
                           "snapshots": observer.snapshots, "thread_phases": observer.thread_phases()}
                    rows.append(row)
                    bench.write_json(output / "profile.json", row)
    summary = fmt_summaries(rows)
    (opt.out / "report.md").write_text(summary)
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(path).open("a") as out:
            out.write(summary)


if __name__ == "__main__":
    main()
