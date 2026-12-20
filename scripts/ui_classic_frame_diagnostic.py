#!/usr/bin/env python3
"""Instrumented-ELF diagnostic: input dispatch through synchronized menu frames."""
import argparse
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path
import re
import runpy

import bench_github as bench
from bench_classic_parity import calibration, observed, paper
from ui_classic_center_secondary import (DISCARDED, MENU_CLOCK, OUTPUT, PRESENT, check, menu_frames)
from ui_classic_scheduled_early import (LATE_CONTROL_US, OLD_CONTROL_US, attempt,
                                        ms, private_route_lab)

KEY=re.compile(r"^qa-key stamp=(\d+) generation=(\d+) focused=(true|false) enter_ns=(\d+) accepted=(true|false) accepted_ns=(\d+)$",re.M)
FRAME=re.compile(r"^qa-menu generation=(\d+) seq=(\d+) feedback=(\d+) panel=(\d+) parent=(\d+) paint_ns=(\d+) submit_ns=(\d+) focused=(true|false) test_t=(true|false)$",re.M)
SETUP=re.compile(r"^qa-timeline setup pid=(\d+) parent=(\d+) ns=(\d+)$",re.M)
COMMIT=re.compile(r"^qa-timeline commit pid=(\d+) feedback=(\d+) panel=(\d+) parent=(\d+) panel_ns=(\d+) parent_ns=(\d+)$",re.M)
AMBIG=re.compile(r"^qa-timeline ambiguous-(?:feedback|child) pid=(\d+)$",re.M)
PENDING=runpy.run_path(str(Path(__file__).resolve().parents[1]/".github/qa/center-secondary/pending_check.py"))
PLAN=runpy.run_path(str(Path(__file__).resolve().parents[1]/
                        ".github/qa/center-secondary/frame-probe-plan.py"))
PROBE_SWEEP=PLAN["sweep"]()
MIN_DIAGNOSTIC_EARLY=PLAN["MIN_EARLY"]


@dataclass
class Paint:
    sequence:int
    feedback:int
    panel:int
    parent:int
    paint:int
    submit:int
    text:bool


def join_timeline(client,server,pid,generation,key_stamp,route_ns):
    """Match actual key handler, paint snapshot, latched frame and true presentation."""
    check(pid not in set(map(int,AMBIG.findall(server))),"ambiguous Wayland parent/feedback join")
    key=[(focused=="true",int(entered),accepted=="true",int(accepted_ns))
         for stamp,g,focused,entered,accepted,accepted_ns in KEY.findall(client)
         if int(stamp)==key_stamp and int(g)==generation]
    if not key:
        return None
    check(len(key)==1,"duplicated diagnostic t dispatch for the same generation")
    focused,enter,accepted,ack=key[0]
    check(enter>=route_ns and (enter<=ack if accepted else ack==0),"client/route timestamps disagree")
    if not accepted:
        return None
    check(focused,"accepted test key without authenticated menu focus")
    draws=menu_frames(client)
    local=[]
    for g,seq,fb,panel,parent,paint,submit,_focus,text in FRAME.findall(client):
        if int(g)!=generation:
            continue
        row=Paint(*map(int,(seq,fb,panel,parent,paint,submit)),text=="true")
        check(row.feedback and row.panel and row.parent and row.paint<=row.submit,
              "invalid client feedback or paint order")
        classic=draws.get(row.sequence)
        if classic is not None:
            check(classic.generation==generation and classic.output==OUTPUT,
                  "diagnostic client feedback refers to another output")
            check(not row.text or classic.nonempty,"diagnostic query and exact frame state disagree")
        local.append(row)
    if not local:
        return None
    check(len({row.sequence for row in local})==len(local),"duplicated client frame")
    server_by_key=defaultdict(list)
    for client_pid,fb,panel,parent,child_ns,parent_ns in COMMIT.findall(server):
        if int(client_pid)==pid:
            latch=(int(child_ns),int(parent_ns))
            check(latch[0]<=latch[1],"Wayland parent commit preceded child commit")
            server_by_key[tuple(map(int,(fb,panel,parent)))].append(latch)
    setup={(int(parent),int(ns)) for client_pid,parent,ns in SETUP.findall(server) if int(client_pid)==pid}
    paired={}
    counts=defaultdict(int)
    for local_frame in local:
        k=(local_frame.feedback,local_frame.panel,local_frame.parent)
        index=counts[k]
        counts[k]+=1
        if index>=len(server_by_key[k]):
            continue
        paired[local_frame.sequence]=(local_frame,*server_by_key[k][index])
    presented=[]
    dropped=set(map(int,DISCARDED.findall(client)))
    clocks={(int(g),int(ns)) for g,ns in MENU_CLOCK.findall(client)}
    for seq,ns in PRESENT.findall(client):
        seq,ns=int(seq),int(ns)
        if seq not in {r.sequence for r in local}:
            continue
        check(seq not in dropped,"discarded frame cannot be a presentation")
        if (generation,ns) not in clocks or seq not in paired:
            # The final two-part client callback or Sway line can still be in flight.
            # Do not silently skip an earlier frame and call another one 'first'.
            return None
        row,panel_ns,parent_ns=paired[seq]
        classic=draws.get(seq)
        if classic is None:
            return None
        check(classic.generation==generation and classic.output==OUTPUT,
              "matching Wayland frame does not belong to the requested menu/output")
        check(parent_ns<=ns,"matching Wayland frame was displayed before its parent commit")
        presented.append((ns,row.sequence,row,panel_ns,parent_ns))
    if not presented:
        return None
    check(len({row[1] for row in presented})==len(presented),"duplicate presentation")
    presented.sort()
    first=presented[0]
    with_t=next((v for v in presented if v[2].text),None)
    if with_t is None:
        return None
    check(with_t[2].paint>=ack,"text painted before the accepted key")
    first_commit=next((paired[r.sequence] for r in local if r.sequence in paired),None)
    check(first_commit is not None and first_commit[0].sequence==local[0].sequence,
          "first submitted menu frame was not paired to a compositor commit")
    setup_for_parent=[ns for parent,ns in setup if parent==first[2].parent]
    check(len(setup_for_parent)==1 and setup_for_parent[0]<=first_commit[1],
          "menu initial configure commit is not uniquely correlated")
    before_text=[v for v in presented if v[0]<with_t[0]]
    show_after_route=[v for v in before_text if v[0]>=route_ns]
    fresh_empty=[v for v in before_text if v[2].paint>=ack and not v[2].text]
    fresh_submit_empty=[r for r in local if ack<=r.paint<with_t[2].paint and not r.text]
    return {"setup":setup_for_parent[0],"first_commit":first_commit,"first":first,"text":with_t,
            "enter":enter,"accepted":ack,"after_route_empty_shown":len(show_after_route),
            "fresh_empty_shown":len(fresh_empty),"fresh_empty_painted":len(fresh_submit_empty)}


def collect(ui,mark,server,pair,pid,generation,first_frame,present_ns,route,item):
    route_ns=route["server_delivery_ns"]
    if route["receiver"] not in ("menu-before-present","menu-after-present") or route_ns is None:
        return
    if item.get("first_symbol_exact") is not True:
        item["timeline_state"]="exact-glyph-not-proved"
        return
    try:
        traces=ui.wait("matched diagnostic key, content commit and text presentation",
                        lambda: join_timeline(ui.read(mark),server(),pid,generation,pair[3],route_ns),
                        timeout=3)
    except RuntimeError as err:
        if not str(err).startswith("timed out waiting for"):
            raise
        item["timeline_state"]="unjoined"
        return
    first_ns,first_seq,first,first_panel,first_parent=traces["first"]
    text_ns,_,text,text_panel,text_parent=traces["text"]
    initial,initial_panel,initial_parent=traces["first_commit"]
    enter,ack=traces["enter"],traces["accepted"]
    check(first_ns==present_ns and first_seq==first_frame.seq,
          "working-frame receipt and diagnostic first presented frame disagree")
    anchor=route["server_f10_ns"]
    item["timeline_state"]="matched"
    item["pending_state"]=PENDING["classify"](ui.read(mark),generation)
    item["timeline"]={
        "null_parent_commit_from_f10_ms":ms(traces["setup"],anchor),
        "first_submitted_panel_commit_from_f10_ms":ms(initial_panel,anchor),
        "first_submitted_parent_commit_from_f10_ms":ms(initial_parent,anchor),
        "first_shown_paint_from_f10_ms":ms(first.paint,anchor),
        "first_shown_client_submit_from_f10_ms":ms(first.submit,anchor),
        "first_shown_panel_commit_from_f10_ms":ms(first_panel,anchor),
        "first_shown_parent_commit_from_f10_ms":ms(first_parent,anchor),
        "first_shown_from_f10_ms":ms(first_ns,anchor),
        "delivery_from_f10_ms":ms(route_ns,anchor),
        "handler_from_f10_ms":ms(enter,anchor),
        "accept_from_f10_ms":ms(ack,anchor),
        "text_paint_from_f10_ms":ms(text.paint,anchor),
        "text_client_submit_from_f10_ms":ms(text.submit,anchor),
        "text_panel_commit_from_f10_ms":ms(text_panel,anchor),
        "text_parent_commit_from_f10_ms":ms(text_parent,anchor),
        "text_shown_from_f10_ms":ms(text_ns,anchor),
        "first_frame_precommitted_before_delivery":first_parent<route_ns,
        "first_frame_painted_before_acceptance":first.paint<ack,
        "application_accepted_before_first_shown":ack<first_ns,
        "first_shown_contains_text":first.text,
        "frames_shown_after_delivery_before_text":traces["after_route_empty_shown"],
        "fresh_empty_frames_shown_before_text":traces["fresh_empty_shown"],
        "fresh_empty_frames_painted_before_text":traces["fresh_empty_painted"],
    }


def run(args,report):
    with private_route_lab(args,args.out/"observations",timeline=True) as (lab,cli,ui,app_pid,sway):
        mark=ui.mark()
        report["phase"]="calibration"
        lab.run(cli,"show","--classic-lab")
        g,_=ui.focus(mark)
        ui.wait_present(mark,g)
        observed(lab,ui.badge,paper)
        first,full=calibration(lab,ui.field)
        ui.exit_menu()
        report["phase"]="controls"
        for label,offset in (("old-cross-check",OLD_CONTROL_US),("late-cross-check",LATE_CONTROL_US)):
            item={"control":label,"offset_us":offset}
            report["controls"].append(item)
            attempt(args,lab,ui,app_pid,sway,offset,first,full,item,diagnostic=collect)
        report["phase"]="scheduled"
        for i,(band,offset,dither) in enumerate(PROBE_SWEEP,1):
            item={"attempt":i,"offset_us":offset,"band":band,"pre_f10_dither_us":dither}
            report["trials"].append(item)
            attempt(args,lab,ui,app_pid,sway,offset,first,full,item,diagnostic=collect,
                    pre_f10_dither_us=dither)
        report["phase"]="evaluation"
        early=[r for r in report["trials"] if r.get("route")=="menu-before-present"]
        joined=[r for r in early if r.get("timeline_state")=="matched"]
        check(len(joined)>=MIN_DIAGNOSTIC_EARLY and len(joined)==len(early),
              "insufficient joined recordings for genuine early menu routes")
        report["phase"]="complete"


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for key in ("cli","pointer","keyboard","pair","route-probe","out"):
        parser.add_argument("--"+key,type=Path,required=True)
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    report={"phase":"lab","controls":[],"trials":[],"pass":False}
    try:
        run(args,report)
        report["pass"]=True
    except Exception as exc:
        (args.out/"private-failure.txt").write_text(f"{type(exc).__name__}: {exc}\n")
    bench.write_json(args.out/"result.json",report)
    return int(not report["pass"])


if __name__=="__main__":
    raise SystemExit(main())
