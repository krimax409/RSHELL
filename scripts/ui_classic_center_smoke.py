#!/usr/bin/env python3
"""Hosted-only native System/Tasks smoke: only synthetic kernel files and private inputs."""
import argparse
import json
from pathlib import Path
import re
import time

import bench_github as bench
import bench_input
from bench_classic_parity import (BASE_REGIONS, H, W, commit_png, hotkey, native_lab_env,
                                  observed, paper, rectangle)
from ui_lab import is_socket, open_lab, pointer_command


def installed_cli(path):
    # The Nix package is a start-menu symlink into the native executable.
    # Following it here changes argv[0] and selects the direct internal CLI.
    path = path.absolute()
    if path.name != "start-menu" or not path.is_file():
        raise ValueError("use the installed bin/start-menu entry point")
    return str(path)


def fixtures(root):
    def put(rel, data):
        file = root / rel
        file.parent.mkdir(parents=True, exist_ok=True)
        tmp = file.with_suffix(".new")
        tmp.write_text(data)
        tmp.replace(file)
    def advance(busy, idle):
        put("center-proc/stat", f"cpu {busy} 0 0 {idle}\ncpu0 {busy} 0 0 {idle}\n")
    advance(100, 100)
    put("center-proc/meminfo", "MemTotal: 1024000 kB\nMemAvailable: 614400 kB\n")
    put("center-hwmon/hwmon0/name", "fixture-chip\n")
    put("center-hwmon/hwmon0/temp1_label", "fixture sensor\n")
    put("center-hwmon/hwmon0/temp1_input", "42500\n")
    fields = ["0"] * 22
    fields[0], fields[11], fields[19], fields[21] = "S", "12", "101", "64"
    put("center-proc/4242/stat", f"4242 (fixture-task) {' '.join(fields)}\n")
    put("center-proc/4243/stat", "4243 (malformed) S\n")
    return advance


def run(args, scale):
    output = args.out / str(scale)
    output.mkdir(parents=True, exist_ok=True)
    with open_lab(args.cli, size=(W, H), fixture="bar-worst", pointer=args.pointer,
                  keyboard=args.keyboard, artifacts=output, defer_daemon=True,
                  output_scale=scale,
                  bar={"autohide": True, "seconds": False, "live_preview": "never"}) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_CENTER="1", RSHELL_CLASSIC_LAB_TRACE="1")
        lab.env.pop("RSHELL_NATIVE_CENTER", None)
        lab.env.pop("PULSE_SERVER", None)
        advance = fixtures(lab.directory)
        cli = installed_cli(args.cli)
        log = lab.directory / "daemon.log"
        hotkey(lab, (cli, "toggle", "--classic-lab"))
        lab.shutdown_argv = (cli, "quit", "--classic-lab")
        lab.spawn("daemon", cli, "daemon", "--classic-lab")
        lab.wait("native IPC", lambda: is_socket(lab.ipc))
        if "classic-center-request " in log.read_text():
            raise RuntimeError("center sampled before opening")
        pointer = lab.directory / "pointer.pipe"
        def move(x, y):
            pointer_command(pointer, ("abs", str(x), str(y)))
        def press(name):
            bench_input.key(lab, keys=[name])
        def click(x, y):
            move(x, y)
            pointer_command(pointer, ("click", "left"))
        def receipt(pattern, start=0):
            return lab.wait(pattern, lambda: re.search(pattern, log.read_text()[start:], re.M))
        def settled_without_background():
            start = len(log.read_text())
            time.sleep(2.2)  # two full sampler periods
            tail = log.read_text()[start:]
            if re.search(r"^classic-center-(?:request|frame|sample) ", tail, re.M):
                raise RuntimeError("center sampled or committed after settling")
        def center_mark(tab, start=0):
            match = receipt(rf"^classic-center-frame id=(\d+) seq=(\d+) tab={tab} ", start)
            identifier, seq = match.groups()
            receipt(rf"^classic-motion-present seq={seq} ", start)
            return identifier
        move(W//2, H-1)
        def button(kind):
            line = receipt(rf"^classic-center-button {kind} x=([\d.]+) y=([\d.]+) w=([\d.]+) h=([\d.]+)$")
            x, y, w, h = map(float, line.groups())
            return int(x+w/2), H-40+int(y+h/2)
        click(*button("panel"))
        popup = center_mark("System")
        receipt(r"^classic-tray-keyboard focused=true$")
        receipt(r"^classic-center-sample tab=System cpu=none ram=419430400 temp=42500 rows=0 pid=0$")
        advance(160, 140)
        sample = receipt(r"^classic-center-sample tab=System cpu=60 ram=419430400 temp=42500 rows=0 pid=0$")
        center_mark("System", sample.end())
        lab.capture(lab.directory / "center-system.png")
        mark = len(log.read_text())
        press("Right")
        if center_mark("Tasks", mark) != popup:
            raise RuntimeError("tab switch unnecessarily recreated the Wayland popup")
        receipt(r"^classic-center-sample tab=Tasks cpu=\S+ ram=0 temp=0 rows=1 pid=4242$", mark)
        mark = len(log.read_text())
        press("Down")
        selected = receipt(r"^classic-center-frame id=\d+ seq=(\d+) tab=Tasks selected=4242$", mark)
        receipt(rf"^classic-motion-present seq={selected[1]} ", mark)
        lab.capture(lab.directory / "center-tasks.png")
        mark = len(log.read_text())
        press("Right")
        center_mark("Media", mark)
        media = receipt(rf"^classic-center-media-state id={popup} seq=(\d+) status=(?:Ready|Unavailable)$", mark)
        receipt(rf"^classic-motion-present seq={media[1]} ", mark)
        lab.capture(lab.directory / "center-media-unsampled.png")
        # Media has no sampler; never enter audio or power in this stand.
        settled_without_background()
        mark = len(log.read_text())
        press("Escape")
        receipt(rf"^classic-center-close id={popup}$", mark)
        settled_without_background()
        badge = rectangle(BASE_REGIONS["menu-badge"])
        for entry in ("START", "F10"):
            if entry == "START":
                move(W//2, H-1)
                click(*button("start"))
            else:
                press("F10")
            commit_png(lab, "launcher-"+entry, observed(lab, badge, paper))
            press("Escape")
            observed(lab, badge, lambda pixels: not paper(pixels))
    bench.write_json(output/"result.json", {"scale": scale, "system": True, "tasks": True,
                     "private_fixtures": True, "idle_after_switch_and_close": True,
                     "start": True, "f10": True})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("cli", "pointer", "keyboard", "out"):
        parser.add_argument("--"+name, type=Path, required=True)
    args = parser.parse_args()
    bench.hosted_only()
    failed = False
    for scale in (1., 1.25):
        try:
            run(args, scale)
        except Exception as exc:
            failed = True
            bench.write_json(args.out/str(scale)/"failure.json", {"error": str(exc)})
            print(f"{scale}: {exc}", flush=True)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
