#!/usr/bin/env python3
"""Compare the same real preview target with two installed native binaries."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
from statistics import median
import math

import bench_github as bench
from ui_classic_feature_parity import run as feature_run
from ui_live_preview import OUTPUT_4K, SOURCE_4K

ROLES=("baseline","candidate")


def summary(items):
    values=sorted(items)
    return dict(n=len(values),p50=median(values),p95=values[math.ceil(.95*len(values))-1],
                p99=values[math.ceil(.99*len(values))-1],max=values[-1]) if values else dict(n=0)


def data(path):
    return json.loads(path.read_text())


def sha(alias):
    with alias.open("rb") as f:
        return hashlib.file_digest(f,"sha256").hexdigest()


def compact(item):
    result={k:item[k] for k in (
        "case","scale","source_rect","target_loss","card_focus_and_close_request",
        "short_hover_no_capture","first_color_ms")}
    result["source_update_count"]=len(item["source_update_ns"])
    result["rendered_observation_count"]=len(item["rendered_color_observations"])
    result["paced_source_to_readback_upper_bound_ms"]=[
        (x["capture_end_ns"]-x["source_request_ns"])/1e6 for x in item["paced_proof"]]
    if item["paced_proof"] and "presentation" in item["paced_proof"][0]:
        result["paced_presentation"] = item["paced_proof"]
    result.update({k:{metric:item[k][metric] for metric in (
        "elapsed_ms","cpu_tree_cores","pss_kib_median_sampled","pss_kib_peak_sampled",
        "rss_kib_peak_sampled")} for k in ("before","static_live","active","after","hidden_after")})
    if "thread_cpu_profile" in item["active"]:
        result["active"]["thread_cpu_profile"] = item["active"]["thread_cpu_profile"]
    result["hidden_after"]["new_render_receipts"]=item["hidden_after"]["new_render_receipts"]
    return result


def stable_preview_pixels(directory, *, one_shot=False):
    """Decode real solid fixture snapshots, not timings or synthetic images."""
    states = ("a",) if one_shot else ("a", "b")
    result = {}
    for state in states:
        rows = bench.decode_png((directory / f"preview-color-{state}.png").read_bytes())
        h, w = len(rows), len(rows[0])
        assert all(len(row) == w for row in rows)
        digest = hashlib.sha256()
        for row in rows:
            digest.update(bytes(channel for pixel in row for channel in pixel[:3]))
        result[state] = dict(width=w, height=h, sha256_rgb=digest.hexdigest())
    return result


def compare(rows,blocks):
    assert [r["block"] for r in rows]==[block for block in range(1,blocks+1) for _ in ROLES]
    expected_order=[role for block in range(1,blocks+1)
                    for role in (ROLES if block%2 else ROLES[::-1])]
    assert [r["role"] for r in rows]==expected_order
    if any("error" in r for r in rows):
        return {"pass":False,"errors":[r for r in rows if "error" in r]}
    group={k:[r for r in rows if r["role"]==k] for k in ROLES}
    compared={}
    for role,cohort in group.items():
        first=summary(r["first_color_ms"] for r in cohort)
        readback=summary(x for r in cohort for x in r["paced_source_to_readback_upper_bound_ms"])
        compared[role]={"first_hover_to_thumbnail_readback_ms":first,"sampled_change_to_readback_ms":readback,
            "active_cpu_cores":summary(r["active"]["cpu_tree_cores"] for r in cohort),
            "active_pss_kib":summary(r["active"]["pss_kib_peak_sampled"] for r in cohort),
            "active_rss_kib":summary(r["active"]["rss_kib_peak_sampled"] for r in cohort),
            "hidden_after_pss_kib":summary(r["hidden_after"]["pss_kib_peak_sampled"] for r in cohort),
            "observed_to_source_ratio":median(min(1.,r["rendered_observation_count"] /
                                                   max(1,r["source_update_count"])) for r in cohort),
            "counts":[[r["source_update_count"],r["rendered_observation_count"]] for r in cohort]}
        segmented = [probe["presentation"] for sample in cohort
                     for probe in sample.get("paced_presentation", ())]
        if segmented:
            complete = [p for p in segmented if p["status"] == "complete"]
            compared[role]["paced_presentation"] = {
                "counts": dict(Counter(p["status"] for p in segmented)),
                "expected": len(segmented), "complete": len(complete),
                "ms": {name:summary(p[name] for p in complete) for name in (
                    "request_to_source_enqueue_ms", "source_enqueue_to_flush_ms",
                    "request_to_source_flush_ms", "request_to_present_ms", "source_flush_to_submit_ms",
                    "submit_to_present_ms", "source_flush_to_present_ms", "present_to_readback_ms")},
            }
    a,b=(compared[r] for r in ROLES)
    reasons=[]
    if any(p["complete"] != p["expected"]
           for role in ROLES if (p := compared[role].get("paced_presentation"))):
        reasons.append("paced source/popup linkage incomplete; see per-transition rejection receipts")
    elif all(role.get("paced_presentation", {}).get("expected", 0) > 0 for role in (a,b)):
        p95 = "p95"
        for key in ("request_to_present_ms", "source_flush_to_present_ms"):
            abase, bcand = [role["paced_presentation"]["ms"][key] for role in (a,b)]
            if bcand[p95] > abase[p95] + 16.7:
                reasons.append(f"candidate {key} p95 worsened by more than one 60 Hz frame")
    exact_frames = [
        a_row["stable_preview_pixels"] == b_row["stable_preview_pixels"]
        for a_row,b_row in zip(group["baseline"],group["candidate"])
    ]
    if not all(exact_frames):
        reasons.append("real stable A or B preview crop changed RGB pixels")
    if b["first_hover_to_thumbnail_readback_ms"]["p95"] > a["first_hover_to_thumbnail_readback_ms"]["p95"] + 16.7:
        reasons.append("candidate first thumbnail p95 worsened by more than one 60 Hz frame (limited samples)")
    if b["sampled_change_to_readback_ms"]["p95"] > a["sampled_change_to_readback_ms"]["p95"] + 16.7:
        reasons.append("candidate paced updates p95 worsened by more than one 60 Hz frame")
    if b["observed_to_source_ratio"] < a["observed_to_source_ratio"] - .05:
        reasons.append("candidate showed over five percentage points fewer observed stress changes")
    if any(r["hidden_after"]["pss_kib_peak_sampled"] > 20*1024 for r in group["candidate"]):
        reasons.append("candidate exceeded the measured whole-tree hidden memory budget")
    paired_delta=median(
        100*(b_row["active"]["cpu_tree_cores"]-a_row["active"]["cpu_tree_cores"])
        for a_row,b_row in zip(group["baseline"],group["candidate"]))
    return {"pass":not reasons,"reasons":reasons,"roles":compared,
        "stable_preview_pair_rgb_exact":exact_frames,
        "latency_basis":"real changed preview pixels via screenshot upper bound, not scanout or GPU timing",
        "paired_delta_candidate_minus_baseline_one_core_percent_points":paired_delta}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for n in ("baseline","candidate","pointer","keyboard","preview-target","out"):
        parser.add_argument("--"+n,type=Path,required=True)
    parser.add_argument("--source-4k",action="store_true",
                        help="run the separate 3840x2160 unscaled source lane")
    parser.add_argument("--paced-source-commit",action="store_true",
                        help="join 20 tagged source updates to exact popup presentation per arm/block")
    parser.add_argument("--blocks",type=int,choices=(2,4,6))
    parser.add_argument("--profile-threads", action="store_true",
                        help="also save stable cgroup thread CPU and scheduling counters around stress")
    args=parser.parse_args()
    args.blocks=args.blocks or (6 if args.paced_source_commit else 4)
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    aliases={k:getattr(args,k).absolute() for k in ROLES}
    if any(p.name!="start-menu" or not p.is_file() for p in aliases.values()):
        parser.error("use the real installed start-menu alias for each arm")
    pins={k:{"alias":str(p),"sha256":sha(p)} for k,p in aliases.items()}
    if pins["baseline"]["sha256"]==pins["candidate"]["sha256"]:
        parser.error("a baseline and candidate with distinct binaries are required")
    bench.write_json(args.out/"binaries.json",pins)
    bench.write_json(args.out/"fixture.json", {
        "source_logical":list(SOURCE_4K) if args.source_4k else [960,360],
        "output_logical":list(OUTPUT_4K) if args.source_4k else [1152,800],
        "compositor":bench.command_text("sway", "--version"),
        "renderer":"Sway headless/Pixman",
        "cpu_scope":"RSHELL cgroup, excluding compositor, fixture and readback",
        "paced_source_commit":args.paced_source_commit,
        "capture_attestation":"separate per-arm/scale one-shot Wayland trace" if args.source_4k else None,
    })
    status={}
    rc=0
    for scale in (1.,1.25):
        dir=args.out/("scale-"+str(scale))
        dir.mkdir()
        rows=[]
        static=[]
        for role in ROLES:
            alias=str(aliases[role])
            cfg={"launch":[alias,"daemon","--classic-lab"],"quit":[alias,"quit","--classic-lab"]}
            destination=dir/"static"/role
            cli=argparse.Namespace(out=destination,pointer=args.pointer,keyboard=args.keyboard,
                                   preview_target=args.preview_target, source_4k=args.source_4k,
                                   attest_preview_size=args.source_4k)
            try:
                feature_run(cli,cfg,"preview-static",scale)
                evidence=destination/str(scale)/"preview-static"
                row=data(evidence/"result.json")
                row["stable_preview_pixels"]=stable_preview_pixels(evidence, one_shot=True)
                if args.source_4k:
                    assert row["capture_protocol_sizes"] == [list(SOURCE_4K)]
                assert row["snapshot"] and row["no_recapture"] and row["short_hover_no_capture"]
            except Exception as exc:
                row={"error":f"{type(exc).__name__}: {exc}"}
            static.append(dict(role=role,**row))
        for block in range(1,args.blocks+1):
            order=ROLES if block%2 else ROLES[::-1]
            for role in order:
                alias=str(aliases[role])
                cfg={"launch":[alias,"daemon","--classic-lab"],"quit":[alias,"quit","--classic-lab"]}
                destination=dir/f"block-{block:03}"/role
                cli=argparse.Namespace(out=destination,pointer=args.pointer,keyboard=args.keyboard,
                                       preview_target=args.preview_target, profile_threads=args.profile_threads,
                                       source_4k=args.source_4k,
                                       paced_source_commit=args.paced_source_commit)
                try:
                    if args.source_4k and any("error" in proof for proof in static):
                        raise RuntimeError("4K measurement refused: separate protocol attestation failed")
                    feature_run(cli,cfg,"preview",scale)
                    evidence=destination/str(scale)/"preview"
                    row=compact(data(evidence/"result.json"))
                    row["stable_preview_pixels"]=stable_preview_pixels(evidence)
                    assert row["source_rect"]==(list(SOURCE_4K) if args.source_4k else [960,360])
                    assert row["target_loss"] and row["card_focus_and_close_request"]
                except Exception as exc:
                    row={"error":f"{type(exc).__name__}: {exc}"}
                rows.append(dict(role=role,block=block,**row))
        result=compare(rows,args.blocks)
        result["static_rules_pass"]=all("error" not in r for r in static)
        if result["static_rules_pass"]:
            result["static_rules_pass"]=static[0]["stable_preview_pixels"] == static[1]["stable_preview_pixels"]
        bench.write_json(dir/"result.json",{"scenarios":rows,"static":static,**result})
        status[str(scale)]={k:result.get(k) for k in (
            "pass","static_rules_pass","reasons","paired_delta_candidate_minus_baseline_one_core_percent_points")}
        rc |= int(not(result["pass"] and result["static_rules_pass"]))
    bench.write_json(args.out/"summary.json",status)
    return rc


if __name__=="__main__":
    raise SystemExit(main())
