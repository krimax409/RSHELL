#!/usr/bin/env python3
"""Real Wayland GPUI/native Classic crossover. Run only on a GitHub-hosted VM."""
import argparse
import json
import os
from pathlib import Path
import math
import shlex
import socket
import struct
import subprocess
import time

import bench_github as bench
import bench_input
import bench_proc
from gridlines import decode_png, read_png
from ui_lab import is_socket, open_lab, pointer_command

W, H = bench.SIZE
PAPER = (236, 235, 230)
GREEN = (8, 245, 130)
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


def hotkey(lab, argv):
    path = lab.directory / "classic-f10"
    path.write_text("#!/bin/sh\nexec " + shlex.join(argv) + "\n")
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


def trial(args, arm, n, cfg):
    destination = args.out / f"block-{n:03}" / arm
    destination.mkdir(parents=True)
    result = {"role": arm, "block": n, "events": []}
    def outputs_fixture(lab, fixture):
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
        keyboard=args.keyboard, tray=args.tray, tray_count=8, extra_apps=24,
        defer_daemon=True, artifacts=destination, prepare_fixture=outputs_fixture,
        output_scale=args.scale, second_output=args.outputs == 2,
        bar={"autohide": True, "seconds": False}, menu={"scale": 1.0},
    ) as lab:
        bench.configure_gpu_policy(lab.env, "default")
        lab.env.pop("START_MENU_DEBUG", None)
        lab.env.update(cfg.get("env", {}))
        if arm == "native":
            lab.env.update(native_lab_env(lab))
        # Explicit test adapter expands only paths inside the active lab.
        exe, _, start_marks = bench.gated_launch(lab, group, membership, command=expand(cfg["launch"], lab))
        if "ready_socket" in cfg:
            lab.wait("native lab socket", lambda: is_socket(lab.directory / "r" / cfg["ready_socket"]))
        else:
            lab.wait("ordinary CLI socket", lambda: is_socket(lab.ipc))
        lab.shutdown_argv = expand(cfg["quit"], lab)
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

        def start_in(rows):
            try:
                bench_input.paper_plate(rows, scale=args.scale)
                return True
            except RuntimeError:
                return False

        def hidden():
            move(*away)
            observed(lab, region["menu-badge"], lambda p: not paper(p))
            observed(lab, region["bar"], lambda p: not start_in(p))

        hidden()
        state_artifacts(lab, "hidden", whole)
        a = bench_proc.sample(group, exe.pid)
        time.sleep(args.idle_s)
        b = bench_proc.sample(group, exe.pid)
        result["hidden"] = bench.phase_metrics(a, b, [a, b])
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
        result["visible_sample"] = bench_proc.sample(group, exe.pid)
        move(*click_at)
        pointer_command(pointer, ("click", "left"))
        observed(lab, region["menu-badge"], paper)
        state_artifacts(lab, "home", whole)
        first_glyph, full_query = calibration(lab, region["field"])
        bench_input.key(lab, text="telegram")
        observed(lab, region["field"], full_query)
        observed(lab, region["result"], green)
        state_artifacts(lab, "search", whole)
        bench_input.key(lab, keys=["Escape", "Escape"])
        hidden()

        for i in range(args.repeats):
            for lane in (("START", "F10", "toggle") if i % 2 == 0 else ("toggle", "F10", "START")):
                ev = {"repeat": i, "lane": lane}
                result["events"].append(ev)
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
                    elif lane == "F10":
                        bench_input.key(lab, keys=["F10"])
                    else:
                        lab.run(*expand(cfg["toggle"], lab))
                    if args.key_at_ms is None:
                        data = observed(lab, region["menu-badge"], paper)
                        ev["menu"] = data[0]; frames.append(data[1])
                    else:
                        ns = ev["action_ns"] + args.key_at_ms * 1_000_000 - bench.monotonic()
                        if ns > 0:
                            time.sleep(ns/1e9)
                    ev["key_ns"] = bench.monotonic()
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
        if args.sni_action:
            move(*edge)
            observed(lab, region["bar"], start_in)
            result["sni"] = tray_action(lab, pointer, move, x, y, args.scale, region["bar"])
            hidden()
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
        for k in ("pss_kib_median_sampled", "rss_kib_median_sampled", "cpu_tree_cores"):
            summary["hidden." + k] = bench.numeric_summary(r.get("hidden", {}).get(k) for r in rr)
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
            for k in ("pss_kib_peak_sampled", "rss_kib_peak_sampled", "cpu_tree_cores"):
                stat[k] = bench.numeric_summary(e.get("peak", {}).get(k) for e in events)
            summary[lane] = stat
        by_role[role] = summary
    return by_role


def native_budget(rows, blocks, repeats):
    '''Missing measurements fail the budget instead of being treated as zero.'''
    native = [r for r in rows if r["role"] == "native"]
    idle = [r.get("hidden", {}).get("pss_kib_median_sampled") for r in native]
    measured_idle = [v for v in idle if isinstance(v, (int, float)) and math.isfinite(v) and v >= 0]
    starts = [e for row in native for e in row.get("events", []) if e["lane"] == "START"]
    latency = [(e["bar"]["capture_end_ns"] - e["edge_request_ns"]) / 1e6 for e in starts
               if not e.get("miss") and "edge_request_ns" in e and "capture_end_ns" in e.get("bar", {})]
    latency = [ms for ms in latency if math.isfinite(ms) and ms >= 0]
    ranks = bench.numeric_summary(latency)
    expected_edges = blocks * repeats
    return {
        "source": "native whole-tree sampled smaps PSS and edge submission to first Classic frame readback (upper bound, includes dwell)",
        "hidden_pss_kib": {"samples": len(measured_idle), "expected": blocks,
                           "worst": max(measured_idle, default=None), "limit": 20 * 1024,
                           "pass": len(native) == len(measured_idle) == blocks
                               and all(v <= 20 * 1024 for v in measured_idle)},
        "edge_p95_ms": {**ranks, "expected": expected_edges, "limit_exclusive": 100,
                        "pass": len(starts) == len(latency) == expected_edges
                            and ranks["p95"] is not None and ranks["p95"] < 100},
    }


def visual_report(out, blocks, min_match, min_coverage):
    ret = []
    for n in range(1, blocks + 1):
        for state, crops in (("hidden", ["bar-all"]), ("bar", ["bar-all"]),
                             ("home", ["launcher-all", "search-field"]),
                             ("search", ["launcher-all", "search-field", "search-results"])):
            for crop in crops:
                r = dict(block=n, state=state, crop=crop)
                try:
                    pair = [[read_png(out/f"block-{n:03}"/a/f"pair-{state}-{i}.png") for i in range(3)]
                            for a in ("gpui", "native")]
                    r.update(visual_score(*pair, BASE_REGIONS[VISUAL_CROPS[crop]]))
                    r["passes_budget"] = (r["stable_coverage"] >= min_coverage and
                                          r["stable_match"] is not None and r["stable_match"] >= min_match)
                except (OSError, ValueError) as err:
                    r["error"] = str(err)
                ret.append(r)
    return ret


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("config", "pointer", "keyboard", "tray", "out"):
        parser.add_argument("--"+key, type=lambda s: Path(s).resolve(), required=True)
    parser.add_argument("--blocks", type=int, default=2, choices=range(1, 21))
    parser.add_argument("--repeats", type=int, default=3, choices=range(1, 17))
    parser.add_argument("--scale", type=float, choices=(1., 1.25), default=1.)
    parser.add_argument("--outputs", type=int, choices=(1, 2), default=1)
    parser.add_argument("--target-output", type=int, choices=(0, 1), default=0)
    parser.add_argument("--idle-s", type=float, default=4.)
    parser.add_argument("--key-at-ms", type=int, choices=(0, 8, 16, 33, 50, 67, 83))
    parser.add_argument("--reference-only", action="store_true")
    parser.add_argument("--enforce-visual", action="store_true")
    parser.add_argument("--sni-action", action="store_true", help="untimed actual private SNI NewIcon/Activate/restore")
    parser.add_argument("--min-stable-coverage", type=float, default=.98)
    parser.add_argument("--min-stable-match", type=float, default=1.)
    args = parser.parse_args()
    args.renderer = "software-lavapipe"
    spec = json.loads(args.config.read_text())
    required = {"gpui"} if args.reference_only else {"gpui", "native"}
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
    if "native" in spec and spec["native"]["launch"][1:] != ["--classic-lab"]:
        parser.error("native arm must use exactly --classic-lab")
    bench.hosted_only()
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.is_file() or not icd.match("lvp_icd*.json"):
        parser.error("set VK_DRIVER_FILES to the exact Lavapipe ICD")
    args.out.mkdir(parents=True, exist_ok=False)
    hashes = {k: bench.file_digest(p) for k, p in vars(args).items() if isinstance(p, Path) and p.is_file()}
    for role, profile in spec.items():
        for k in ("launch", "toggle", "quit"):
            hashes[f"{role}:{k}"] = bench.file_digest(Path(profile[k][0]))
    bench.write_json(args.out / "metadata.json", dict(
        machine=bench.machine_info(args), hashes=hashes, config=spec, anchors=BASE_REGIONS,
        topology=[args.outputs, args.target_output, args.scale], key_at_ms=args.key_at_ms,
        meaning="real seat, edge FIFO submission includes all dwell, readback upper bound; not actual listener timestamp or scanout",
        memory="dedicated app cgroup sampled PSS/RSS; excludes compositor, observer, input and fixture services",
        stable_coverage=args.min_stable_coverage, stable_match=args.min_stable_match))
    rows = []
    for n in range(1, args.blocks+1):
        for role in block_order(n) if not args.reference_only else ("gpui",):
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
    if not args.reference_only:
        verdict = visual_report(args.out, args.blocks, args.min_stable_match, args.min_stable_coverage)
        bench.write_json(args.out/"visual.json", verdict)
        budget = native_budget(rows, args.blocks, args.repeats)
        bench.write_json(args.out/"budget.json", budget)
        budget_failure = not all(budget[key]["pass"] for key in ("hidden_pss_kib", "edge_p95_ms"))
        if budget_failure:
            print("Native hidden PSS or edge p95 budget not proved; see budget.json", flush=True)
    return int(any("error" in r or any("miss" in e for e in r.get("events", [])) for r in rows)
               or budget_failure
               or (args.enforce_visual and any(not r.get("passes_budget") for r in verdict)))


if __name__ == "__main__":
    raise SystemExit(main())
