#!/usr/bin/env python3
"""Real Sway pixels of the test-only Center; no host accounts, audio or power."""
import argparse
from pathlib import Path
import re

import bench_github as bench
from ui_classic_center_redesign import kernel_fixture as design_kernel_fixture
from bench_classic_parity import H, W, native_lab_env
from ui_classic_center_extras_smoke import COORD
from ui_classic_center_smoke import installed_cli
from ui_classic_center_secondary import Interactions
from ui_lab import is_socket, open_lab, pointer_command



def capture(args):
    step = getattr(args, "step", lambda _name: None)
    step("lab-open")
    def usable(seq, trace):
        return re.search(rf"^classic-motion-present seq={seq} ", trace, re.M) is not None and re.search(rf"^classic-motion-discard seq={seq}$", trace, re.M) is None

    with open_lab(args.cli, size=(W,H), fixture="bar-worst", pointer=args.pointer,
                  keyboard=args.keyboard, artifacts=args.out, defer_daemon=True,
                  output_scale=args.scale,
                  bar={"autohide":True,"seconds":False,"live_preview":"never"}) as lab:
        step("lab-ready")
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_CENTER="1",RSHELL_CLASSIC_LAB_TRACE="1")
        lab.env.pop("RSHELL_NATIVE_CENTER",None)
        lab.env.pop("PULSE_SERVER",None)
        system,tasks = design_kernel_fixture(lab.directory, tasks_proof=args.tasks_proof)
        step("mpris-ready")
        lab.spawn("mpris-peer",args.mpris_peer.resolve())
        peer=lab.directory/"mpris-peer.log"
        lab.wait("authenticated private media fixture",lambda: "classic-center-mpris ready" in peer.read_text())
        cli=installed_cli(args.cli)
        log=lab.directory/"daemon.log"
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        ui = Interactions(lab, cli, "HEADLESS-1", 0)
        step("f10-bind")
        ui.f10_install()
        step("daemon-ipc")
        lab.spawn("daemon",cli,"daemon","--classic-lab")
        lab.wait("native IPC",lambda: is_socket(lab.ipc))
        pointer=lab.directory/"pointer.pipe"

        def view():
            return log.read_text()
        def receipt(pattern,mark=0):
            return lab.wait(pattern,lambda: re.search(pattern,view()[mark:],re.M))
        def move(x,y):
            pointer_command(pointer,("abs",str(round(x)),str(round(y))))
        def click(x,y):
            move(x,y)
            pointer_command(pointer,("click","left"))
        step("center-open")
        ui.move(W//2,H-1)
        opened = ui.show_center(lambda sub: step("center-initial-"+sub))
        step("center-placement")
        loc=receipt(rf"^classic-center-placement id=(\d+) x={COORD} y={COORD} w={COORD} h={COORD}$")
        identifier=loc[1]
        if int(identifier) != opened:
            raise RuntimeError("placement and focused popup disagree")
        x,y,w,h=map(float,loc.groups()[1:])
        y=H-40+y
        assert (w,h)==(560,470) and 0<=x<=W-w and 0<=y<=H-h, (x,y,w,h)

        def presented_frame(tab,mark=0):
            # A ready data commit can replace a loading frame before a vblank.
            # Only a genuinely presented frame of this exact popup/tab counts.
            pattern=re.compile(rf"^classic-center-frame id={identifier} seq=(\d+) tab={tab} ",re.M)
            def match():
                s=view()
                return next((h for h in reversed(list(pattern.finditer(s[mark:]))) if usable(h[1], s)),None)
            return lab.wait(f"presented {tab} frame",match)
        def presented_hit(tab,action,mark=0):
            pattern=re.compile(rf"^classic-center-hit id={identifier} seq=(\d+) tab={tab} action={action} "
                               rf"x={COORD} y={COORD} w={COORD} h={COORD}$",re.M)
            def match():
                s=view()
                return next((h for h in reversed(list(pattern.finditer(s[mark:]))) if usable(h[1], s)),None)
            found=lab.wait(f"presented {tab}/{action}",match)
            a,b,c,d=map(float,found.groups()[1:])
            return x+a+c/2,y+b+d/2
        def tab(old,new):
            mark=len(view())
            step(f"{new.lower()}-tab-hit")
            click(*presented_hit(old,"tab-"+new.lower()))
            step(f"{new.lower()}-tab-present")
            presented_frame(new, mark)
            return mark
        def snapshot(name, tab, mark=0, expected_samples=None):
            # Capture only the state whose latest same-popup frame has actually
            # presented. A sample or newer commit racing capture invalidates it.
            tab_frames = lambda s: re.findall(
                rf"^classic-center-frame id={identifier} seq=(\d+) tab={tab} ", s[mark:], re.M)
            samples = lambda s: len(re.findall(rf"^classic-center-sample tab={tab} ", s, re.M))
            def stable_target():
                log = view()
                seqs = tab_frames(log)
                if expected_samples is not None and samples(log) > expected_samples:
                    raise RuntimeError(f"{tab}: missed exact fixture sample ordinal")
                if (seqs and usable(seqs[-1], log) and
                    (expected_samples is None or samples(log) == expected_samples)):
                    return log, seqs
                return None
            step(f"{name}-snapshot-present")
            log_before, seqs = lab.wait(f"exact presented fixture state for {tab}", stable_target)
            step(f"{name}-snapshot-grim")
            lab.capture(lab.directory/(name+".png"),f"{round(x)},{round(y)} {round(w)}x{round(h)}")
            log_after = view()
            if tab_frames(log_after) != seqs or samples(log_after) != samples(log_before):
                raise RuntimeError(f"{tab}: capture raced a new frame/sample")
            step(f"{name}-snapshot-verified")


        step("system-initial-present")
        presented_frame("System")
        step("system-baseline")
        receipt(r"^classic-center-sample tab=System cpu=none ")
        loads=(28,44,58,50,33,68) if args.fast else (28,44,58,50,33,68,82,74,55,48,37,43,69,75,61,46,32,28,40,58,64,46,35,52)
        for i,value in enumerate(loads):
            mark=len(view())
            step(f"system-sample-{i+1}")
            system(value, 9084400)
            sample=receipt(rf"^classic-center-sample tab=System cpu={value} ",mark)
            step(f"system-present-{i+1}")
            presented_frame("System",mark+sample.end())
        snapshot("01-system", "System", mark+sample.end(), 1+len(loads))

        mark=tab("System","Tasks")
        step("tasks-baseline")
        first_task=receipt(r"^classic-center-sample tab=Tasks cpu=none .*rows=6 pid=\d+$",mark)
        step("tasks-baseline-present")
        presented_frame("Tasks",mark+first_task.end())
        if args.tasks_proof:
            snapshot("02-tasks-before-cpu", "Tasks", mark+first_task.end(), 1)
        mark=len(view())
        tasks(1)
        if args.tasks_proof:
            # Since the same window and process IDs are shown, only the running
            # counter data changes. Per-task percentages normalize to one core.
            system(43, 8199600, ticks=1600)
        elif not args.fast:
            system(43, 8199600, ticks=1600)
        ready = r"cpu=43 .*rows=6 pid=4255$" if args.tasks_proof or not args.fast else r".*rows=6 pid=\d+$"
        step("tasks-next-sample")
        sample=receipt(rf"^classic-center-sample tab=Tasks {ready}",mark)
        step("tasks-next-present")
        presented_frame("Tasks",mark+sample.end())
        snapshot("02-tasks", "Tasks", mark+sample.end(), 2)
        if args.tasks_proof:
            assert (lab.directory/"02-tasks.png").read_bytes() != (lab.directory/"02-tasks-before-cpu.png").read_bytes()
            return

        mark=tab("Tasks","Audio")
        step("audio-fixture-ready")
        presented_hit("Audio",r"audio-playback-\d+-volume-29",mark)
        snapshot("03-audio", "Audio", mark)

        mark=tab("Audio","Media")
        step("media-fixture-ready")
        presented_hit("Media",r"media-\d+-next",mark)
        snapshot("04-media", "Media", mark)

        mark=tab("Media","Power")
        step("power-choose-hit")
        choose = presented_hit("Power","power-choose-sleep",mark)
        snapshot("05-power", "Power", mark)
        mark=len(view())
        click(*choose)
        step("power-confirm-hit")
        presented_hit("Power","power-confirm-sleep",mark)
        # Open the second screen for the visual proof; never confirm.
        snapshot("06-power-confirm", "Power", mark)
        assert "classic-center-mock-power action=" not in view()
        step("power-cancel")
        mark=len(view())
        ui.key("Escape")  # cancel confirmation, never dispatch
        presented_hit("Power","power-choose-sleep",mark)
        close_mark = ui.mark()
        ui.key("Escape")
        step("center-close")
        ui.require_center_exit(int(identifier), close_mark)
        ui.move(W//2, H-1)
        new_id = ui.show_center(lambda sub: step("center-reopen-"+sub))
        if new_id == int(identifier):
            raise RuntimeError("reopen reused the already destroyed popup")
        close_mark = ui.mark()
        ui.key("Escape")
        step("center-reopen-close")
        ui.require_center_exit(new_id, close_mark)
        if getattr(args, "launcher", None) is not None:
            args.launcher(lab, cli, ui)



def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("cli","pointer","keyboard","mpris-peer","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    parser.add_argument("--scale", type=float, choices=(1.,1.25), default=1.)
    parser.add_argument("--fast", action="store_true", help="six real graph samples for the visual capture")
    parser.add_argument("--tasks-proof", action="store_true",
                        help="also drive aggregate CPU delta and show a long Cyrillic name, then stop after Tasks")
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=True)
    capture(args)
    bench.write_json(args.out/"capture.json",{
        "viewport":[W,H],"scale":args.scale,"popup_logical":[560,470],"renderer":"native wl_shm / Sway",
        "fixtures":["synthetic proc/hwmon","mock Pulse data","a private MPRIS actor"],
        "power_dispatched":False,
    })


if __name__=="__main__":
    main()
