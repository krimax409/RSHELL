#!/usr/bin/env python3
"""Real private Sway secondary-output Center crossover and popup handoff smoke."""
import argparse
from contextlib import contextmanager
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import shlex
import time

import bench_github as bench
import bench_input
from bench_classic_parity import (BASE_REGIONS, H, W, calibration, first_menu_leaf, green,
                                  hotkey, native_lab_env, observed, paper, rectangle, rgb_count)
from gridlines import decode_png
from ui_classic_center_smoke import fixtures, installed_cli
from ui_lab import is_socket, open_lab, pointer_command

SCALE=1.25
OUTPUT="HEADLESS-2"
ATTEMPTS=6
MIN_EARLY=3
C=r"(-?\d+(?:\.\d+)?)"
MOTION=re.compile(r"^classic-motion-frame t_ns=(\d+) surface=(\S+) output=(\S+) seq=(\d+) ")
SUBMIT=re.compile(r"^classic-menu generation=(\d+) frame-submitted t_ns=(\d+)$")
QUERY=re.compile(r"^classic-search-frame query_empty=(true|false) caret=(true|false)$")
FOCUS=re.compile(r"^classic-keyboard-focus generation=(\d+) t_ns=(\d+)$", re.M)
PRESENT=re.compile(r"^classic-motion-present seq=(\d+) t_ns=(\d+)$", re.M)
DISCARDED=re.compile(r"^classic-motion-discard seq=(\d+)$", re.M)
MENU_CLOCK=re.compile(r"^classic-presentation surface=Menu\((\d+)\) clock=monotonic ns=(\d+) ", re.M)
CENTER=re.compile(r"^classic-center-frame id=(\d+) seq=(\d+) tab=System ", re.M)
CENTER_CLOSE=re.compile(r"^classic-center-close id=(\d+)$", re.M)


def check(ok, label):
    if not ok:
        raise RuntimeError(label)


@dataclass
class MenuFrame:
    seq: int
    generation: int
    stamp: int
    output: str
    nonempty: bool
    caret: bool


def menu_frames(data):
    waiting=None
    query=None
    frames={}
    for line in data.splitlines():
        if m:=MOTION.match(line):
            waiting=m if m[2]=="menu" else None
            query=None
        elif m:=QUERY.match(line):
            if waiting is not None:
                check(query is None,"ambiguous query-to-frame join")
                query=m
        elif m:=SUBMIT.match(line):
            if waiting is None or query is None:
                raise RuntimeError("menu submission lacks exact trace join")
            seq=int(waiting[4])
            ts=int(m[2])
            check(seq not in frames and int(waiting[1])<=ts,"ambiguous menu commit timestamp")
            frames[seq]=MenuFrame(seq,int(m[1]),ts,waiting[3],query[1]=="false",query[2]=="true")
            waiting=None
            query=None
    return frames


def joined_menu(data, generation, output):
    # The compositor callback writes its two receipts separately. While
    # tailing the log, an unfinished final callback is pending evidence.
    head, sep, _=data.rpartition("\n")
    data=head+sep
    frames=menu_frames(data)
    gone=set(map(int,DISCARDED.findall(data)))
    presented={}
    clocks={(int(g),int(ns)) for g,ns in MENU_CLOCK.findall(data)}
    for receipt in PRESENT.finditer(data):
        seq,ns=map(int,receipt.groups())
        if seq not in frames or frames[seq].generation!=generation:
            continue
        f=frames[seq]
        check(seq not in presented and seq not in gone and f.output==output,
              "wrong output, duplicate or discarded menu presentation")
        if (generation,ns) not in clocks and not data[receipt.end():].strip():
            return None
        check((generation,ns) in clocks and ns>=f.stamp,
              "missing same-generation CLOCK_MONOTONIC presentation")
        presented[seq]=ns
    if not presented:
        return None
    earliest=min(presented,key=presented.get)
    typed=[f for f in frames.values() if f.generation==generation and f.output==output
           and f.nonempty and f.caret]
    return (frames[earliest],presented[earliest],min(typed,key=lambda f:f.stamp) if typed else None)


def presented_bar_button(data, output, kind, offset):
    """Reuse the existing visible hitbox; a quiet enter need not repaint."""
    head, sep, _=data.rpartition("\n")
    data=head+sep
    presented={int(seq) for seq,_ in PRESENT.findall(data)}-set(map(int,DISCARDED.findall(data)))
    pattern=re.compile(rf"^classic-center-button {kind} x={C} y={C} w={C} h={C}$")
    anchored=False
    answer=None
    for line in data.splitlines():
        if f:=MOTION.match(line):
            anchored=f[2]=="bar" and f[3]==output and int(f[4]) in presented
        if anchored and (m:=pattern.fullmatch(line)):
            x,y,w,h=map(float,m.groups())
            check(w>0 and h>0,"invalid presented Center bar hitbox")
            answer=(offset+x+w/2,H-40+y+h/2)
    return answer


def progress(record,lane,phase):
    record.setdefault("progress",{})[lane]=phase


class Interactions:
    def __init__(self,lab,cli,out_name,offset):
        self.lab,self.cli,self.out_name,self.x=lab,cli,out_name,offset
        self.log=lab.directory/"daemon.log"
        self.pointer=lab.directory/"pointer.pipe"
        self.badge,self.field,self.result=(rectangle(BASE_REGIONS[name],x=offset) for name in
                                          ("menu-badge","field","result"))
        self.markers=lab.directory/"test-f10-receipt"

    def read(self,mark=0):
        return self.log.read_text(errors="replace")[mark:]

    def mark(self):
        return len(self.read())

    def wait(self,name,fn,*,timeout=4):
        return self.lab.wait(name,fn,timeout=timeout)

    def move(self,x,y):
        pointer_command(self.pointer,("abs",str(round(x)),str(round(y))))

    def click(self,x,y,button="left"):
        self.move(x,y)
        pointer_command(self.pointer,("click",button))

    def key(self,name):
        bench_input.key(self.lab,keys=[name])

    def f10_install(self):
        hotkey(self.lab,(self.cli,"toggle","--classic-lab"))
        fn=self.lab.directory/"classic-f10"
        body=fn.read_text()
        match=re.search(r"^exec ",body,re.M)
        check(match is not None and body.count("\nexec ")==1,"unexpected private F10 wrapper")
        atom="printf '%s\\n' fired >>"+shlex.quote(str(self.markers))+"\n"
        fn.write_text(body[:match.start()]+atom+body[match.start():])

    def f10_count(self):
        return self.markers.read_text().splitlines().count("fired") if self.markers.exists() else 0

    def button(self,kind):
        return self.wait("presented panel button on the expected output",
                         lambda: presented_bar_button(self.read(),self.out_name,kind,self.x))

    def center_proof(self,mark):
        def found():
            data=self.read(mark)
            present=set(int(s) for s,_ in PRESENT.findall(data))-set(map(int,DISCARDED.findall(data)))
            pops={int(m[4]) for line in data.splitlines() if (m:=MOTION.match(line))
                  and m[2]=="popup" and m[3]==self.out_name}
            matched={int(i) for i,s in CENTER.findall(data) if int(s) in (pops & present)}
            check(len(matched)<=1,"duplicate presented centers")
            if matched and re.search(r"^classic-tray-keyboard focused=true$",data,re.M):
                return next(iter(matched))
            return None
        return self.wait("real presented Center and scoped focus on the expected output",found)

    def show_center(self,advance):
        advance("bar-hitbox")
        point=self.button("panel")
        offset=self.mark()
        advance("center-focus-present")
        self.click(*point)
        return self.center_proof(offset)

    def require_center_exit(self,center,mark):
        def exit_receipt():
            return any(int(n)==center for n in CENTER_CLOSE.findall(self.read(mark)))
        self.wait("closed the same focused Center popup",exit_receipt)
        tail=self.read(mark)
        closed=re.search(rf"^classic-center-close id={center}$",tail,re.M)
        check(closed is not None and not re.search(
            r"^classic-center-(?:frame|request|sample|gpu) ",tail[closed.end():],re.M),
            "old Center submitted work after close")

    def focus(self,mark,*,tight=False):
        if not tight:
            return self.wait("new launcher keyboard focus",lambda: self.focused(mark))
        # Wait only for wl_keyboard::Enter in the application, not a render,
        # screenshot, frame callback or fixed grace window.
        end=bench.monotonic()+1_500_000_000
        while bench.monotonic()<end:
            if answer:=self.focused(mark):
                return answer
            time.sleep(.00035)
        raise RuntimeError("new native launcher never received keyboard focus")

    def focused(self,mark):
        focused=FOCUS.findall(self.read(mark))
        if not focused:
            return None
        records={(int(g),int(t)) for g,t in focused}
        check(len({g for g,_ in records})==1,"competing launcher focus generations")
        return min(records,key=lambda v:v[1])

    def wait_present(self,mark,g):
        return self.wait("same-generation first real menu presentation",lambda: joined_menu(
            self.read(mark),g,self.out_name))

    def exit_menu(self):
        self.key("Escape")
        self.key("Escape")
        observed(self.lab,self.badge,lambda rows:not paper(rows))

    def viewport_proof(self):
        # A concurrent popup of the launcher on the primary output is not a pass.
        observed(self.lab,rectangle(BASE_REGIONS["menu-badge"]),lambda rows:not paper(rows))


def focus_secondary(lab,mock):
    record=json.loads(mock.read_text())
    check({m["name"] for m in record["monitors"]}=={"HEADLESS-1","HEADLESS-2"},
          "expected two fixture outputs")
    for item in record["monitors"]:
        item["focused"]=item["name"]==OUTPUT
    mock.write_text(json.dumps(record))
    lab.run("swaymsg","focus","output",OUTPUT,capture_output=True,text=True)
    out=json.loads(lab.run("swaymsg","-r","-t","get_outputs",capture_output=True,text=True).stdout)
    check(len([o for o in out if o["active"]])==2 and all(abs(o["scale"]-SCALE)<.005 for o in out if o["active"]),
          "unexpected compositor fractional-output setup")


@contextmanager
def secondary_lab(args,out):
    cli=installed_cli(args.cli)
    with open_lab(cli,pointer=args.pointer,keyboard=args.keyboard,fixture="bar-worst",defer_daemon=True,
                  second_output=True,output_scale=SCALE,prepare_fixture=focus_secondary,
                  bar={"autohide":False,"seconds":False,"live_preview":"never"},artifacts=out) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_CENTER="1",RSHELL_CLASSIC_LAB_TRACE="1")
        lab.env.pop("RSHELL_NATIVE_CENTER",None)
        lab.env.pop("PULSE_SERVER",None)
        fixtures(lab.directory)
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        lab.spawn("daemon",cli,"daemon","--classic-lab")
        lab.wait("authenticated native IPC",lambda:is_socket(lab.ipc))
        ui=Interactions(lab,cli,OUTPUT,W)
        ui.f10_install()
        yield lab,cli,ui


def early_case(args,out,record):
    def advance(phase): progress(record,"early",phase)
    advance("lab")
    with secondary_lab(args,out) as (lab,cli,ui):
        advance("calibration")
        mark=ui.mark()
        lab.run(cli,"show","--classic-lab")
        g,_=ui.focus(mark)
        ui.wait_present(mark,g)
        observed(lab,ui.badge,paper)
        first,full=calibration(lab,ui.field)
        ui.exit_menu()

        for i in range(ATTEMPTS):
            item={"attempt":i+1}
            record["early"].append(item)
            center=ui.show_center(advance)
            item["center_focused_presented"]=True
            mark=ui.mark()
            fired=ui.f10_count()
            advance("f10-request")
            ui.key("F10")
            item["f10_ack"]=True
            advance("menu-focus")
            g,focus_ns=ui.focus(mark,tight=True)
            item["menu_focus_enter"]=True
            advance("key-dispatch")
            sent_ns=bench.monotonic()
            item["key_request_after_focus_ms"]=(sent_ns-focus_ns)/1e6
            bench_input.key(lab,text="t")  # exactly one symbol, no repeat; no wait for a frame
            item["keyboard_ack"]=True
            advance("hotkey-close")
            ui.require_center_exit(center,mark)
            check(ui.f10_count()==fired+1,"not exactly one real Sway F10 dispatch")
            advance("menu-present")
            frame, stamp, _ = ui.wait_present(mark,g)
            item.update(output=OUTPUT,center_closed_by_hotkey=True,
                        first_present_after_focus_ms=(stamp-focus_ns)/1e6,
                        first_present_had_text=frame.nonempty)
            advance("glyph")
            observed(lab,ui.field,first,timeout=1.5)
            item["first_symbol_exact"]=True
            ui.viewport_proof()
            trip=ui.wait("rendered exact first glyph associated with presented menu generation",
                         lambda: (v if (v:=joined_menu(ui.read(mark),g,OUTPUT)) and v[2] else None))
            first_frame,first_ns,typed_frame=trip
            check(typed_frame is not None and sent_ns<=typed_frame.stamp,
                  "nonempty frame predated the only key request")
            item.update(
                output=OUTPUT,center_closed_by_hotkey=True,first_present_after_focus_ms=(first_ns-focus_ns)/1e6,
                submitted_nonempty_after_focus_ms=(typed_frame.stamp-focus_ns)/1e6,
                nonempty_submit_before_first_present=typed_frame.stamp<first_ns,
                first_present_had_text=first_frame.nonempty)
            advance("query")
            bench_input.key(lab,text="elegram")
            observed(lab,ui.field,full,timeout=1.5)
            observed(lab,ui.result,green,timeout=1.5)
            item["correct_result"]=True
            advance("menu-close")
            ui.exit_menu()
        advance("sample-evaluation")


def ime_case(args,out,record):
    def advance(phase): progress(record,"ime",phase)
    proof=record.setdefault("ime",{"output":OUTPUT})
    advance("lab")
    with secondary_lab(args,out) as (lab,_,ui):
        advance("peer")
        fifo=lab.directory/"classic-ime.commands"
        os.mkfifo(fifo,0o600)
        fd=os.open(fifo,os.O_RDWR|os.O_NONBLOCK)
        try:
            lab.spawn("ime-peer",args.ime_peer)
            peer=lab.directory/"ime-peer.log"
            ui.wait("registered genuine private zwp_input_method_v2 peer",
                    lambda:"classic-ime-peer ready" in peer.read_text())
            proof["real_peer_ready"]=True
            center=ui.show_center(advance)
            advance("activate")
            check(not re.search(r"^active=1 serial=",peer.read_text(),re.M),"Center activated search IME")
            proof["initially_inactive_in_center"]=True
            mark=ui.mark()
            ui.key("F10")
            g,_=ui.focus(mark)
            ui.require_center_exit(center,mark)
            ui.wait_present(mark,g)
            def imeline(s): return bool(re.search(s,peer.read_text(),re.M))
            ui.wait("new menu enabled IME",lambda:imeline(r"^active=1 serial=(\d+)$"))
            proof["menu_focus_and_activation"]=True
            empty=decode_png(observed(lab,ui.field,lambda _:True)[1])
            off=ui.mark()
            advance("preedit")
            os.write(fd,b"preedit\n")
            ui.wait("nonempty composition frame",lambda:"classic-ime-frame preedit=true" in ui.read(off))
            composed=decode_png(observed(lab,ui.field,lambda r:r!=empty)[1])
            proof["preedit"]=True
            off=ui.mark()
            advance("unicode")
            os.write(fd,b"unicode\n")
            ui.wait("accepted Unicode",lambda:"classic-ime-done committed=true deleted=false" in ui.read(off))
            observed(lab,ui.field,lambda r:r!=empty and r!=composed)
            proof["unicode"]=True
            off=ui.mark()
            advance("replace")
            os.write(fd,b"replace\n")
            ui.wait("accepted UTF-8 deletion and commit",lambda:"classic-ime-done committed=true deleted=true" in ui.read(off))
            observed(lab,ui.result,green)
            proof["utf8_delete"]=True
            advance("external-edit")
            n=peer.read_text().count("text-change-cause=1")
            bench_input.key(lab,text="x")
            ui.wait("physical edit reported to IME",lambda:peer.read_text().count("text-change-cause=1")>n)
            proof["external_change_cause"]=True
            ui.exit_menu()
            center=ui.show_center(advance)
            advance("deactivate")
            os.write(fd,b"inactive\nquit\n")
            check(lab.services["ime-peer"].wait(timeout=4)==0 and "inactive confirmed" in peer.read_text(),
                  "IME stayed active or peer ended unexpectedly")
            lab.services.pop("ime-peer")
            proof["inactive_in_center"]=True
            advance("fallback")
            mark=ui.mark()
            ui.key("F10")
            g,_=ui.focus(mark)
            ui.require_center_exit(center,mark)
            ui.wait_present(mark,g)
            bench_input.key(lab,text="telegram")
            observed(lab,ui.result,green)
            ui.viewport_proof()
            proof["ordinary_fallback"]=True
            ui.exit_menu()
            advance("complete")
        finally:
            os.close(fd)


def tray_case(args,out,record):
    proof=record.setdefault("tray_to_center",{"output":"HEADLESS-1"})
    cli=installed_cli(args.cli)
    def prepare(lab,mock):
        lab.env["GRIDLINES_DBUS_MENU_PID"]=str(lab.services["dbus"].pid)

    progress(record,"tray","lab")
    with open_lab(cli,pointer=args.pointer,keyboard=args.keyboard,tray=args.tray,tray_count=8,
                  fixture="bar-worst",prepare_fixture=prepare,defer_daemon=True,output_scale=SCALE,
                  bar={"autohide":False,"seconds":False,"live_preview":"never"},artifacts=out) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_CENTER="1",RSHELL_CLASSIC_LAB_TRACE="1")
        lab.env.pop("RSHELL_NATIVE_CENTER",None)
        lab.env.pop("PULSE_SERVER",None)
        fixtures(lab.directory)
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        lab.spawn("daemon",cli,"daemon","--classic-lab")
        lab.wait("authenticated native IPC",lambda:is_socket(lab.ipc))
        ui=Interactions(lab,cli,"HEADLESS-1",0)
        def last(pattern,mark=0):
            return ui.wait(pattern,lambda:re.search(pattern,ui.read(mark),re.M))
        progress(record,"tray","locate-item")
        def call(path,interface,method,*argv):
            return lab.run("busctl","--address="+lab.env["DBUS_SESSION_BUS_ADDRESS"],"--timeout=2s",
                           "call","org.kde.StatusNotifierWatcher",path,interface,method,*argv,
                           capture_output=True,text=True).stdout.split()

        # Reuse the proved SNI fixture: assert an update at the same pixels
        # rather than treating every teal pixel in a populated bar as one icon.
        base,changed=(117,194,181),(238,40,250)
        bar=rectangle(BASE_REGIONS["bar"])
        visible=observed(lab,bar,lambda rows:rgb_count(rows,base)>=24)
        possible=[(x,y) for y,row in enumerate(decode_png(visible[1]))
                  for x,rgb in enumerate(row) if rgb[:3]==base]
        def overlap(rows):
            return [(x,y) for x,y in possible if rows[y][x][:3]==changed]
        progress(record,"tray","icon-update")
        call("/Item0","org.kde.StatusNotifierItem","BenchSetIcon","b","true")
        marked=observed(lab,bar,lambda rows:len(overlap(rows))>=16)
        pixels=overlap(decode_png(marked[1]))
        check(max(x for x,_ in pixels)-min(x for x,_ in pixels)<=24*SCALE,"ambiguous SNI icon")
        proof["unique_real_sni_icon"]=True
        ix=round(sum(x for x,_ in pixels)/len(pixels)/SCALE)
        iy=754+round(sum(y for _,y in pixels)/len(pixels)/SCALE)
        crop=rectangle((max(0,ix-550),410,min(W,ix+320)-max(0,ix-550),339))
        original=decode_png(observed(lab,crop,lambda _:True)[1])
        def counts():
            vals=call("/Menu0","com.canonical.dbusmenu","BenchMenuEvents")
            check(len(vals)==6 and vals[0]=="uuuui","unverified private DBusMenu")
            return list(map(int,vals[1:]))
        progress(record,"tray","dbus-ready")
        before=counts()
        mark=ui.mark()
        progress(record,"tray","popup-pixels")
        ui.click(ix,iy,"right")
        observed(lab,crop,lambda rows:first_menu_leaf(original,rows,SCALE) is not None)
        proof["had_real_popup"]=True
        progress(record,"tray","menu-layout")
        lab.wait("private item GetLayout",lambda:counts()[0]>before[0])
        proof["private_dbus_layout"]=True
        progress(record,"tray","menu-focus")
        last(r"^classic-tray-keyboard focused=true$",mark)
        proof["tray_keyboard_focus"]=True
        progress(record,"tray","bar-hitbox")
        bar_panel=ui.button("panel")
        progress(record,"tray","outside-click")
        mark=ui.mark()
        ui.click(*bar_panel)
        # A compositor may consume an outside click to dismiss its popup.
        # Record that outcome; never hide a lost first click as a successful transition.
        try:
            center=ui.center_proof(mark)
            proof["first_click_opened_center"]=True
        except RuntimeError as err:
            if not str(err).startswith("timed out waiting for"):
                raise
            proof["first_click_opened_center"]=False
            progress(record,"tray","dismissed-retry")
            observed(lab,crop,lambda rows:first_menu_leaf(original,rows,SCALE) is None)
            mark=ui.mark()
            ui.click(*bar_panel)
            center=ui.center_proof(mark)
        proof["center_presented"]=True
        progress(record,"tray","retired-menu")
        lab.wait("D-Bus closure after the rendered handoff",
                 lambda: counts()[2]>before[2],timeout=2)
        check(counts()[3]==before[3],"transition unexpectedly activated a tray action")
        proof["tray_closed"]=True
        mark=ui.mark()
        ui.key("Escape")
        last(rf"^classic-center-close id={center}$",mark)
        progress(record,"tray","no-stale-input")
        ui.key("Return")
        # A vkeyboard ACK is not app input delivery. Observe the actual
        # private D-Bus action counter for a bounded interval after Return.
        until=time.monotonic()+.2
        while True:
            check(counts()[3]==before[3],"stale tray popup activated")
            if time.monotonic()>=until:
                break
            time.sleep(.025)
        proof["no_stale_activation"]=True
        progress(record,"tray","complete")


def run_lane(name,args,report,run=None):
    if run is None:
        run={"early":early_case,"ime":ime_case,"tray":tray_case}[name]
    try:
        run(args,args.out/"observations",report)
        if name=="early":
            count=sum(a.get("nonempty_submit_before_first_present",False) for a in report["early"])
            check(count>=MIN_EARLY,"insufficient genuinely pre-present first-glyph submissions")
            progress(report,"early","complete")
    finally:
        if name=="early":
            report["actual_early_count"]=sum(a.get("nonempty_submit_before_first_present",False)
                                             for a in report["early"])


def main():
    p=argparse.ArgumentParser(description=__doc__)
    for key in ("cli","pointer","keyboard","out"):
        p.add_argument("--"+key,type=Path,required=True)
    for key in ("ime-peer","tray"):
        p.add_argument("--"+key,type=Path)
    p.add_argument("--stage",choices=("early","ime","tray"),required=True)
    args=p.parse_args()
    if args.stage=="ime" and not args.ime_peer:
        p.error("--ime-peer is required for IME")
    if args.stage=="tray" and not args.tray:
        p.error("--tray is required for SNI")
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    report={"scale":SCALE,"scope":"synthetic private Wayland; no real power or audio","pass":False,
            "stage":args.stage}
    if args.stage=="early":
        report.update(early=[],attempts_required=ATTEMPTS,min_early_required=MIN_EARLY)
    try:
        run_lane(args.stage,args,report)
        report["pass"]=True
    except Exception as exc:
        # Keep raw path-bearing failures outside upload; the sanitizer allows fixed fields only.
        (args.out/"private-failure.txt").write_text(f"{type(exc).__name__}: {exc}\n")
    bench.write_json(args.out/"result.json",report)
    return int(not report["pass"])


if __name__=="__main__":
    raise SystemExit(main())
