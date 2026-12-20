#!/usr/bin/env python3
"""Fail closed on incomplete or regressed quiet menu-only raster crossover."""
import argparse
import json
from pathlib import Path
import statistics

from bench_github import numeric_summary
from bench_classic_parity import BASE_REGIONS, read_png, visual_score

ARMS = ("native_control", "native_candidate")
LANES = ("START", "F10", "toggle")
FRAME_MS = 1000 / 60


def check(path, scale):
    def read(name):
        return json.loads((path/name).read_text())
    rows = [json.loads(line) for line in (path/"trials.jsonl").read_text().splitlines()]
    arms = {role:{r["block"]:r for r in rows if r["role"]==role} for role in ARMS}
    assert len(rows)==8 and all(set(x)=={1,2,3,4} for x in arms.values()), "incomplete ABBA"
    controls, candidates = (arms[k] for k in ARMS)
    maps_ok = True
    menu = {}
    memory_limit_kib = (1.2 if scale==1 else 2.)*1024
    for phase in ("launcher-home","launcher-search"):
        values = {role:{} for role in ARMS}
        for role, cohort in arms.items():
            for n,row in cohort.items():
                sample = row["raster_menu_idle"][phase]
                maps = json.loads((path/f"block-{n:03}"/role/f"residency-maps/{phase}.json").read_text())
                maps_ok &= maps["available"] is True
                assert sample["window_ns"]>=10e9 and sample["commits"]==0, "menu not quiet"
                assert not sample["bar_release_receipts"], "bar raster was released"
                assert bool(sample["release_receipts"]) == (role=="native_candidate"), "wrong release arm"
                values[role][n] = statistics.median(x["pss_kib"] for x in sample["measurements"])
        savings=[values[ARMS[0]][n]-values[ARMS[1]][n] for n in range(1,5)]
        menu[phase]={"paired_savings_kib":savings,"median_savings_kib":statistics.median(savings),
                     "minimum_median_savings_kib":memory_limit_kib,
                     "pass":statistics.median(savings)>=memory_limit_kib}

    hidden=[candidates[n]["warm_hidden"]["pss_kib_median_sampled"]-
            controls[n]["warm_hidden"]["pss_kib_median_sampled"] for n in range(1,5)]
    for role in ARMS:
        for n in range(1,5):
            item=json.loads((path/f"block-{n:03}"/role/"residency-maps/warm-hidden.json").read_text())
            maps_ok &= item["available"] is True
    assert maps_ok,"partial whole-tree map coverage"
    latency = {}
    for lane in LANES:
        timing = {role:numeric_summary((e["glyph"]["capture_end_ns"]-e["key_ns"])/1e6
                    for row in cohort.values() for e in row["events"] if e["lane"]==lane)
                  for role,cohort in arms.items()}
        assert all(r["n"]==20 for r in timing.values()), f"missing {lane} first-key readback"
        delta = timing[ARMS[1]]["p95"]-timing[ARMS[0]]["p95"]
        latency[lane]={"first_key_readback_upper_bound_ms":timing,"p95_delta_ms":delta,
                       "pass":delta<=FRAME_MS}
    motion = read("native-ab.json")
    edge = {role: motion["arms"][role]["wayland_enter_to_present_ms"] for role in ARMS}
    assert all(r["n"]==20 for r in edge.values()), "missing true compositor presentation"
    delta = edge[ARMS[1]]["p95"]-edge[ARMS[0]]["p95"]
    visuals = [v for v in read("visual.json") if v["state"] in ("home","search")]
    exact = len(visuals)==20 and all(v.get("different_pixels")==v.get("unstable_pixels")==0 for v in visuals)
    hover = {role:numeric_summary(r["raster_hover"]["request_to_present_ms"] for r in cohort.values())
             for role,cohort in arms.items()}
    hover_delta=hover[ARMS[1]]["p95"]-hover[ARMS[0]]["p95"]
    hover_rgb = [visual_score(*[[read_png(path/f"block-{n:03}"/role/f"pair-raster-hover-{i}.png")
                                  for i in range(3)] for role in ARMS], BASE_REGIONS["menu"])
                 for n in range(1,5)]
    hover_exact=all(d["different_pixels"]==d["unstable_pixels"]==0 for d in hover_rgb)
    return {"scope":"settled menu; n=4 controlled first pointer-only hover per arm; long-run leak absence/GPU not proven",
            "first_hover":hover,"first_hover_p95_delta_ms":hover_delta,"hover_exact":hover_exact,
            "hover_rgb":hover_rgb,
            "menu_rgb_exact":exact,"menu_samples":menu, "hidden_paired_deltas_kib":hidden,
            "first_key":latency, "true_edge_ms":edge,"true_edge_p95_delta_ms":delta,
            "pass":exact and motion["pass"] and read("native-packaged-ab.json")["pass"]
                   and max(hidden)<=512 and delta<=FRAME_MS and hover_exact and hover_delta<=FRAME_MS
                   and all(x["pass"] for x in [*menu.values(),*latency.values()])}


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("path",type=Path)
    p.add_argument("scale",type=float,choices=(1.,1.25))
    a=p.parse_args()
    verdict=check(a.path,a.scale)
    (a.path/"menu-raster-verdict.json").write_text(json.dumps(verdict,indent=2))
    raise SystemExit(0 if verdict["pass"] else 1)
