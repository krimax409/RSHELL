#!/usr/bin/env python3
"""Private Sway 1.12 virtual output replacement (not a physical cable/Hyprland test)."""
import argparse
import json
from pathlib import Path
import re

import bench_github as bench
import bench_input
from bench_classic_parity import (
    BASE_REGIONS, H, W, calibration, hotkey, native_lab_env, observed, paper,
    rectangle, wait_actual_start,
)
from gridlines import decode_png
from ui_lab import is_socket, open_lab, pointer_command


def run(args, scale, owner):
    out=args.out/str(scale)/owner
    out.mkdir(parents=True)
    with open_lab(args.cli,size=(W,H),fixture="bar-worst",pointer=args.pointer,
                  keyboard=args.keyboard,artifacts=out,defer_daemon=True,
                  output_scale=scale,second_output=True,
                  bar={"autohide":True,"seconds":False},menu={"scale":1.}) as lab:
        def sway(*command):
            return json.loads(lab.run("swaymsg","-r",*command,capture_output=True,text=True).stdout)
        def send(command):
            replies=sway(command)
            if not replies or not all(item.get("success") for item in replies):
                raise RuntimeError(f"Sway command {command!r} failed: {replies}")
        version=sway("-t","get_version")
        if (version.get("major"),version.get("minor"))!=(1,12):
            raise RuntimeError(f"requires pinned Sway 1.12, got {version!r}")
        bench.write_json(out/"sway-version.json",version)
        def active():
            return {o["name"]:o for o in sway("-t","get_outputs") if o["active"]}
        def topology(name, expected):
            def matches():
                rows=active()
                if set(rows)!=set(expected):
                    return None
                return rows if all(
                    abs(rows[n]["scale"]-scale)<.01 and
                    (rows[n]["rect"]["x"],rows[n]["rect"]["y"],
                     rows[n]["rect"]["width"],rows[n]["rect"]["height"])==(x,0,W,H)
                    for n,x in expected.items()) else None
            receipt=lab.wait("verified topology "+name,matches)
            bench.write_json(out/(name+"-outputs.json"),receipt)
        initial={"HEADLESS-1":0,"HEADLESS-2":W}
        topology("initial",initial)
        # Fixture's mock Hyprland intentionally stays focused on the surviving
        # primary for F10. Seat, layer and actual output removal are real Sway.
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_TRACE="1",WAYLAND_DEBUG="client")
        cli=str(args.cli.absolute())  # preserve package alias
        hotkey(lab,(cli,"toggle","--classic-lab"))
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        lab.spawn("daemon",cli,"daemon","--classic-lab")
        lab.wait("authenticated native IPC",lambda:is_socket(lab.ipc))
        pointer=lab.directory/"pointer.pipe"
        log=lab.directory/"daemon.log"
        def read():
            return log.read_text(errors="replace")
        def move(x,y):
            pointer_command(pointer,("abs",str(x),str(y)))
        def crop(name, x):
            return rectangle(BASE_REGIONS[name],x)
        def receipt(pattern, offset):
            return lab.wait(pattern,lambda:re.search(pattern,read()[offset:],re.M))
        def opened(name,x,route):
            offset=len(read())
            if route=="F10":
                bench_input.key(lab,keys=["F10"])
            else:
                move(x+W//2,H-1)
                def plate(rows):
                    try:
                        return bench_input.paper_plate(rows,scale=scale)
                    except RuntimeError:
                        return None
                _,png=observed(lab,crop("bar",x),plate)
                cx,cy=plate(decode_png(png))
                move(x+cx,cy)
                request=bench.monotonic()
                pointer_command(pointer,("click","left"))
                wait_actual_start(log,request)
            observed(lab,crop("menu-badge",x),paper)
            receipt(rf"^classic-motion-frame t_ns=\d+ surface=menu output={re.escape(name)} ",offset)
            focus=receipt(r"^classic-keyboard-focus generation=(\d+) ",offset)
            return int(focus[1])
        def png(tag,name):
            lab.run("grim","-o",name,str(lab.directory/(tag+".png")))
        def f10_primary():
            send("focus output HEADLESS-1")
            return opened("HEADLESS-1",0,"F10")
        def first_text(x):
            field=crop("field",x)
            glyph,_=calibration(lab,field)
            bench_input.key(lab,text="t")
            observed(lab,field,glyph)
            return glyph
        def close(primary_x):
            lab.run(cli,"hide","--classic-lab")
            observed(lab,crop("menu-badge",primary_x),lambda rows:not paper(rows))

        target,x=("HEADLESS-2",W) if owner=="removed-owner" else ("HEADLESS-1",0)
        generation=opened(target,x,"START") if x else f10_primary()
        first_text(x)
        png("query-before-unplug",target)
        if not x:
            # Demand retention of the exact one-symbol field, not just some
            # changed RGB or a positive caret frame on a replacement menu.
            query=decode_png(lab.run("grim","-g",crop("field",0),"-",capture_output=True).stdout)
        mark=len(read())
        send("output HEADLESS-2 unplug")
        topology("unplugged",{"HEADLESS-1":0})
        if owner=="removed-owner":
            observed(lab,crop("menu-badge",0),lambda rows:not paper(rows))
            if f10_primary()==generation:
                raise RuntimeError("removed owning menu generation was reused")
            first_text(0)
        else:
            observed(lab,crop("field",0),lambda rows:rows==query)
            if re.search(r"^classic-keyboard-focus generation=(?!"+str(generation)+r"\b)\d+ ",read()[mark:],re.M):
                raise RuntimeError("unplugging another output recreated the surviving menu")
            # No focus handoff or reopening: a subsequent real key extends
            # the already-visible retained query.
            bench_input.key(lab,text="elegram")
            from bench_classic_parity import green
            observed(lab,crop("result",0),green)
        png("surviving-query","HEADLESS-1")
        close(0)
        remove_debug=[line for line in read()[mark:].splitlines() if ".global_remove(" in line]
        mark=len(read())
        send("create_output")
        def created():
            rows=active()
            names=set(rows)-{"HEADLESS-1"}
            return next(iter(names)) if len(rows)==2 and len(names)==1 else None
        new=lab.wait("one dynamically added newly announced active output",created)
        if not re.fullmatch(r"HEADLESS-\d+",new):
            raise RuntimeError(f"unexpected new headless output {new!r}")
        send(f"output {new} mode {round(W*scale)}x{round(H*scale)} scale {scale} pos {W} 0")
        topology("added",{"HEADLESS-1":0,new:W})
        opened(new,W,"START")
        first_text(W)
        png("added-query",new)
        close(W)
        final=read()
        if "classic-launch " in final:
            raise RuntimeError("unplug/readd triggered an unintended launch")
        add_debug=[line for line in final[mark:].splitlines()
                   if '"wl_output"' in line and (".global(" in line or ".bind(" in line)]
        result={
            "scale":scale,"case":owner,"removed":"HEADLESS-2","added":new,
            "sway_receipts":"initial/unplugged/added-outputs.json",
            "raw_registry_remove_events":remove_debug,"raw_registry_output_added_events":add_debug,
            "registry_note":"supplementary debug lines; topology and newly painted layer are required",
            "survivor_keyboard_and_query_work":True,"new_output_real_start_and_first_glyph":True,
            "physical_hotplug":False,"hypr_focus_fixture":"static surviving primary",
        }
        # open_lab's context exit additionally requires graceful CLI quit and unlink.
    bench.write_json(out/"result.json",result | {"quit_and_unlink":True})


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("cli","pointer","keyboard","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    parser.add_argument("--scale",type=float,choices=(1.,1.25))
    args=parser.parse_args()
    bench.hosted_only()
    failures=[]
    for scale in ((args.scale,) if args.scale is not None else (1.,1.25)):
        for owner in ("removed-owner","surviving-owner"):
            try:
                run(args,scale,owner)
            except Exception as exc:
                info={"scale":scale,"case":owner,"type":type(exc).__name__,"reason":str(exc)}
                dest=args.out/str(scale)/owner
                dest.mkdir(parents=True,exist_ok=True)
                bench.write_json(dest/"failure.json",info)
                failures.append(info)
                print(info,flush=True)
    bench.write_json(args.out/"verdict.json",{"pass":not failures,"failures":failures})
    return int(bool(failures))


if __name__=="__main__":
    raise SystemExit(main())
