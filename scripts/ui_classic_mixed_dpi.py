#!/usr/bin/env python3
"""Real Sway mixed DPI or no-fractional-manager integer resize, private lab only."""
import argparse
import json
from pathlib import Path
import re
import struct

import bench_github as bench
import bench_input
from bench_classic_parity import (BASE_REGIONS, H, W, green, hotkey, native_lab_env,
                                  observed, paper, rectangle, wait_actual_start)
from gridlines import decode_png
from ui_lab import is_socket, open_lab, pointer_command


def run(args, route):
    secondary = 2 if args.integer else 1.25
    out = args.out / route
    out.mkdir(parents=True)
    index = 1 if route == "START-secondary" else 0
    target = f"HEADLESS-{index+1}"
    origin = index*W
    def focus(lab, path):
        data = json.loads(path.read_text())
        for i, monitor in enumerate(data["monitors"]):
            monitor["focused"] = i == index
        path.write_text(json.dumps(data))
    with open_lab(args.cli, size=(W,H), fixture="bar-worst", pointer=args.pointer,
                  keyboard=args.keyboard, defer_daemon=True, artifacts=out,
                  output_scale=1, second_output=True, secondary_scale=secondary,
                  prepare_fixture=focus, bar={"seconds":False,"autohide":True}) as lab:
        registry = lab.run("wayland-info", capture_output=True,text=True).stdout
        (lab.directory/"dpi-registry.log").write_text(registry)
        fraction = "wp_fractional_scale_manager_v1" in registry
        if fraction == args.integer:
            raise RuntimeError("actual compositor advertises unexpected fractional protocol")
        def topology(first, second, name):
            def get():
                rows = json.loads(lab.run("swaymsg","-r","-t","get_outputs",
                                          capture_output=True,text=True).stdout)
                active = sorted((x["name"],x["scale"],x["rect"]["x"],x["rect"]["width"],x["rect"]["height"])
                                for x in rows if x["active"])
                return rows if active == [("HEADLESS-1",first,0,W,H),
                                           ("HEADLESS-2",second,W,W,H)] else None
            receipt = lab.wait("actual Sway topology "+name,get)
            bench.write_json(out/(name+"-outputs.json"),receipt)
        topology(1,secondary,"initial")

        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        cli = str(args.cli.absolute())  # preserve installed alias
        hotkey(lab,(cli,"toggle","--classic-lab"))
        lab.shutdown_argv = (cli,"quit","--classic-lab")
        lab.spawn("daemon",cli,"daemon","--classic-lab")
        lab.wait("authenticated native IPC",lambda:is_socket(lab.ipc))
        pointer = lab.directory/"pointer.pipe"
        trace = lab.directory/"daemon.log"
        def move(x,y):
            pointer_command(pointer,("abs",str(x),str(y)))
        badge, field, result = (rectangle(BASE_REGIONS[name],origin)
                                for name in ("menu-badge","field","result"))
        if index:
            move(origin+W//2,H-1)
            # Locate the real plate; transform local crop coordinates to the real seat.
            def start(rows):
                try:
                    return bench_input.paper_plate(rows,scale=secondary)
                except RuntimeError:
                    return None
            shown = observed(lab,rectangle(BASE_REGIONS["bar"],origin),start)
            sx,sy = start(decode_png(shown[1]))
            move(origin+sx,sy)
            requested = bench.monotonic()
            pointer_command(pointer,("click","left"))
            wait_actual_start(trace,requested)
        else:
            bench_input.key(lab,keys=["F10"])
        observed(lab,badge,paper)
        if paper(decode_png(lab.run("grim","-g",rectangle(
                BASE_REGIONS["menu-badge"],(1-index)*W),"-",capture_output=True).stdout)):
            raise RuntimeError("launcher appeared on the non-owning output")
        lab.wait("native menu keyboard focus",lambda:"classic-keyboard-focus generation=" in trace.read_text())
        mark = len(trace.read_text())
        first = bench.monotonic()
        bench_input.key(lab,text="t")
        lab.wait("native rendered first symbol before remaining query",
                 lambda: "classic-search-frame query_empty=false caret=true" in trace.read_text()[mark:])
        first_observed_ms = (bench.monotonic()-first)/1e6
        bench_input.key(lab,text="elegram")
        observed(lab,result,green)

        def snapshot(name):
            lab.capture(lab.directory/(name+".png"))
        snapshot("owner-before")
        frame = re.compile(rf"surface=menu output={target} seq=(\d+).*total_px=(\d+)")
        if not frame.findall(trace.read_text()):
            raise RuntimeError("menu frame not owned by the expected output")

        def set_scale(scale, name):
            mark=len(trace.read_text())
            cmd=f"output {target} mode {round(W*scale)}x{round(H*scale)} scale {scale}"
            replies=json.loads(lab.run("swaymsg","-r",cmd,capture_output=True,text=True).stdout)
            if not all(reply.get("success") for reply in replies):
                raise RuntimeError(f"Sway rejected dynamic mode/scale: {replies}")
            topology(scale if not index else 1, scale if index else secondary,name)
            expected = round(640*scale)*round(720*scale)
            def updated():
                log = trace.read_text()[mark:]
                for seq, area in reversed(frame.findall(log)):
                    presented = bool(re.search(rf"^classic-motion-present seq={seq} ",log,re.M))
                    # Old wlroots headless often sends no Presented event.
                    # Never use that lane for latency; independently verify its
                    # actual screencopy, below, after the correctly sized commit.
                    if int(area) == expected and (args.integer or presented):
                        return seq, int(area), presented
                return None
            check_name = "correctly sized owning menu after " + name
            try:
                seq, area, presented = lab.wait(check_name,updated)
            except RuntimeError as err:
                if not args.observe_integer_control or str(err) != f"timed out waiting for {check_name}":
                    raise
                # Allow only the missing-size failure on the old control, not
                # missed focus/input, process exits, or broken compositor setup.
                seq, last = frame.findall(trace.read_text())[-1]
                area, presented = int(last), False
                if area == expected:
                    raise
            observed(lab,badge,paper)
            observed(lab,result,green)
            capture = lab.run("grim", "-o", target, "-",capture_output=True).stdout
            width,height = struct.unpack_from(">II",capture,16)
            if (width,height) != (round(W*scale),round(H*scale)):
                raise RuntimeError(f"owning output screencopy size {width}x{height} at {scale}")
            (lab.directory/(name+".png")).write_bytes(capture)
            return {"seq":seq,"pixels":area,"expected_pixels":expected,"scale":scale,
                    "correct_size":area == expected,"wp_presentation":presented,
                    "screencopy":[width,height]}

        changes = []
        if index:
            changes = [set_scale(1,"changed"),set_scale(secondary,"restored")]
        # Input after reconfigure must still affect the same visible search.
        before = observed(lab,field,lambda _:True)
        bench_input.key(lab,text="x")
        observed(lab,field,lambda rows:rows != decode_png(before[1]))
        mark = len(trace.read_text())
        bench_input.key(lab,keys=["Escape"])
        lab.wait("first Escape clears search without closing",
                 lambda: "classic-search-frame query_empty=true" in trace.read_text()[mark:])
        observed(lab,badge,paper)
        bench_input.key(lab,keys=["Escape"])
        observed(lab,badge,lambda rows:not paper(rows))
        bench.write_json(out/"result.json",{"route":route,"owning_output":target,"changes":changes,
                         "fractional_manager":fraction,"query_retained":True,"subsequent_input":True,
                         "first_symbol_trace_observed_ms":first_observed_ms})


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("cli","pointer","keyboard","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    parser.add_argument("--integer",action="store_true")
    parser.add_argument("--observe-integer-control",action="store_true")
    args=parser.parse_args()
    if args.observe_integer_control and not args.integer:
        parser.error("--observe-integer-control requires a real integer-only compositor")
    bench.hosted_only()
    for route in ("F10-primary","START-secondary"):
        run(args,route)


if __name__=="__main__":
    main()
