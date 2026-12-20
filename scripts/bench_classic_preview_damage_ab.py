#!/usr/bin/env python3
"""Pair observed real compositor damage updates on one GitHub-hosted runner."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import statistics

import bench_github as bench
from bench_classic_preview_ab import ROLES, summary
from ui_classic_feature_parity import run as feature_run


def round_proof(directory):
    prefix = "damage-stress-paced-"
    contents = [(p.name, p) for p in directory.glob(f"{prefix}*.png")]
    assert len(contents) == 6, "six genuine paced proof frames per arm"
    result = {}
    for key, path in sorted(contents):
        rows = bench.decode_png(path.read_bytes())
        h, w = len(rows), len(rows[0])
        digest = hashlib.sha256()
        for row in rows:
            assert len(row) == w
            digest.update(bytes(c for pixel in row for c in pixel[:3]))
        result[key] = {"height": h, "width": w, "sha256_rgb": digest.hexdigest()}
    return result


def compare(rows):
    if any("error" in row for row in rows):
        return {"pass": False, "errors": [r for r in rows if "error" in r]}
    groups = {role:[r for r in rows if r["role"] == role] for role in ROLES}
    a, b = [groups[role] for role in ROLES]
    exact = [x["rgb"] == y["rgb"] for x, y in zip(a,b)]
    summary_by_role = {}
    for role, cohort in groups.items():
        summary_by_role[role] = {
            "whole_tree_cpu_percent_one_core": summary(100*r["active"]["cpu_tree_cores"] for r in cohort),
            "active_pss_kib_peak_sampled": summary(r["active"]["pss_kib_peak_sampled"] for r in cohort),
            "active_rss_kib_peak_sampled": summary(r["active"]["rss_kib_peak_sampled"] for r in cohort),
            "hidden_after_pss_kib_peak_sampled": summary(r["hidden_after"]["pss_kib_peak_sampled"] for r in cohort),
            "hidden_after_rss_kib_peak_sampled": summary(r["hidden_after"]["rss_kib_peak_sampled"] for r in cohort),
            "paired_inputs_to_grim_bounds_ms": summary(t for r in cohort for t in r["bound_ms"]),
            "median_delivered_fraction": statistics.median(min(1.,r["readback_count"]/r["true_commits"]) for r in cohort),
            "resize_modes": dict(sum((Counter(r["resize_modes"]) for r in cohort),Counter())),
        }
    x,y = [summary_by_role[role] for role in ROLES]
    failures = []
    if not all(exact) or len(exact) != 4:
        failures.append("a comparable real cropped frame differs in RGB")
    if min(r["resize_modes"].get("partial",0) for r in b) < 20:
        failures.append("candidate did not exercise the partial path through the real compositor")
    if y["median_delivered_fraction"] < x["median_delivered_fraction"] - .05:
        failures.append("candidate lost over five points of observed source updates")
    if y["paired_inputs_to_grim_bounds_ms"]["p95"] > x["paired_inputs_to_grim_bounds_ms"]["p95"] + 16.7:
        failures.append("paced readback bound p95 lost over one 60Hz frame")
    if max(r["hidden_after"]["pss_kib_peak_sampled"] for r in b) > 20*1024:
        failures.append("candidate exceeded the measured whole-tree hidden memory budget")
    delta = statistics.median(100*(y["active"]["cpu_tree_cores"]-x["active"]["cpu_tree_cores"]) for x,y in zip(a,b))
    return {"pass":not failures,"failures":failures,"same_rgb_by_block":exact,"roles":summary_by_role,
            "paired_delta_cpu_percent_one_core":delta,"sample":"4 A/B alternated pairs, 24 paced samples per scale"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline","candidate","pointer","keyboard","preview-target","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    args = parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    results = {}
    for scale in (1.,1.25):
        rows = []
        root = args.out / f"scale-{scale}"
        root.mkdir()
        for block in (1,2,3,4):
            for role in (ROLES if block % 2 else ROLES[::-1]):
                cli = getattr(args,role).absolute()
                assert cli.is_file() and cli.name == "start-menu"
                cfg = {"launch":[str(cli),"daemon","--classic-lab"],"quit":[str(cli),"quit","--classic-lab"]}
                out = root/f"block-{block:03}"/role
                cli_args = argparse.Namespace(out=out,pointer=args.pointer,keyboard=args.keyboard,preview_target=args.preview_target)
                try:
                    feature_run(cli_args,cfg,"preview-damage",scale)
                    work = out/str(scale)/"preview-damage"
                    data = json.loads((work/"result.json").read_text())
                    assert data["source_rect"] == [960,360] and data["initial_full"]
                    stress = data["stress"]
                    row = dict(active=stress["active"],hidden_after=stress["hidden_after"],
                               rgb=round_proof(work),resize_modes=dict(Counter(stress["resize_modes"])),
                               true_commits=stress["source_commits"],readback_count=len(stress["rendered_color_observations"]),
                               bound_ms=[(p["capture_end_ns"]-p["source_request_ns"])/1e6 for p in stress["paced_proof"]])
                except Exception as exc:
                    row = {"error":f"{type(exc).__name__}: {exc}"}
                    out.mkdir(parents=True,exist_ok=True)
                    bench.write_json(out/"failure.json",row)
                rows.append(dict(role=role,block=block,**row))
        verdict = compare(rows)
        bench.write_json(root/"result.json",{"scenarios":rows,**verdict})
        results[str(scale)] = verdict
    bench.write_json(args.out/"summary.json",results)
    return int(any(not item["pass"] for item in results.values()))


if __name__ == "__main__":
    raise SystemExit(main())
