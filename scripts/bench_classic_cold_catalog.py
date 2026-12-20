#!/usr/bin/env python3
"""True fresh-process Native show and warm reopen; measure only the hosted private lab."""
import argparse
import json
from pathlib import Path
import re

import bench_github as bench
import bench_input
from bench_classic_parity import (
    BASE_REGIONS, calibration, commit_png, green, native_lab_env, observed, paper, rectangle,
)
from ui_lab import is_socket, open_lab

MENU = re.compile(r"^classic-presentation surface=Menu\((\d+)\) clock=monotonic ns=(\d+) ", re.M)
FOCUS = re.compile(r"^classic-keyboard-focus generation=(\d+) t_ns=(\d+)$", re.M)
CATALOG = re.compile(r"^classic-boot-catalog phase=([-\w]+) elapsed_ns=(\d+) entries=(\d+)$", re.M)
STAGES = ("fixture-validation", "desktop-parse", "fixture-app-filter", "catalog-model", "state-and-initial-query")
ROLES = ("baseline", "profiled")


def startup(lab, binary):
    alias = str(binary.absolute())
    lab.env.update(native_lab_env(lab))
    lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
    lab.shutdown_argv = (alias, "quit", "--classic-lab")
    return alias


def calibration_per_scale(args, scale, out):
    with open_lab(args.baseline, fixture="bar-normal", pointer=args.pointer,
                  keyboard=args.keyboard, defer_daemon=True, artifacts=out,
                  output_scale=scale, bar={"seconds":False}, menu={"scale":1.0}) as lab:
        alias=startup(lab,args.baseline)
        lab.spawn("daemon",alias,"show","--classic-lab")
        lab.wait("native IPC",lambda:is_socket(lab.ipc))
        observed(lab,rectangle(BASE_REGIONS["menu-badge"]),paper)
        return calibration(lab,rectangle(BASE_REGIONS["field"]))


def trial(args, role, scale, entries, block, masks, order):
    binary=getattr(args,role)
    out=args.out/f"scale-{scale}"/f"catalog-{entries}"/f"block-{block}"/role
    out.mkdir(parents=True,exist_ok=False)
    badge, field, result = (rectangle(BASE_REGIONS[key]) for key in ("menu-badge","field","result"))
    first, full=masks
    with bench.daemon_group() as (group, membership), open_lab(
        binary, fixture="bar-normal", pointer=args.pointer, keyboard=args.keyboard,
        defer_daemon=True, artifacts=out, output_scale=scale, extra_apps=entries-3,
        bar={"autohide":True,"seconds":False},menu={"scale":1.0},
    ) as lab:
        alias=startup(lab,binary)
        if role=="profiled":
            lab.env["RSHELL_CLASSIC_LAB_BOOT_TRACE"]="1"
        apps=(lab.directory/"data"/"applications")
        if len(list(apps.glob("*.desktop")))!=entries:
            raise RuntimeError("wrong private catalog size")
        daemon, before_exec, boot=bench.gated_launch(lab,group,membership,
                                            command=(alias,"show","--classic-lab"))
        log=lab.directory/"daemon.log"
        def phase_ready(after, generation=None):
            txt=log.read_text()
            presents={}; focuses={}
            for g,t in MENU.findall(txt):
                g,t=int(g),int(t)
                if t>=after and (generation is None or g==generation):
                    presents[g]=min(t,presents.get(g,t))
            for g,t in FOCUS.findall(txt):
                g,t=int(g),int(t)
                if t>=after and (generation is None or g==generation):
                    focuses[g]=min(t,focuses.get(g,t))
            if not (both:=presents.keys() & focuses.keys()):
                return None
            g=min(both,key=lambda seq:max(presents[seq],focuses[seq]))
            return g,presents[g],focuses[g]

        meter=bench.Samples(group,daemon.pid,"software")
        meter.thread.start()
        warm={}
        try:
            lab.wait("new daemon IPC",lambda:is_socket(lab.ipc))
            ipc_observed=bench.monotonic()
            cold_seq, cold_present, cold_focus=lab.wait("first cold delivered frame and keyboard",lambda:phase_ready(boot["exec_observed_ns"]))
            ready=max(cold_present,cold_focus)
            cold_sample=meter.sample("first-interactive-observed")
            first_key_ns=bench.monotonic()
            bench_input.key(lab,text="t")
            cold_first=observed(lab,field,first,timeout=1.5)
            commit_png(lab,"cold-first-symbol",cold_first)
            bench_input.key(lab,text="elegram")
            observed(lab,field,full,timeout=1.5)
            commit_png(lab,"cold-complete-search",observed(lab,result,green,timeout=1.5))
            bench_input.key(lab,keys=["Escape","Escape"])
            observed(lab,badge,lambda rows:not paper(rows),timeout=1.5)

            warm_request=bench.monotonic()
            lab.run(alias,"show","--classic-lab")
            warm_seq, warm_present, warm_focus=lab.wait("warm frame in a new menu generation",
                                                   lambda:phase_ready(warm_request,cold_seq+1))
            warm_key_ns=bench.monotonic()
            bench_input.key(lab,text="t")
            warm_first=observed(lab,field,first,timeout=1.5)
            commit_png(lab,"warm-first-symbol",warm_first)
            warm=dict(menu_generation=warm_seq,request_ns=warm_request,
                      first_present_ns=warm_present,focus_ns=warm_focus,
                      request_to_interactive_ms=(max(warm_present,warm_focus)-warm_request)/1e6,
                      first_key_readback_upper_ms=(warm_first[0]["capture_end_ns"]-warm_key_ns)/1e6)
        finally:
            meter.close()

        stamps=CATALOG.findall(log.read_text())
        if role=="profiled" and (tuple(k for k,_,_ in stamps)!=STAGES
                                  or any(int(i)!=entries for _,_,i in stamps)):
            raise RuntimeError(f"catalog receipts were incomplete or contained the wrong count: {stamps}")
        if role=="baseline" and stamps:
            raise RuntimeError("control unexpectedly emitted catalog profiling receipts")
        stages={k:dict(ns=int(d),entries=int(i)) for k,d,i in stamps}
        cold=dict(menu_generation=cold_seq,exec_observed_ns=boot["exec_observed_ns"],ipc_observed_ns=ipc_observed,
                  present_ns=cold_present,focus_ns=cold_focus,
                  exec_to_interactive_ms=(ready-boot["exec_observed_ns"])/1e6,
                  first_key_readback_upper_ms=(cold_first[0]["capture_end_ns"]-first_key_ns)/1e6)
        whole=bench.phase_metrics(before_exec,cold_sample,[before_exec,*meter.raw])
        if whole["cpu_tree_ms"] is None or cold_sample["pss_kib"] is None:
            raise RuntimeError("cold process-tree accounting is incomplete")
        record=dict(role=role, scale=scale, entries=entries, block=block, order=order,
                   catalog_stages=stages, cold=cold, warm=warm, startup=whole)
        bench.write_json(out/"outcome.json",record)
        return record


def summarize(rows, n):
    results={}
    for role in ROLES:
        selected=[x for x in rows if x["role"]==role]
        if len(selected)!=n:
            raise RuntimeError("missing cold startup sample")
        results[role]=dict(
            n=len(selected),
            cold=bench.numeric_summary(r["cold"]["exec_to_interactive_ms"] for r in selected),
            warm=bench.numeric_summary(r["warm"]["request_to_interactive_ms"] for r in selected),
            first_symbol_cold_readback=bench.numeric_summary(r["cold"]["first_key_readback_upper_ms"] for r in selected),
            first_symbol_warm_readback=bench.numeric_summary(r["warm"]["first_key_readback_upper_ms"] for r in selected),
            startup_tree_cpu_ms=bench.numeric_summary(r["startup"]["cpu_tree_ms"] for r in selected),
            startup_tree_pss_peak_kib=bench.numeric_summary(r["startup"]["pss_kib_peak_sampled"] for r in selected),
            startup_tree_rss_peak_kib=bench.numeric_summary(r["startup"]["rss_kib_peak_sampled"] for r in selected),
            catalog_phase_ms={} if role=="baseline" else {
                k:bench.numeric_summary(t["catalog_stages"][k]["ns"]/1e6 for t in selected) for k in STAGES},
        )
    return results


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in (*ROLES,"pointer","keyboard","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    parser.add_argument("--blocks",type=int,choices=(2,4,6),default=6)
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    bench.write_json(args.out/"metadata.json",dict(
       scope="Warm OS caches unspecified; fresh daemon not cold disk. Stock installed show CLI, private Sway/Pixman, first presentation and keyboard focus, plus real first symbol. Not physical Hyprland/RTX.",
       control=bench.file_digest(args.baseline), observer=bench.file_digest(args.profiled),
       app_parser_note="Lab first authenticates every fixture file separately. That cost is not part of the production parser. The shared desktop parsing phase is reported separately.",
       sway=bench.command_text("sway","--version"), repeats=args.blocks, exact_catalog_entries=[51,243,2048],
    ))
    results={}
    for scale in (1.,1.25):
        masks=calibration_per_scale(args,scale,args.out/f"scale-{scale}"/"calibration")
        results[str(scale)]={}
        for entries in (51,243,2048):
            rows=[]
            for block in range(1,args.blocks+1):
                order=ROLES if block%2 else ROLES[::-1]
                for position,role in enumerate(order):
                    print(f"cold show {scale=} {entries=} {block=} {role=}",flush=True)
                    r=trial(args,role,scale,entries,block,masks,position)
                    rows.append(r)
                    with (args.out/"trials.jsonl").open("a") as stream:
                        print(json.dumps(r,allow_nan=False),file=stream)
            results[str(scale)][str(entries)]=summarize(rows,args.blocks)
            bench.write_json(args.out/"summary.json",results)
    return 0


if __name__=="__main__":
    raise SystemExit(main())
