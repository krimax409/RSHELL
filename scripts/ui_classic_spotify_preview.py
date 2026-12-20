#!/usr/bin/env python3
"""Real Sway pixels and private Spotify MPRIS actions for the opt-in preview."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import time

import bench_github as bench
import bench_input
import bench_proc
from bench_classic_parity import H, W, native_lab_env, observed, rectangle, rgb_count
from gridlines import decode_png
from ui_lab import is_socket, open_lab, pointer_command
from ui_live_preview import A, prepare_source, target_node

PEER = "org.mpris.MediaPlayer2.spotify"
OBJECT = "/org/mpris/MediaPlayer2"
PLAYER = PEER.rsplit(".", 1)[0] + ".Player"


def run(args, scale, name, spotify, enabled, binary, with_peer=True):
    out=args.out/str(scale)/name
    out.mkdir(parents=True)
    special=spotify and enabled
    def prepare(lab, mock):
        modes=("--damage-on-change","--watch-keyboard") if special else ("--damage-on-change",)
        prepare_source(lab,mock,args.preview_target,*modes)
        source=json.loads(mock.read_text())
        if spotify:
            source["clients"][0].update({"class":"Spotify","initialClass":"Spotify"})
        mock.write_text(json.dumps(source))
    with bench.daemon_group() as (group, membership), open_lab(
                  binary,size=(W,H),fixture="bar-worst",pointer=args.pointer,
                  keyboard=args.keyboard,artifacts=out,defer_daemon=True,
                  prepare_fixture=prepare,output_scale=scale,
                  bar={"autohide":True,"seconds":False,"live_preview":"always"}) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"]="1"
        lab.env.pop("RSHELL_CLASSIC_SPOTIFY_PREVIEW",None)
        lab.env["RSHELL_SPOTIFY_PREVIEW_FIXTURE"]="1"
        if enabled:
            lab.env["RSHELL_CLASSIC_SPOTIFY_PREVIEW"]="1"
        peer=lab.directory/"spotify-peer.log"
        if with_peer:
            lab.spawn("spotify-peer",args.mpris_peer.resolve())
            lab.wait("authenticated Spotify MPRIS peer",lambda:"spotify-peer ready" in peer.read_text())
        cli=str(binary.absolute())
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        daemon, _, _ = bench.gated_launch(lab, group, membership,
                                          command=(cli,"daemon","--classic-lab"))
        lab.wait("native IPC",lambda:is_socket(lab.ipc))
        pointer=lab.directory/"pointer.pipe"
        log=lab.directory/"daemon.log"
        hypr=lab.directory/"hypr.log"
        def move(x,y):
            pointer_command(pointer,("abs",str(round(x)),str(round(y))))
        def actions():
            return re.findall(r"^spotify-peer action=(\w+)$",peer.read_text(),re.M) if with_peer else []
        def reads():
            return peer.read_text().count("spotify-peer read=") if with_peer else 0
        def focuses():
            return hypr.read_text().count("hl.dsp.focus(")
        def snap(tag):
            lab.capture(lab.directory/(tag+".png"))
        def spotbox(x,y,w,h):
            return rectangle((round(x),round(y),round(w),round(h)))
        def worker_alive():
            task=Path(f"/proc/{daemon.pid}/task")
            for thread in task.iterdir():
                try:
                    if (thread/"comm").read_text().startswith("classic-spotify"):
                        return True
                except FileNotFoundError:
                    pass
            return False
        def hidden():
            states=re.findall(r"^classic-bar output=HEADLESS-1 visible=(true|false) ",log.read_text(),re.M)
            return states[-1:]==["false"]
        def sample():
            row=bench_proc.sample(group,daemon.pid)
            if not row["coverage"]["complete"] or row["pss_kib"] is None or row["rss_kib"] is None:
                raise RuntimeError("incomplete Spotify test process-tree memory")
            return row
        def idle_window():
            lab.wait("bar really hidden before idle accounting",hidden)
            time.sleep(.20)
            commits=log.read_text().count("classic-motion-frame ")
            start=sample()
            time.sleep(2.0)
            end=sample()
            n=log.read_text().count("classic-motion-frame ")-commits
            if (n or not hidden() or worker_alive()
                    or max(start["pss_kib"],end["pss_kib"])>20*1024):
                raise RuntimeError("hidden preview repainted, kept worker, or exceeded the PSS budget")
            return {"commits":n,"begin":start,"end":end}
        key_log=lab.directory/"preview-target.log"
        def key_events():
            return re.findall(r"^preview-keyboard (enter|leave|key=0)$",key_log.read_text(),re.M)
        def probe_keyboard():
            # The private virtual keyboard encodes a one-symbol request at evdev 0.
            # The actual fixture's wl_keyboard event establishes delivery, not swaymsg alone.
            before=key_events().count("key=0")
            bench_input.key(lab,keys=["F8"])
            try:
                lab.wait("actual source wl_keyboard F8 receipt",
                         lambda:key_events().count("key=0")==before+1,timeout=.75)
                return True
            except TimeoutError:
                return False
        if not (node:=target_node(lab)) or not node.get("focused"):
            raise RuntimeError("real fixture must start focused")
        if special and not probe_keyboard():
            raise RuntimeError("source did not receive the initial real F8 control")
        # No worker traffic merely because Spotify exists on the private bus.
        idle_before=idle_window()
        if reads() or actions():
            raise RuntimeError("background MPRIS access before hover")
        move(W-4,H-1)
        rect=lab.wait("visible task with real capture identity",lambda:re.search(
            r"classic-preview-target x=([\d.]+) y=([\d.]+) w=([\d.]+) h=([\d.]+)",log.read_text()))
        x,y,w,h=map(float,rect.groups())
        task=(x+w/2,H-40+y+h/2)
        move(*task)
        place=lab.wait("configured actual preview popup",lambda:re.search(
            r"classic-preview-placement x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)",log.read_text()))
        px,py,w,h=map(int,place.groups())
        py+=H-40
        if special and "classic-preview-transport pointer-layer" not in log.read_text():
            raise RuntimeError("missing no-keyboard Wayland layer role evidence")
        if (w,h)!=(360,294 if special else 230):
            raise RuntimeError(f"unexpected popup dimensions {(w,h)}")
        color_crop=spotbox(px+145,py+125,60,35)
        observed(lab,color_crop,lambda rgb:rgb_count(rgb,A)>=80)
        snap("ready")
        if not special:
            time.sleep(.35)
            visible=sample()
            # Capture only the card, not the clock or pointer. Both arms use the
            # same A input buffer and title, regardless of the previous hover.
            card=decode_png(lab.run("grim","-g",spotbox(px,py,w,h),"-",capture_output=True).stdout)
            card_rgb=hashlib.sha256(bytes(byte for row in card for p in row for byte in p[:3])).hexdigest()
            if reads() or actions() or worker_alive():
                raise RuntimeError("ordinary/off preview consulted Spotify")
            move(10,10)
            lab.wait("ordinary preview canceled",lambda:"classic-preview-stop" in log.read_text())
            idle_after=idle_window()
            bench.write_json(out/"result.json",{"geometry":[w,h],"background_mpris_reads":reads(),
                "card_rgb_sha256":card_rgb,"idle_before":idle_before,
                "visible_preview":visible,"idle_after":idle_after})
            return
        def ready_receipt(control_mask,after=0,state="ready"):
            def match():
                s=log.read_text()
                hits=re.findall(rf"^classic-preview-media-frame seq=(\d+) state={state} controls=([^\s]+)",s[after:],re.M)
                return next(((seq,controls) for seq,controls in reversed(hits)
                             if controls==control_mask
                             and re.search(rf"^classic-motion-present seq={seq} ",s,re.M)),None)
            return lab.wait("real presented live media controls",match)
        pointer_receipts=[]
        focus_issues=[]
        source_initial_leaves=key_events().count("leave")
        def record_focus(label, send_probe=False):
            node=target_node(lab)
            focus=bool(node and node.get("focused"))
            actual_key=probe_keyboard() if send_probe else None
            new_leaves=key_events().count("leave")-source_initial_leaves
            pointer_receipts.append({"label":label,"source_focused":focus,
                                     "source_new_keyboard_leaves":new_leaves,
                                     "source_actual_key_received":actual_key,
                                     "focus_dispatches":focuses(),"actions":actions()})
            bench.write_json(out/"pointer-focus-receipts.json",pointer_receipts)
            if not focus or new_leaves or actual_key is False:
                focus_issues.append(label)
            return focus
        def exact_pointer(mark,phases,local_x,local_y):
            rx=re.compile(r"^classic-preview-media-pointer phase=(\w+) popup=(\d+) x=(-?[\d.]+) y=(-?[\d.]+)$",re.M)
            return next((m.groups() for m in rx.finditer(log.read_text()[mark:])
                         if m[1] in phases and abs(float(m[3])-local_x)<=2
                         and abs(float(m[4])-local_y)<=2),None)
        def click(x,y,label):
            lx,ly=x-px,y-py
            record_focus(label+"-before-motion")
            mark=len(log.read_text())
            move(x,y)
            motion=lab.wait("actual preview pointer enter/move",lambda:exact_pointer(mark,("enter","move"),lx,ly))
            record_focus(label+"-after-motion")
            before_click=len(log.read_text())
            pointer_command(pointer,("click","left"))
            delivered=lab.wait("actual preview pointer release",lambda:exact_pointer(before_click,("click",),lx,ly))
            if delivered[1]!=motion[1]:
                raise RuntimeError(f"popup changed before release: {label}: {delivered}")
            record_focus(label+"-after-click",send_probe=True)
        if not with_peer:
            absent=ready_receipt("000",state="unavailable")
            snap("no-mpris")
            before=focuses()
            click(px+300,py+262,"unavailable")
            time.sleep(.25)
            record_focus("unavailable-settled")
            if focuses()!=before:
                raise RuntimeError("unavailable MPRIS control focused the underlying task")
            move(10,10)
            lab.wait("unavailable preview canceled",lambda:"classic-preview-stop" in log.read_text())
            idle_after=idle_window()
            bench.write_json(out/"result.json",{"geometry":[w,h],"unavailable_present":absent,
                "idle_before":idle_before,"idle_after":idle_after,"focus_issues":focus_issues})
            if focus_issues:
                raise RuntimeError(f"source focus not preserved: {focus_issues}")
            return
        initial=ready_receipt("011")
        if not worker_alive():
            raise RuntimeError("ready controls without actual MPRIS worker")
        visible=sample()
        snap("controls-ready")
        before=focuses()
        click(px+266,py+262,"disabled")  # Previous disabled until the real Next receipt
        click(px+283,py+262,"gap")  # gap, no playback and no underlying task activation
        time.sleep(.30)
        record_focus("after-disabled-tests")
        if actions() or focuses()!=before:
            raise RuntimeError("disabled/gap hit dispatched MPRIS or focused the source via RSHELL")
        footer=spotbox(px+8,py+233,235,54)
        old=decode_png(lab.run("grim","-g",footer,"-",capture_output=True).stdout)
        mark=len(log.read_text())
        click(px+334,py+262,"next")
        lab.wait("one true MPRIS Next",lambda:actions()==["Next"])
        updated=ready_receipt("111",mark)
        def metadata_changed(rows):
            return sum(a[:3]!=b[:3] for r,q in zip(rows,old) for a,b in zip(r,q)) > 12
        observed(lab,footer,metadata_changed)
        snap("metadata-tick")
        click(px+266,py+262,"previous")
        lab.wait("enabled real MPRIS Previous",lambda:actions()==["Next","Previous"])
        click(px+300,py+262,"play-pause")
        lab.wait("one real MPRIS PlayPause",lambda:actions()==["Next","Previous","PlayPause"])
        move(10,10)
        lab.wait("preview canceled",lambda:"classic-preview-stop" in log.read_text())
        observed(lab,color_crop,lambda rgb:rgb_count(rgb,A)<80)
        lab.wait("Spotify MPRIS worker exited with the preview",lambda:not worker_alive())
        idle_after=idle_window()
        # A real D-Bus signal while the preview is closed must not trigger polling/actions.
        lab.run("busctl",f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}","--timeout=2s",
                "call",PEER,OBJECT,PLAYER,"FixtureTick",capture_output=True)
        settled=(reads(),actions(),focuses())
        time.sleep(1.0)
        if (reads(),actions(),focuses())!=settled or focuses()!=before:
            raise RuntimeError("closed popup generated extra commands/focus/reads")
        bench.write_json(out/"result.json",{"geometry":[w,h],"initial_present":initial,
            "metadata_present":updated,"actions":actions(),"cancelled":True,
            "idle_before":idle_before,"visible_preview":visible,"idle_after":idle_after,
            "idle_scope":"no observed property reads/actions; dedicated MPRIS worker exited",
            "focus_issues":focus_issues})
        if focus_issues:
            raise RuntimeError(f"source focus not preserved: {focus_issues}")


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("baseline","cli","pointer","keyboard","preview-target","mpris-peer","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=True)
    failures=[]
    def check(scale,name,spotify,enabled,binary,**extra):
        try:
            run(args,scale,name,spotify,enabled,binary,**extra)
        except (RuntimeError,TimeoutError,OSError,AssertionError,subprocess.CalledProcessError) as err:
            failures.append({"scale":scale,"case":name,"error":str(err)})
    for scale in (1.,1.25):
        # Independent actual installed aliases, exact same otherwise ordinary
        # preview workload, each runner order once. Small sample, no p95.
        for n,roles in enumerate(((("base",args.baseline),("candidate",args.cli)),
                                   (("candidate",args.cli),("base",args.baseline))), 1):
            for role,binary in roles:
                check(scale,f"ordinary-ab/{n}/{role}",True,False,binary)
            location=args.out/str(scale)/"ordinary-ab"/str(n)
            hashes=[json.loads(p.read_text())["card_rgb_sha256"]
                    for role in ("base","candidate") if (p:=location/role/"result.json").is_file()]
            if len(hashes)!=2 or hashes[0]!=hashes[1]:
                failures.append({"scale":scale,"case":f"ordinary-rgb/{n}",
                                 "error":"missing or different actual ordinary preview pixels"})
        for name,spotify in (("ordinary-opt-in",False),("spotify-opt-in",True)):
            check(scale,name,spotify,True,args.cli)
        check(scale,"spotify-absent",True,True,args.cli,with_peer=False)
    bench.write_json(args.out/"verdict.json",{"passed":not failures,"failures":failures})
    if failures:
        raise RuntimeError(f"Spotify Wayland gates failed: {failures}")


if __name__=="__main__":
    main()
