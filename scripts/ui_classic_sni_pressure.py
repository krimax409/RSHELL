#!/usr/bin/env python3
"""Measure a small, authenticated private StatusNotifier cohort only."""
import argparse

import hosted_exact_clocks as exact
import hashlib
from pathlib import Path
import re
import time

import bench_github as bench
import bench_input
import bench_maps
import bench_proc
from bench_classic_parity import BASE_REGIONS, H, W, native_lab_env, rectangle
from ui_lab import is_socket, open_lab, pointer_command

BAR = rectangle(BASE_REGIONS["bar"])
COLORS = ((117,194,181), (146,171,239), (242,190,109), (202,153,214))
WATCHER = "org.kde.StatusNotifierWatcher"
ITEM = "org.kde.StatusNotifierItem"


def fingerprints(rows,scale,colors=COLORS):
    result = []
    for color in colors:
        coords = [(x,y) for y, row in enumerate(rows) for x, pixel in enumerate(row)
                  if pixel[:3] == color]
        if len(coords) < 10:
            return None
        xs, ys = zip(*coords)
        if max(xs)-min(xs) > 24*scale or max(ys)-min(ys) > 24*scale:
            return None
        # The bounding box must really belong to one small, separate tray cell.
        h = hashlib.sha256(";".join(f"{x},{y}" for x,y in coords).encode("ascii")).hexdigest()
        bounds = [min(xs),min(ys),max(xs),max(ys)]
        cx, cy = (bounds[0]+bounds[2])//2, (bounds[1]+bounds[3])//2
        radius = round(10*scale)
        x0, x1 = max(0,cx-radius), min(len(rows[0]),cx+radius+1)
        y0, y1 = max(0,cy-radius), min(len(rows),cy+radius+1)
        rgba = bytes(c for row in rows[y0:y1] for px in row[x0:x1] for c in px)
        result.append(dict(rgb=color, count=len(coords), box=bounds, sha256=h,
                           crop_px=[x0,y0,x1-x0,y1-y0],
                           full_rgba_sha256=hashlib.sha256(rgba).hexdigest()))
    if len({tuple(r["box"]) for r in result}) != len(colors):
        return None
    return result



def capture_marker(lab, out, label, predicate, *, timeout=8, positive_readback=None):
    """Keep actual positive proof, or bounded first/last negative frames."""
    until = time.monotonic() + timeout
    misses = 0
    last = None
    while time.monotonic() < until:
        png = lab.run("grim", "-g", BAR, "-", capture_output=True).stdout
        done = bench.monotonic() if positive_readback is not None else None
        if predicate(bench.decode_png(png)):
            if positive_readback is not None:
                positive_readback.append(done)
            (out / f"{label}.png").write_bytes(png)
            return png
        if misses == 0:
            (out / f"{label}-first-miss.png").write_bytes(png)
        last = png
        misses += 1
    if last is not None:
        (out / f"{label}-last-miss.png").write_bytes(last)
    raise TimeoutError(f"region {BAR}: predicate absent after {misses} captures")

def run(cli, pointer, keyboard, helper, out, scale, profile, after_exit_seconds, *, phase_observer=False, registration_probe=None):
    if registration_probe not in (None, "off", "wall", "cpu"):
        raise ValueError("invalid initial registration probe mode")
    if registration_probe is not None:
        bench.hosted_only()
        if not phase_observer or scale != 1.0 or profile != "color":
            raise ValueError("use the dedicated 100% stock dense-colour hosted diagnostic")
    out.mkdir(parents=True, exist_ok=False)
    result = dict(scale=scale, profile=profile, after_exit_seconds=after_exit_seconds,
                  samples={}, pixels={}, post_exit={})
    with bench.daemon_group() as (group, membership), open_lab(
        cli, size=(W,H), fixture="bar-worst", pointer=pointer, keyboard=keyboard,
        extra_apps=0, output_scale=scale, defer_daemon=True, artifacts=out,
        bar={"autohide": True, "seconds": False},
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        if registration_probe is not None:
            lab.env["RSHELL_SNI_REG_PROBE"] = registration_probe
        daemon, _, _ = bench.gated_launch(lab, group, membership,
                                          command=(cli,"daemon","--classic-lab"))
        lab.shutdown_argv = (cli,"quit","--classic-lab")
        lab.wait("native IPC", lambda: is_socket(lab.ipc))
        pointer = lab.directory / "pointer.pipe"
        log = lab.directory / "daemon.log"
        tray_log = lab.directory / "tray-pressure.log"

        def move(x,y):
            pointer_command(pointer, ("abs",str(x),str(y)))

        def hidden():
            states = re.findall(r"^classic-bar output=HEADLESS-1 visible=(true|false) ", log.read_text(),re.M)
            return states[-1:] == ["false"]

        def snapshot(label):
            row = bench_proc.sample(group, daemon.pid)
            if not row["coverage"]["complete"] or row["rss_kib"] is None or row["pss_kib"] is None:
                raise RuntimeError(f"incomplete whole-tree measurement: {label}")
            maps = bench_maps.sample(group, daemon.pid, raw=out/"maps"/label)
            if not maps["available"]:
                raise RuntimeError(f"unavailable resident maps: {label}")
            bench.write_json(out/f"maps-{label}.json", maps)
            result["samples"][label] = row
            bench.write_json(out/"partial.json", result)
            return row

        def clocks():
            return exact.counts(daemon.pid,detailed=True,group=group)

        def hide(*, measure_quiet=False):
            move(10,10)
            lab.wait("native bar hidden", hidden)
            a=clocks() if measure_quiet else None
            time.sleep(2)
            return exact.delta(a,clocks()) if measure_quiet else None

        def four(label,colors=COLORS,*,positive_readback=None):
            move(W-4,H-1)
            prior = None
            def settled(rows):
                nonlocal prior
                current = fingerprints(rows,scale,colors)
                matched = current is not None and current == prior
                prior = current
                return matched
            png = capture_marker(lab, out, label, settled, positive_readback=positive_readback)
            result["pixels"][label] = fingerprints(bench.decode_png(png),scale,colors)

        def call(idx, method, *args):
            return lab.run("busctl", f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}",
                           "--timeout=4s", "call", WATCHER, f"/Item{idx}", ITEM, method,
                           *args, capture_output=True, text=True)

        def reads():
            return tuple(tray_log.read_text().count(f"sni-pressure-read item={i}\n") for i in range(4,8))

        def route_counts():
            events=log.read_text()
            return tuple(events.count(f"sni-private {mode}-pixmaps-body\n") for mode in ("typed","legacy"))

        def activations(i):
            r=call(i,"BenchActivations").stdout.strip()
            matched=re.fullmatch(r"u (\d+)",r)
            if not matched:
                raise RuntimeError(f"missing typed activation receipt for item {i}: {r}")
            return int(matched[1])

        hide()
        snapshot("hidden-before-owner")
        # Child authenticates the socket path, mode, owner and dbus-daemon PID.
        lab.env.update(GRIDLINES_SNI_PRESSURE=profile,
                       GRIDLINES_SNI_PRESSURE_BUS_PID=str(lab.services["dbus"].pid))
        owner_start=clocks() if phase_observer else None
        fixture_start = bench.monotonic() if registration_probe is not None else None
        owner = lab.spawn("tray-pressure", helper, "4", "--serve")
        rgb = [] if registration_probe is not None else None
        four("tray-before-newicon", positive_readback=rgb)
        owner_ready=clocks() if phase_observer else None
        quiet=hide(measure_quiet=phase_observer)
        snapshot("hidden-four-icons")
        before = reads()
        before_typed, before_legacy = route_counts()
        result["initial_routes"]={"typed":before_typed,"legacy":before_legacy}
        # Short regular samples during the authentic refresh, outside
        # the app cgroup. This is a sampled peak, not an allocator count.
        sampler = bench.Samples(group,daemon.pid,"software")
        refresh_start=clocks() if phase_observer else None
        cpu_start = sampler.sample("same-data:start")
        sampler.thread.start()
        try:
            for i in range(4,8):
                call(i,"BenchSetIcon","b","false")
            lab.wait("each NewIcon re-reads the same source pixmap",
                     lambda: all(now > old for now,old in zip(reads(),before)))
            reads_observed=clocks() if phase_observer else None
            time.sleep(2)
            after_settle=clocks() if phase_observer else None
            cpu_end = snapshot("hidden-after-same-NewIcon")
        finally:
            sampler.close()
        result["same_refresh_residency"] = bench.phase_metrics(cpu_start,cpu_end,[*sampler.raw,cpu_end])
        bench.write_json(out/"refresh-samples.json",sampler.raw)
        result["typed_bodies"] = log.read_text().count("sni-private typed-pixmaps-body\n") - before_typed
        elapsed = cpu_end["t_ns"] - cpu_start["t_ns"]
        cpu_use = bench.usage_delta(cpu_start, cpu_end, "cpu_usage_usec")
        result["same_data_refresh_cpu"] = dict(
            scope="RSHELL tree cgroup CPU; four signals, audited reads and 2 s settle, includes idle, not frame latency",
            begin_ns=cpu_start["t_ns"], end_ns=cpu_end["t_ns"],
            usage_begin_usec=cpu_start["cpu_usage_usec"], usage_end_usec=cpu_end["cpu_usage_usec"],
            usage_delta_usec=cpu_use,
            average_percent_one_core=100_000 * cpu_use / elapsed if cpu_use is not None and elapsed > 0 else None,
            available=cpu_use is not None and elapsed > 0,
        )
        bench.write_json(out/"partial.json", result)
        if phase_observer:
            result['diagnostic_cpu_phases']={
                'owner_registration':exact.delta(owner_start,owner_ready),
                'quiet_hidden_2s':quiet,
                'sending_to_observed_reads':exact.delta(refresh_start,reads_observed),
                'post_read_settle_2s':exact.delta(reads_observed,after_settle),
                'refresh_total':exact.delta(refresh_start,after_settle),
            }
            result['diagnostic_cpu_phases']['refetch_counts']=[n-o for n,o in zip(reads(),before)]
            result['diagnostic_cpu_phases']['whole_window_boundary_diff_usec']=cpu_use-result['diagnostic_cpu_phases']['refresh_total']['cpu_ns']/1000
        four("tray-after-newicon")
        if result["pixels"]["tray-before-newicon"] != result["pixels"]["tray-after-newicon"]:
            raise RuntimeError("same-version NewIcon changed tray marker pixels")
        hide()

        # Once the owner exits, don't reveal/repaint the bar or open the
        # menu between passive samples. Anchor times to observed process exit.
        zero = re.compile(r"^sni-private emit items=0$", re.M)
        empty_events = lambda: len(zero.findall(log.read_text()))
        before_exit = empty_events()
        call(4,"BenchExitPressureOwner")
        if owner.wait(timeout=6) != 0:
            raise RuntimeError("fixture owner failed to exit normally")
        left = bench.monotonic()
        lab.services.pop("tray-pressure")
        result["normal_owner_exit"] = True
        lab.wait("native SNI transport received removal of all owned items",
                 lambda: empty_events() > before_exit)
        result["owner_removal_observed_ns_after_exit"] = bench.monotonic() - left
        bench.write_json(out/"partial.json", result)

        for seconds in after_exit_seconds:
            target = left + seconds * 1_000_000_000
            time.sleep(max(0, target - bench.monotonic()) / 1e9)
            if not hidden():
                raise RuntimeError("passive post-exit bar no longer hidden")
            begin = bench.monotonic()
            label = f"hidden-after-owner-exit-{seconds}s"
            snapshot(label)
            memory_end = bench.monotonic()
            png_at = bench.monotonic()
            lab.capture(out/f"{label}.png", BAR)
            result["post_exit"][str(seconds)] = dict(
                target_seconds=seconds,
                memory_begin_ns_after_exit=begin-left,
                memory_end_ns_after_exit=memory_end-left,
                png_begin_ns_after_exit=png_at-left,
                png_end_ns_after_exit=bench.monotonic()-left,
                png=f"{label}.png",
            )
            bench.write_json(out/"partial.json", result)

        # Verify exact marker disappearance on a real visible frame, after
        # sampling so that this reveal cannot perturb the retention series.
        move(W-4,H-1)
        def empty_tray(rows):
            try:
                bench_input.paper_plate(rows, scale=scale)
            except RuntimeError:
                return False
            return all(sum(px[:3] == c for row in rows for px in row) < 10 for c in COLORS)
        capture_marker(lab, out, "tray-after-exit", empty_tray)
        result["visible_marker_exit_confirmed"] = True
        result["reads_after_refresh"] = reads()
        if profile == "color":
            # Integrity challenge only after every passive measurement. A new
            # unique owner must display and an actual NewIcon must recolor the
            # first cell without replacing its three neighbors.
            typed_before,legacy_before=route_counts()
            lab.spawn("tray-next-owner",helper,"4","--serve")
            four("tray-new-owner")
            typed_new,legacy_new=route_counts()
            result["replacement_initial_routes"]={"typed":typed_new-typed_before,"legacy":legacy_new-legacy_before}
            base = result["pixels"]["tray-new-owner"]
            x0,y0,x1,y1=base[0]["box"]
            bx,by,_,_=BASE_REGIONS["bar"]
            sx=bx+round((x0+x1)/(2*scale))
            sy=by+round((y0+y1)/(2*scale))
            if not (0 <= sx < W and H-40 <= sy < H):
                raise RuntimeError("replacement marker outside real tray hits")
            before_actions=[activations(i) for i in range(4,8)]
            move(sx,sy)
            pointer_command(lab.directory/"pointer.pipe",("click","left"))
            lab.wait("native pointer activated exactly the replacement fixture item",
                     lambda: activations(4)==before_actions[0]+1)
            after_actions=[activations(i) for i in range(4,8)]
            if after_actions!=[before_actions[0]+1,*before_actions[1:]]:
                raise RuntimeError("SNI activation hit an unrelated item")
            result["replacement_activate"]=True
            call(4,"BenchSetIcon","b","true")
            four("tray-genuine-newicon",((238,40,250),*COLORS[1:]))
            result["replacement_update_typed"]=route_counts()[0]-typed_new
            changed = result["pixels"]["tray-genuine-newicon"]
            result["genuine_color_change"] = (
                changed[0]["full_rgba_sha256"] != base[0]["full_rgba_sha256"]
                and changed[1:] == base[1:])
            if not result["genuine_color_change"]:
                raise RuntimeError("actual changed icon was lost or replaced a neighbor")
    if registration_probe is not None:
        result["registration_probe"] = dict(mode=registration_probe)
        if registration_probe != "off":
            from inspect_native_sni_registration import inspect
            try:
                result["registration_probe"].update(inspect((out/"daemon.log").read_text(), fixture_start, rgb[0]))
            except (OSError,ValueError) as exc:
                # The held-out probe must not shorten the ordinary lifecycle.
                result["registration_probe"]["incomplete"] = str(exc)
    bench.write_json(out/"result.json",result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("cli","pointer","keyboard","tray","out"):
        parser.add_argument("--"+name,required=True,type=Path)
    parser.add_argument("--scale", type=float, choices=(1.0,1.25),
                        help="run only this logical output scale")
    parser.add_argument("--profile", choices=("small","solid","color"),
                        help="run only this SNI workload")
    parser.add_argument("--after-exit-seconds", nargs="+", type=int, default=[2,10,60],
                        help="strictly increasing passive sample offsets, default 2 10 60")
    args = parser.parse_args()
    offsets = args.after_exit_seconds
    if len(offsets) > 6 or min(offsets) < 1 or max(offsets) > 300 or sorted(set(offsets)) != offsets:
        parser.error("--after-exit-seconds: use up to six strictly increasing offsets in 1..300")
    bench.hosted_only()
    cli = args.cli.absolute()
    if cli.name != "start-menu" or not cli.is_file():
        parser.error("use the installed guarded start-menu alias")
    ok = True
    for scale, profiles in [(1.0, ("small","solid","color")), (1.25, ("color","solid","small"))]:
        if args.scale is not None and scale != args.scale:
            continue
        for profile in profiles:
            if args.profile is not None and profile != args.profile:
                continue
            out = args.out/str(scale)/profile
            try:
                run(str(cli),args.pointer,args.keyboard,args.tray,out,scale,profile,offsets)
            except Exception as exc:
                out.mkdir(parents=True,exist_ok=True)
                bench.write_json(out/"failure.json",dict(error=f"{type(exc).__name__}: {exc}"))
                ok = False
    return int(not ok)


if __name__ == "__main__":
    raise SystemExit(main())
