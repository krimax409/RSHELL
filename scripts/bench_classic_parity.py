#!/usr/bin/env python3
"""Real Wayland GPUI/native Classic crossover. Run only on a GitHub-hosted VM."""
import argparse
import json
import os
from pathlib import Path
import math
import re
import shlex
import socket
import struct
import subprocess
import time

import bench_github as bench
import bench_input
import bench_maps
import bench_proc
from gridlines import decode_png, read_png
from ui_lab import is_socket, open_lab, pointer_command

W, H = bench.SIZE
PAPER = (236, 235, 230)
GREEN = (8, 245, 130)
LAUNCH_KEY = "Return"  # XKB keysym for the ordinary Enter key.
# Same anchored logical regions in both arms. Never align to candidate content.
BASE_REGIONS = {"bar": (0, 754, 1152, 46), "menu": (220, 8, 716, 700),
                "menu-badge": (315, 37, 45, 28), "field": (310, 95, 190, 28),
                "result": (576, 130, 288, 172)}
VISUAL_CROPS = {"bar-all": "bar", "launcher-all": "menu", "search-field": "field",
                "search-results": "result"}


def rectangle(r, x=0, y=0):
    a, b, w, h = r
    return f"{a+x},{b+y} {w}x{h}"


def rgb_count(rows, color):
    return sum(px[:3] == color for row in rows for px in row)


def paper(rows):
    return rgb_count(rows, PAPER) >= 61


def green(rows):
    return rgb_count(rows, GREEN) >= 61


def observed(lab, region, predicate, *, timeout=4):
    until = time.monotonic() + timeout
    misses = 0
    last = None
    while time.monotonic() < until:
        before = bench.monotonic()
        raw = lab.run("grim", "-g", region, "-", capture_output=True).stdout
        after = bench.monotonic()
        rows = decode_png(raw)
        if predicate(rows):
            return {"capture_begin_ns": before, "capture_end_ns": after, "missed_frames": misses,
                    "last_absent_capture_ns": last}, raw
        last = after
        misses += 1
    raise TimeoutError(f"region {region}: predicate absent after {misses} captures")


def commit_png(lab, name, evidence):
    (lab.directory / (name + ".png")).write_bytes(evidence[1])
    return evidence[0]


def masks(samples, positive, negative):
    def flat(rows):
        return [v[:3] for row in rows for v in row]
    source = [flat(f) for f in samples[positive]]
    others = [[flat(f) for f in samples[k]] for k in negative]
    m = [[(i, v) for i, v in enumerate(source[0]) if all(f[i] == v for f in source[1:])
          and all(f[i] != v for f in other)] for other in others]
    if not m or min(map(len, m)) < 12:
        raise RuntimeError(f"search label failed calibration for {positive!r}")
    def matches(rows):
        pixels = flat(rows)
        return len(pixels) == len(source[0]) and all(
            10 * sum(pixels[i] == v for i, v in mask) >= 9 * len(mask) for mask in m)
    if any(matches(f) != (k == positive) for k, fs in samples.items() for f in fs):
        raise RuntimeError(f"ambiguous glyph calibration for {positive!r}")
    return matches


def calibration(lab, field):
    samples = {}
    for value in ("", "r", "t", "telegrm", "telegram"):
        if value:
            bench_input.key(lab, text=value)
        time.sleep(.17)
        frames = []
        for i in range(3):
            f = lab.directory / f"calibration-{value or 'empty'}-{i}.png"
            lab.capture(f, field)
            frames.append(read_png(f))
            if i < 2:
                time.sleep(.28)
        samples[value] = frames
        if value:
            bench_input.key(lab, keys=["Escape"])
            time.sleep(.14)
    return (masks(samples, "t", ("", "r", "telegrm", "telegram")),
            masks(samples, "telegram", ("", "r", "t", "telegrm")))


def anchored(full, r):
    # Captures cover exactly one output. Map logical edges to physical
    # pixels, preserving a single scale for every crop. No re-sampling.
    h, w = len(full), len(full[0])
    x, y, cw, ch = r
    lo = lambda v, mul, div: v * mul // div
    hi = lambda v, mul, div: math.ceil(v * mul / div)
    x0, x1 = lo(x, w, W), hi(x+cw, w, W)
    y0, y1 = lo(y, h, H), hi(y+ch, h, H)
    if not (0 <= x0 < x1 <= w and 0 <= y0 < y1 <= h):
        raise ValueError("visual crop is outside this output")
    return [[rgb[:3] for rgb in row[x0:x1]] for row in full[y0:y1]]


def visual_score(frames_a, frames_b, region):
    a = [anchored(f, region) for f in frames_a]
    b = [anchored(f, region) for f in frames_b]
    shape = (len(a[0]), len(a[0][0]))
    if any((len(f), len(f[0])) != shape for f in a+b):
        raise ValueError("paired physical crop dimensions differ")
    d = bench.pixel_difference(a, b)
    d["shape"] = list(reversed(shape))
    d["unstable_pixels"] = d["pixels"] - d["stable_pixels"]
    d["stable_coverage"] = d["stable_pixels"] / d["pixels"]
    d["stable_match"] = (1 - d["different_pixels"] / d["stable_pixels"]) if d["stable_pixels"] else None
    return d


def exact_argv(v):
    if not isinstance(v, list) or not v or not all(isinstance(s, str) and s for s in v):
        raise ValueError("command must be a nonempty JSON argv array")
    if not Path(v[0]).is_absolute() or not os.access(v[0], os.X_OK):
        raise ValueError("executable must be an absolute runnable file")
    return v


def expand(argv, lab):
    fields = {"{LAB}": str(lab.directory), "{RUNTIME}": str(lab.directory / "r")}
    return [fields.get(i, i) for i in argv]


F10_FIXTURE_KEYS = (
    "RSHELL_LAB_DIR", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
    "HYPRLAND_INSTANCE_SIGNATURE", "XDG_CONFIG_HOME", "XDG_STATE_HOME",
    "XDG_DATA_HOME", "XDG_DATA_DIRS", "RSHELL_CLASSIC_LAB_COMPOSITOR_PID",
    "RSHELL_CLASSIC_LAB_DBUS_PID", "RSHELL_CLASSIC_LAB_HYPR_PID",
)


def hotkey_script(argv, fixture_env, log):
    lines = ["#!/bin/sh"]
    if "--classic-lab" in argv[1:]:
        # Sway was started before the test had collected the exact socket peer
        # PIDs. A real F10 dispatch still launches the packaged CLI; give it
        # the same guarded fixture identity as the direct CLI lane, never fake
        # a runner flag or reuse an arbitrary environment.
        missing = [key for key in F10_FIXTURE_KEYS if not fixture_env.get(key)]
        if missing:
            raise RuntimeError(f"unverified private F10 fixture: {missing}")
        lines.extend(f"export {key}={shlex.quote(fixture_env[key])}"
                     for key in F10_FIXTURE_KEYS)
    lines.append("exec " + shlex.join(argv) + " >>" + shlex.quote(str(log)) + " 2>&1")
    return "\n".join(lines) + "\n"


def hotkey(lab, argv):
    path = lab.directory / "classic-f10"
    path.write_text(hotkey_script(argv, lab.env, lab.directory / "hotkey.log"))
    path.chmod(0o700)
    answer = lab.run("swaymsg", "-r", "bindsym", "F10", "exec", str(path),
                     capture_output=True, text=True)
    if not all(x.get("success") for x in json.loads(answer.stdout)):
        raise RuntimeError("private Sway rejected F10")


def state_artifacts(lab, stage, whole):
    for i in range(3):
        lab.capture(lab.directory / f"pair-{stage}-{i}.png", whole)
        if i < 2:
            time.sleep(.30)


def native_lab_env(lab):
    runtime = lab.directory / "r"
    instance = runtime / "hypr" / lab.env["HYPRLAND_INSTANCE_SIGNATURE"]
    pairs = {
        "RSHELL_CLASSIC_LAB_COMPOSITOR_PID": ("sway", [runtime / lab.env["WAYLAND_DISPLAY"]]),
        "RSHELL_CLASSIC_LAB_DBUS_PID": ("dbus", [runtime / "bus"]),
        "RSHELL_CLASSIC_LAB_HYPR_PID": ("hypr", [instance / ".socket.sock", instance / ".socket2.sock"]),
    }
    result = {}
    for key, (service, paths) in pairs.items():
        pid = lab.services[service].pid
        for path in paths:
            with socket.socket(socket.AF_UNIX) as conn:
                conn.settimeout(2)
                conn.connect(str(path))
                observed_pid, uid, _ = struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
                if (observed_pid, uid) != (pid, os.getuid()):
                    raise RuntimeError(f"private fixture peer mismatch for {service}")
        result[key] = str(pid)
    return result


def tray_action(lab, pointer, move, x, y, scale, bar):
    """Change one real private SNI pixmap; click its actual rendered pixels."""
    base = (117, 194, 181)
    magenta = (238, 40, 250)
    lab.capture(lab.directory / "sni-before.png", bar)
    rows = read_png(lab.directory / "sni-before.png")
    points = [(px, py) for py, line in enumerate(rows) for px, color in enumerate(line)
              if color[:3] == base]
    if len(points) < 24:
        raise RuntimeError("inline Item0 reference pixmap is not visible")

    def calls(method, *argv):
        return lab.run("busctl", f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}", "--timeout=2s",
                       "call", "org.kde.StatusNotifierWatcher", "/Item0", "org.kde.StatusNotifierItem",
                       method, *argv, capture_output=True, text=True).stdout.split()

    def activations():
        a = calls("BenchActivations")
        if len(a) != 2 or a[0] != "u":
            raise RuntimeError("unsupported SNI fixture activation counter")
        return int(a[1])

    def overlap(rows, color):
        return [(px, py) for px, py in points if rows[py][px][:3] == color]

    count = activations()
    try:
        calls("BenchSetIcon", "b", "true")
        changed = observed(lab, bar, lambda rows: len(overlap(rows, magenta)) >= 16)
        found = overlap(decode_png(changed[1]), magenta)
        # One output, one Item0. Fail on separated duplicated regions instead
        # of sending a click between icons.
        if (max(px for px, _ in found) - min(px for px, _ in found) > 24 * scale
                or max(py for _, py in found) - min(py for _, py in found) > 24 * scale):
            raise RuntimeError("SNI activation crop is ambiguous")
        local_x = sum(px for px, _ in found) / len(found)
        local_y = sum(py for _, py in found) / len(found)
        move(x + round(local_x / scale), y + 754 + round(local_y / scale))
        pointer_command(pointer, ("click", "left"))
        lab.wait("one actual SNI Activate", lambda: activations() == count + 1, timeout=2)
        result = {"activate_delta": activations() - count, "changed": commit_png(lab, "sni-changed", changed)}
    finally:
        move(x + W//2, y + H - 1)
        calls("BenchSetIcon", "b", "false")
    restore = observed(lab, bar, lambda rows: len(overlap(rows, base)) * 10 >= 9 * len(points)
                       and rgb_count(rows, magenta) == 0)
    result["restored"] = commit_png(lab, "sni-restored", restore)
    return result


def first_menu_leaf(before, pixels, scale):
    """Locate only newly painted Classic paper; no guessed absolute click."""
    rows = []
    min_width = round(100 * scale)
    for y, row in enumerate(pixels):
        points = [x for x, p in enumerate(row) if p[:3] == PAPER and before[y][x][:3] != PAPER]
        if len(points) >= min_width:
            rows.append((y, points))
    if len(rows) < round(6*scale):
        return None
    y0 = rows[0][0]
    band = [p for y, row in rows if y < y0 + round(27 * scale) for p in row]
    covers = len({y for y, _ in rows if y < y0 + round(27 * scale)})
    if covers < round(6*scale) or max(band)-min(band) > round(460 * scale):
        return None
    # RhinE popup header=26, top pad=4, first row=30 logical; near
    # its center, past the glyph gutter and away from margins.
    return (round((min(band)+max(band))/(2*scale)), round(y0/scale)+45)


def tray_menu_action(lab, pointer, move, x, y, scale, bar, *, keyboard=False):
    """Real tray right-click -> popup -> first visible enabled leaf."""
    base, changed = (117, 194, 181), (238, 40, 250)
    path = lab.directory / "dbus-menu-proof.log"
    proof = {"stage": "calibrate-icon"}
    try:
        lab.capture(lab.directory / "sni-menu-icon-before.png", bar)
        initial = read_png(lab.directory / "sni-menu-icon-before.png")
        pixels = [(px, py) for py, row in enumerate(initial) for px, rgb in enumerate(row)
                  if rgb[:3] == base]
        if len(pixels) < 24:
            raise RuntimeError("inline Item0 reference color is absent")
        def call(bus_path, iface, method, *argv):
            return lab.run("busctl", f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}", "--timeout=2s",
                           "call", "org.kde.StatusNotifierWatcher", bus_path, iface, method,
                           *argv, capture_output=True, text=True).stdout.split()
        def counts():
            row = call("/Menu0", "com.canonical.dbusmenu", "BenchMenuEvents")
            if len(row) != 6 or row[0] != "uuuui":
                raise RuntimeError(f"unrecognized private DBusMenu event reply signature: {row[:1]}")
            return dict(zip(("requests", "opened", "closed", "clicked", "last_id"), map(int,row[1:])))
        def set_icon(on):
            call("/Item0", "org.kde.StatusNotifierItem", "BenchSetIcon", "b", str(on).lower())
        def overlapping(rows):
            return [(px,py) for px,py in pixels if rows[py][px][:3] == changed]

        before = counts()
        set_icon(True)
        try:
            frame = observed(lab, bar, lambda rows: len(overlapping(rows)) >= 16)
            spots = overlapping(decode_png(frame[1]))
            if max(px for px,_ in spots)-min(px for px,_ in spots) > 24*scale:
                raise RuntimeError("ambiguous painted Item0")
            icon_x = round(sum(px for px,_ in spots)/len(spots)/scale)
            icon_y = 754 + round(sum(py for _,py in spots)/len(spots)/scale)
            crop = (max(0, icon_x - 550), 410, min(W, icon_x + 320) - max(0, icon_x - 550), 339)
            region = rectangle(crop, x, y)
            lab.capture(lab.directory/"sni-menu-popup-before.png", region)
            closed_frame = read_png(lab.directory/"sni-menu-popup-before.png")
            move(x+icon_x,y+icon_y)
            proof["stage"] = "right-click"
            pointer_command(pointer, ("click","right"))
            opened = observed(lab, region, lambda rows: first_menu_leaf(closed_frame, rows, scale) is not None, timeout=2.5)
            proof["popup"] = commit_png(lab, "sni-menu-popup", opened)
            leaf_x,leaf_y = first_menu_leaf(closed_frame, decode_png(opened[1]), scale)
            if not (0 <= leaf_x < crop[2] and 0 <= leaf_y < crop[3]):
                raise RuntimeError("first visible leaf lies outside popup capture")
            proof["stage"] = "dbusmenu-layout"
            lab.wait("actual root GetLayout from right click", lambda: counts()["requests"] > before["requests"], timeout=2)
            if keyboard:
                trace = lab.directory / "daemon.log"
                lab.wait("scoped tray keyboard focus",
                         lambda: "classic-tray-keyboard focused=true" in trace.read_text())
                proof["stage"] = "keyboard-nested-leaf"
                # Root: 1 enabled, 2 disabled, 3 enabled, 4 submenu, 6 invisible.
                # Down skips disabled 2. Returning from a child with Left
                # must restore the parent selection, so Right reopens 4.
                for key in ("Home", "Down", "Down", "Right", "Home", "Left", "Right", "Home", "Return"):
                    bench_input.key(lab, keys=[key])
                expected_leaf = 5
            else:
                move(x+crop[0]+leaf_x,y+crop[1]+leaf_y)
                proof["stage"] = "first-leaf"
                pointer_command(pointer, ("click","left"))
                expected_leaf = 1
            lab.wait("actual DBusMenu leaf Event", lambda: counts()["clicked"] > before["clicked"], timeout=2)
            after = counts()
            if after["clicked"] != before["clicked"] + 1 or after["last_id"] != expected_leaf:
                raise RuntimeError("clicked a different/duplicate DBusMenu node")
            proof["events"] = {k: after[k]-before[k] for k in ("requests","opened","closed","clicked")}
            proof["node"] = after["last_id"]
            proof["stage"] = "dismissal"
            gone = observed(lab, region, lambda rows: first_menu_leaf(closed_frame, rows, scale) is None, timeout=2)
            proof["dismissal"] = commit_png(lab, "sni-menu-popup-dismissed", gone)
            if keyboard:
                move(x+icon_x,y+icon_y)
                pointer_command(pointer, ("click", "right"))
                observed(lab, region, lambda rows: first_menu_leaf(closed_frame, rows, scale) is not None)
                bench_input.key(lab, keys=["Escape"])
                observed(lab, region, lambda rows: first_menu_leaf(closed_frame, rows, scale) is None)
                bench_input.key(lab, keys=["Return"])
                if counts()["clicked"] != after["clicked"]:
                    raise RuntimeError("stale DBusMenu activated after Escape")
                proof["stale_after_escape"] = False
            proof["stage"] = "verified"
        finally:
            move(x+W//2,y+H-1)
            set_icon(False)
        return proof
    except (OSError, RuntimeError, subprocess.SubprocessError) as err:
        proof["error"] = str(err)
        try:
            lab.capture(lab.directory/"sni-menu-failure.png", rectangle((0,0,W,H),x,y))
        except (OSError, subprocess.SubprocessError):
            pass
        raise
    finally:
        bench.write_json(path, proof)


ABORTED_EDGE = re.compile(r"^classic-dwell-abort enter_ns=(\d+) leave_ns=(\d+)$", re.M)
EDGE_POLICY = re.compile(r"^classic-edge-policy dwell_ms=(\d+)$", re.M)


CLASSIC_VIEW = re.compile(r"^classic-bar output=(\S+) visible=true t_ns=(\d+) workspace=(-?\d+) tasks=(\d+)$", re.M)


# The FIFO write is not delivery: vpointer is an independent Wayland client
# and can queue behind a round trip. Both exact native arms record the click
# at the established entry point before opening the menu.
ACTUAL_START = re.compile(rb"^pointer-start t_ns=(\d+)$", re.M)


def start_deliveries(trace, not_before):
    return [int(stamp) for stamp in ACTUAL_START.findall(trace) if int(stamp) >= not_before]


def wait_actual_start(path, request_ns):
    deadline = bench.monotonic() + 1_000_000_000
    while bench.monotonic() < deadline:
        with path.open("rb") as f:
            end = f.seek(0, 2)
            f.seek(max(0, end - 8192))
            marks = start_deliveries(f.read(), request_ns)
        if marks:
            if len(marks) != 1:
                raise RuntimeError("could not correlate exactly one real native START click")
            return marks[0]
        time.sleep(.001)
    raise RuntimeError("no real native START click entered the app within 1 second")


def check_click_pacing(start_ns, key_ns, target_ms):
    offset_ns = key_ns - start_ns
    return target_ms * 1_000_000 <= offset_ns <= (target_ms + 8) * 1_000_000


def native_output_view(trace, name, request, seen):
    matches = [(int(t), int(w), int(n)) for output, t, w, n in CLASSIC_VIEW.findall(trace)
               if output == name and request <= int(t) <= seen]
    if matches:
        stamp, workspace, tasks = min(matches)
        return {"submitted_ns": stamp, "workspace": workspace, "tasks": tasks}
    return None


def short_edge_check(lab, move, edge, away, bar, start_in, *, dwell_ms, rehide=None):
    """Observe short visits before the normal hide deadline; gate only positive dwell."""
    attempts = []
    for pause_ms in (20, 35, 20):
        start = bench.monotonic()
        move(*edge)
        time.sleep(pause_ms / 1000)
        move(*away)
        end = bench.monotonic()
        # If the bar appeared, the unchanged 450 ms hide grace should carry
        # it through this capture even though the pointer has departed.
        time.sleep(.105)
        evidence = lab.run("grim", "-g", bar, "-", capture_output=True).stdout
        seen = bench.monotonic()
        attempts.append(dict(start_ns=start, submitted_leave_ns=end, capture_end_ns=seen,
                             revealed=start_in(decode_png(evidence))))
        (lab.directory / f"short-edge-{len(attempts)}.png").write_bytes(evidence)
        if rehide is not None:
            rehide()
    observed = [(int(a), int(b)) for a, b in ABORTED_EDGE.findall(
        (lab.directory / "daemon.log").read_text(errors="replace"))]
    for p in attempts:
        fits = [(a,b) for a,b in observed if p["start_ns"] <= a <= b <= p["capture_end_ns"]]
        if len(fits) == 1:
            p["wayland_dwell_ms"] = (fits[0][1] - fits[0][0]) / 1e6
        p["submitted_dwell_ms"] = (p["submitted_leave_ns"] - p["start_ns"]) / 1e6
        p["captured_before_hide"] = p["capture_end_ns"] - p["submitted_leave_ns"] < 450_000_000
    return {"dwell_ms": dwell_ms, "attempts": attempts,
            "reveals": sum(p["revealed"] for p in attempts),
            "pass": (all(not p["revealed"] and p["captured_before_hide"]
                         and 0 <= p.get("wayland_dwell_ms", math.inf) < dwell_ms
                         for p in attempts) if dwell_ms > 0 else None)}


PRESENTED_EDGE = re.compile(r"^classic-edge-presentation clock=monotonic enter_ns=(\d+) present_ns=(\d+)(?: |$)", re.M)


def correlate_presentation(result, trace):
    """Role must show the expected readback; use monotonic same-cycle feedback if unique."""
    pairs = [(int(a), int(b)) for a, b in PRESENTED_EDGE.findall(trace)]
    def attach(bounds, request, final):
        if request is None or final is None:
            return
        fits = [(enter, present) for enter, present in pairs if request <= enter <= present <= final]
        if len(fits) == 1:
            bounds["wayland_enter_ns"], bounds["present_ns"] = fits[0]
    cold = result.get("first_edge", {})
    attach(cold, cold.get("request_ns"), cold.get("capture_end_ns"))
    for event in result.get("events", []):
        seen = event.get("bar", {})
        attach(seen, event.get("edge_request_ns"), seen.get("capture_end_ns"))


NATIVE_AB_ROLES = ("native_control", "native_candidate")


def is_native(arm):
    return arm == "native" or arm in NATIVE_AB_ROLES


SEARCH_FRAME = re.compile(r"^classic-search-frame query_empty=(true|false) caret=(true|false)$", re.M)
MENU_COMMITS = re.compile(r"^classic-motion-frame t_ns=(\d+) surface=menu ", re.M)
NATIVE_COMMITS = re.compile(r"^classic-motion-frame t_ns=(\d+) surface=\S+ ", re.M)


def check_quiet_search(lab, pointer, move, region, field_click, timeout=1.35):
    """Test actual empty autofocus and click; preserve crops and commit receipts."""
    trace = lab.directory / "daemon.log"

    def read_trace():
        return trace.read_text(errors="replace")

    def snapshot(name):
        encoded = lab.run("grim", "-g", region["field"], "-", capture_output=True).stdout
        (lab.directory / ("quiet-search-" + name + ".png")).write_bytes(encoded)
        return decode_png(encoded)

    lab.wait("native empty autofocus lacks a caret",
             lambda: SEARCH_FRAME.findall(read_trace())[-1:] == [("true", "false")])
    time.sleep(.30)  # let the genuine opening motion settle first
    empty = snapshot("empty")
    before = bench.monotonic()
    time.sleep(timeout)  # more than twice the former 530 ms blink interval
    quiet = snapshot("settled")
    after = bench.monotonic()
    commits = sum(before <= int(t) <= after for t in MENU_COMMITS.findall(read_trace()))
    if empty != quiet or commits:
        raise RuntimeError("empty Classic search changed pixels or committed frames after settling")
    move(*field_click)
    pointer_command(pointer, ("click", "left"))
    lab.wait("native displays a caret on explicit empty-field click",
             lambda: SEARCH_FRAME.findall(read_trace())[-1:] == [("true", "true")])
    observed(lab, region["field"], lambda rows: rows != quiet)
    time.sleep(.20)  # pointer hover motion is intentional, caret animation is not
    clicked = snapshot("clicked")
    if clicked == quiet:
        raise RuntimeError("explicit search click did not change the actual field pixels")
    before_solid = bench.monotonic()
    time.sleep(timeout)
    solid = snapshot("solid")
    after_solid = bench.monotonic()
    solid_commits = sum(before_solid <= int(t) <= after_solid
                        for t in MENU_COMMITS.findall(read_trace()))
    if clicked != solid or solid_commits:
        raise RuntimeError("explicit search caret did not remain still")
    return {"quiet_window_ms": (after-before)/1e6,
            "quiet_commits": commits, "solid_window_ms": (after_solid-before_solid)/1e6,
            "solid_commits": solid_commits, "explicit_click_changed_pixels": True}


def trial(args, arm, n, cfg):
    destination = args.out / f"block-{n:03}" / arm
    destination.mkdir(parents=True)
    packaged = args.default_gate or getattr(args, "packaged_native_ab", False)
    result = {"role": arm, "block": n, "events": []}
    def outputs_fixture(lab, fixture):
        if args.sni_menu:
            lab.env["GRIDLINES_DBUS_MENU_PID"] = str(lab.services["dbus"].pid)
        else:
            lab.env.pop("GRIDLINES_DBUS_MENU_PID", None)
        if not args.target_output:
            return
        obj = json.loads(fixture.read_text())
        primary, secondary = obj["monitors"]
        active_id = primary["activeWorkspace"]["id"]
        primary["focused"], secondary["focused"] = False, True
        primary["activeWorkspace"], secondary["activeWorkspace"] = secondary["activeWorkspace"], primary["activeWorkspace"]
        for workspace in obj["workspaces"]:
            if workspace["id"] == active_id:
                workspace["monitor"] = secondary["name"]
        for client in obj["clients"]:
            if client["workspace"]["id"] == active_id:
                client["monitor"] = secondary["id"]
                if "at" in client:
                    client["at"][0] += W
        fixture.write_text(json.dumps(obj))

    with bench.daemon_group() as (group, membership), open_lab(
        cfg["launch"][0], size=(W, H), fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray, tray_count=8, extra_apps=args.extra_apps,
        defer_daemon=True, artifacts=destination, prepare_fixture=outputs_fixture,
        output_scale=args.scale, second_output=args.outputs == 2,
        bar={"autohide": True, "seconds": False}, menu={"scale": 1.0},
    ) as lab:
        bench.configure_gpu_policy(lab.env, "default")
        lab.env.pop("START_MENU_DEBUG", None)
        lab.env.update(cfg.get("env", {}))
        if is_native(arm):
            lab.env.update(native_lab_env(lab))
        if getattr(args,"raster_menu_ab", False):
            key = "RSHELL_CLASSIC_LAB_RELEASE_CPU_RASTER"
            lab.env.pop(key, None)
            if arm == "native_candidate":
                lab.env[key] = "menu"
        # Explicit test adapter expands only paths inside the active lab.
        exe, _, start_marks = bench.gated_launch(lab, group, membership, command=expand(cfg["launch"], lab))
        if "ready_socket" in cfg:
            lab.wait("native lab socket", lambda: is_socket(lab.directory / "r" / cfg["ready_socket"]))
        else:
            lab.wait("ordinary CLI socket", lambda: is_socket(lab.ipc))
        lab.shutdown_argv = expand(cfg["quit"], lab)
        expected_dwell = cfg.get("expected_edge_dwell_ms")
        if expected_dwell is not None:
            trace = lab.directory / "daemon.log"
            lab.wait("native Classic declared its active edge policy",
                     lambda: EDGE_POLICY.findall(trace.read_text(errors="replace")), timeout=2)
            observed_dwell = [int(value) for value in EDGE_POLICY.findall(trace.read_text(errors="replace"))]
            if observed_dwell != [expected_dwell]:
                raise RuntimeError(f"edge dwell mismatch: expected {expected_dwell}, got {observed_dwell}")
            result["edge_policy_ms"] = observed_dwell[0]
        outputs = sorted(json.loads(lab.run("swaymsg", "-t", "get_outputs", "-r", capture_output=True,
                                            text=True).stdout), key=lambda o: o["rect"]["x"])
        active = [o for o in outputs if o["active"]]
        output = active[args.target_output]
        if len(active) != args.outputs or output["scale"] != args.scale:
            raise RuntimeError("unexpected Wayland topology")
        if (output["rect"]["width"], output["rect"]["height"]) != (W, H):
            raise RuntimeError("unexpected Wayland output extent")
        x, y = output["rect"]["x"], output["rect"]["y"]
        lab.run("swaymsg", "focus", "output", output["name"])
        region = {k: rectangle(r, x, y) for k, r in BASE_REGIONS.items()}
        whole = rectangle((0, 0, W, H), x, y)
        pointer = lab.directory / "pointer.pipe"
        def move(dx, dy): pointer_command(pointer, ("abs", str(dx), str(dy)))
        away, edge = (x + 25, y + 20), (x + W//2, y + H-1)
        hotkey(lab, expand(cfg["toggle"], lab))
        result.update(outputs=active, boot=start_marks)
        expected_view = None
        if args.outputs > 1:
            # Independently record what the real Wayland globals advertise. A
            # fixed GPUI source may resolve wl_output geometry differently from
            # the compositor's logical topology; do not normalize it to pass.
            wayland = lab.run("wayland-info", capture_output=True, text=True).stdout
            (lab.directory / "wayland-outputs.log").write_text(wayland)
            mock = json.loads((lab.directory / "hypr.json").read_text())
            mon = next(m for m in mock["monitors"] if m["name"] == output["name"])
            expected = mon["activeWorkspace"]["id"]
            expected_view = {"workspace": expected, "tasks": sum(
                c.get("monitor") == mon["id"] and c.get("workspace", {}).get("id") == expected
                for c in mock["clients"])}
            result["target_view"] = {"output": output["name"], "expected": expected_view}

        def start_in(rows):
            try:
                bench_input.paper_plate(rows, scale=args.scale)
                return True
            except RuntimeError:
                return False

        def hidden():
            move(*away)
            observed(lab, region["menu-badge"], lambda p: not paper(p))
            if is_native(arm):
                trace = lab.directory / "daemon.log"
                visibility = re.compile(
                    rf"^classic-bar output={re.escape(output['name'])} visible=(true|false) ", re.M)
                def wayland_hidden():
                    states = visibility.findall(trace.read_text(errors="replace"))
                    return bool(states) and states[-1] == "false"
                lab.wait("native target output actually hidden", wayland_hidden)
            observed(lab, region["bar"], lambda p: not start_in(p))
            if is_native(arm) and not wayland_hidden():
                raise RuntimeError("native hidden Wayland state disagrees with absent START pixels")

        diagnostic_maps = getattr(args, "residency_maps", False)
        maps = destination / "residency-maps"

        def diagnostic(phase, activity=None):
            if not diagnostic_maps:
                return
            item = bench_maps.sample(group, exe.pid, raw=maps / phase)
            if activity is not None:
                item["thread_activity"] = bench_maps.thread_activity_delta(
                    activity, bench_maps.thread_activity(group))
            bench.write_json(maps / f"{phase}.json", item)

        def settled_menu(phase):
            start = bench_proc.sample(group, exe.pid)
            time.sleep(args.idle_s)
            end = bench_proc.sample(group, exe.pid)
            log = (lab.directory / "daemon.log").read_text(errors="replace")
            commits = sum(start["t_ns"] <= int(t) <= end["t_ns"]
                          for t in MENU_COMMITS.findall(log))
            diagnostic(phase)
            result.setdefault("raster_menu_idle", {})[phase] = {
                "window_ns": end["t_ns"] - start["t_ns"], "commits": commits,
                "measurements": [start, end],
                "release_receipts": len(re.findall(r"^classic-raster-release surface=menu ",
                                                  log, re.M)),
                "bar_release_receipts": len(re.findall(r"^classic-raster-release surface=bar ",
                                                      log, re.M)),
            }

        def raster_first_hover():
            # Same pinned tile used by the hosted drag test; the pointer was
            # on START, outside the panel. No key, click or model update here.
            box = rectangle((316, 200, 30, 30), x, y)
            before = lab.run("grim", "-g", box, "-", capture_output=True).stdout
            trace = lab.directory / "daemon.log"
            mark = len(trace.read_text(errors="replace"))
            initial_usage = bench_proc.sample(group,exe.pid)["cpu_usage_usec"]
            fired = bench.monotonic()
            move(x + (W-640)//2 + 70, y + H-40-12-720+165)
            frame = observed(lab, box, lambda rows: rows != decode_png(before))
            evidence = commit_png(lab, "raster-first-hover", frame)
            def presented():
                log = trace.read_text(errors="replace")[mark:]
                for t, seq in re.findall(
                    r"^classic-motion-frame t_ns=(\d+) surface=menu output=\S+ seq=(\d+) phase=hover ", log, re.M
                ):
                    match = re.search(rf"^classic-motion-present seq={seq} t_ns=(\d+)$", log, re.M)
                    if match and fired <= int(t) <= int(match[1]):
                        return int(match[1])
                return None
            shown = lab.wait("native same-cycle hover presentation", presented)
            present = {"pointer_request_ns":fired,"present_ns":shown,
                       "request_to_present_ms":(shown-fired)/1e6,"changed_pixels":evidence}
            state_artifacts(lab, "raster-hover", whole)
            finished_usage = bench_proc.sample(group,exe.pid)["cpu_usage_usec"]
            if initial_usage is None or finished_usage is None or finished_usage < initial_usage:
                raise RuntimeError("no monotonic cgroup accounting for pointer-only hover")
            present["cgroup_cpu_usec_hover_and_settle"] = finished_usage - initial_usage
            move(*click_at)
            return present

        def settled_hidden(phase):
            hidden()
            activity = bench_maps.thread_activity(group) if diagnostic_maps else None
            a = bench_proc.sample(group, exe.pid)
            time.sleep(args.idle_s)
            b = bench_proc.sample(group, exe.pid)
            result = bench.phase_metrics(a, b, [a, b])
            diagnostic(phase, activity)
            return result, a["t_ns"], b["t_ns"]

        result["hidden"], _, _ = settled_hidden("cold-hidden")
        state_artifacts(lab, "hidden", whole)
        # First deliberate activation is recorded; later untimed coordinate
        # calibration cannot reduce the official cold request lifetime.
        requested = bench.monotonic()
        move(*edge)
        first = observed(lab, region["bar"], start_in)
        first_rows = decode_png(first[1])
        result["first_edge"] = {"request_ns": requested, **commit_png(lab, "first-edge", first)}
        sx, sy = bench_input.paper_plate(first_rows, scale=args.scale)
        click_at = x + sx, y + sy
        result["start_at"] = click_at
        state_artifacts(lab, "bar", whole)
        if is_native(arm) and expected_view is not None:
            trace = (lab.directory / "daemon.log").read_text(errors="replace")
            actual = native_output_view(trace, output["name"], requested, first[0]["capture_end_ns"])
            result["target_view"]["observed"] = actual
            bench.write_json(destination / "partial.json", result)
            if actual is None or any(actual[key] != value for key, value in expected_view.items()):
                raise RuntimeError("actual native edge uses the wrong output's workspace or task list")
        result["visible_sample"] = bench_proc.sample(group, exe.pid)
        if packaged:
            activity = bench_maps.thread_activity(group) if diagnostic_maps else None
            a = bench_proc.sample(group, exe.pid)
            t0 = bench.monotonic()
            time.sleep(args.idle_s)
            t1 = bench.monotonic()
            b = bench_proc.sample(group, exe.pid)
            result["visible_idle"] = bench.phase_metrics(a, b, [a, b])
            result["visible_idle"]["observed_seconds"] = (t1 - t0) / 1e9
            diagnostic("visible-bar", activity)
        elif diagnostic_maps:
            diagnostic("visible-bar")
        move(*click_at)
        pointer_command(pointer, ("click", "left"))
        observed(lab, region["menu-badge"], paper)
        state_artifacts(lab, "home", whole)
        if getattr(args,"raster_menu_ab", False):
            settled_menu("launcher-home")
            result["raster_hover"] = raster_first_hover()
        else:
            diagnostic("launcher-home")
        if packaged and is_native(arm):
            fx, fy, fw, fh = BASE_REGIONS["field"]
            result["quiet_search"] = check_quiet_search(
                lab, pointer, move, region, (x + fx + fw // 2, y + fy + fh // 2))
            bench_input.key(lab, keys=["Escape", "Escape"])
            hidden()
            lab.run(*expand(cfg["toggle"], lab))
            observed(lab, region["menu-badge"], paper)
        first_glyph, full_query = calibration(lab, region["field"])
        bench_input.key(lab, text="telegram")
        observed(lab, region["field"], full_query)
        observed(lab, region["result"], green)
        state_artifacts(lab, "search", whole)
        if getattr(args,"raster_menu_ab", False):
            settled_menu("launcher-search")
        else:
            diagnostic("launcher-search")
        bench_input.key(lab, keys=["Escape", "Escape"])
        hidden()

        for i in range(args.repeats):
            for lane in (("START", "F10", "toggle") if i % 2 == 0 else ("toggle", "F10", "START")):
                ev = {"repeat": i, "lane": lane}
                result["events"].append(ev)
                if lane == "START":
                    hidden()
                sample = bench.Samples(group, exe.pid, "software-lavapipe")
                a = sample.sample()
                sample.thread.start()
                frames = []
                try:
                    if lane == "START":
                        ev["edge_request_ns"] = bench.monotonic()
                        move(*edge)
                        data = observed(lab, region["bar"], start_in)
                        ev["bar"] = data[0]; frames.append(data[1])
                        move(*click_at)
                    ev["action_ns"] = bench.monotonic()
                    if lane == "START":
                        pointer_command(pointer, ("click", "left"))
                        if is_native(arm) and (args.native_ab or packaged) and args.key_at_ms is not None:
                            ev["click_delivery_ns"] = wait_actual_start(lab.directory / "daemon.log", ev["action_ns"])
                    elif lane == "F10":
                        bench_input.key(lab, keys=["F10"])
                    else:
                        lab.run(*expand(cfg["toggle"], lab))
                    if args.key_at_ms is None:
                        data = observed(lab, region["menu-badge"], paper)
                        ev["menu"] = data[0]; frames.append(data[1])
                    else:
                        when = ev.get("click_delivery_ns", ev["action_ns"]) + args.key_at_ms * 1_000_000
                        ns = when - bench.monotonic()
                        if ns > 0:
                            time.sleep(ns/1e9)
                    ev["key_ns"] = bench.monotonic()
                    if "click_delivery_ns" in ev and not check_click_pacing(ev["click_delivery_ns"], ev["key_ns"], args.key_at_ms):
                        raise RuntimeError("the driver did not inject t within 8 ms of the selected real click offset")
                    bench_input.key(lab, text="t")
                    data = observed(lab, region["field"], first_glyph, timeout=1.5)
                    ev["glyph"] = data[0]; frames.append(data[1])
                    bench_input.key(lab, text="elegram")
                    data = observed(lab, region["field"], full_query, timeout=1.5)
                    ev["query"] = data[0]; frames.append(data[1])
                    data = observed(lab, region["result"], green, timeout=2)
                    ev["result"] = data[0]; frames.append(data[1])
                except (OSError, RuntimeError, subprocess.SubprocessError) as err:
                    ev["miss"] = str(err)
                    lab.capture(lab.directory / f"miss-{i}-{lane}.png", whole)
                finally:
                    b = sample.sample()
                    sample.close()
                    ev["peak"] = bench.phase_metrics(a, b, sample.raw)
                    for n_frame, raw in enumerate(frames):
                        (lab.directory/f"event-{i}-{lane}-{n_frame}.png").write_bytes(raw)
                    bench.write_json(destination / "partial.json", result)
                bench_input.key(lab, keys=["Escape", "Escape"])
                hidden()
        # Rejection of short visits is a requirement only for a declared
        # delayed policy, never for the default immediate reveal.
        dwell_ms = cfg.get("short_edge_dwell_ms")
        if dwell_ms is not None:
            result["short_edge"] = short_edge_check(
                lab, move, edge, away, region["bar"], start_in, dwell_ms=dwell_ms)
            bench.write_json(destination / "partial.json", result)
            if not result["short_edge"]["pass"]:
                raise RuntimeError("could not prove that a short genuine edge visit stays hidden")
        if args.sni_action:
            move(*edge)
            observed(lab, region["bar"], start_in)
            result["sni"] = tray_action(lab, pointer, move, x, y, args.scale, region["bar"])
            hidden()
            bench.write_json(destination / "partial.json", result)
        if args.sni_menu:
            move(*edge)
            observed(lab, region["bar"], start_in)
            result["sni_menu"] = tray_menu_action(lab, pointer, move, x, y, args.scale, region["bar"])
            hidden()
            bench.write_json(destination / "partial.json", result)
        # Do not let a cold hidden sample stand in for residency after fonts,
        # launcher, application icons and real SNI state were touched.
        result["warm_hidden"], t0, t1 = settled_hidden("warm-hidden")
        if packaged and is_native(arm):
            # Preserve the measured boundaries before collecting attribution.
            # Exclude only the first 100 ms of the validated hidden interval.
            t0 += 100_000_000
            trace = (lab.directory / "daemon.log").read_text(errors="replace")
            result["hidden_commits"] = sum(t0 <= int(t) <= t1 for t in NATIVE_COMMITS.findall(trace))
        if is_native(arm):
            correlate_presentation(result, (lab.directory / "daemon.log").read_text(errors="replace"))
        bench.write_json(destination / "partial.json", result)
        # One untimed real launcher action after timing and initial screenshots.
        # The approved fixture's only command is the literal harmless /bin/true.
        lab.run(*expand(cfg["toggle"], lab))
        observed(lab, region["menu-badge"], paper)
        bench_input.key(lab, text="telegram")
        observed(lab, region["field"], full_query)
        observed(lab, region["result"], green)
        bench_input.key(lab, keys=[LAUNCH_KEY])
        observed(lab, region["menu-badge"], lambda px: not paper(px))
        if is_native(arm):
            proof = lambda: "classic-launch app=sample-telegram " in (lab.directory / "daemon.log").read_text(errors="replace")
        else:
            record = lab.directory / "state/rshell/start-menu.json"
            proof = lambda: "sample-telegram" in json.loads(record.read_text()).get("recent", [])
        lab.wait("selected harmless launcher action", proof, timeout=2)
        result["launcher_action"] = {"app": "sample-telegram", "menu_closed": True}
        if getattr(args, "native_ab", False):
            from bench_classic_motion import exercise
            result["motion"] = exercise(lab, out_name=output["name"], arm=arm, move=move,
                                        edge=edge, away=away, click_at=click_at, pointer=pointer,
                                        region=region, hidden=hidden, observed=observed, start_in=start_in,
                                        paper=paper, first_glyph=first_glyph, scale=args.scale)
            if n == 1 and expected_dwell == 0:
                # The default may reveal on a graze; report it without turning
                # that tradeoff into a failing gate or changing the idle sample.
                hidden()
                result["default_graze"] = short_edge_check(
                    lab, move, edge, away, region["bar"], start_in, dwell_ms=0, rehide=hidden)
        bench.write_json(destination / "partial.json", result)
    return result


def block_order(n):
    return ("gpui", "native") if n % 2 else ("native", "gpui")


def summary(rows):
    by_role = {}
    for role in sorted({r["role"] for r in rows}):
        rr = [r for r in rows if r["role"] == role]
        summary = {"trials": len(rr), "trial_failures": sum("error" in r for r in rr)}
        summary["first_edge_submit_to_content_ms"] = bench.numeric_summary(
            (r["first_edge"]["capture_end_ns"] - r["first_edge"]["request_ns"]) / 1e6
            for r in rr if "first_edge" in r)
        for phase in ("hidden", "warm_hidden", "visible_idle"):
            for k in ("pss_kib_median_sampled", "rss_kib_median_sampled", "cpu_tree_cores"):
                summary[f"{phase}.{k}"] = bench.numeric_summary(r.get(phase, {}).get(k) for r in rr)
        for k in ("pss_kib", "rss_kib"):
            summary["visible." + k] = bench.numeric_summary(r.get("visible_sample", {}).get(k) for r in rr)
        for lane in ("START", "F10", "toggle"):
            events = [e for r in rr for e in r.get("events", []) if e["lane"] == lane]
            stat = {"attempts": len(events), "misses": sum(bool(e.get("miss")) for e in events)}
            for key, start, end in (("edge_content", "edge_request_ns", "bar"),
                                    ("edge_glyph", "edge_request_ns", "glyph"),
                                    ("action_menu", "action_ns", "menu"),
                                    ("action_glyph", "action_ns", "glyph"),
                                    ("first_key_glyph", "key_ns", "glyph")):
                stat[key + "_ms"] = bench.numeric_summary(
                    (e[end]["capture_end_ns"] - e[start]) / 1e6 for e in events if start in e and end in e)
            if lane == "START":
                stat["click_delivery_to_key_request_ms"] = bench.numeric_summary(
                    (e["key_ns"] - e["click_delivery_ns"]) / 1e6 for e in events
                    if "click_delivery_ns" in e and "key_ns" in e)
                stat["click_delivery_to_glyph_readback_ms"] = bench.numeric_summary(
                    (e["glyph"]["capture_end_ns"] - e["click_delivery_ns"]) / 1e6 for e in events
                    if "click_delivery_ns" in e and "glyph" in e)
                stat["edge_request_to_wayland_present_ms"] = bench.numeric_summary(
                    (e["bar"]["present_ns"] - e["edge_request_ns"]) / 1e6 for e in events
                    if "edge_request_ns" in e and "present_ns" in e.get("bar", {}))
                stat["wayland_enter_to_wayland_present_ms"] = bench.numeric_summary(
                    (e["bar"]["present_ns"] - e["bar"]["wayland_enter_ns"]) / 1e6 for e in events
                    if "wayland_enter_ns" in e.get("bar", {}))
            for k in ("pss_kib_peak_sampled", "rss_kib_peak_sampled", "cpu_tree_cores"):
                stat[k] = bench.numeric_summary(e.get("peak", {}).get(k) for e in events)
            summary[lane] = stat
        by_role[role] = summary
    return by_role


def native_budget(rows, blocks, repeats):
    '''Missing measurements fail the budget instead of being treated as zero.'''
    native = [r for r in rows if r["role"] == "native"]
    def measured_idle(phase):
        values = [r.get(phase, {}).get("pss_kib_median_sampled") for r in native]
        return [v for v in values if isinstance(v, (int, float)) and math.isfinite(v) and v >= 0]
    initial = measured_idle("hidden")
    warmed = measured_idle("warm_hidden")
    starts = [e for row in native for e in row.get("events", []) if e["lane"] == "START"]
    complete = [e for e in starts if not e.get("miss") and "edge_request_ns" in e
                and "capture_end_ns" in e.get("bar", {})]
    presented = [e for e in complete if "present_ns" in e["bar"]]
    # Compare request-to-presentation when actual Wayland evidence is available.
    # A missing callback never improves the number: use the later readback upper bound.
    latency = [(e["bar"].get("present_ns", e["bar"]["capture_end_ns"]) - e["edge_request_ns"]) / 1e6
               for e in complete]
    latency = [ms for ms in latency if math.isfinite(ms) and ms >= 0]
    ranks = bench.numeric_summary(latency)
    expected_edges = blocks * repeats
    return {
        "source": "native whole-tree sampled smaps PSS and edge submission including dwell to Wayland presentation when correlated, otherwise to independently matched readback upper bound",
        "hidden_pss_kib": {"startup_samples": len(initial), "warm_samples": len(warmed), "expected_each": blocks,
                           "startup_worst": max(initial, default=None), "warm_worst": max(warmed, default=None),
                           "limit": 20 * 1024, "pass": len(native) == len(initial) == len(warmed) == blocks
                               and all(v <= 20 * 1024 for v in initial + warmed)},
        "edge_p95_ms": {**ranks, "expected": expected_edges, "limit_exclusive": 100,
                        "with_wayland_presentation": len(presented),
                        "with_readback_only": len(complete) - len(presented),
                        "pass": len(starts) == len(latency) == expected_edges
                            and ranks["p95"] is not None and ranks["p95"] < 100},
    }


def visual_report(out, blocks, min_match, min_coverage, roles=("gpui", "native")):
    ret = []
    for n in range(1, blocks + 1):
        for state, crops in (("hidden", ["bar-all"]), ("bar", ["bar-all"]),
                             ("home", ["launcher-all", "search-field"]),
                             ("search", ["launcher-all", "search-field", "search-results"])):
            try:
                pair = [[read_png(out/f"block-{n:03}"/a/f"pair-{state}-{i}.png") for i in range(3)]
                        for a in roles]
            except (OSError, ValueError) as err:
                ret.extend(dict(block=n, state=state, crop=crop, error=str(err)) for crop in crops)
                continue
            for crop in crops:
                r = dict(block=n, state=state, crop=crop)
                try:
                    r.update(visual_score(*pair, BASE_REGIONS[VISUAL_CROPS[crop]]))
                    r["passes_budget"] = (r["stable_coverage"] >= min_coverage and
                                          r["stable_match"] is not None and r["stable_match"] >= min_match)
                except (OSError, ValueError) as err:
                    r["error"] = str(err)
                ret.append(r)
    return ret


def native_ab_metrics(rows, blocks, repeats, *, key_at_ms=None):
    arms = {}
    for role in NATIVE_AB_ROLES:
        cohort = [r for r in rows if r["role"] == role]
        edges = [e for r in cohort for e in r.get("events", []) if e["lane"] == "START"]
        values = [(e["bar"]["present_ns"]-e["bar"]["wayland_enter_ns"])/1e6
                  for e in edges if not e.get("miss") and "present_ns" in e.get("bar", {})
                  and "wayland_enter_ns" in e["bar"]]
        latency = bench.numeric_summary(values)
        warm = {k: bench.numeric_summary(r.get("warm_hidden", {}).get(k) for r in cohort)
                for k in ("pss_kib_median_sampled","rss_kib_median_sampled","cpu_tree_cores")}
        motion = [r.get("motion", {}).get("quiescence") for r in cohort]
        lane_counts = {lane: sum(e["lane"] == lane and not e.get("miss")
                                 for r in cohort for e in r.get("events", []))
                       for lane in ("START", "F10", "toggle")}
        complete = (len(values) == blocks*repeats and len(cohort) == blocks
                    and all(warm[k]["n"] == blocks for k in warm)
                    and all(v == blocks*repeats for v in lane_counts.values())
                    and all("error" not in r and all(not e.get("miss") for e in r.get("events", []))
                            for r in cohort))
        paced = [((e["key_ns"] - e["click_delivery_ns"]) / 1e6) for e in edges
                 if "click_delivery_ns" in e and "key_ns" in e and key_at_ms is not None
                 and check_click_pacing(e["click_delivery_ns"], e["key_ns"], key_at_ms)]
        if key_at_ms is not None:
            complete &= len(paced) == blocks * repeats
        limit = 20 * 1024
        sizes = [r.get("warm_hidden", {}).get("pss_kib_median_sampled") for r in cohort]
        valid = [v for v in sizes if isinstance(v, (int, float)) and math.isfinite(v) and v >= 0]
        worst = max(valid, default=None)
        within = len(valid) == blocks and worst is not None and worst <= limit
        if role == "native_candidate":
            complete &= (latency["p95"] is not None and latency["p95"] < 50
                         and all(v is True for v in motion) and within)
        arms[role] = {"wayland_enter_to_present_ms": latency, "warm_hidden": warm,
                     "hidden_pss": {"worst_kib": worst, "limit_kib": limit, "pass": within},
                     "actual_start_to_key_request_ms": bench.numeric_summary(paced),
                     "interactive_lane_passes": lane_counts,
                     "quiescence": motion, "pass": complete}
    return {"expected_edges_per_arm": blocks*repeats,
            "latency": "actual Wayland enter and same-cycle monotonic presentation; no readback substitution",
            "pass": all(v["pass"] for v in arms.values()), "arms": arms}



def packaged_entry_smoke(args, cfg):
    """Cold show, launcher-only daemon and reload on the guarded private bus."""
    cli = cfg["launch"][0]
    for mode in ("cold-show", "no-bar", "reload"):
        destination = args.out / mode
        destination.mkdir()
        with open_lab(cli, size=(W, H), fixture="bar-worst", pointer=args.pointer,
                      keyboard=args.keyboard, tray=args.tray, artifacts=destination,
                      defer_daemon=True, output_scale=args.scale,
                      bar={"autohide": True, "seconds": False}) as lab:
            lab.env.update(native_lab_env(lab))
            lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
            # Inspect only this isolated Wayland client's actual layer requests.
            if mode != "reload":
                lab.env["WAYLAND_DEBUG"] = "client"
            terminator = (cli, "quit", "--classic-lab")
            lab.shutdown_argv = terminator
            action = ("show",) if mode == "cold-show" else ("daemon",)
            if mode == "no-bar":
                action += ("--no-bar",)
            lab.spawn("daemon", cli, *action, "--classic-lab")
            lab.wait("native packaged IPC socket", lambda: is_socket(lab.ipc))
            bar = rectangle(BASE_REGIONS["bar"])
            # This 1152×800 fixture fits the panel at 1× logical size in
            # either mode. A launcher-only session has no 40px BAR_HEIGHT
            # inset, so its real panel is 40 logical pixels lower.
            menu_dy = 40 if mode == "no-bar" else 0
            field = rectangle(BASE_REGIONS["field"], y=menu_dy)
            badge = rectangle(BASE_REGIONS["menu-badge"], y=menu_dy)
            result = rectangle(BASE_REGIONS["result"], y=menu_dy)
            trace = lab.directory / "daemon.log"

            def start_visible(rows):
                try:
                    bench_input.paper_plate(rows, scale=args.scale)
                    return True
                except RuntimeError:
                    return False

            if mode == "reload":
                observed(lab, bar, lambda rows: not start_visible(rows))
                config = Path(lab.env["XDG_CONFIG_HOME"]) / "rshell/bar.json"
                state = json.loads(config.read_text())
                for autohide, seconds in ((False, True), (True, False)):
                    state.update(autohide=autohide, seconds=seconds)
                    config.write_text(json.dumps(state))
                    lab.run(cli, "reload", "--classic-lab")
                    expected = f"classic-settings-reload autohide={str(autohide).lower()} seconds={str(seconds).lower()}"
                    lab.wait("native applied live bar settings", lambda: expected in trace.read_text())
                    image = observed(lab, bar, lambda rows: start_visible(rows) != autohide)
                    commit_png(lab, f"reload-autohide-{str(autohide).lower()}", image)
            else:
                if mode == "no-bar":
                    pointer_command(lab.directory / "pointer.pipe", ("abs", str(W//2), str(H-1)))
                    time.sleep(.20)
                    observed(lab, bar, lambda rows: not start_visible(rows))
                    lab.run(cli, "toggle", "--classic-lab")
                observed(lab, badge, paper)
                lab.wait("native packaged menu owns keyboard focus",
                         lambda: "classic-keyboard-focus generation=" in trace.read_text())
                # Prove the first character worked, not just a later full query.
                bench_input.key(lab, text="t")
                lab.wait("native rendered first character",
                         lambda: SEARCH_FRAME.findall(trace.read_text(errors="replace"))[-1:] ==
                         [("false", "true")])
                bench_input.key(lab, text="elegram")
                commit_png(lab, "launcher-first-input", observed(lab, result, green))
                if mode == "no-bar":
                    log = trace.read_text(errors="replace")
                    if '"rshell-bar"' in log or re.search(r"^classic-bar ", log, re.M):
                        raise RuntimeError("launcher-only daemon created a bar layer")
                    lab.capture(lab.directory / "launcher-only-field.png", field)
        bench.write_json(destination/"result.json", {"mode": mode, "pass": True})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("config", "pointer", "keyboard", "tray", "out"):
        parser.add_argument("--"+key, type=lambda s: Path(s).resolve(), required=True)
    parser.add_argument("--extra-apps", type=int, choices=(24, 240), default=24)
    parser.add_argument("--blocks", type=int, default=2, choices=range(1, 21))
    parser.add_argument("--repeats", type=int, default=3, choices=range(1, 17))
    parser.add_argument("--scale", type=float, choices=(1., 1.25), default=1.)
    parser.add_argument("--outputs", type=int, choices=(1, 2), default=1)
    parser.add_argument("--target-output", type=int, choices=(0, 1), default=0)
    parser.add_argument("--idle-s", type=float, default=4.)
    parser.add_argument("--key-at-ms", type=int, choices=(0, 8, 16, 33, 50, 67, 83))
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--reference-only", action="store_true")
    mode.add_argument("--native-ab", action="store_true",
                      help="native control/candidate on one runner, strict present and candidate quiescence")
    parser.add_argument("--packaged-native-ab", action="store_true",
                        help="require both real native package CLIs, quiet search, and 10 s idle")
    parser.add_argument("--enforce-visual", action="store_true")
    parser.add_argument("--default-entry-smoke", action="store_true")
    parser.add_argument("--raster-menu-ab", action="store_true",
                        help="same-ELF, authenticated native lab: candidate releases menu raster only")
    parser.add_argument("--residency-maps", action="store_true",
                        help="collect extra untimed smaps and matching-thread counters in isolated runs")
    parser.add_argument("--default-gate", action="store_true",
                        help="require packaged CLI, actual presentation and quiet search")
    parser.add_argument("--sni-menu", action="store_true", help="actual private SNI right-click and first DBusMenu leaf")
    parser.add_argument("--sni-action", action="store_true", help="untimed actual private SNI NewIcon/Activate/restore")
    parser.add_argument("--min-stable-coverage", type=float, default=.98)
    parser.add_argument("--min-stable-match", type=float, default=1.)
    args = parser.parse_args()
    args.renderer = "software-lavapipe"
    spec = json.loads(args.config.read_text())
    required = (set(NATIVE_AB_ROLES) if args.native_ab else
                {"gpui"} if args.reference_only else {"gpui", "native"})
    if set(spec) != required:
        parser.error(f"exact config arms required: {sorted(required)}")
    if args.target_output >= args.outputs or not 1 <= args.idle_s <= 120:
        parser.error("require an existing output and 1–120 s idle")
    if not all(0 <= v <= 1 for v in (args.min_stable_match, args.min_stable_coverage)):
        parser.error("visual cutoffs must be fractions")
    for profile in spec.values():
        for key in ("launch", "toggle", "quit"):
            exact_argv(profile[key])
        if any(arg.startswith("--live-") for arg in profile["launch"][1:]):
            parser.error("use the guarded headless Classic CI adapter, not a live mode")
        env = profile.get("env", {})
        if any(k != "RSHELL_CLASSIC_LAB_TRACE" or not isinstance(v, str) for k, v in env.items()):
            parser.error("only the optional Classic lab trace flag may be passed by config")
        socket_name = profile.get("ready_socket", "")
        if socket_name and (socket_name in {".", ".."} or Path(socket_name).name != socket_name):
            parser.error("readiness socket must be a basename in the private runtime")
    if args.raster_menu_ab and (
        not args.packaged_native_ab or not args.residency_maps
        or spec.get("native_control") != spec.get("native_candidate")
    ):
        parser.error("menu raster crossover requires identical packaged arms and raw maps")
    if args.packaged_native_ab:
        if not args.native_ab or args.default_gate or args.idle_s < 10:
            parser.error("packaged native crossover requires --native-ab and 10 s idle")
        for arm in spec.values():
            binary = arm["launch"][0]
            if (Path(binary).name != "start-menu"
                    or any(arm[k] != [binary, verb, "--classic-lab"]
                           for k, verb in (("launch", "daemon"), ("toggle", "toggle"), ("quit", "quit")))):
                parser.error("use the same installed start-menu binary on all routes for each arm")
    elif args.default_gate:
        if args.native_ab or args.reference_only or args.idle_s < 10:
            parser.error("default gate requires GPUI/native crossover with at least 10 s idle")
        n = spec["native"]
        binary = n["launch"][0]
        if (Path(binary).name != "start-menu"
                or any(n[k] != [binary, verb, "--classic-lab"]
                       for k, verb in (("launch", "daemon"), ("toggle", "toggle"), ("quit", "quit")))):
            parser.error("test the same packaged start-menu binary on all candidate routes")
    elif any(is_native(role) and profile["launch"][1:] != ["--classic-lab"]
             for role, profile in spec.items()):
        parser.error("native arms require --classic-lab")
    bench.hosted_only()
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.is_file() or not icd.match("lvp_icd*.json"):
        parser.error("set VK_DRIVER_FILES to the exact Lavapipe ICD")
    args.out.mkdir(parents=True, exist_ok=False)
    if args.default_entry_smoke:
        if not args.default_gate:
            parser.error("entry smoke requires the packaged default gate")
        packaged_entry_smoke(args, spec["native"])
        return 0
    hashes = {k: bench.file_digest(p) for k, p in vars(args).items() if isinstance(p, Path) and p.is_file()}
    for role, profile in spec.items():
        for k in ("launch", "toggle", "quit"):
            hashes[f"{role}:{k}"] = bench.file_digest(Path(profile[k][0]))
    bench.write_json(args.out / "metadata.json", dict(
        machine=bench.machine_info(args), hashes=hashes, config=spec, anchors=BASE_REGIONS,
        topology=[args.outputs, args.target_output, args.scale], key_at_ms=args.key_at_ms,
        fixture_catalog_entries=3 + args.extra_apps,
        meaning="real seat, edge FIFO submission includes all dwell, readback upper bound; not actual listener timestamp or scanout",
        memory="dedicated app cgroup sampled PSS/RSS; excludes compositor, observer, input and fixture services",
        stable_coverage=args.min_stable_coverage, stable_match=args.min_stable_match))
    rows = []
    for n in range(1, args.blocks+1):
        if args.native_ab:
            order = NATIVE_AB_ROLES if n % 2 else tuple(reversed(NATIVE_AB_ROLES))
        else:
            order = block_order(n) if not args.reference_only else ("gpui",)
        for role in order:
            print(f"Classic block {n}/{args.blocks}: {role}", flush=True)
            try:
                row = trial(args, role, n, spec[role])
            except (OSError, RuntimeError, subprocess.SubprocessError, ValueError) as err:
                p = args.out / f"block-{n:03}" / role / "partial.json"
                row = json.loads(p.read_text()) if p.is_file() else {"role": role, "block": n}
                row["error"] = str(err)
                print(f"{role}: {err}", flush=True)
            rows.append(row)
            with (args.out/"trials.jsonl").open("a") as out:
                out.write(json.dumps(row, allow_nan=False) + "\n")
    bench.write_json(args.out/"summary.json", summary(rows))
    verdict = []
    budget_failure = False
    if args.native_ab:
        verdict = visual_report(args.out, args.blocks, args.min_stable_match, args.min_stable_coverage,
                                roles=NATIVE_AB_ROLES)
        bench.write_json(args.out/"visual.json", verdict)
        metrics = native_ab_metrics(rows, args.blocks, args.repeats, key_at_ms=args.key_at_ms)
        bench.write_json(args.out/"native-ab.json", metrics)
        # Exercise the actual candidate under the explicit opt-back without
        # including its timing or memory samples in the default ABBA cohorts.
        profile = spec["native_candidate"]
        delayed = dict(profile, expected_edge_dwell_ms=80, short_edge_dwell_ms=80,
                       env={**profile.get("env", {}), "RSHELL_CLASSIC_EDGE_DWELL_MS": "80"})
        try:
            row = trial(argparse.Namespace(**(vars(args) | {"repeats": 1, "idle_s": 1., "sni_action": False})),
                        "native_candidate", args.blocks + 1, delayed)
            delayed_pass = row["short_edge"]["pass"]
        except (OSError, RuntimeError, subprocess.SubprocessError, ValueError) as err:
            row, delayed_pass = {"error": str(err)}, False
        bench.write_json(args.out/"native-dwell-80.json", {
            "explicit_edge_dwell_ms": 80, "pass": delayed_pass, "trial": row})
        packaged_pass = True
        if args.packaged_native_ab:
            package_rows = [r for r in rows if r.get("block", 0) <= args.blocks]
            package_evidence = {
                role: [{"block": r["block"], "cold_hidden": r.get("hidden"),
                        "warm_hidden": r.get("warm_hidden"), "visible_idle": r.get("visible_idle"),
                        "hidden_commits": r.get("hidden_commits"), "quiet_search": r.get("quiet_search"),
                        "sni_menu": r.get("sni_menu")} for r in package_rows if r["role"] == role]
                for role in NATIVE_AB_ROLES}
            packaged_pass = all(
                len(cohort) == args.blocks and all(
                    (r.get("visible_idle") or {}).get("observed_seconds", 0.) >= 10.
                    and r.get("hidden_commits") == 0 and bool(r.get("quiet_search"))
                    and (not args.sni_menu or bool(r.get("sni_menu")))
                    for r in cohort)
                for cohort in package_evidence.values())
            bench.write_json(args.out/"native-packaged-ab.json", {
                "pass": packaged_pass, "arms": package_evidence})
        budget_failure = not (metrics["pass"] and delayed_pass and packaged_pass)
        if budget_failure:
            print("Native immediate or explicit-dwell gate not proved; see native-ab.json and native-dwell-80.json", flush=True)
    elif not args.reference_only:
        verdict = visual_report(args.out, args.blocks, args.min_stable_match, args.min_stable_coverage)
        bench.write_json(args.out/"visual.json", verdict)
        budget = native_budget(rows, args.blocks, args.repeats)
        bench.write_json(args.out/"budget.json", budget)
        budget_failure = not all(budget[key]["pass"] for key in ("hidden_pss_kib", "edge_p95_ms"))
        if args.default_gate:
            nrows = [r for r in rows if r["role"] == "native"]
            starts = [e for r in nrows for e in r.get("events", []) if e["lane"] == "START"]
            genuine = [(e["bar"]["present_ns"] - e["bar"]["wayland_enter_ns"])/1e6
                       for e in starts if "present_ns" in e.get("bar", {})
                       and "wayland_enter_ns" in e["bar"]]
            edge = bench.numeric_summary(genuine)
            gates = dict(default_dwell=all(r.get("edge_policy_ms") == 0 for r in nrows),
                         edge=len(genuine) == args.blocks * args.repeats and edge["p95"] < 50,
                         quiet_search=all("quiet_search" in r and r.get("hidden_commits") == 0 for r in nrows),
                         visible_idle=all(r.get("visible_idle", {}).get("observed_seconds", 0) >= 10 for r in rows),
                         input=all(sum(e["lane"] == lane and not e.get("miss")
                                       for e in r.get("events", [])) == args.repeats
                                   for r in rows for lane in ("START", "F10", "toggle")))
            bench.write_json(args.out/"native-default.json", {
                "pass": all(gates.values()), "gates": gates, "edge_ms": edge,
                "idle_seconds_per_window": args.idle_s,
                "quiet_search": [r.get("quiet_search") for r in nrows],
                "native_hidden_commits": [r.get("hidden_commits") for r in nrows],
                "exact_rgb_gate": all(r.get("passes_budget") is True for r in verdict),
                "summary": summary(rows)})
            budget_failure |= not all(gates.values())
        if budget_failure:
            print("Native hidden PSS or edge p95 budget not proved; see budget.json", flush=True)
    return int(any("error" in r or any("miss" in e for e in r.get("events", [])) for r in rows)
               or budget_failure
               or (args.enforce_visual and any(not r.get("passes_budget") for r in verdict)))


if __name__ == "__main__":
    raise SystemExit(main())
