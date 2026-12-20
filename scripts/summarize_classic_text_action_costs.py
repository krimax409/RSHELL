#!/usr/bin/env python3
"""Pair the CPU cost and readback-bounded first input of real scripted actions."""
import argparse
import json
import math
from pathlib import Path
from statistics import median


def summarize(values):
    seq = sorted(values)
    return (dict(n=len(seq), p50=median(seq), p95=seq[math.ceil(0.95 * len(seq)) - 1])
            if seq else dict(n=0))


def ingest(path):
    groups = {}
    if path.exists():
        for line in path.read_text().splitlines():
            row = json.loads(line)
            for event in row.get("events", []):
                if event.get("miss") or event["peak"]["cpu_tree_ms"] is None:
                    continue
                groups.setdefault(row["role"], {})[(row["block"],event["repeat"],event["lane"])] = (
                    event["peak"]["cpu_tree_ms"],
                    (event["glyph"]["capture_end_ns"] - event["key_ns"]) / 1e6,
                )
    return groups


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("artifacts", type=Path)
    args = parser.parse_args()
    result = {}
    for scale in ("1.0", "1.25"):
        groups = ingest(args.artifacts / f"scale-{scale}" / "trials.jsonl")
        a, b = [groups.get(role,{}) for role in ("native_control","native_candidate")]
        out = {}
        for lane in ("START","F10","toggle"):
            keys = sorted(k for k in a.keys() & b.keys() if k[-1] == lane)
            out[lane] = {
                "matched": len(keys),
                "cpu_tree_ms_per_completed_action": {
                    "base": summarize(a[k][0] for k in keys),
                    "candidate": summarize(b[k][0] for k in keys),
                    "paired_delta": summarize(b[k][0]-a[k][0] for k in keys),
                },
                "key_submission_to_first_matching_grim_readback_upper_bound_ms": {
                    "base": summarize(a[k][1] for k in keys),
                    "candidate": summarize(b[k][1] for k in keys),
                    "paired_delta": summarize(b[k][1]-a[k][1] for k in keys),
                },
            }
        result[scale] = out
    (args.artifacts / "action-costs.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
