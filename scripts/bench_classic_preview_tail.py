#!/usr/bin/env python3
"""Compare the same real preview target with two installed native binaries."""
import argparse
import hashlib
import json
from pathlib import Path
from statistics import median
import math

import bench_github as bench
from ui_classic_feature_parity import run as feature_run

ROLES=("baseline","candidate")


def summary(items):
    values=sorted(items)
    if not values:
        return dict(n=0)
    return dict(n=len(values), p50=median(values), p95=values[math.ceil(.95*len(values))-1],
                p99=values[math.ceil(.99*len(values))-1], max=values[-1])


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
    result["paced_pipeline"] = [dict(color=x["color"], **x.get("pipeline", {
        "status": "missing_receipt",
    })) for x in item["paced_proof"]]
    if len(result["paced_pipeline"]) != 16:
        raise RuntimeError("expected exactly 16 changed-frame paced screenshot receipts")
    result.update({k:{metric:item[k][metric] for metric in (
        "elapsed_ms","cpu_tree_cores","pss_kib_median_sampled","pss_kib_peak_sampled",
        "rss_kib_peak_sampled")} for k in ("before","static_live","active","after","hidden_after")})
    if "thread_cpu_profile" in item["active"]:
        result["active"]["thread_cpu_profile"] = item["active"]["thread_cpu_profile"]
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
    for role, cohort in group.items():
        receipts = [x for r in cohort for x in r["paced_pipeline"]]
        counts = {}
        for receipt in receipts:
            name = receipt["status"]
            counts[name] = counts.get(name, 0) + 1
        complete = [r for r in receipts if r["status"] == "complete"]
        compared[role]["pipeline_status_counts"] = counts
        compared[role]["pipeline_complete"] = len(complete)
        compared[role]["pipeline_missing_or_ambiguous"] = len(receipts) - len(complete)
        compared[role]["pipeline_segments_ms_complete_only"] = {
            k: summary(r[k] for r in complete)
            for k in ("request_to_enqueue_ms", "enqueue_to_ready_ms", "ready_to_scale_ms",
                      "scale_to_publish_ms", "publish_to_submit_ms", "submit_to_present_ms",
                      "present_to_grim_ms")
        }
    a,b=(compared[r] for r in ROLES)
    reasons=[]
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
    parser.add_argument("--blocks",type=int,choices=(6,8),default=6)
    parser.add_argument("--profile-threads", action="store_true",
                        help="also save stable cgroup thread CPU and scheduling counters around stress")
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    aliases={k:getattr(args,k).absolute() for k in ROLES}
    if any(p.name!="start-menu" or not p.is_file() for p in aliases.values()):
        parser.error("use the real installed start-menu alias for each arm")
    pins={k:{"alias":str(p),"sha256":sha(p)} for k,p in aliases.items()}
    if pins["baseline"]["sha256"]==pins["candidate"]["sha256"]:
        parser.error("a baseline and candidate with distinct binaries are required")
    bench.write_json(args.out/"binaries.json",pins)
    status={}
    rc=0
    for scale in (1.25,):
        dir=args.out/("scale-"+str(scale))
        dir.mkdir()
        rows=[]
        for block in range(1,args.blocks+1):
            order=ROLES if block%2 else ROLES[::-1]
            for role in order:
                alias=str(aliases[role])
                cfg={"launch":[alias,"daemon","--classic-lab"],"quit":[alias,"quit","--classic-lab"]}
                destination=dir/f"block-{block:03}"/role
                cli=argparse.Namespace(out=destination,pointer=args.pointer,keyboard=args.keyboard,
                                       preview_target=args.preview_target, profile_threads=args.profile_threads,
                                       profile_pipeline=True, paced_transitions=16)
                try:
                    feature_run(cli,cfg,"preview",scale)
                    evidence=destination/str(scale)/"preview"
                    row=compact(data(evidence/"result.json"))
                    row["stable_preview_pixels"]=stable_preview_pixels(evidence)
                    assert row["source_rect"]==[960,360] and row["target_loss"] and row["card_focus_and_close_request"]
                except Exception as exc:
                    row={"error":f"{type(exc).__name__}: {exc}"}
                rows.append(dict(role=role,block=block,**row))
        static=[]
        for role in ROLES:
            alias=str(aliases[role])
            cfg={"launch":[alias,"daemon","--classic-lab"],"quit":[alias,"quit","--classic-lab"]}
            destination=dir/"static"/role
            cli=argparse.Namespace(out=destination,pointer=args.pointer,keyboard=args.keyboard,preview_target=args.preview_target)
            try:
                feature_run(cli,cfg,"preview-static",scale)
                evidence=destination/str(scale)/"preview-static"
                row=data(evidence/"result.json")
                row["stable_preview_pixels"]=stable_preview_pixels(evidence, one_shot=True)
                assert row["snapshot"] and row["no_recapture"] and row["short_hover_no_capture"]
            except Exception as exc:
                row={"error":f"{type(exc).__name__}: {exc}"}
            static.append(dict(role=role,**row))
        result=compare(rows,args.blocks)
        result["static_rules_pass"]=all("error" not in r for r in static)
        if result["static_rules_pass"]:
            result["static_rules_pass"]=static[0]["stable_preview_pixels"] == static[1]["stable_preview_pixels"]
        bench.write_json(dir/"result.json",{"scenarios":rows,"static":static,**result})
        status[str(scale)]={k:result.get(k) for k in (
            "pass","static_rules_pass","reasons","roles","paired_delta_candidate_minus_baseline_one_core_percent_points")}
        rc |= int(not(result["pass"] and result["static_rules_pass"]))
    bench.write_json(args.out/"summary.json",status)
    return rc


if __name__=="__main__":
    raise SystemExit(main())
