#!/usr/bin/env python3
"""Exact native Center F10 crossover: actual private Wayland routing, not request time."""
import argparse
from contextlib import contextmanager
from pathlib import Path
import re
import time
from statistics import median

import bench_github as bench
import bench_input
from bench_classic_parity import calibration, green, native_lab_env, observed, paper
from ui_classic_center_secondary import (ATTEMPTS, MIN_EARLY, OUTPUT, SCALE, W, Interactions,
                                         check, focus_secondary, joined_menu)
from ui_classic_center_smoke import fixtures, installed_cli
from ui_lab import is_socket, open_lab

F10_LINE=re.compile(r"^qa-route f10 stamp=(\d+) ns=(\d+)$",re.M)
PRODUCER_LINE=re.compile(r"^qa-route producer stamp=(\d+) ns=(\d+)$",re.M)
FOCUS_LINE=re.compile(r"^qa-route focus pid=(\d+) id=(\d+) role=(menu|bar|other|unproven) ns=(\d+)$",re.M)
DELIVERY_LINE=re.compile(r"^qa-route delivery stamp=(\d+) pid=(\d+) id=(\d+) role=(menu|bar|other|unproven) ns=(\d+)$",re.M)
PAIR=re.compile(r"^qa-pair f10_ns=(\d+) f10_stamp=(\d+) t_ns=(\d+) t_stamp=(\d+) offset_us=(\d+)$")
OLD_CONTROL_US=0
LATE_CONTROL_US=62000


def focus_rows(data):
    return [(int(pid),int(token),role,int(stamp)) for pid,token,role,stamp in FOCUS_LINE.findall(data)]


def route_observation(data,pair,old,app_pid,present_ns):
    """No entry is early unless a real matched wl_keyboard delivery was emitted."""
    f10_ns,f10_stamp,t_ns,t_stamp,_=pair
    f10=[int(ns) for stamp,ns in F10_LINE.findall(data) if int(stamp)==f10_stamp]
    producer=[int(ns) for stamp,ns in PRODUCER_LINE.findall(data) if int(stamp)==t_stamp]
    if not f10 or not producer:
        return None
    check(len(f10)==len(producer)==1,"ambiguous producer protocol receipt")
    f10=f10[0]
    producer=producer[0]
    check(f10_ns<=f10<=producer and t_ns<=producer and f10_ns<=t_ns,"clocks or producer order disagree")
    routes=[(int(pid),int(token),role,int(ns))
            for stamp,pid,token,role,ns in DELIVERY_LINE.findall(data) if int(stamp)==t_stamp]
    own_menu=[ns for pid,_,role,ns in focus_rows(data) if pid==app_pid and role=="menu" and ns>=f10]
    result={"receiver":"no-delivery-observed","server_f10_ns":f10,"server_producer_ns":producer,
            "server_menu_focus_ns":min(own_menu) if own_menu else None,"server_delivery_ns":None}
    if not routes:
        return result
    views={(pid,token,role) for pid,token,role,_ in routes}
    if len(views)!=1:
        result["receiver"]="ambiguous-delivery"
        return result
    pid,token,role=next(iter(views))
    first=min(ns for _,_,_,ns in routes)
    check(first>=producer,"actual Wayland delivery preceded producer request")
    result["server_delivery_ns"]=first
    result["server_surface_label"]=token
    scoped=[item for item in focus_rows(data) if item[0]==pid and item[1]==token and f10<=item[3]<=first]
    if pid==app_pid and role=="menu" and token!=0 and scoped and all(r[2]=="menu" for r in scoped):
        result["receiver"]="menu-before-present" if first<present_ns else "menu-after-present"
    elif (pid,token,role)==old[:3] and token!=0:
        result["receiver"]="old-focus"
    else:
        result["receiver"]="other-or-unproven-focus"
    return result


def ms(t,anchor):
    return (t-anchor)/1e6


def control_offsets(old,late):
    """Spread samples across the *observed* routing/display boundary; no verdict uses this plan."""
    offsets=[]
    for row in (old,late):
        if "focus_from_f10_ms" in row and "first_present_from_f10_ms" in row:
            offsets.append((row["focus_from_f10_ms"],row["first_present_from_f10_ms"]))
    check(offsets,"no usable independent pilot reference")
    focus=median(f for f,_ in offsets)
    present=median(t for _,t in offsets)
    if present-focus>0.5:
        candidates=[focus+(present-focus)*p for p in (.08,.22,.38,.54,.70,.86)]
    else:
        pivot=(focus+present)/2
        candidates=[pivot+d for d in (-1.6,-.8,-.25,.25,.8,1.6)]
    return [int(round(min(80000,max(0,t*1000)))) for t in candidates]


@contextmanager
def private_route_lab(args,out,*,timeline=False):
    cli=installed_cli(args.cli)
    def prepare(lab,mock):
        focus_secondary(lab,mock)
        lab.env["RSHELL_QA_PAIRED_KEYBOARD_PID"]=str(lab.services["sway"].pid)
    prefix=("env","LD_PRELOAD="+str(args.route_probe),"RSHELL_QA_ROUTE_TRACE=1")
    if timeline:
        prefix+=("RSHELL_QA_FRAME_TRACE=1",)
    with open_lab(cli,pointer=args.pointer,keyboard=args.keyboard,fixture="bar-worst",defer_daemon=True,
                  second_output=True,output_scale=SCALE,prepare_fixture=prepare,
                  bar={"autohide":False,"seconds":False,"live_preview":"never"},artifacts=out,
                  private_sway_prefix=prefix) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_CENTER="1",RSHELL_CLASSIC_LAB_TRACE="1")
        if timeline:
            lab.env["RSHELL_CLASSIC_KEY_TIMELINE"]="1"
        lab.env.pop("RSHELL_NATIVE_CENTER",None)
        lab.env.pop("PULSE_SERVER",None)
        fixtures(lab.directory)
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        sway=lab.directory/"sway.log"
        lab.wait("authenticated Wayland route observer",
                 lambda:"qa-route observer ready" in sway.read_text(errors="replace"))
        proc=lab.spawn("daemon",cli,"daemon","--classic-lab")
        lab.wait("authenticated native IPC",lambda:is_socket(lab.ipc))
        ui=Interactions(lab,cli,OUTPUT,W)
        ui.f10_install()
        yield lab,cli,ui,proc.pid,sway


def attempt(args,lab,ui,app_pid,sway,offset,first,full,item,*,diagnostic=None,pre_f10_dither_us=0):
    stage=lambda value: item.update(phase=value)
    stage("center")
    center=ui.show_center(stage)
    before=sway.read_text(errors="replace")
    leaders=[r for r in focus_rows(before) if r[0]==app_pid]
    check(leaders and leaders[-1][1]!=0 and leaders[-1][2] in ("bar","other"),
          "old Center focus could not be independently identified")
    old=leaders[-1]
    mark=ui.mark()
    fired=ui.f10_count()
    stage("pair")
    # Phase diversity is deliberately BEFORE F10 on the private fixture.
    # Paired keyboard's sender still never waits for the menu, a frame or focus.
    check(type(pre_f10_dither_us) is int and 0<=pre_f10_dither_us<=12000,
          "invalid pre-F10 diagnostic dither")
    if pre_f10_dither_us:
        time.sleep(pre_f10_dither_us/1e6)
    pair_output=lab.run(args.pair,str(offset),timeout=4,capture_output=True,text=True).stdout.strip()
    m=PAIR.fullmatch(pair_output)
    check(m is not None,"scheduled keyboard lacks exact producer bookkeeping")
    pair=tuple(map(int,m.groups()))
    check(pair[4]==offset,"producer offset did not match test configuration")
    # There is deliberately no focus/ready/readback wait until after the
    # keyboard helper has requested both physical keys on the private seat.
    stage("menu-focus")
    g,_=ui.focus(mark)
    ui.require_center_exit(center,mark)
    check(ui.f10_count()==fired+1,"not exactly one real F10 dispatch")
    stage("menu-present")
    first_frame,present,_=ui.wait_present(mark,g)
    item["first_frame_had_text"]=first_frame.nonempty
    stage("route")
    raw=lambda:sway.read_text(errors="replace")[len(before):]
    observed_route=ui.wait("actual source and routing receipts",
                           lambda:route_observation(raw(),pair,old,app_pid,present),timeout=2)
    if observed_route["receiver"]=="no-delivery-observed":
        # The request is already attested. Give the observer a bounded chance
        # to reach a receiver, without ever making a missing route successful.
        try:
            observed_route=ui.wait("bounded forwarding receipt",lambda:
                proof if (proof:=route_observation(raw(),pair,old,app_pid,present))
                         and proof["receiver"]!="no-delivery-observed" else None,timeout=.25)
        except RuntimeError as err:
            if not str(err).startswith("timed out waiting for"):
                raise
    anchor=observed_route["server_f10_ns"]
    route=observed_route["receiver"]
    received=observed_route["server_delivery_ns"]
    entered=observed_route["server_menu_focus_ns"]
    item.update(route=route, actual_request_from_f10_ms=ms(observed_route["server_producer_ns"],anchor),
                first_present_from_f10_ms=ms(present,anchor))
    if diagnostic is not None:
        item.update(client_pair_spacing_ms=ms(pair[2],pair[0]),
                    server_f10_queue_ms=ms(anchor,pair[0]),
                    server_t_queue_ms=ms(observed_route["server_producer_ns"],pair[2]))
    if entered is not None:
        item["focus_from_f10_ms"]=ms(entered,anchor)
    if received is not None:
        item["delivery_from_f10_ms"]=ms(received,anchor)
    ui.viewport_proof()
    if route in ("menu-before-present","menu-after-present"):
        stage("glyph")
        try:
            observed(lab,ui.field,first,timeout=1.5)
            item["first_symbol_exact"]=True
        except TimeoutError:
            # Even a proved route without matching pixels is not an
            # application drop unless the client-state trace corroborates it.
            item["glyph_observation_failed"]=True
        typed=joined_menu(ui.read(mark),g,OUTPUT)
        if typed and typed[2] is not None:
            submitted=typed[2].stamp
            check(received<=submitted,"render bound precedes actual keyboard delivery")
            item["nonempty_submit_from_f10_ms"]=ms(submitted,anchor)
            item["accepted_before_present_proved"]=(item.get("first_symbol_exact") is True
                                                     and route=="menu-before-present" and submitted<present)
        if diagnostic is not None:
            stage("timeline")
            diagnostic(ui,mark,raw,pair,app_pid,g,first_frame,present,observed_route,item)
        if item.get("first_symbol_exact") is True:
            stage("query")
            bench_input.key(lab,text="elegram")
            try:
                observed(lab,ui.field,full,timeout=1.5)
                observed(lab,ui.result,green,timeout=1.5)
                item["correct_result"]=True
            except TimeoutError:
                item["query_observation_failed"]=True
    stage("menu-close")
    ui.exit_menu()
    stage("complete")


WIRE=re.compile(r"^qa-wire-t stamp=(\d+) pid=(\d+) id=(\d+) set_ns=(\d+) commit_ns=(\d+)$", re.M)


def wire_receipt(_ui,_mark,raw,pair,pid,_generation,_first,present,route,item):
    if item.get("first_symbol_exact") is not True:
        return
    matches=[(int(sent),int(commit)) for stamp,client,surface,sent,commit in WIRE.findall(raw())
             if (int(stamp),int(client),int(surface))==(pair[3],pid,route["server_surface_label"])]
    if not matches:
        return
    check(len(matches)==1,"ambiguous wire acceptance observation")
    sent,commit=matches[0]
    anchor=route["server_f10_ns"]
    check(route["server_delivery_ns"]<=sent<=commit,"wire accept order inconsistent")
    item.update(wire_accept_set_from_f10_ms=ms(sent,anchor),
                wire_accept_commit_from_f10_ms=ms(commit,anchor),
                wire_accept_upper_bound_before_present=sent<present)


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
            attempt(args,lab,ui,app_pid,sway,offset,first,full,item,diagnostic=wire_receipt)
        report["phase"]="scheduled"
        check([x.get("route") for x in report["controls"]]==["old-focus","menu-after-present"],
              "old/late independent controls failed")
        offsets=(26_000,31_000,27_000,31_500,28_000,32_000)
        for i,offset in enumerate(offsets,1):
            item={"attempt":i,"offset_us":offset}
            report["trials"].append(item)
            attempt(args,lab,ui,app_pid,sway,offset,first,full,item,diagnostic=wire_receipt,pre_f10_dither_us=(0,5556,11111)[(i-1)//2])
        report["phase"]="evaluation"
        early=sum(r.get("accepted_before_present_proved") is True for r in report["trials"])
        check(len(report["trials"])==ATTEMPTS and early>=MIN_EARLY and
              all(r.get("correct_result") is True for r in report["trials"]),
              "exact renderer did not prove the unchanged early gate")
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
        # Raw diagnostics stay on the disposable runner; only fixed states and
        # relative timing pass through the publisher to the public artifact.
        (args.out/"private-failure.txt").write_text(f"{type(exc).__name__}: {exc}\n")
    bench.write_json(args.out/"result.json",report)
    return int(not report["pass"])


if __name__=="__main__":
    raise SystemExit(main())
