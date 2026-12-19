#!/usr/bin/env python3
"""Functional gates for the installed native client, only in its hosted Wayland lab."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import socket
import threading
import time

import bench_github as bench
import bench_input
from bench_classic_parity import (BASE_REGIONS, H, W, commit_png, expand, green,
                                  native_lab_env, observed, paper, rectangle,
                                  rgb_count, tray_menu_action)
from gridlines import decode_png
from ui_lab import is_socket, open_lab, pointer_command
from ui_live_preview import A, B, prepare_source, target_node

FIXTURES = Path(__file__).with_name("fixtures")
COORD = r"(-?\d+(?:\.\d+)?)"


def pulse_sample(group, daemon, seconds=2):
    sampler = bench.Samples(group, daemon.pid, "software")
    start = sampler.sample()
    sampler.thread.start()
    try:
        time.sleep(seconds)
    finally:
        end = sampler.sample()
        sampler.close()
    return bench.phase_metrics(start, end, sampler.raw)


def ime(lab, cfg, helper):
    path = lab.directory / "classic-ime.commands"
    os.mkfifo(path, 0o600)
    fd = os.open(path, os.O_RDWR | os.O_NONBLOCK)
    log = lab.directory / "daemon.log"
    peer = lab.directory / "ime-peer.log"
    badge, field, result = (rectangle(BASE_REGIONS[name]) for name in ("menu-badge", "field", "result"))
    try:
        lab.spawn("ime-peer", helper)
        lab.wait("registered real input-method-v2 peer", lambda: "classic-ime-peer ready" in peer.read_text())
        lab.run(*expand(cfg["toggle"], lab))
        observed(lab, badge, paper)
        lab.wait("IME active on focused search", lambda: re.search(r"^active=1 serial=", peer.read_text(), re.M))
        empty = observed(lab, field, lambda _: True)
        os.write(fd, b"preedit\n")
        lab.wait("submitted preedit frame", lambda: "classic-ime-frame preedit=true" in log.read_text())
        composed = observed(lab, field, lambda r: r != decode_png(empty[1]))
        commit_png(lab, "ime-preedit", composed)
        os.write(fd, b"unicode\n")
        lab.wait("accepted Unicode commit",
                 lambda: "classic-ime-done committed=true deleted=false" in log.read_text())
        committed = observed(lab, field, lambda r: r != decode_png(empty[1]) and r != decode_png(composed[1]))
        commit_png(lab, "ime-unicode-commit", committed)
        os.write(fd, b"replace\n")
        lab.wait("accepted UTF-8 byte deletion and replacement",
                 lambda: "classic-ime-done committed=true deleted=true" in log.read_text())
        commit_png(lab, "ime-replacement-result", observed(lab, result, green))
        lab.run(cfg["toggle"][0], "hide", "--classic-lab")
        observed(lab, badge, lambda pixels: not paper(pixels))
        # Wake the peer and let the display round-trip deliver deactivation.
        os.write(fd, b"inactive\nquit\n")
        if lab.services["ime-peer"].wait(timeout=4) != 0 or "inactive confirmed" not in peer.read_text():
            raise RuntimeError("IME stayed active after the launcher was dismissed")
        # Remove the intentionally stopped service before Lab.wait's liveness check.
        lab.services.pop("ime-peer")
        lab.run(*expand(cfg["toggle"], lab))
        observed(lab, badge, paper)
        bench_input.key(lab, text="telegram")
        commit_png(lab, "ime-ordinary-fallback", observed(lab, result, green))
    finally:
        os.close(fd)
    return {"preedit": True, "unicode": True, "delete_bytes": 2, "focus_loss": True, "fallback": True}


def notifications(lab, pointer, move):
    log = lab.directory / "daemon.log"
    state_path = lab.directory / "notification-noctalia-state.json"
    pattern = re.compile(rf"classic-notifications dnd=(\w+) unread=(\d+) bell_x={COORD} bell_y={COORD} bell_w={COORD} bell_h={COORD} output=(\S+)")
    def row(dnd, unread):
        def match():
            rows = pattern.findall(log.read_text())
            return rows[-1] if rows and rows[-1][:2] == (dnd, str(unread)) else None
        return lab.wait(f"visible bell {dnd=} {unread=}", match)
    def event(operation):
        peer = Path(lab.env["XDG_RUNTIME_DIR"]) / "hypr" / lab.env["HYPRLAND_INSTANCE_SIGNATURE"] / ".socket.sock"
        with socket.socket(socket.AF_UNIX) as conn:
            conn.settimeout(2)
            conn.connect(str(peer))
            conn.sendall(f"bench/notification/{operation}".encode())
            conn.shutdown(socket.SHUT_WR)
            if conn.recv(32).strip() != b"ok":
                raise RuntimeError("private Hypr fixture did not acknowledge notification event")
    dnd, count, x, y, w, h, output = row("off", 0)
    if output != "HEADLESS-1":
        raise RuntimeError(f"unexpected bell output: {output}")
    pos = (int(float(x) + float(w)/2), H - 40 + int(float(y) + float(h)/2))
    for count in (1, 2):
        event("open")
        row("off", count)
    move(*pos)
    pointer_command(pointer, ("click", "left"))
    row("off", 0)
    pointer_command(pointer, ("click", "right"))
    row("on", 0)
    event("open")
    event("close")
    row("on", 0)
    state_path.write_text(json.dumps({"dnd": True, "query_error": True, "toggle_error": True}))
    pointer_command(pointer, ("click", "right"))
    event("close")
    row("unknown", 0)
    return {"unread_increment": True, "successful_open_clears": True, "dnd_toggle_and_suppression": True,
            "backend_error": True}


def preview(lab, group, daemon, source, move):
    log = lab.directory / "daemon.log"
    pattern = re.compile(rf"classic-preview-target x={COORD} y={COORD} w={COORD} h={COORD}")
    coords = lab.wait("real preview target on visible bar", lambda: pattern.search(log.read_text()))
    x, y, w, h = map(float, coords.groups())
    pos = (int(x + w/2), H - 40 + int(y + h/2))
    region = rectangle((0, 455, W, H - 495))
    def colors(rows, color):
        return rgb_count(rows, color) >= 80
    before = pulse_sample(group, daemon)
    if "classic-preview-frame" in log.read_text():
        raise RuntimeError("preview captured before hovering the task")
    started = time.monotonic_ns()
    move(*pos)
    first = observed(lab, region, lambda rows: colors(rows, A))
    commit_png(lab, "preview-color-a", first)
    ident, control = source["window"]
    control.write_text("B\n")
    second = observed(lab, region, lambda rows: colors(rows, B))
    commit_png(lab, "preview-color-b", second)
    done = threading.Event()
    changes = []
    def animate():
        while not done.wait(.05):
            color = "A" if len(changes) % 2 == 0 else "B"
            tmp = control.with_suffix(".tmp")
            tmp.write_text(color + "\n")
            tmp.replace(control)
            changes.append(time.monotonic_ns())
    driver = threading.Thread(target=animate)
    sampler = bench.Samples(group, daemon.pid, "software")
    frame_colors = []
    a = sampler.sample()
    sampler.thread.start()
    driver.start()
    try:
        until = time.monotonic() + 3
        while time.monotonic() < until:
            _, timestamp, pixels = bench.frame_at(lab, region)
            for color in (A, B):
                if colors(pixels, color) and (not frame_colors or frame_colors[-1][1] != color):
                    frame_colors.append((timestamp, color))
    finally:
        done.set()
        driver.join()
        b = sampler.sample()
        sampler.close()
    if len(frame_colors) < 3:
        raise RuntimeError("not enough observed changes while the captured source animated")
    active = bench.phase_metrics(a, b, sampler.raw)
    if not (node := target_node(lab)) or not node.get("focused"):
        raise RuntimeError("hover preview stole Wayland keyboard focus from the source")
    move(10, 10)
    lab.wait("capture stopped on pointer departure", lambda: "classic-preview-stop" in log.read_text())
    observed(lab, region, lambda rows: not colors(rows, A) and not colors(rows, B))
    receipts = log.read_text().count("classic-preview-frame")
    after = pulse_sample(group, daemon)
    if log.read_text().count("classic-preview-frame") != receipts:
        raise RuntimeError("new preview frame after settled cancellation")
    # Destroy the real target while still hovering, without changing its task
    # metadata or moving the pointer. The last thumbnail must disappear.
    move(*pos)
    observed(lab, region, lambda rows: colors(rows, A) or colors(rows, B))
    control.write_text("quit\n")
    target = lab.services.pop("preview-target")
    if target.wait(timeout=4) != 0:
        raise RuntimeError("test source did not close normally")
    lab.wait("native notices its vanished capture target",
             lambda: "classic-preview-unavailable:" in log.read_text(), timeout=6)
    observed(lab, region, lambda rows: not colors(rows, A) and not colors(rows, B))
    return {"identifier": ident, "source_rect": source["rect"], "target_loss": True, "first_color_ms": (first[0]["capture_end_ns"]-started)/1e6,
            "source_update_ns": changes, "rendered_color_observations": frame_colors,
            "before": before, "active": active, "after": after}


def run(args, cfg, case, scale):
    output = args.out / str(scale) / case
    source = {}
    def prepare(lab, mock):
        if case == "preview":
            source["window"] = prepare_source(lab, mock, args.preview_target)
            source["rect"] = json.loads(mock.read_text())["clients"][0]["size"]
        if case == "tray":
            lab.env["GRIDLINES_DBUS_MENU_PID"] = str(lab.services["dbus"].pid)
        if case == "notifications":
            fixture = lab.directory / "notification-noctalia"
            shutil.copyfile(FIXTURES / "classic-notification-noctalia.py", fixture)
            fixture.chmod(0o700)

    with bench.daemon_group() as (group, membership), open_lab(
        cfg["launch"][0], size=(W, H), fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray if case == "tray" else None, tray_count=8,
        defer_daemon=True, artifacts=output, prepare_fixture=prepare, output_scale=scale,
        bar={"autohide": True, "live_preview": "always" if case == "preview" else "never"},
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        daemon, _, _ = bench.gated_launch(lab, group, membership, command=expand(cfg["launch"], lab))
        lab.wait("installed start-menu IPC", lambda: is_socket(lab.ipc))
        lab.shutdown_argv = expand(cfg["quit"], lab)
        pointer = lab.directory / "pointer.pipe"
        def move(x, y):
            pointer_command(pointer, ("abs", str(x), str(y)))
        if case == "ime":
            result = ime(lab, cfg, args.ime_peer)
        else:
            move(W-4 if case == "preview" else W//2, H-1)
            if case == "notifications":
                result = notifications(lab, pointer, move)
            elif case == "tray":
                result = tray_menu_action(lab, pointer, move, 0, 0, scale, rectangle(BASE_REGIONS["bar"]),
                                          keyboard=True)
            else:
                result = preview(lab, group, daemon, source, move)
        bench.write_json(output / "result.json", {"case": case, "scale": scale, **result})


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("config", "out", "pointer", "keyboard", "tray", "ime-peer", "preview-target"):
        p.add_argument("--"+name, type=Path, required=True)
    p.add_argument("--cases", nargs="+", choices=("ime", "notifications", "tray", "preview"), required=True)
    args = p.parse_args()
    bench.hosted_only()
    cfg = json.loads(args.config.read_text())["native"]
    if cfg["launch"][1:] != ["daemon", "--classic-lab"]:
        p.error("requires the installed, guarded native entry")
    failed = False
    for scale in (1., 1.25):
        for case in args.cases:
            try:
                run(args, cfg, case, scale)
            except Exception as exc:
                failed = True
                path = args.out / str(scale) / case
                path.mkdir(parents=True, exist_ok=True)
                bench.write_json(path / "failure.json", {"type": type(exc).__name__, "error": str(exc)})
                print(f"{scale} {case}: {exc}", flush=True)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
