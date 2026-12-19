#!/usr/bin/env python3
"""Real Sway pixels of the test-only Center; no host accounts, audio or power."""
import argparse
from pathlib import Path
import re

import bench_github as bench
from bench_classic_parity import H, W, native_lab_env
from ui_classic_center_extras_smoke import COORD
from ui_classic_center_smoke import installed_cli
from ui_lab import is_socket, open_lab, pointer_command


PROCESSES = (
    (4242, "Fixture compositor", 187_200, 30),
    (4246, "Fixture browser", 304_500, 60),
    (4248, "Fixture player", 68_800, 20),
    (4251, "Fixture terminal", 30_100, 8),
    (4255, "Fixture game", 510_400, 83),
    (4260, "Fixture file manager", 49_500, 2),
)


def writer(root):
    def put(rel, data):
        file = root / rel
        file.parent.mkdir(parents=True, exist_ok=True)
        tmp = file.with_suffix(".tmp")
        tmp.write_text(data)
        tmp.replace(file)
    return put


def kernel_fixture(root):
    put = writer(root)
    put("center-proc/cpuinfo", "processor : 0\nmodel name : RSHELL demo CPU (fixture)\n")
    put("center-hwmon/hwmon0/name", "fixture-cpu\n")
    put("center-hwmon/hwmon0/temp1_label", "CPU package\n")
    put("center-hwmon/hwmon0/temp1_input", "54500\n")
    put("center-hwmon/hwmon0/temp2_label", "CPU edge\n")
    put("center-hwmon/hwmon0/temp2_input", "46100\n")
    busy = idle = 100
    def system(value, memory):
        nonlocal busy, idle
        busy += value
        idle += 100-value
        processors = "".join(f"cpu{i} {busy+i*3} 0 0 {idle+i*4}\n" for i in range(8))
        put("center-proc/stat", f"cpu {busy} 0 0 {idle}\n"+processors)
        put("center-proc/meminfo", f"MemTotal: 16384000 kB\nMemAvailable: {memory} kB\n")

    def tasks(followup):
        for pid,label,rss,work in PROCESSES:
            fields = ["0"]*22
            fields[0],fields[11],fields[19],fields[21] = "S",str(50+work*followup),str(pid+101),str(rss//4)
            put(f"center-proc/{pid}/stat", f"{pid} ({label}) {' '.join(fields)}\n")
    system(28, 9084400)
    tasks(0)
    return system, tasks


def capture(args):
    with open_lab(args.cli, size=(W,H), fixture="bar-worst", pointer=args.pointer,
                  keyboard=args.keyboard, artifacts=args.out, defer_daemon=True,
                  output_scale=1.,
                  bar={"autohide":True,"seconds":False,"live_preview":"never"}) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_CENTER="1",RSHELL_CLASSIC_LAB_TRACE="1")
        lab.env.pop("RSHELL_NATIVE_CENTER",None)
        lab.env.pop("PULSE_SERVER",None)
        system,tasks = kernel_fixture(lab.directory)
        lab.spawn("mpris-peer",args.mpris_peer.resolve())
        peer=lab.directory/"mpris-peer.log"
        lab.wait("authenticated private media fixture",lambda: "classic-center-mpris ready" in peer.read_text())
        cli=installed_cli(args.cli)
        log=lab.directory/"daemon.log"
        lab.shutdown_argv=(cli,"quit","--classic-lab")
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
        move(W//2,H-1)
        hit=receipt(rf"^classic-center-button panel x={COORD} y={COORD} w={COORD} h={COORD}$")
        x,y,w,h=map(float,hit.groups())
        click(x+w/2,H-40+y+h/2)
        loc=receipt(rf"^classic-center-placement id=(\d+) x={COORD} y={COORD} w={COORD} h={COORD}$")
        identifier=loc[1]
        x,y,w,h=map(float,loc.groups()[1:])
        y=H-40+y
        assert (w,h)==(560,470) and 0<=x<=W-w and 0<=y<=H-h, (x,y,w,h)

        def presented_frame(tab,mark=0):
            # A ready data commit can replace a loading frame before a vblank.
            # Only a genuinely presented frame of this exact popup/tab counts.
            pattern=re.compile(rf"^classic-center-frame id={identifier} seq=(\d+) tab={tab} ",re.M)
            def match():
                s=view(); shown=set(re.findall(r"^classic-motion-present seq=(\d+) ",s,re.M))
                return next((h for h in reversed(list(pattern.finditer(s[mark:]))) if h[1] in shown),None)
            return lab.wait(f"presented {tab} frame",match)
        def presented_hit(tab,action,mark=0):
            pattern=re.compile(rf"^classic-center-hit id={identifier} seq=(\d+) tab={tab} action={action} "
                               rf"x={COORD} y={COORD} w={COORD} h={COORD}$",re.M)
            def match():
                s=view(); shown=set(re.findall(r"^classic-motion-present seq=(\d+) ",s,re.M))
                return next((h for h in reversed(list(pattern.finditer(s[mark:]))) if h[1] in shown),None)
            found=lab.wait(f"presented {tab}/{action}",match)
            a,b,c,d=map(float,found.groups()[1:])
            return x+a+c/2,y+b+d/2
        def tab(old,new):
            mark=len(view())
            click(*presented_hit(old,"tab-"+new.lower()))
            presented_frame(new, mark)
            return mark
        def snapshot(name):
            lab.capture(lab.directory/(name+".png"),f"{round(x)},{round(y)} {round(w)}x{round(h)}")

        presented_frame("System")
        receipt(r"^classic-center-sample tab=System cpu=none ")
        loads=(28,44,58,50,33,68,82,74,55,48,37,43,69,75,61,46,32,28,40,58,64,46,35,52)
        for i,value in enumerate(loads):
            mark=len(view())
            system(value, 9084400 - (i%7)*126400)
            sample=receipt(rf"^classic-center-sample tab=System cpu={value} ",mark)
            presented_frame("System",mark+sample.end())
        snapshot("01-system")

        mark=tab("System","Tasks")
        receipt(r"^classic-center-sample tab=Tasks .*rows=6 pid=\d+$",mark)
        mark=len(view())
        tasks(1)
        sample=receipt(r"^classic-center-sample tab=Tasks .*rows=6 pid=\d+$",mark)
        presented_frame("Tasks",mark+sample.end())
        snapshot("02-tasks")

        mark=tab("Tasks","Audio")
        presented_hit("Audio",r"audio-playback-\d+-volume-29",mark)
        snapshot("03-audio")

        mark=tab("Audio","Media")
        presented_hit("Media",r"media-\d+-next",mark)
        snapshot("04-media")

        mark=tab("Media","Power")
        presented_hit("Power","power-choose-sleep",mark)
        # Merely show the choices: do not activate or confirm any of them.
        snapshot("05-power")
        assert "classic-center-mock-power action=" not in view()


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("cli","pointer","keyboard","mpris-peer","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    args=parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=True)
    capture(args)
    bench.write_json(args.out/"capture.json",{
        "viewport":[W,H],"scale":1,"popup_png":[560,470],"renderer":"native wl_shm / Sway",
        "fixtures":["synthetic proc/hwmon","mock Pulse data","a private MPRIS actor"],
        "power_dispatched":False,
    })


if __name__=="__main__":
    main()
