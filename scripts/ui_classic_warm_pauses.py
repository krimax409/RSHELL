#!/usr/bin/env python3
"""Same hosted VM: true warm-hidden pauses and real F10/key at 125%."""
import argparse
import re
import time
from pathlib import Path

import bench_github as bench
import bench_input
import bench_maps
import bench_proc
from bench_classic_parity import (BASE_REGIONS, H, NATIVE_COMMITS, W, calibration,
                                  commit_png, hotkey, native_lab_env, observed, paper, rectangle)
from ui_lab import is_socket, open_lab, pointer_command

PAUSES = (1, 10, 60, 300)
ARMS = ("baseline", "candidate")


def run(args, alias, destination):
    destination.mkdir(parents=True)
    with bench.daemon_group() as (group, membership), open_lab(
        alias, size=(W,H), fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray, tray_count=8,
        defer_daemon=True, artifacts=destination, output_scale=1.25,
        bar={"autohide":True,"seconds":False},
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        cli = str(alias.absolute())
        hotkey(lab,(cli,"toggle","--classic-lab"))
        lab.shutdown_argv = (cli,"quit","--classic-lab")
        daemon, _, _ = bench.gated_launch(lab,group,membership,command=[cli,"daemon","--classic-lab"])
        lab.wait("authenticated native IPC",lambda: is_socket(lab.ipc))
        pointer = lab.directory/"pointer.pipe"
        log = lab.directory/"daemon.log"
        bar,badge,field = (rectangle(BASE_REGIONS[name]) for name in ("bar","menu-badge","field"))
        def read():
            return log.read_text(errors="replace")
        def mark():
            return len(read())
        def physical_f10():
            bench_input.key(lab,keys=["F10"])
        def plate(rows):
            try:
                bench_input.paper_plate(rows,scale=1.25)
                return True
            except RuntimeError:
                return False
        def hidden():
            states = re.findall(r"^classic-bar output=HEADLESS-1 visible=(true|false) ",read(),re.M)
            return bool(states) and states[-1]=="false"

        # Exercise rendered bar and load real launcher/font/icon paths before
        # any pause. All subsequent windows are warmed, not fresh daemon boots.
        pointer_command(pointer,("abs",str(W//2),str(H-1)))
        observed(lab,bar,plate)
        physical_f10()
        observed(lab,badge,paper)
        first_glyph,_ = calibration(lab,field)
        rows = []
        for pause in PAUSES:
            lab.run(cli,"hide","--classic-lab")
            pointer_command(pointer,("abs","25","20"))
            lab.wait("confirmed hidden bar",hidden)
            observed(lab,bar,lambda pixels:not plate(pixels))
            observed(lab,badge,lambda pixels:not paper(pixels))
            if not hidden():
                raise RuntimeError("pixel absence does not agree with native hidden state")
            a_sched = bench_maps.thread_activity(group)
            a = bench_proc.sample(group,daemon.pid)
            time.sleep(pause)
            b = bench_proc.sample(group,daemon.pid)
            b_sched = bench_maps.thread_activity(group)
            def complete(row):
                return all(row[k] is not None for k in ("pss_kib","rss_kib","cpu_usage_usec"))
            if not complete(a) or not complete(b) or a["pid_start_ticks"] != b["pid_start_ticks"]:
                raise RuntimeError("incomplete or changed process tree over hidden pause")
            sched = bench_maps.thread_activity_delta(a_sched,b_sched)
            if sched["unreadable_at_start"] or sched["unreadable_at_end"] or sched["identity_rejected"]:
                raise RuntimeError("incomplete scheduler counter capture")
            commits = sum(a["t_ns"] <= int(t) <= b["t_ns"] for t in NATIVE_COMMITS.findall(read()))
            if commits or not hidden() or b["t_ns"]-a["t_ns"] < pause*10**9:
                raise RuntimeError("not a full frame-free warm hidden pause")
            i = mark()
            request=time.monotonic_ns()
            physical_f10()
            # Same first-key timing policy as the prior crossover. Do not
            # wait for the focus signal or a captured frame before typing.
            key_target = request + 50_000_000
            time.sleep(max(0,(key_target - time.monotonic_ns())/1e9))
            key_ns = time.monotonic_ns()
            if not 0 <= key_ns-key_target <= 12_000_000:
                raise RuntimeError("could not submit the first key in the 50–62ms window")
            bench_input.key(lab,text="t")
            def receipt():
                tail = read()[i:]
                sequences=set(re.findall(r"^classic-motion-frame t_ns=\d+ surface=menu output=HEADLESS-1 seq=(\d+) ",tail,re.M))
                found=[int(t) for seq,t in re.findall(r"^classic-motion-present seq=(\d+) t_ns=(\d+)$",tail,re.M)
                       if seq in sequences and int(t)>=request]
                return min(found) if found else None
            first = lab.wait("actual new menu presentation after F10",receipt)
            commit_png(lab,f"reopen-{pause}",observed(lab,badge,paper))
            lab.wait("fresh launcher keyboard focus",
                     lambda: bool(re.search(r"^classic-keyboard-focus generation=.+",read()[i:],re.M)))
            glyph = commit_png(lab,f"first-glyph-{pause}",observed(lab,field,first_glyph))
            rows.append({"pause_s":pause,"commits":commits,"idle":bench.phase_metrics(a,b,[a,b]),
                         "raw_tree_endpoints":[a,b],"scheduler_proxy":sched,
                         "f10_request_ns":request,"menu_present_ns":first,
                         "f10_submission_to_present_ms":(first-request)/1e6,
                         "first_key_ns":key_ns,"glyph_capture":glyph,
                         "key_submission_to_glyph_capture_upper_ms":(glyph["capture_end_ns"]-key_ns)/1e6})
            bench.write_json(destination/"trials.json",rows)
        return rows


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("baseline","candidate","pointer","keyboard","tray","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=True)
    rows={role:[] for role in ARMS}
    for block,order in enumerate((ARMS,ARMS[::-1]),1):
        for role in order:
            rows[role].append(run(args,getattr(args,role),args.out/f"block-{block}"/role))
    summary={}
    for pause in PAUSES:
        summary[pause]={}
        for role,blocks in rows.items():
            items=[next(x for x in block if x["pause_s"]==pause) for block in blocks]
            stats={}
            for metric in ("f10_submission_to_present_ms","key_submission_to_glyph_capture_upper_ms"):
                vals=[x[metric] for x in items]
                stats[metric]={"values":vals,"max":max(vals),"n":len(vals)}
            stats["hidden_pss_kib"] = [x["idle"]["pss_kib_median_sampled"] for x in items]
            stats["hidden_rss_kib"] = [x["idle"]["rss_kib_median_sampled"] for x in items]
            stats["hidden_cpu_one_core_pct"] = [100*x["idle"]["cpu_tree_cores"] for x in items]
            stats["f10_to_first_key_submission_ms"] = [(x["first_key_ns"]-x["f10_request_ns"])/1e6 for x in items]
            summary[pause][role]=stats
    bench.write_json(args.out/"summary.json",{
        "timing_scope":"virtual F10 submission to wp_presentation; glyph is screenshot upper bound",
        "sample_scope":"two AB/BA observations of each pause per arm; no p95",
        "pauses":summary,"physical_input_or_gpu_measured":False})


if __name__=="__main__":
    main()
