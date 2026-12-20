#!/usr/bin/env python3
"""Compare first-preview stages and separate actual Wayland present from readback.

Only compatible with the same private observer instrumentation on both installed
packages. A request timestamp is recorded before the virtual seat writes; the
app's verified pointer receipt, not that upper bound, anchors actual latency.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import time

from collections import Counter

import bench_github as bench
import bench_input
from bench_classic_parity import BASE_REGIONS, commit_png, native_lab_env, observed, rectangle, rgb_count
from inspect_native_first_preview import PROBE, TARGET_RECEIPT, join
from ui_lab import is_socket, open_lab, pointer_command
from ui_live_preview import A, B, prepare_source, target_node

WIDTH, HEIGHT = bench.SIZE
ROLES = ("baseline", "candidate")
MODES = ("actual-only", "original-poll")
COORD = r"(-?\d+(?:\.\d+)?)"
TARGET = re.compile(rf"^classic-preview-target x={COORD} y={COORD} w={COORD} h={COORD}$", re.M)
PLACEMENT = re.compile(r"^classic-preview-placement x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)$", re.M)
PANEL = rectangle((0, 455, WIDTH, HEIGHT-495))
BAR = rectangle(BASE_REGIONS["bar"])


def rgb_present(rows, color):
    return rgb_count(rows, color) >= 80


def fresh_target_receipts(raw, requested):
    fresh = [(int(epoch), int(stamp)) for epoch, output, address, stamp
             in TARGET_RECEIPT.findall(raw)
             if output == "HEADLESS-1" and address == "0xcafe" and int(stamp) >= requested]
    if len(fresh) > 1:
        raise RuntimeError("more than one fresh hover generation reached this pointer request")
    return fresh


def probe_after_receipt(raw, requested):
    fresh = fresh_target_receipts(raw, requested)
    if not fresh:
        return None
    probe = fresh[0][0]
    try:
        return join(raw, probe, requested)
    except ValueError as exc:
        # State may still be arriving, but never suppress contradictory receipts.
        key = str(exc)
        if key.startswith("missing independent") or key in (
            "no valid image-bearing commit after this thumbnail reached the UI",
            "no actually presented preview frame for this hover",
        ):
            return None
        raise


def close_confirmed(daemon, log, stops):
    if log.read_text().count("classic-preview-stop") <= stops:
        return False
    for p in (Path("/proc")/str(daemon.pid)/"task").glob("*/comm"):
        try:
            if p.read_text().strip() == "classic-preview":
                return False
        except FileNotFoundError:
            pass
    return True


def trial(args, role, scale, block):
    alias = getattr(args, role).absolute()
    location = args.out/f"scale-{scale}"/f"block-{block:02}"/role
    location.mkdir(parents=True,exist_ok=False)
    source = {}

    def prepare(lab, fixture):
        source["id"], source["control"] = prepare_source(lab, fixture, args.fixture, "--damage-on-change")

    with bench.daemon_group() as (group, membership), open_lab(
        alias, pointer=args.pointer, keyboard=args.keyboard, defer_daemon=True,
        fixture="bar-worst", tray_count=0, output_scale=scale, artifacts=location, prepare_fixture=prepare,
        bar={"autohide": True, "live_preview": "always", "seconds": False},
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_PREVIEW_STAGE_TRACE="1", RSHELL_CLASSIC_LAB_TRACE="1")
        lab.shutdown_argv = (str(alias),"quit","--classic-lab")
        daemon, _, _ = bench.gated_launch(lab, group, membership,
                                        command=(str(alias),"daemon","--classic-lab"))
        lab.wait("native IPC",lambda:is_socket(lab.ipc))
        pointer = lab.directory/"pointer.pipe"
        log = lab.directory/"daemon.log"
        def move(point):
            pointer_command(pointer,("abs",*map(str,point)))
        away=(WIDTH-4,HEIGHT-20)
        move((WIDTH-4,HEIGHT-1))
        def actual_bar(rows):
            try:
                bench_input.paper_plate(rows,scale=scale)
                return True
            except RuntimeError:
                return False
        observed(lab,BAR,actual_bar)
        hit=lab.wait("real preview task hit rectangle",lambda: TARGET.search(log.read_text()))
        x,y,w,h=map(float,hit.groups())
        task=(int(x+w/2),HEIGHT-40+int(y+h/2))
        if not (0 <= task[0] < WIDTH and HEIGHT-40 <= task[1] < HEIGHT):
            raise RuntimeError(f"task calibration outside visible bar: {task}")
        win=target_node(lab)
        if not win or not win["focused"]:
            raise RuntimeError("fixture capture target must start focused")
        initial=win["rect"]
        src_region=rectangle((initial["x"]+initial["width"]//2-24,
                              initial["y"]+initial["height"]//2-24,48,48))

        # Same short-hover cancellation as the earlier observer; it should cause
        # no new capture worker and no source frame.
        starts=log.read_text().count("classic-preview-start")
        short_offset = log.stat().st_size
        def short_log():
            return log.read_bytes()[short_offset:].decode(errors="replace")
        short_request = bench.monotonic()
        move(task)
        lab.wait("short hover actual task entry", lambda: fresh_target_receipts(short_log(), short_request))
        [(epoch, enter)] = fresh_target_receipts(short_log(), short_request)
        leave_request = bench.monotonic()
        move(away)
        def short_leave():
            return [int(stamp) for receipt, phase, stamp, seq in PROBE.findall(short_log())
                    if int(receipt) == epoch and phase == "pointer_left" and not seq]
        leaves = lab.wait("short hover actual task departure", short_leave)
        if len(leaves) != 1 or not enter <= leave_request <= leaves[0] < enter + 400_000_000:
            raise RuntimeError("short hover did not prove a distinct sub-dwell visit")
        time.sleep(.45)
        if log.read_text().count("classic-preview-start")!=starts:
            raise RuntimeError("short hover incorrectly started a capture")

        results=[]
        for i in range(args.per_mode):
            order=MODES if (i+block)%2 else MODES[::-1]
            for mode in order:
                idx=len(results)
                color = A if (i+block)%2 else B
                tag = "A" if color==A else "B"
                path=source["control"]
                temp=path.with_suffix(".first-hover-next")
                temp.write_text(tag+"\n")
                temp.replace(path)
                observed(lab,src_region,lambda rows: rgb_present(rows,color))
                observed(lab,PANEL,lambda rows: not rgb_present(rows,A) and not rgb_present(rows,B))
                # Match the previous 400-ms dwell test without leaving a screenshot
                # observer running after the request in the actual-only mode.
                offset=log.stat().st_size
                clicked=bench.monotonic()
                move(task)
                capture=None
                if mode=="original-poll":
                    capture=observed(lab,PANEL,lambda rows: rgb_present(rows,color))
                def packet():
                    raw=log.read_bytes()[offset:].decode(errors="replace")
                    return probe_after_receipt(raw,clicked)
                proof=lab.wait("first actual image-bearing compositor receipt",packet)
                if capture is None:
                    # In this mode, this screenshot is evidence of content only.
                    # Its time is deliberately not a measurement.
                    capture=observed(lab,PANEL,lambda rows: rgb_present(rows,color))
                elif mode=="original-poll":
                    # The exact same observed frame can be compared with the
                    # actual presentation, but not used to replace it.
                    proof=join(log.read_bytes()[offset:].decode(errors="replace"),
                               proof["probe"],clicked,capture[0]["capture_end_ns"])
                commit_png(lab,f"hover-{idx:03}-{mode}-{tag}",capture)
                # Pixel proof from the same clipped stable content area as the
                # existing preview workload; independent of the timestamp.
                matches = PLACEMENT.findall(log.read_bytes()[offset:].decode(errors="replace"))
                if not matches:
                    raise RuntimeError("the first thumbnail has no verified popup placement")
                px,py,pw,ph=map(int,matches[-1])
                spot=rectangle((px+pw//2-16,HEIGHT-40+py+26+(ph-26)//2-16,32,32))
                content=observed(lab,spot,lambda rows: rgb_count(rows,color) >= .9*sum(map(len,rows)))
                commit_png(lab,f"content-{idx:03}-{mode}-{tag}",content)
                pixels=bench.decode_png(content[1])
                fingerprint=hashlib.sha256(bytes(ch for row in pixels for v in row for ch in v[:3])).hexdigest()
                proof.update(role=role,scale=scale,block=block,mode=mode,index=idx,color=tag,
                             stable_content_rgb_sha256=fingerprint,first_recorded_hover_of_process=idx==0)
                if not 398 <= proof["phase_ms"]["dwell_armed→dwell_elapsed"] < 1000:
                    raise RuntimeError("the existing dwell was bypassed or wedged")
                if not (node:=target_node(lab)) or not node["focused"]:
                    raise RuntimeError("preview stole source keyboard focus")
                results.append(proof)
                bench.write_json(location/"receipts.json",results)
                stops=log.read_text().count("classic-preview-stop")
                move(away)
                lab.wait("capture worker, not just pixels, gone",lambda:close_confirmed(daemon,log,stops))
                observed(lab,PANEL,lambda rows: not rgb_present(rows,A) and not rgb_present(rows,B))
        return results


def tolerance(rows, blocks, per_mode):
    expected = Counter(
        (role, block, i*len(MODES)+j, mode, "A" if (i+block)%2 else "B")
        for role in ROLES for block in range(1, blocks+1) for i in range(per_mode)
        for j, mode in enumerate(MODES if (i+block)%2 else MODES[::-1]))
    actual = Counter((q["role"], q["block"], q["index"], q["mode"], q["color"]) for q in rows)
    if actual != expected:
        raise RuntimeError("duplicate, missing or unexpected paired hover sample key")
    verdict={}
    for mode in MODES:
        numbers={}
        for role in ROLES:
            selected=[item for item in rows if item["role"]==role and item["mode"]==mode]
            if len(selected)!=blocks*per_mode:
                raise RuntimeError("not enough actual source receipts to compare a percentile")
            fields=("true_first_hover_to_present_ms","pointer_request_to_present_upper_ms")
            if mode=="original-poll":
                fields=(*fields,"screenshot_upper_ms_from_request")
            numbers[role]={field:bench.numeric_summary(q[field] for q in selected) for field in fields}
            numbers[role]["phase_ms"]={phase:bench.numeric_summary(q["phase_ms"][phase] for q in selected)
                                      for phase in selected[0]["phase_ms"]}
        a,b=(numbers[r] for r in ROLES)
        actual=b["true_first_hover_to_present_ms"]["p95"] <= a["true_first_hover_to_present_ms"]["p95"]+16.7
        screenshot=None if mode=="actual-only" else (
            b["screenshot_upper_ms_from_request"]["p95"] <= a["screenshot_upper_ms_from_request"]["p95"]+16.7)
        rgb_by_role={
            role: {(q["block"],q["index"],q["color"]):q["stable_content_rgb_sha256"]
                   for q in rows if q["role"]==role and q["mode"]==mode} for role in ROLES
        }
        exact_rgb = bool(rgb_by_role["baseline"]) and rgb_by_role["baseline"]==rgb_by_role["candidate"]
        gate_eligible = blocks*per_mode >= 40
        verdict[mode]={"gate_eligible": gate_eligible,
                       "same_true_present_gate":actual if gate_eligible else None,
                       "retained_original_readback_gate":screenshot if gate_eligible else None,
                       "stable_content_rgb_exact":exact_rgb,
                       "pass":(actual and screenshot is not False and exact_rgb) if gate_eligible else None,
                       "roles":numbers}
    return verdict


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for key in (*ROLES,"pointer","keyboard","fixture","out"):
        parser.add_argument("--"+key,type=Path,required=True)
    parser.add_argument("--blocks",type=int,choices=(2,4,6),default=4)
    parser.add_argument("--per-mode",type=int,choices=(2,5,10,20),default=10)
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    elfs={}
    for role in ROLES:
        alias=getattr(args,role).absolute()
        if alias.name!="start-menu" or not alias.is_file():
            parser.error("test both installed start-menu aliases")
        with alias.open("rb") as f:
            elfs[role]=hashlib.file_digest(f,"sha256").hexdigest()
    if elfs["baseline"]==elfs["candidate"]:
        parser.error("the two instrumented app packages must actually differ")
    bench.write_json(args.out/"metadata.json",dict(
        probe="Actual private Sway compositor feedback; readback only in original-poll mode.",
        physical_gpu=False, elf_sha256=elfs, sway=bench.command_text("sway","--version"),
        blocks=args.blocks, repeats_per_mode=args.per_mode))
    out={}
    for scale in (1.,1.25):
        rows=[]
        for block in range(1,args.blocks+1):
            order=ROLES if block%2 else ROLES[::-1]
            for role in order:
                print(f"first-preview {scale=} {block=} {role=}",flush=True)
                rows.extend(trial(args,role,scale,block))
        out[str(scale)]=tolerance(rows,args.blocks,args.per_mode)
        bench.write_json(args.out/"summary.json",out)
    if args.blocks*args.per_mode < 40:
        print("Diagnostic only: no verdict below 40 unique samples per role/mode/scale.", flush=True)
        return 2
    return int(not all(mode["pass"] for scale in out.values() for mode in scale.values()))


if __name__=="__main__":
    raise SystemExit(main())
