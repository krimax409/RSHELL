#!/usr/bin/env python3
"""Real Wayland folder rename in a guarded disposable RSHELL session."""
import argparse
import copy
import json
import os
from pathlib import Path
import re
import shutil
import time

import bench_github as bench
import bench_input
from bench_classic_parity import (
    BASE_REGIONS, H, PAPER, W, hotkey, native_lab_env, observed, paper, rectangle, rgb_count, wait_actual_start,
)
from gridlines import decode_png
from ui_lab import is_socket, open_lab, pointer_command


INITIAL={"version":3,"pinned":[{"name":"Seed","apps":["sample-telegram","sample-notes"],
                               "opaque_folder":{"keep":[1,2]}},"sample-terminal"],
         "recent":[],"opaque_top":{"keep":"yes"}}
OX,OY=(W-640)//2,H-40-12-720
HEADER=rectangle((112,100,416,78),OX,OY)


def open_group_header(rows):
    # The opaque sheet band is >10k pixels at 1x. A hovered home tile or
    # one tiny label above a changing desktop cannot satisfy this witness.
    return rgb_count(rows,PAPER)>=2000


def capture_reference(args,scale):
    out=args.out/("baseline-"+str(scale))
    out.mkdir(parents=True)
    alias=str(args.baseline.absolute())
    with open_lab(alias,size=(W,H),fixture="bar-worst",pointer=args.pointer,
                  keyboard=args.keyboard,artifacts=out,defer_daemon=True,
                  output_scale=scale,bar={"autohide":True,"seconds":False},
                  menu={"scale":1.0}) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"]="1"
        state=lab.directory/"state/rshell/start-menu.json"
        state.write_text(json.dumps(INITIAL,ensure_ascii=False))
        lab.shutdown_argv=(alias,"quit","--classic-lab")
        lab.spawn("daemon",alias,"daemon","--classic-lab")
        lab.wait("authenticated baseline IPC",lambda:is_socket(lab.ipc))
        lab.run(alias,"show","--classic-lab")
        observed(lab,rectangle(BASE_REGIONS["menu-badge"]),paper)
        log=lab.directory/"daemon.log"
        lab.wait("baseline launcher focus",lambda:"classic-keyboard-focus generation=" in log.read_text())
        previous=decode_png(lab.run("grim","-g",HEADER,"-",capture_output=True).stdout)
        pointer=lab.directory/"pointer.pipe"
        pointer_command(pointer,("abs",str(OX+70),str(OY+165)))
        pointer_command(pointer,("click","left"))
        _,opened=observed(lab,HEADER,lambda rows:rows!=previous and open_group_header(rows))
        file=out/"folder-initial-header.png"
        file.write_bytes(opened)
        return file


def run(args, scale):
    out=args.out/str(scale)
    out.mkdir(parents=True)
    with open_lab(args.cli,size=(W,H),fixture="bar-worst",pointer=args.pointer,
                  keyboard=args.keyboard,artifacts=out,defer_daemon=True,
                  output_scale=scale,bar={"autohide":True,"seconds":False},
                  menu={"scale":1.0}) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"]="1"
        cli=str(args.cli.absolute())  # preserve the installed alias
        hotkey(lab,(cli,"toggle","--classic-lab"))
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        state=lab.directory/"state/rshell/start-menu.json"
        log=lab.directory/"daemon.log"
        peer=lab.directory/"ime-peer.log"
        pointer=lab.directory/"pointer.pipe"
        fifo=lab.directory/"classic-ime.commands"
        os.mkfifo(fifo,0o600)
        fd=os.open(fifo,os.O_RDWR|os.O_NONBLOCK)
        initial=copy.deepcopy(INITIAL)
        def put(document):
            temp=state.with_suffix(".external-tmp")
            temp.write_text(json.dumps(document,ensure_ascii=False))
            temp.replace(state)
        def contents():
            return json.loads(state.read_text())
        def receipt(pattern, offset=0):
            return lab.wait(pattern,lambda:re.search(pattern,log.read_text()[offset:],re.M))
        def key(*symbols):
            bench_input.key(lab,keys=list(symbols))
        def text(value):
            bench_input.key(lab,text=value)
        def move(x,y):
            pointer_command(pointer,("abs",str(round(x)),str(round(y))))
        def click(x,y):
            move(x,y)
            request=bench.monotonic()
            pointer_command(pointer,("click","left"))
            return request
        def start_daemon():
            lab.spawn("daemon",cli,"daemon","--classic-lab")
            lab.wait("authenticated native IPC",lambda:is_socket(lab.ipc))
        badge=rectangle(BASE_REGIONS["menu-badge"])
        bar=rectangle(BASE_REGIONS["bar"])
        ox,oy=OX,OY
        title=rectangle((124,129,392,36),ox,oy)
        def open_launcher(route):
            mark=len(log.read_text())
            if route=="show":
                lab.run(cli,"show","--classic-lab")
            elif route=="F10":
                key("F10")
            else:
                move(W//2,H-1)
                def plate(rows):
                    try:
                        return bench_input.paper_plate(rows,scale=scale)
                    except RuntimeError:
                        return None
                _,png=observed(lab,bar,plate)
                request=click(*plate(decode_png(png)))
                wait_actual_start(log,request)
            observed(lab,badge,paper)
            receipt(r"^classic-keyboard-focus generation=",mark)
        def pixels():
            return decode_png(lab.run("grim","-g",title,"-",capture_output=True).stdout)
        def changed(before):
            return observed(lab,title,lambda rows:rows!=before)
        def open_folder():
            before=pixels()
            click(ox+70,oy+165)  # proven first pin region from pinned-drag lab
            changed(before)
        def enter_edit(route):
            before=pixels()
            if route=="title":
                click(ox+310,oy+145)
            else:
                key("F2")
            changed(before)
        def assert_no_launch_or_search(*texts):
            for trace in texts:
                if ("classic-launch " in trace or
                    re.search(r"^classic-search-frame query_empty=false ",trace,re.M)):
                    raise RuntimeError("renaming leaked into tile activation or launcher search")
        def save(expected_name, doc):
            offset=len(log.read_text())
            key("Return")
            receipt(r"^classic-folder-rename accepted=true$",offset)
            expected=copy.deepcopy(doc)
            expected["pinned"][0]["name"]=expected_name
            lab.wait("pinned state persisted exactly",lambda:contents()==expected)
            return expected

        try:
            put(initial)
            lab.spawn("ime-peer",args.ime_peer.resolve())
            lab.wait("private real input method ready",lambda:"classic-ime-peer ready" in peer.read_text())
            start_daemon()
            first_route="show" if scale==1.0 else "START"
            open_launcher(first_route)
            open_folder()
            shown=out/"folder-initial-header.png"
            _,opened=observed(lab,HEADER,open_group_header)
            shown.write_bytes(opened)
            key("Down")  # deliberately leave an app selectable behind the editor
            enter_edit("title")
            value=pixels()
            text("discard")
            changed(value)
            key("Escape")
            if contents()!=initial or "classic-folder-rename " in log.read_text():
                raise RuntimeError("Escape wrote a draft")
            enter_edit("F2")
            key(*(["BackSpace"]*len(initial["pinned"][0]["name"])))
            empty=save("Папка",initial)
            enter_edit("F2")
            key(*(["BackSpace"]*len("Папка")))
            # Use real input-method-v2 peer and ensure composition is routed to
            # this editor, not the underlying search. No stale serial injection.
            lab.wait("IME active",lambda:re.search(r"^active=1 serial=",peer.read_text(),re.M))
            idle=pixels()
            mark=len(log.read_text())
            os.write(fd,b"preedit\n")
            receipt(r"^classic-folder-ime committed=false deleted=false$",mark)
            changed(idle)
            if contents()!=empty:
                raise RuntimeError("IME preedit wrote a draft")
            old_serial=None
            if args.ime_epoch:
                os.write(fd,b"hold-epoch\n")
                held=lab.wait("saved fixture epoch for the folder editor",lambda:re.search(
                    r"^held epoch=(\d+)$",peer.read_text(),re.M))
                old_serial=int(held[1])
                mark=len(log.read_text())
                key("Escape")
                receipt(r"^classic-search-frame query_empty=true ",mark)
                def fresh_epoch():
                    active = re.findall(r"^active=([01]) serial=(\d+)$",peer.read_text(),re.M)
                    return active and active[-1][0]=="1" and int(active[-1][1])>old_serial
                lab.wait("separate Wayland input-method epoch after cancelling preedit",fresh_epoch)
                mark=len(log.read_text())
                os.write(fd,b"delayed-commit\n")
                lab.wait("fixture flushed delayed commit from the old epoch",lambda:re.search(
                    rf"^sent delayed epoch old={old_serial} current=(\d+)$",peer.read_text(),re.M))
                time.sleep(.15)
                assert_no_launch_or_search(log.read_text()[mark:])
                if contents()!=empty:
                    raise RuntimeError("cancelled IME epoch changed persisted pins")
                if re.search(r"^classic-ime-done committed=true",log.read_text()[mark:],re.M):
                    raise RuntimeError("the delayed folder IME commit entered the search")
                enter_edit("F2")
                key(*(["BackSpace"]*len("Папка")))
                lab.wait("fresh rename method is active",fresh_epoch)
            mark=len(log.read_text())
            os.write(fd,b"unicode\n")
            receipt(r"^classic-folder-ime committed=true deleted=false$",mark)
            saved=save("т",empty)
            assert_no_launch_or_search(log.read_text())
            lab.capture(lab.directory/"folder-renamed.png")

            lab.run(cli,"quit","--classic-lab")
            if lab.services.pop("daemon").wait(timeout=6)!=0:
                raise RuntimeError("could not gracefully restart native daemon")
            lab.wait("former socket removed",lambda:not is_socket(lab.ipc))
            shutil.copyfile(log,lab.directory/"daemon-before-restart.log")
            start_daemon()
            open_launcher("F10")
            open_folder()
            if contents()!=saved:
                raise RuntimeError("rename/ordering/opaque fields changed across restart")
            lab.capture(lab.directory/"folder-after-restart.png")

            enter_edit("title")
            untouched=pixels()
            text("stale")
            changed(untouched)
            attempted=pixels()
            external=copy.deepcopy(saved)
            external["pinned"].reverse()
            external["opaque_top"]["owner"]="external"
            put(external)
            mark=len(log.read_text())
            key("Return")
            receipt(r"^classic-folder-rename accepted=false$",mark)
            if contents()!=external:
                raise RuntimeError("stale edit overwrote external pins")
            changed(attempted)
            lab.capture(lab.directory/"folder-not-saved.png")
            key("Escape")
            assert_no_launch_or_search(log.read_text())
            bench.write_json(out/"result.json",{"scale":scale,"entrypoints":[first_route,"F10"],
                "escape_kept_original":True,"empty_fallback":"Папка","ime_saved":"т",
                "state_and_extra_fields_survived_restart":True,"stale_save_rejected":True,
                "launches":0,"accidental_query":False,"cancelled_ime_epoch_isolated":bool(args.ime_epoch),
                "limitations":["managed file policy not separately exercised",
                               "BackSpace used: existing virtual keyboard has no modifier chords",
                               "actual compositor may reject old IME commit before the launcher"]})
        finally:
            os.close(fd)
    return shown


def compare_headers(base,candidate):
    def rgb(path):
        return [tuple(px[:3] for px in row) for row in decode_png(path.read_bytes())]
    a,b=rgb(base),rgb(candidate)
    if a!=b:
        raise RuntimeError("stationary folder header changed before entering rename")
    return {"rgb_equal":True,"height_px":len(a),"width_px":len(a[0]),"comparison":"header only, no clock or editing frames"}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("cli","pointer","keyboard","ime-peer","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    parser.add_argument("--scale",type=float,choices=(1.,1.25))
    parser.add_argument("--baseline",type=Path)
    parser.add_argument("--ime-epoch",action="store_true")
    args=parser.parse_args()
    bench.hosted_only()
    for scale in ((args.scale,) if args.scale is not None else (1.,1.25)):
        base=None
        if args.baseline is not None and scale==1.0:
            base=capture_reference(args,scale)
        candidate=run(args,scale)
        if args.baseline is not None:
            base=base or capture_reference(args,scale)
            report=compare_headers(base,candidate)
            report["order"]=["base","candidate"] if scale==1.0 else ["candidate","base"]
            bench.write_json(args.out/str(scale)/"before-edit-rgb.json",report)


if __name__=="__main__":
    main()
