#!/usr/bin/env python3
"""A/B native first input during an attested real SNI NewIcon burst on isolated Wayland."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import re
import subprocess
import time

import bench_github as bench
import bench_input
from bench_classic_parity import (
    BASE_REGIONS, H, PAPER, PRESENTED_EDGE, W, calibration, check_click_pacing,
    commit_png, green, native_lab_env, observed, paper, rectangle, rgb_count, wait_actual_start,
)
from gridlines import decode_png
from ui_classic_sni_pressure import ITEM, WATCHER, fingerprints
from ui_lab import is_socket, open_lab, pointer_command

ROLES = ("baseline","candidate")


def run(args, role, scale, block, out):
    out.mkdir(parents=True, exist_ok=False)
    binary = getattr(args, role)
    try:
        # Owner, event and state are isolated; capture parent excludes fixture CPU and memory.
        with bench.daemon_group() as (group, membership), open_lab(
            binary, size=(W,H), fixture="bar-worst", pointer=args.pointer,
            keyboard=args.keyboard, artifacts=out, defer_daemon=True,
            output_scale=scale, bar={"autohide":True,"seconds":False}, menu={"scale":1.0},
        ) as lab:
            lab.env.update(native_lab_env(lab))
            lab.env["RSHELL_CLASSIC_LAB_TRACE"]="1"
            alias=str(binary.absolute())
            lab.shutdown_argv=(alias,"quit","--classic-lab")
            exe,_,_ = bench.gated_launch(lab, group, membership,
                                        command=(alias,"daemon","--classic-lab"))
            lab.wait("native IPC",lambda:is_socket(lab.ipc))
            fifo=lab.directory/"pointer.pipe"
            log=lab.directory/"daemon.log"
            traylog=lab.directory/"tray-pressure.log"
            lab.env.update(GRIDLINES_SNI_PRESSURE="color",
                           GRIDLINES_SNI_PRESSURE_BUS_PID=str(lab.services["dbus"].pid))
            lab.spawn("tray-pressure",args.tray,"4","--serve")
            regions = {name:rectangle(coords) for name,coords in BASE_REGIONS.items()}
            edge = (W-4,H-1)
            def move(where):
                pointer_command(fifo,("abs",*map(str,where)))
            def reads():
                s=traylog.read_text()
                return tuple(s.count(f"sni-pressure-read item={i}\n") for i in range(4,8))
            def observed_reads(before,require_all=False):
                now=reads()
                changed=all(c>b for b,c in zip(before,now)) if require_all else any(c>b for b,c in zip(before,now))
                return now if changed else None
            def hidden():
                states=re.findall(r"^classic-bar output=HEADLESS-1 visible=(true|false) ",log.read_text(),re.M)
                return states[-1:]==["false"]
            def settle_hidden():
                move((8,8))
                lab.wait("hidden native bar",hidden)
            def notify(i):
                t0=bench.monotonic()
                bus=lab.env["DBUS_SESSION_BUS_ADDRESS"]
                lab.run("busctl",f"--address={bus}","--timeout=3s","call",
                        WATCHER,f"/Item{i}",ITEM,"BenchSetIcon","b","false",capture_output=True)
                return {"item":i,"request_ns":t0,"returned_ns":bench.monotonic()}

            move(edge)
            bar = regions["bar"]
            def actual_tray_and_start(rows):
                return fingerprints(rows,scale) is not None and rgb_count(rows,PAPER)>75
            _, initial=observed(lab,bar,actual_tray_and_start,timeout=10)
            (lab.directory/"initial-bar.png").write_bytes(initial)
            # paper_plate already returns an absolute screen Y (BAR_Y plus
            # crop offset). Only X is relative to the extracted bar crop.
            dx,screen_y=bench_input.paper_plate(decode_png(initial),scale=scale)
            bx,_,_,_=BASE_REGIONS["bar"]
            start_at=(bx+dx,screen_y)
            bench.write_json(out/"calibration-start.json",{"absolute_wayland_xy":start_at})
            if not (0 <= start_at[0] < W and H-40 <= start_at[1] < H):
                raise RuntimeError(f"START calibration outside bar: {start_at}")
            move(start_at)
            start_request=bench.monotonic()
            pointer_command(fifo,("click","left"))
            wait_actual_start(log,start_request)
            commit_png(lab,"initial-start",observed(lab,regions["menu-badge"],paper))
            first, full = calibration(lab,regions["field"])
            bench_input.key(lab,keys=["Escape"])
            observed(lab, regions["menu-badge"], lambda pixels:not paper(pixels))
            settle_hidden()
            result={"role":role,"scale":scale,"block":block,"trials":[],"initial_reads":reads()}
            if not all(result["initial_reads"]): raise RuntimeError("tray pressure peers missing")

            with ThreadPoolExecutor(max_workers=4) as dispatch:
                for i in range(args.repeats):
                    lanes = ("quiet","burst") if (block+i)%2==0 else ("burst","quiet")
                    for lane in lanes:
                        settle_hidden()
                        time.sleep(.10)
                        event={"trial":i,"phase":lane}
                        result["trials"].append(event)
                        sample=bench.Samples(group,exe.pid,"software")
                        cpu_start=sample.sample("before")
                        sample.thread.start()
                        try:
                            initial_reads=reads()
                            futures=[]
                            if lane=="burst":
                                futures=[dispatch.submit(notify,j) for j in range(4,8)]
                                event["provider_first_observed"] = lab.wait(
                                    "first real SNI reread of the pressure burst",
                                    lambda:observed_reads(initial_reads))
                            event["read_counts_before_edge"]=reads()
                            event["edge_request_ns"]=bench.monotonic()
                            move(edge)
                            def presentation():
                                found=[(int(a),int(b)) for a,b in PRESENTED_EDGE.findall(log.read_text())
                                       if int(a)>=event["edge_request_ns"]]
                                return found[0] if found else None
                            enter,present=lab.wait("first actual working bar frame",presentation,timeout=1.5)
                            event.update(enter_ns=enter,present_ns=present,edge_to_present_ms=(present-enter)/1e6)
                            move(start_at)
                            event["click_request_ns"]=bench.monotonic()
                            pointer_command(fifo,("click","left"))
                            click=wait_actual_start(log,event["click_request_ns"])
                            when=click+50_000_000
                            before=bench.monotonic()
                            if before<when: time.sleep((when-before)/1e9)
                            event["read_counts_before_key"]=reads()
                            event["key_request_ns"]=bench.monotonic()
                            if not check_click_pacing(click,event["key_request_ns"],50):
                                raise RuntimeError("could not pace the first key after the real click")
                            bench_input.key(lab,text="t")
                            key=observed(lab,regions["field"],first,timeout=1.5)
                            event["key_to_readback_upper_ms"]=(key[0]["capture_end_ns"]-event["key_request_ns"])/1e6
                            commit_png(lab,f"{lane}-{i}-first-symbol",key)
                            bench_input.key(lab,text="elegram")
                            observed(lab,regions["field"],full,timeout=1.5)
                            visible=observed(lab,regions["result"],green,timeout=1.5)
                            commit_png(lab,f"{lane}-{i}-full-search",visible)
                            if lane=="burst":
                                event["provider_calls"]=[f.result() for f in futures]
                                event["provider_all_reads"] = lab.wait(
                                    "all four real SNI rereads",
                                    lambda:observed_reads(initial_reads,require_all=True))
                            else:
                                if reads()!=initial_reads:
                                    raise RuntimeError("background icon reread contaminated quiet reference")
                            event["pass"]=True
                        except (OSError,ValueError,RuntimeError,TimeoutError,subprocess.SubprocessError) as err:
                            event.update({"pass":False,"error":str(err)})
                            lab.capture(lab.directory/f"fail-{lane}-{i}.png")
                        finally:
                            c=sample.sample("after")
                            sample.close()
                            event["activity"]=bench.phase_metrics(cpu_start,c,sample.raw)
                            if not all((p.get("coverage",{}).get("complete") and p.get("pss_kib") is not None)
                                       for p in (cpu_start,c)):
                                event.update({"pass":False,"sampling_error":"incomplete process tree"})
                            bench.write_json(out/"partial.json",result)
                        bench_input.key(lab,keys=["Escape","Escape"])
                settle_hidden()
            result["pass"]=len(result["trials"])==2*args.repeats and all(t["pass"] for t in result["trials"])
            bench.write_json(out/"result.json",result)
            return result
    except (OSError,ValueError,RuntimeError,TimeoutError,subprocess.SubprocessError) as err:
        return {"role":role,"block":block,"error":str(err),"pass":False}


def compare(items, repeats):
    summary={}
    for role in ROLES:
        rows=[t for arm in items if arm["role"]==role for t in arm.get("trials",[])]
        summary[role]={}
        for lane in ("quiet","burst"):
            chosen=[t for t in rows if t.get("phase")==lane and t.get("pass")]
            summary[role][lane]={"n_expected":2*repeats,"n":len(chosen),
                                **{k:bench.numeric_summary(t[k] for t in chosen) for k in
                                   ("edge_to_present_ms","key_to_readback_upper_ms")}}
    passed=all(row["pass"] for row in items)
    for lane in ("quiet","burst"):
        passed &= all(summary[role][lane]["n"]==2*repeats for role in ROLES)
        for k in ("edge_to_present_ms","key_to_readback_upper_ms"):
            a,b=(summary[role][lane][k]["p95"] for role in ROLES)
            passed &= a is not None and b is not None and b <= a+16.7
            if k == "edge_to_present_ms":
                passed &= b is not None and b < 100
    return {"pass":passed,"summary":summary,
            "scope":"physically delivered private Wayland edge/presentation; query latency upper-bound from key request to verified screenshot; alternate real SNI bursts against quiet, not a physical GPU result",
            "rows":items}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in (*ROLES,"pointer","keyboard","tray","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    parser.add_argument("--repeats",type=int,choices=(2,4,6),default=6)
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    verdict={}
    for scale in (1.,1.25):
        rows=[]
        for block,roles in enumerate((ROLES,ROLES[::-1])):
            for role in roles:
                rows.append(run(args,role,scale,block,args.out/str(scale)/str(block)/role))
        verdict[str(scale)]=compare(rows,args.repeats)
        bench.write_json(args.out/"verdict.json",verdict)
    return int(not all(item["pass"] for item in verdict.values()))


if __name__=="__main__":
    raise SystemExit(main())
