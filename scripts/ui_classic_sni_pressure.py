#!/usr/bin/env python3
"""Measure a small, authenticated private StatusNotifier cohort only."""
import argparse
import hashlib
from pathlib import Path
import re
import time

import bench_github as bench
import bench_input
import bench_maps
import bench_proc
from bench_classic_parity import BASE_REGIONS, H, W, native_lab_env, observed, rectangle
from ui_lab import is_socket, open_lab, pointer_command

BAR = rectangle(BASE_REGIONS["bar"])
COLORS = ((117,194,181), (146,171,239), (242,190,109), (202,153,214))
WATCHER = "org.kde.StatusNotifierWatcher"
ITEM = "org.kde.StatusNotifierItem"


def fingerprints(rows, scale):
    result = []
    for color in COLORS:
        coords = [(x,y) for y, row in enumerate(rows) for x, pixel in enumerate(row)
                  if pixel[:3] == color]
        if len(coords) < 10:
            return None
        xs, ys = zip(*coords)
        if max(xs)-min(xs) > 24*scale or max(ys)-min(ys) > 24*scale:
            return None
        # The bounding box must really belong to one small, separate tray cell.
        h = hashlib.sha256(";".join(f"{x},{y}" for x,y in coords).encode("ascii")).hexdigest()
        result.append(dict(rgb=color, count=len(coords), box=[min(xs),min(ys),max(xs),max(ys)], sha256=h))
    if len({tuple(r["box"]) for r in result}) != len(COLORS):
        return None
    return result


def run(cli, pointer, keyboard, helper, out, scale, profile):
    out.mkdir(parents=True, exist_ok=False)
    result = dict(scale=scale, profile=profile, samples={}, pixels={})
    with bench.daemon_group() as (group, membership), open_lab(
        cli, size=(W,H), fixture="bar-worst", pointer=pointer, keyboard=keyboard,
        extra_apps=0, output_scale=scale, defer_daemon=True, artifacts=out,
        bar={"autohide": True, "seconds": False},
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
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

        def hide():
            move(10,10)
            lab.wait("native bar hidden", hidden)
            time.sleep(2)

        def four(label):
            move(W-4,H-1)
            _,png = observed(lab, BAR, lambda rows: fingerprints(rows, scale) is not None, timeout=8)
            (lab.directory/f"{label}.png").write_bytes(png)
            result["pixels"][label] = fingerprints(bench.decode_png(png), scale)

        def call(idx, method, *args):
            return lab.run("busctl", f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}",
                           "--timeout=4s", "call", WATCHER, f"/Item{idx}", ITEM, method,
                           *args, capture_output=True, text=True)

        def reads():
            return tuple(tray_log.read_text().count(f"sni-pressure-read item={i}\n") for i in range(4,8))

        hide()
        snapshot("hidden-before-owner")
        # Child authenticates the socket path, mode, owner and dbus-daemon PID.
        lab.env.update(GRIDLINES_SNI_PRESSURE=profile,
                       GRIDLINES_SNI_PRESSURE_BUS_PID=str(lab.services["dbus"].pid))
        owner = lab.spawn("tray-pressure", helper, "4", "--serve")
        four("tray-before-newicon")
        hide()
        snapshot("hidden-four-icons")
        before = reads()
        for i in range(4,8):
            call(i, "BenchSetIcon", "b", "false")  # same bytes, real NewIcon signal
        lab.wait("each NewIcon re-reads the same source pixmap",
                 lambda: all(now > old for now, old in zip(reads(),before)))
        time.sleep(2)
        snapshot("hidden-after-same-NewIcon")
        four("tray-after-newicon")
        if result["pixels"]["tray-before-newicon"] != result["pixels"]["tray-after-newicon"]:
            raise RuntimeError("same-version NewIcon changed tray marker pixels")
        hide()

        call(4,"BenchExitPressureOwner")
        if owner.wait(timeout=6) != 0:
            raise RuntimeError("fixture owner failed to exit normally")
        lab.services.pop("tray-pressure")
        move(W-4,H-1)
        def empty_tray(rows):
            try:
                bench_input.paper_plate(rows, scale=scale)
            except RuntimeError:
                return False
            return all(sum(px[:3] == c for row in rows for px in row) < 10 for c in COLORS)
        _,png = observed(lab, BAR, empty_tray, timeout=8)
        (lab.directory/"tray-after-exit.png").write_bytes(png)
        hide()
        snapshot("hidden-after-owner-exit")
        result["normal_owner_exit"] = True
        result["reads_after_refresh"] = reads()
    bench.write_json(out/"result.json",result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("cli","pointer","keyboard","tray","out"):
        parser.add_argument("--"+name,required=True,type=Path)
    args = parser.parse_args()
    bench.hosted_only()
    cli = args.cli.absolute()
    if cli.name != "start-menu" or not cli.is_file():
        parser.error("use the installed guarded start-menu alias")
    ok = True
    for scale, profiles in [(1.0, ("small","solid","color")), (1.25, ("color","solid","small"))]:
        for profile in profiles:
            out = args.out/str(scale)/profile
            try:
                run(str(cli),args.pointer,args.keyboard,args.tray,out,scale,profile)
            except Exception as exc:
                out.mkdir(parents=True,exist_ok=True)
                bench.write_json(out/"failure.json",dict(error=f"{type(exc).__name__}: {exc}"))
                ok = False
    return int(not ok)


if __name__ == "__main__":
    raise SystemExit(main())
