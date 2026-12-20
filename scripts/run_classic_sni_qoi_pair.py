#!/usr/bin/env python3
"""Pair private tray residency and actual pixmaps with the same Sway on one host."""
import argparse
import json
from pathlib import Path
import statistics
import subprocess
import sys

import bench_github as bench

EARLY = (
    "hidden-before-owner", "hidden-four-icons", "hidden-after-same-NewIcon",
    "hidden-after-owner-exit-2s", "hidden-after-owner-exit-10s",
)


def pss(row, phase):
    return row["samples"][phase]["pss_kib"] / 1024


def cpu_refresh(row):
    window = row.get("same_data_refresh_cpu", {})
    usec = window.get("usage_delta_usec")
    return usec / 1000 if window.get("available") and isinstance(usec,(int,float)) and usec >= 0 else None


def equivalent(pair):
    phases = ["tray-before-newicon", "tray-after-newicon"]
    if pair["profile"] == "color":
        phases.extend(("tray-new-owner","tray-genuine-newicon"))
    for phase in phases:
        left = pair["base"]["pixels"][phase]
        right = pair["candidate"]["pixels"][phase]
        if len(left) != 4 or len(right) != 4:
            return False
        for a, b in zip(left, right):
            if a["rgb"] != b["rgb"] or a.get("full_rgba_sha256") is None:
                return False
            if a["full_rgba_sha256"] != b.get("full_rgba_sha256"):
                return False
    return True


def attested_owner(data, profile, ages, expects_typed):
    initial = data.get("initial_routes", {})
    replacement = data.get("replacement_initial_routes", {})
    typed = data.get("typed_bodies", -1)
    expected_legacy = (lambda n: n >= 4) if expects_typed else (lambda n: n == 0)
    replacement_update = data.get("replacement_update_typed", -1)
    samples = data.get("samples", {})
    return bool(data.get("normal_owner_exit") and data.get("visible_marker_exit_confirmed")
                and initial.get("typed") == 0 and expected_legacy(initial.get("legacy", -1))
                and (typed >= 4 if expects_typed else typed == 0)
                and (profile != "color" or (data.get("genuine_color_change")
                     and data.get("replacement_activate") and replacement.get("typed") == 0
                     and expected_legacy(replacement.get("legacy", -1))
                     and (replacement_update > 0 if expects_typed else replacement_update == 0)))
                and all(phase in samples for phase in EARLY)
                and (60 not in ages or "hidden-after-owner-exit-60s" in samples))


def compare_verdict(rows):
    valid = [r for r in rows if not r["errors"]]
    delta = [v for r in valid for v in r["pss_delta_candidate_mib"].values()]
    cpu = [r["cpu_refresh_delta_ms"] for r in valid if r["cpu_refresh_delta_ms"] is not None]
    refresh_pss = [r["pss_delta_candidate_mib"]["hidden-after-same-NewIcon"] for r in valid]
    return {"complete": len(valid) == 2,
            "rgb_equal": len(valid) == 2 and all(r["rgb_equal"] for r in valid),
            "no_hidden_pss_regression_mib": len(valid) == 2 and max(delta) <= .5,
            "no_refresh_cpu_regression_ms": len(cpu) == 2 and statistics.median(cpu) <= 5,
            "refresh_pss_median_delta_mib": statistics.median(refresh_pss) if refresh_pss else None,
            "refresh_cpu_median_delta_ms": statistics.median(cpu) if cpu else None}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "candidate", "pointer", "keyboard", "tray", "out"):
        parser.add_argument("--"+name, type=Path, required=True)
    parser.add_argument("--candidate-tray-route", choices=("typed", "stock"), default="typed",
                        help="attest stock for a non-tray candidate; keep the same regression ceilings")
    args = parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True, exist_ok=False)
    aliases = {"base": args.baseline.absolute(), "candidate": args.candidate.absolute()}
    if not all(p.is_file() and p.name == "start-menu" for p in aliases.values()):
        parser.error("require two real packaged start-menu aliases")
    hashes = {role: bench.file_digest(p) for role, p in aliases.items()}
    if hashes["base"] == hashes["candidate"]:
        parser.error("require two distinct packaged binaries")
    bench.write_json(args.out/"binaries.json", hashes)
    summary = {}
    for scale in (1.0, 1.25):
        summary[str(scale)] = {}
        for profile in ("small", "solid", "color"):
            rows = []
            for block, order in enumerate((("base","candidate"),("candidate","base")), start=1):
                ages = (2, 10, 60) if block == 1 and profile != "small" else (2, 10)
                cohort = {"profile": profile, "scale": scale, "block": block, "age_s": ages}
                errors = []
                for role in order:
                    path = args.out / str(scale) / profile / f"block-{block}" / role
                    path.mkdir(parents=True)
                    cmd = [sys.executable, "-B", "scripts/ui_classic_sni_pressure.py",
                           "--cli", str(aliases[role]), "--pointer", str(args.pointer),
                           "--keyboard", str(args.keyboard), "--tray", str(args.tray),
                           "--out", str(path/"actual"), "--profile", profile, "--scale", str(scale),
                           "--after-exit-seconds", *map(str, ages)]
                    with (path/"driver.log").open("w") as log:
                        try:
                            outcome = subprocess.run(cmd, stdout=log, stderr=subprocess.STDOUT,
                                                     timeout=200, check=False)
                        except subprocess.TimeoutExpired:
                            errors.append({"role": role, "reason": "private attempt exceeded 200 s"})
                            continue
                    found = sorted(path.glob("actual/**/result.json"))
                    if outcome.returncode or len(found) != 1:
                        errors.append({"role": role, "exit": outcome.returncode, "result_count": len(found)})
                        continue
                    data = json.loads(found[0].read_text())
                    expects_typed = role == "candidate" and args.candidate_tray_route == "typed"
                    if not attested_owner(data, profile, ages, expects_typed):
                        errors.append({"role": role, "reason": "missing real owner/refresh/borrow/changed-icon proof"})
                        continue
                    cohort[role] = data
                if not errors:
                    cohort["rgb_equal"] = equivalent(cohort)
                    phases = list(EARLY) + (["hidden-after-owner-exit-60s"] if 60 in ages else [])
                    cohort["pss_delta_candidate_mib"] = {
                        phase: pss(cohort["candidate"], phase)-pss(cohort["base"], phase)
                        for phase in phases}
                    base, candidate = [cpu_refresh(cohort[k]) for k in ("base","candidate")]
                    cohort["cpu_refresh_window_ms"] = {"base": base, "candidate": candidate}
                    cohort["refresh_sampled_peak_pss_kib"] = {
                        k: cohort[k]["same_refresh_residency"]["pss_kib_peak_sampled"]
                        for k in ("base","candidate")}
                    cohort["cpu_refresh_delta_ms"] = None if base is None or candidate is None else candidate-base
                cohort["errors"] = errors
                rows.append(cohort)
            verdict = compare_verdict(rows)
            summary[str(scale)][profile] = verdict
            bench.write_json(args.out/str(scale)/profile/"paired.json", {"pairs": rows, "verdict": verdict})
    positive = {
        scale: all(summary[scale][profile]["refresh_cpu_median_delta_ms"] is not None
                   and summary[scale][profile]["refresh_cpu_median_delta_ms"] <= -5
                   for profile in ("solid","color"))
        for scale in summary} if args.candidate_tray_route == "typed" else None
    passed = all(all(v[k] for k in ("complete","rgb_equal","no_hidden_pss_regression_mib","no_refresh_cpu_regression_ms"))
                 for profiles in summary.values() for v in profiles.values())
    passed = passed and (positive is None or all(positive.values()))
    bench.write_json(args.out/"summary.json", {"profiles": summary, "candidate_tray_route": args.candidate_tray_route,
        "material_large_typed_cpu_win_by_scale": positive,
        "pass": passed, "scope": "exact private SNI geometry, sampled whole tree; CPU time across a controlled refresh window "
                                 "is not visible latency; allocator ownership is not inferred"})
    return int(not passed)


if __name__ == "__main__":
    raise SystemExit(main())
