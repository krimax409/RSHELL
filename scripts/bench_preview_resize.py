#!/usr/bin/env python3
"""Pair synthetic 4K BGRA resize algorithms on one Linux VM."""
import argparse
import json
from pathlib import Path
import platform
import selectors
import subprocess
import time

from bench_github import numeric_summary

ARMS = ("reference", "stream")
FILTERS = ("triangle", "lanczos3")


def sample_pss(pid):
    try:
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            if line.startswith("Pss:"):
                return int(line.split()[1])
    except OSError:
        pass
    return None


def run_trial(binary, arm, filter_name):
    with subprocess.Popen([binary, arm, filter_name], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True) as child, selectors.DefaultSelector() as selector:
        selector.register(child.stdout, selectors.EVENT_READ)
        try:
            if not selector.select(15) or child.stdout.readline().strip() != "ready":
                raise RuntimeError(f"{arm}/{filter_name} failed to prepare a 4K source")
            before = sample_pss(child.pid)
            child.stdin.write("go\n")
            child.stdin.flush()
            values = []
            deadline = time.monotonic() + 30
            while not selector.select(timeout=0.001):
                if time.monotonic() >= deadline:
                    raise RuntimeError(f"{arm}/{filter_name} timed out")
                if (pss := sample_pss(child.pid)) is not None:
                    values.append(pss)
            result = json.loads(child.stdout.readline())
            if child.wait(timeout=5):
                raise RuntimeError(f"{arm}/{filter_name} exited unsuccessfully")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
    return {**result, "pss_before_kib": before,
            "pss_peak_sampled_kib": max(values, default=None), "pss_samples": len(values)}


def summarize(rows):
    info = {}
    for filter_name in FILTERS:
        pairs = {}
        for row in rows:
            if row["filter"] != filter_name:
                continue
            pair = pairs.setdefault(row["pair"], {})
            if row["arm"] in pair:
                raise RuntimeError(f"duplicate {filter_name} arm")
            pair[row["arm"]] = row
        if not pairs or any(set(pair) != set(ARMS) for pair in pairs.values()):
            raise RuntimeError(f"incomplete {filter_name} pairing")
        if len({(row["digest"], row["output_bytes"])
                for pair in pairs.values() for row in pair.values()}) != 1:
            raise RuntimeError(f"{filter_name} output digest mismatch; inspect trials.jsonl")
        metrics = ("elapsed_ms", "rss_peak_kib", "rss_hwm_before_kib", "pss_peak_sampled_kib")
        info[filter_name] = {}
        for metric in metrics:
            a = [pair["reference"][metric] for pair in pairs.values()]
            b = [pair["stream"][metric] for pair in pairs.values()]
            info[filter_name][metric] = {
                "reference": numeric_summary(a), "stream": numeric_summary(b),
                "paired_delta": numeric_summary(y - x if x is not None and y is not None else None
                                                for x, y in zip(a, b)),
            }
    return info


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--pairs", type=int, default=6, choices=range(2, 31))
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    rows = []
    with (args.out / "trials.jsonl").open("w") as raw:
        for pair in range(args.pairs):
            order = ARMS if pair % 2 == 0 else ARMS[::-1]
            for filter_name in (FILTERS if pair % 2 == 0 else FILTERS[::-1]):
                for arm in order:
                    row = {"pair": pair + 1, "arm": arm, "filter": filter_name,
                           **run_trial(args.bin.resolve(), arm, filter_name)}
                    rows.append(row)
                    raw.write(json.dumps(row, allow_nan=False) + "\n")
                    raw.flush()
    (args.out / "summary.json").write_text(json.dumps({
        "scope": "Synthetic premultiplied BGRA before straighten; not Wayland/Hyprland capture",
        "machine": platform.uname()._asdict(),
        "cpu": next((line.split(":", 1)[1].strip()
                     for line in Path("/proc/cpuinfo").read_text().splitlines()
                     if line.startswith("model name")), None),
        "input_size": [3840, 2160], "output_size": [358, 202],
        "note": "RSS high water mark includes source; PSS is sampled and may miss transient peaks",
        "results": summarize(rows),
    }, indent=2, allow_nan=False) + "\n")


if __name__ == "__main__":
    main()
