#!/usr/bin/env python3
"""Real Sway pixels of the test-only Center; no host accounts, audio or power."""
import argparse
from pathlib import Path
import re
import time

import bench_input
import bench_proc

import bench_github as bench
from bench_classic_parity import BASE_REGIONS, H, W, hotkey, native_lab_env, observed, paper, rectangle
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


def kernel_fixture(root, *, tasks_proof=False):
    put = writer(root)
    put("center-proc/cpuinfo", "processor : 0\nmodel name : RSHELL demo CPU (fixture)\n")
    put("center-hwmon/hwmon0/name", "fixture-cpu\n")
    put("center-hwmon/hwmon0/temp1_label", "CPU package\n")
    put("center-hwmon/hwmon0/temp1_input", "54500\n")
    put("center-hwmon/hwmon0/temp2_label", "CPU edge\n")
    put("center-hwmon/hwmon0/temp2_input", "46100\n")
    # Same private raw files on both arms. The historical design did not
    # know DRM metrics; the new System page must not invent NVIDIA values.
    for rel, value in {
        "card0/device/vendor": "0x1002",
        "card0/device/device": "0x164e",
        "card0/device/product_name": "Radeon fixture",
        "card0/device/gpu_busy_percent": "37",
        "card0/device/mem_info_vram_used": "536870912",
        "card0/device/mem_info_vram_total": "2147483648",
        "card0/device/hwmon/hwmon0/temp1_input": "47875",
        "card1/device/vendor": "0x10de",
        "card1/device/device": "0x2705",
    }.items():
        put("center-drm/" + rel, value + "\n")
    busy = idle = 100
    def system(value, memory, *, ticks=100):
        nonlocal busy, idle
        used = ticks * value // 100
        busy += used
        idle += ticks - used
        processors = "".join(f"cpu{i} {busy+i*3} 0 0 {idle+i*4}\n" for i in range(8))
        put("center-proc/stat", f"cpu {busy} 0 0 {idle}\n"+processors)
        put("center-proc/meminfo", f"MemTotal: 16384000 kB\nMemAvailable: {memory} kB\n")

    def tasks(followup):
        for pid,label,rss,work in PROCESSES:
            if tasks_proof and pid == 4246:
                label = "Длинное имя процесса: редактор научных документов и графиков"
            fields = ["0"]*22
            fields[0],fields[11],fields[19],fields[21] = "S",str(50+work*followup),str(pid+101),str(rss//4)
            put(f"center-proc/{pid}/stat", f"{pid} ({label}) {' '.join(fields)}\n")
    system(28, 9084400)
    tasks(0)
    return system, tasks


def capture(args):
    with bench.daemon_group() as (group, membership), open_lab(args.cli, size=(W,H), fixture="bar-worst", pointer=args.pointer,
                  keyboard=args.keyboard, artifacts=args.out, defer_daemon=True,
                  output_scale=args.scale,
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
        hotkey(lab, (cli, "toggle", "--classic-lab"))
        daemon, _, _ = bench.gated_launch(lab, group, membership,
                                          command=[cli, "daemon", "--classic-lab"])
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
            requested = time.monotonic_ns()
            pointer_command(pointer,("click","left"))
            return requested

        def mem():
            result = bench_proc.sample(group, daemon.pid)
            if result["pss_kib"] is None or daemon.pid not in result["pids"]:
                raise RuntimeError(f"incomplete native tree memory: {result}")
            return result

        receipt(r"^classic-bar output=HEADLESS-1 visible=false ")
        before = mem()
        edge_mark = len(view())
        edge_request_ns = time.monotonic_ns()
        move(W//2,H-1)
        edge = None
        if args.long_metrics:
            edge = receipt(r"^classic-edge-presentation clock=monotonic enter_ns=(\d+) present_ns=(\d+) ", edge_mark)
            enter_ns, edge_present_ns = map(int, edge.groups())
            if not edge_request_ns <= enter_ns <= edge_present_ns:
                raise RuntimeError("unmatched real edge-entry and presentation timestamps")
        hit=receipt(rf"^classic-center-button panel x={COORD} y={COORD} w={COORD} h={COORD}$")
        x,y,w,h=map(float,hit.groups())
        requested = click(x+w/2,H-40+y+h/2)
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

        presented_hit("System", "tab-audio")
        pattern = rf"^classic-center-hit id={identifier} seq=(\d+) tab=System action=tab-audio "
        frames = set(re.findall(pattern, view(), re.M))
        stamps = [int(ns) for seq,ns in re.findall(
            r"^classic-motion-present seq=(\d+) t_ns=(\d+)$", view(), re.M)
                  if seq in frames and int(ns) >= requested]
        if not stamps:
            raise RuntimeError("no monotonic presentation for a frame with a System hit")
        result = {"closed_before": before, "request_ns": requested, "presentation_ns": min(stamps),
                  "request_to_present_ms": (min(stamps)-requested)/1e6,
                  "geometry": [x,y,w,h], "scale": args.scale}

        if edge:
            result["edge"] = dict(enter_ns=enter_ns,present_ns=edge_present_ns,
                                  actual_enter_to_present_ms=(edge_present_ns-enter_ns)/1e6)

        def close_and_sample():
            offset = len(view())
            bench_input.key(lab, keys=["Escape"])
            receipt(rf"^classic-center-close id={identifier}$",offset)
            move(W//2, 20)
            receipt(r"^classic-bar output=HEADLESS-1 visible=false ",offset)
            first = mem()
            if args.actions or args.metrics:
                quiet_mark = len(view())
                seconds = 12.0 if args.long_metrics else 2.2 if args.actions else 1.1
                time.sleep(seconds)
                last = mem()
                if re.search(r"^classic-center-(?:request|sample|frame|gpu) ", view()[quiet_mark:], re.M):
                    raise RuntimeError("Center produced work after settling closed")
                result["closed_settled"] = bench.phase_metrics(first, last, [first,last])
                first = last
            if max(result["closed_before"]["pss_kib"], first["pss_kib"]) > 20 * 1024:
                raise RuntimeError("closed Center exceeds the 20 MiB whole-tree PSS budget")
            result["closed_after"] = first
            return result

        if args.metrics:
            if args.long_metrics:
                for old,new in (("System","Tasks"),("Tasks","Media"),("Media","Audio"),("Audio","Power")):
                    mark = tab(old,new)
                    assert presented_frame(new, mark)
                result["open_after_visiting_all"] = mem()
            return close_and_sample()

        if args.quick:
            receipt(r"^classic-center-sample tab=System cpu=none ")
            for i, value in enumerate((28, 44, 58, 50, 33, 68)):
                mark = len(view())
                system(value, 9084400 - i*126400)
                sample = receipt(rf"^classic-center-sample tab=System cpu={value} ", mark)
                presented_frame("System", mark+sample.end())
            snapshot("01-system")
            offset = tab("System", "Audio")
            presented_hit("Audio", r"audio-playback-\d+-volume-29", offset)
            snapshot("03-audio")
            if args.actions:
                click(*presented_hit("Audio", r"audio-playback-\d+-volume-29"))
                receipt(r"^classic-center-mock-audio set-sink-input-volume 21 29%$")
                click(*presented_hit("Audio", r"audio-input-\d+-mute"))
                receipt(r"^classic-center-mock-audio set-source-mute fixture-mic 1$")
                presented_hit("Audio", r"audio-input-\d+-unmute")
                click(*presented_hit("Audio", r"audio-playback-\d+-volume-24"))
                receipt(r"^classic-center-mock-audio set-sink-input-volume 21 24%$")
                mark = len(view())
                click(*presented_hit("Audio", "audio-refresh"))
                presented_hit("Audio", r"audio-playback-\d+-volume-29", mark)
                snapshot("03-audio-after-actions")
                # Refresh currently has focus. Down must focus the first
                # Output row action; Return changes only the private fixture.
                mark = len(view())
                bench_input.key(lab, keys=["Down"])
                presented_frame("Audio", mark)
                mark = len(view())
                bench_input.key(lab, keys=["Return"])
                receipt(r"^classic-center-mock-audio set-sink-mute fixture-sink 1$", mark)
                # Audio -> Power is only keyboard tab navigation, not a command.
                mark = len(view())
                bench_input.key(lab, keys=["Tab"])
                presented_frame("Power", mark)
                if "classic-center-mock-power action=" in view():
                    raise RuntimeError("keyboard tab navigation dispatched power")
            close_and_sample()
            if args.actions:
                badge = rectangle(BASE_REGIONS["menu-badge"])
                fresh = len(view())
                move(W//2,H-1)
                receipt(r"^classic-bar output=HEADLESS-1 visible=true ", fresh)
                def plate(rows):
                    try:
                        bench_input.paper_plate(rows, scale=args.scale)
                        return True
                    except RuntimeError:
                        return False
                # Do not leave the live edge to click a bar which is still
                # only configured, or rely on the trace from a previous map.
                observed(lab, rectangle(BASE_REGIONS["bar"]), plate)
                hit = receipt(rf"^classic-center-button start x={COORD} y={COORD} w={COORD} h={COORD}$", fresh)
                bx,by,bw,bh = map(float,hit.groups())
                click(bx+bw/2,H-40+by+bh/2)
                observed(lab,badge,paper)
                bench_input.key(lab,keys=["Escape"])
                observed(lab,badge,lambda rows:not paper(rows))
                bench_input.key(lab,keys=["F10"])
                observed(lab,badge,paper)
                bench_input.key(lab,keys=["Escape"])
                observed(lab,badge,lambda rows:not paper(rows))
            return result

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
        return result


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("cli","pointer","keyboard","mpris-peer","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    parser.add_argument("--scale", type=float, choices=(1.,1.25), default=1.)
    parser.add_argument("--quick", action="store_true")
    parser.add_argument("--actions", action="store_true")
    parser.add_argument("--metrics", action="store_true")
    parser.add_argument("--long-metrics", action="store_true",
                        help="also match the actual Wayland edge, visit every page and sample a 12s closed window")
    args=parser.parse_args()
    if args.long_metrics and not args.metrics:
        parser.error("--long-metrics requires --metrics")
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=True)
    result=capture(args)
    bench.write_json(args.out/"capture.json",{
        "viewport":[W,H],"scale":args.scale,"popup_logical":[560,470],"renderer":"native wl_shm / Sway",
        "fixtures":["synthetic proc/hwmon","mock Pulse data","a private MPRIS actor"],
        "power_dispatched":False, "measured":result,
    })


if __name__=="__main__":
    main()
