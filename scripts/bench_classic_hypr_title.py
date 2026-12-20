#!/usr/bin/env python3
"""Measure private Hyprland title replay on real Wayland with exact installed binaries."""

import argparse
import json
from pathlib import Path
import re
import time

import bench_github as bench
import bench_input
from bench_classic_parity import (
    BASE_REGIONS, PRESENTED_EDGE, calibration, commit_png, green, native_lab_env, observed,
    paper, rectangle, wait_actual_start,
)
from gridlines import decode_png, read_png
from ui_lab import is_socket, open_lab, pointer_command

ROLES = ("baseline", "candidate")
READS = ("j/clients", "j/monitors", "j/workspaces", "j/activewindow",
         "j/devices", "j/getoption input:kb_layout")
EVENTS = [
    {"after_ms": 100 + i * 12,
     "line": f"windowtitlev2>>0xc0{i % 3},Title {i % 3}: {i}, обновление"}
    for i in range(180)
]
W, H = bench.SIZE
VISIBLE = re.compile(r"^classic-bar output=HEADLESS-1 visible=(true|false) ", re.M)
HIDDEN_FRAMES = re.compile(r"^classic-motion-frame .*? surface=bar ", re.M)
BAR_SUBMIT = re.compile(r"^classic-motion-frame t_ns=(\d+) surface=bar output=HEADLESS-1 seq=(\d+) phase=(\S+)", re.M)
PRESENT_SEQ = re.compile(r"^classic-motion-present seq=(\d+) t_ns=(\d+)$", re.M)
DISCARD_SEQ = re.compile(r"^classic-motion-discard seq=(\d+)$", re.M)
TITLE_REGION = rectangle((0, 758, 345, 39))


def bar_presentation(trace, request):
    submits = {int(seq): int(stamp) for stamp,seq,phase in BAR_SUBMIT.findall(trace)
               if phase != "hidden" and int(stamp) >= request}
    discards = set(map(int, DISCARD_SEQ.findall(trace)))
    found = [(int(stamp),int(seq)) for seq,stamp in PRESENT_SEQ.findall(trace)
             if int(seq) in submits and int(seq) not in discards and int(stamp) >= submits[int(seq)]]
    if not found:
        return None
    present,seq = min(found)
    edge = next((int(enter) for enter,t in PRESENTED_EDGE.findall(trace)
                 if int(t)==present and request<=int(enter)<=submits[seq]), None)
    discarded_first = next((s for s in sorted(submits) if s<seq and s in discards), None)
    return dict(seq=seq, pointer_request_ns=request, submission_ns=submits[seq], actual_present_ns=present,
                discarded_earlier_visible_seq=discarded_first, actual_edge_enter_ns=edge,
                request_to_present_upper_ms=(present-request)/1e6,
                actual_edge_to_present_ms=None if edge is None else (present-edge)/1e6)


def prepare(_lab, fixture):
    mock = json.loads(fixture.read_text())
    # Keep the existing 30 clients. Use a single visible workspace tab
    # so the regular Classic status label actually has space to show a title.
    active = next(c for c in mock["clients"] if c["address"] == mock["activewindow"])
    active["class"] = active["initialClass"] = "Terminal"
    active["title"] = "Before fixture title"
    mock["workspaces"] = [dict(id=99, name="99", monitor="HEADLESS-1", windows=30)]
    mock["urgent"] = []
    fixture.write_text(json.dumps(mock))


def trial(args, role, scale, block):
    binary = getattr(args, role)
    out = args.out / f"scale-{scale}" / f"pair-{block}" / role
    out.mkdir(parents=True,exist_ok=False)
    regions = {name:rectangle(coords) for name,coords in BASE_REGIONS.items()}
    with bench.daemon_group() as (group, membership), open_lab(
        binary, pointer=args.pointer, keyboard=args.keyboard, defer_daemon=True,
        output_scale=scale, fixture="bar-worst", artifacts=out, events=EVENTS,
        bar={"autohide":True,"seconds":False}, menu={"scale":1.0}, prepare_fixture=prepare,
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        alias = str(binary.absolute())
        lab.shutdown_argv = (alias, "quit", "--classic-lab")
        daemon, _, _ = bench.gated_launch(lab, group, membership,
                                        command=(alias,"daemon","--classic-lab"))
        lab.wait("native IPC", lambda:is_socket(lab.ipc))
        log = lab.directory/"daemon.log"
        fifo = lab.directory/"pointer.pipe"
        hypr = lab.directory/"r"/"hypr"/lab.env["HYPRLAND_INSTANCE_SIGNATURE"]/".socket.sock"
        res = dict(role=role, scale=scale, block=block)
        def move(where):
            pointer_command(fifo,("abs",*map(str,where)))
        def status():
            return json.loads(bench.ready_request(hypr,"bench/status"))
        lab.wait("private event subscriber",lambda:status()["listeners"] > 0)

        def visibility(shown):
            want = "true" if shown else "false"
            return VISIBLE.findall(log.read_text())[-1:] == [want]
        def rehide():
            move((8,8))
            lab.wait("hidden native bar",lambda:visibility(False))
        def reveal():
            t = bench.monotonic()
            move((W-4,H-1))
            lab.wait("visible native bar",lambda:visibility(True))
            receipt = lab.wait("first actual presented bar frame",lambda:bar_presentation(log.read_text(),t))
            if not 0 <= receipt["request_to_present_upper_ms"] < 100:
                raise RuntimeError(f"request→presented bar exceeded 100 ms: {receipt}")
            # A matching real frame must also show the usable START; a surface
            # acknowledgement without a presented first frame is never enough.
            clean_pixel_frame()
            return receipt
        def start_click(start):
            move(start)
            t = bench.monotonic()
            pointer_command(fifo,("click","left"))
            return wait_actual_start(log,t)
        def capture(path,region,check):
            evidence=observed(lab,region,check)
            commit_png(lab,path,evidence)
            return decode_png(evidence[1])
        def clean_pixel_frame():
            _, image=observed(lab,regions["bar"],paper)
            return decode_png(image)
        def measure(name, action):
            meter=bench.Samples(group,daemon.pid,"software")
            begin=meter.sample(f"{name}:begin")
            meter.thread.start()
            try:
                receipt=action()
            finally:
                end=meter.sample(f"{name}:end")
                meter.close()
                for row in (begin,end):
                    pids = row.get("pids",{})
                    if row.get("pss_kib") is None or not row.get("coverage",{}).get("complete"):
                        raise RuntimeError(f"incomplete whole process tree: {pids}")
                bench.write_json(out/f"{name}-samples.json",meter.raw)
            result=bench.phase_metrics(begin,end,meter.raw)
            if result["cpu_tree_ms"] is None or result["pss_kib_peak_sampled"] is None:
                raise RuntimeError("no valid cgroup CPU/PSS")
            res[name]=dict(metrics=result, receipt=receipt)
        def settled():
            s=status()
            return s if not s["running"] and s["sent"]==len(EVENTS) and s["snapshot_after_burst"] else None
        def burst():
            bench.require_ack(hypr,"bench/start")
            lab.wait("all real Unix events and a final client reply", settled)
            # Finish the last frame and any remaining snapshot fields in both arms.
            time.sleep(.25)
            return status()
        def trace_count():
            return len(HIDDEN_FRAMES.findall(log.read_text()))

        rehide()
        res["edge_initial"]=reveal()
        start=bench_input.paper_plate(clean_pixel_frame(),scale=scale)
        if not (0 <= start[0] < W and H-40 <= start[1] < H):
            raise RuntimeError(f"calibrated START outside bar: {start}")
        baseline_title = capture("title-before",TITLE_REGION,lambda rows:True)
        start_click(start)
        capture("initial-start",regions["menu-badge"],paper)
        first, full=calibration(lab,regions["field"])
        bench_input.key(lab,keys=["Escape","Escape"])
        observed(lab,regions["menu-badge"],lambda rows:not paper(rows))
        rehide()

        before=trace_count()
        if before == 0:
            raise RuntimeError("no prior bar commits in the active frame observer")
        measure("quiet_hidden",lambda:time.sleep(3))
        measure("hidden_burst",burst)
        res["hidden_frames"] = trace_count()-before
        if res["hidden_frames"] != 0:
            raise RuntimeError("an event-only hidden bar committed a new frame")
        res["edge_after_hidden_burst"]=reveal()
        final_title = capture("title-after-hidden",TITLE_REGION,lambda rows: rows != baseline_title)

        bench.require_ack(hypr,"bench/reset")
        capture("title-reset",TITLE_REGION,lambda rows:rows == baseline_title)
        measure("visible_burst",burst)
        capture("title-after-visible",TITLE_REGION,lambda rows:rows == final_title)
        # Real event socket, deliberately simulated compositor state: structural
        # focus changes still require all six reads and a new visible label.
        before=status()["reads"]
        bench.require_ack(hypr,'dispatch hl.dsp.focus({window = "address:0xc01"})')
        def all_full():
            after=status()["reads"]
            return after if all(after[k] > before[k] for k in READS) else None
        res["full_event_reads"]=lab.wait("full refresh after structural focus",all_full)
        capture("title-after-focus",TITLE_REGION,lambda rows:rows!=final_title)

        # Real click and Wayland keyboard during a separate replay, not mixed
        # into the measured background CPU/PSS burst.
        bench.require_ack(hypr,"bench/reset")
        capture("title-second-reset",TITLE_REGION,lambda rows:rows==baseline_title)
        rehide()
        bench.require_ack(hypr,"bench/start")
        lab.wait("title replay has begun",lambda:status()["sent"] >= 2)
        res["edge_under_burst"]=reveal()
        click=start_click(start)
        mark=click+50_000_000
        now=bench.monotonic()
        if now < mark:
            time.sleep((mark-now)/1e9)
        res["sent_at_first_input"]=status()["sent"]
        if not 0 < res["sent_at_first_input"] < len(EVENTS):
            raise RuntimeError("first input did not overlap the event replay")
        key_ns=bench.monotonic()
        bench_input.key(lab,text="t")
        first_frame=observed(lab,regions["field"],first,timeout=1.5)
        res["first_symbol_readback_upper_ms"]=(first_frame[0]["capture_end_ns"]-key_ns)/1e6
        commit_png(lab,"first-symbol-under-burst",first_frame)
        bench_input.key(lab,text="elegram")
        observed(lab,regions["field"],full,timeout=1.5)
        capture("complete-search-under-burst",regions["result"],green)
        lab.wait("press replay complete",settled)
        bench_input.key(lab,keys=["Escape","Escape"])
        rehide()
        res["pass"]=True
        bench.write_json(out/"outcome.json",res)
        return res


def report(rows, out, scale):
    by_role = {role:[r for r in rows if r["role"]==role] for role in ROLES}
    facts={}
    for role, trials in by_role.items():
        facts[role] = {
            "n":len(trials),
            "edge_request_to_present_under_burst_upper_ms":bench.numeric_summary(
                t["edge_under_burst"]["request_to_present_upper_ms"] for t in trials),
            "actual_edge_to_present_under_burst_ms":bench.numeric_summary(
                t["edge_under_burst"]["actual_edge_to_present_ms"] for t in trials
                if t["edge_under_burst"]["actual_edge_to_present_ms"] is not None),
            "first_symbol_readback_upper_ms":bench.numeric_summary(t["first_symbol_readback_upper_ms"] for t in trials),
            "phases":{phase:{
                field:bench.numeric_summary(t[phase]["metrics"][field] for t in trials)
                for field in ("cpu_tree_ms","cpu_tree_cores","pss_kib_median_sampled",
                              "pss_kib_peak_sampled","rss_kib_peak_sampled")
            } for phase in ("quiet_hidden","hidden_burst","visible_burst")},
        }
    exact={}
    for pair in (1,2):
        paths=[out/f"scale-{scale}"/f"pair-{pair}"/r for r in ROLES]
        for name in ("title-before","title-after-hidden","title-after-visible","title-after-focus"):
            exact[f"{pair}:{name}"]=read_png(paths[0]/f"{name}.png")==read_png(paths[1]/f"{name}.png")
    gates = {r:{} for r in ROLES}
    for role, trials in by_role.items():
        for phase in ("hidden_burst","visible_burst"):
            seen = [t[phase]["receipt"]["reads"] for t in trials]
            gates[role][phase] = len(seen)==2 and all(counts["j/clients"] >= 1 and
                all(counts[k] == counts["j/clients"] if role=="baseline" else counts[k]==0
                    for k in READS[1:]) for counts in seen)
    # This focused short lane establishes accounting and UI correctness. Only
    # call a CPU benefit defensible when both paired blocks improve, not from n=2 p95.
    delta = {}
    for phase in ("hidden_burst","visible_burst"):
        delta[phase] = [
            b[phase]["metrics"]["cpu_tree_ms"]-a[phase]["metrics"]["cpu_tree_ms"]
            for a,b in zip(by_role["baseline"],by_role["candidate"],strict=True)
        ]
    latency_ok = all(
        facts["candidate"][metric]["p95"] <= facts["baseline"][metric]["p95"] + 16.7
        for metric in ("edge_request_to_present_under_burst_upper_ms","first_symbol_readback_upper_ms"))
    residency_ok = all(
        t[phase]["metrics"]["pss_kib_median_sampled"] <= 20*1024
        for t in rows for phase in ("quiet_hidden","hidden_burst","visible_burst"))
    residency_ok &= all(
        b[phase]["metrics"]["pss_kib_median_sampled"] <= a[phase]["metrics"]["pss_kib_median_sampled"]+512
        for a,b in zip(by_role["baseline"],by_role["candidate"],strict=True)
        for phase in ("quiet_hidden","hidden_burst","visible_burst"))
    return dict(pass_=len(rows)==4 and all(all(g.values()) for g in gates.values())
                and all(exact.values()) and latency_ok and residency_ok,
                queries=gates, exact_title_rgb=exact, descriptive_input_tail_gate=latency_ok,
                whole_tree_at_most_20mib=residency_ok, paired_cpu_delta_ms=delta, stats=facts)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in (*ROLES,"pointer","keyboard","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    bench.write_json(args.out/"metadata.json",dict(
        scope="Real Sway/Pixman Wayland, isolated Hyprland IPC replay; no physical GPU or compositor benchmark.",
        edge_observer="True first visible compositor-presented sequence. Request-to-present is an upper bound; actual entry separately reported only when attested.",
        events=EVENTS, roles=ROLES, sway=bench.command_text("sway","--version"),
        full_whole_tree_cpu_and_rss=True,
    ))
    results={}
    for scale in (1.,1.25):
        rows=[]
        for block,roles in enumerate((ROLES,ROLES[::-1]),1):
            for role in roles:
                print(f"title replay: {scale=} {block=} {role=}",flush=True)
                rows.append(trial(args,role,scale,block))
        results[str(scale)] = report(rows,args.out,scale)
        bench.write_json(args.out/"verdict.json",results)
    return int(not all(item["pass_"] for item in results.values()))


if __name__=="__main__":
    raise SystemExit(main())
