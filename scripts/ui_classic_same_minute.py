#!/usr/bin/env python3
"""Compare exact native visible-bar RGB on one hosted VM, with the real clock."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import threading
import time

import bench_github as bench
import bench_input
from bench_classic_parity import (BASE_REGIONS, H, W, PRESENTED_EDGE, anchored, native_lab_env, observed, paper, wait_actual_start,
                                  rectangle, rgb_count, visual_score)
from gridlines import decode_png
from ui_lab import is_socket, open_lab, pointer_command

MINUTE_NS = 60 * 10**9
BAR = BASE_REGIONS["bar"]
# The bar-worst fixture marks an omitted window urgent one second after
# each independent client connects. Require the actual orange "+27" glyph
# before timing the settled comparisons. This is a readiness witness, not
# a mask: every pixel of the full bar is still compared for every pair.
URGENT_OVERFLOW = (650, 774, 45, 13)
ACCENT = (255, 107, 26)
VISIBLE = re.compile(r"^classic-bar output=HEADLESS-1 visible=(true|false) ", re.M)
ITEM0 = (117, 194, 181)


def minute_for_capture(now=time.time_ns, sleep=time.sleep):
    # Allow real clock callbacks to update after rollover, and leave enough
    # time for all three concurrent repeat pairs; no fake time or clock masking.
    while True:
        t = now()
        minute, offset = divmod(t, MINUTE_NS)
        if 5 * 10**9 <= offset <= 51 * 10**9:
            return minute
        sleep(((5 * 10**9 - offset) % MINUTE_NS) / 10**9)


def timestamps_in_minute(receipts, minute):
    return all(r["start_epoch_ns"] // MINUTE_NS == minute ==
               r["end_epoch_ns"] // MINUTE_NS and r["start_epoch_ns"] <= r["end_epoch_ns"]
               for r in receipts)


def setup(stack, args, alias, scale, destination):
    def fixture(lab, _):
        lab.env["GRIDLINES_DBUS_MENU_PID"] = str(lab.services["dbus"].pid)

    lab = stack.enter_context(open_lab(
        alias, size=(W, H), fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray, tray_count=8,
        defer_daemon=True, artifacts=destination, prepare_fixture=fixture,
        output_scale=scale, bar={"autohide": True, "seconds": False},
        menu={"scale": 1.0},
    ))
    lab.env.update(native_lab_env(lab))
    lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
    lab.shutdown_argv = (str(alias), "quit", "--classic-lab")
    lab.spawn("daemon", alias, "daemon", "--classic-lab")
    lab.wait("authenticated native IPC", lambda: is_socket(lab.ipc))
    outputs = json.loads(lab.run("swaymsg", "-t", "get_outputs", "-r",
                                capture_output=True, text=True).stdout)
    active = [o for o in outputs if o.get("active")]
    if len(active) != 1 or active[0]["name"] != "HEADLESS-1" or active[0]["scale"] != scale:
        raise RuntimeError(f"unexpected private output at scale {scale}: {active!r}")
    return lab


def verify_visible(lab):
    log = lab.directory / "daemon.log"
    def visible():
        rows = VISIBLE.findall(log.read_text())
        return bool(rows) and rows[-1] == "true"
    lab.wait("real visible Classic bar", visible)
    # Test fixture must actually appear in the rendered full bar, not silently
    # compare two hidden strips or two bars with unloaded SNI.
    observed(lab, rectangle(BAR), lambda rows: rgb_count(rows, ITEM0) >= 24)


def screenshot(lab, role, number, barrier):
    barrier.wait(timeout=8)
    start = time.time_ns()
    png = lab.run("grim", "-o", "HEADLESS-1", "-", capture_output=True).stdout
    end = time.time_ns()
    path = lab.directory / f"bar-full-output-{number}.png"
    path.write_bytes(png)
    return png, {"role": role, "start_epoch_ns": start, "end_epoch_ns": end,
                 "png_sha256": hashlib.sha256(png).hexdigest(), "png": path.name}


def start_proof(lab, alias, scale):
    trace = lab.directory / "daemon.log"
    bar, badge = rectangle(BAR), rectangle(BASE_REGIONS["menu-badge"])
    fifo = lab.directory / "pointer.pipe"
    def move(x, y):
        pointer_command(fifo, ("abs", str(x), str(y)))
    def start_in(rows):
        try:
            bench_input.paper_plate(rows, scale=scale)
            return True
        except RuntimeError:
            return False
    def latest_state():
        return (VISIBLE.findall(trace.read_text()) or [None])[-1]
    def keep(name, frame):
        (lab.directory / (name + ".png")).write_bytes(frame[1])
        return frame[0]
    def click_open(name):
        request = time.monotonic_ns()
        pointer_command(fifo, ("click", "left"))
        delivered = wait_actual_start(trace, request)
        menu = keep(name, observed(lab, badge, paper))
        return {"click_request_ns": request, "click_delivery_ns": delivered, "menu": menu}

    move(25, 20)
    lab.wait("native bar really hidden", lambda: latest_state() == "false")
    hidden = keep("start-hidden-before", observed(lab, bar, lambda rows: not start_in(rows)))
    if latest_state() != "false":
        raise RuntimeError("hidden pixels and Wayland state disagree")
    request = time.monotonic_ns()
    move(W//2, H-1)
    visible = observed(lab, bar, start_in)
    def edge():
        pairs = [(int(e), int(p)) for e,p in PRESENTED_EDGE.findall(trace.read_text())
                 if request <= int(e) <= int(p) <= visible[0]["capture_end_ns"]]
        return pairs[0] if len(pairs) == 1 else None
    enter, presented = lab.wait("new hidden edge has genuine feedback", edge)
    point = bench_input.paper_plate(decode_png(visible[1]), scale=scale)
    move(*point)
    first = click_open("start-hidden-menu")
    lab.run(str(alias), "hide", "--classic-lab")
    keep("start-consecutive-closed", observed(lab, badge, lambda rows: not paper(rows)))
    if latest_state() != "true":
        raise RuntimeError("consecutive START scenario did not retain the visible bar")
    second = click_open("start-consecutive-menu")
    # This arm exercises real consecutive opens without an edge movement.
    # Do not publish it as another latency sample.
    lab.run(str(alias), "hide", "--classic-lab")
    return {"hidden": {"hidden_frame": hidden, "pointer_request_ns": request,
                       "enter_ns": enter, "present_ns": presented,
                       "edge_to_present_ms": (presented-enter)/1e6, **first},
            "consecutive": {"visible_before_second_click": True, **second},
            "hidden_n": 1}


def run(args, scale, destination):
    with ExitStack() as stack, ThreadPoolExecutor(max_workers=2) as pool:
        labs = {role: setup(stack, args, alias, scale, destination / role)
                for role, alias in (("baseline", args.baseline), ("candidate", args.candidate))}
        if len({lab.env["XDG_RUNTIME_DIR"] for lab in labs.values()}) != 2:
            raise RuntimeError("comparison arms share a runtime")
        for lab in labs.values():
            pointer_command(lab.directory / "pointer.pipe", ("abs", str(W//2), str(H-1)))
        for lab in labs.values():
            verify_visible(lab)
        ready = {}
        for role, lab in labs.items():
            def painted_urgent_fixture():
                # At 125%, grim -g samples a raster for its geometry (which
                # can change an exact RGB witness). Use the same physical
                # full-output capture as the real comparison, and map only
                # the logical witness coordinates without resampling any pixel.
                first = time.time_ns()
                png = lab.run("grim", "-o", "HEADLESS-1", "-", capture_output=True).stdout
                last = time.time_ns()
                pixels = rgb_count(anchored(decode_png(png), URGENT_OVERFLOW), ACCENT)
                if pixels >= 8:
                    path = lab.directory / "fixture-urgent-overflow-ready.png"
                    path.write_bytes(png)
                    return {"start_epoch_ns": first, "end_epoch_ns": last,
                            "accent_pixels": pixels, "region": URGENT_OVERFLOW,
                            "png_sha256": hashlib.sha256(png).hexdigest()}
                return None
            ready[role] = lab.wait("presented orange urgent overflow glyph", painted_urgent_fixture)
        # Let any reveal animation finish; this is a settled visual test.
        time.sleep(.2)
        for attempt in range(2):
            minute = minute_for_capture()
            ended = []
            captured = {role: [] for role in labs}
            for repeat in range(3):
                barrier = threading.Barrier(2)
                pending = {role: pool.submit(screenshot, lab, role, f"{attempt}-{repeat}", barrier)
                           for role, lab in labs.items()}
                for role, future in pending.items():
                    png, receipt = future.result()
                    captured[role].append(png)
                    ended.append(receipt)
                time.sleep(.25)
            bench.write_json(destination / f"capture-receipts-{attempt}.json",
                             {"expected_epoch_minute": minute, "receipts": ended})
            if timestamps_in_minute(ended, minute):
                break
        else:
            raise RuntimeError("capture receipts do not prove a single epoch minute")
        base, cand = ([decode_png(png) for png in captured[role]]
                      for role in ("baseline", "candidate"))
        scores = [visual_score([a], [b], BAR) for a, b in zip(base, cand)]
        consensus = visual_score(base, cand, BAR)
        # Repeated-frame scoring normally excludes unstable coordinates. This
        # gate additionally requires all of them stable and every pair exact.
        exact = all(not (d["unstable_pixels"] or d["different_pixels"]) for d in [consensus, *scores])
        for lab in labs.values():
            verify_visible(lab)
        bench.write_json(destination / "result.json", {
            "scale": scale, "epoch_minute": minute,
            "utc_minute": datetime.fromtimestamp(minute * 60, timezone.utc).isoformat(),
            "visual_only": True, "clock": "real wall clock",
            "logical_full_bar_crop": BAR, "exact_rgb": exact, "receipts": ended,
            "fixture_urgent_overflow_ready": ready,
            "consensus": consensus, "same_minute_pairs": scores,
        })
        if args.start_proof:
            for role, lab in labs.items():
                alias = args.baseline if role == "baseline" else args.candidate
                proof = start_proof(lab, alias, scale)
                (destination / role).mkdir(exist_ok=True)
                bench.write_json(destination / role / "start-proof.json", proof)
        if not exact:
            raise RuntimeError("strict same-minute bar mismatch; see result.json and raw PNGs")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "candidate", "pointer", "keyboard", "tray", "out"):
        parser.add_argument("--"+name, type=Path, required=True)
    parser.add_argument("--start-proof", action="store_true")
    args = parser.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True, exist_ok=True)
    aliases = {}
    for role in ("baseline", "candidate"):
        alias = getattr(args, role).absolute()  # do not change argv[0] using resolve()
        setattr(args, role, alias)
        with alias.open("rb") as f:
            aliases[role] = {"alias": str(alias), "resolved_path": str(alias.resolve()),
                             "sha256": hashlib.file_digest(f, "sha256").hexdigest()}
    if args.baseline.samefile(args.candidate):
        parser.error("baseline and candidate resolve to the same executable")
    bench.write_json(args.out/"aliases.json", aliases)
    ok = True
    for scale in (1., 1.25):
        path = args.out / str(scale)
        path.mkdir()
        try:
            run(args, scale, path)
        except Exception as exc:
            ok = False
            bench.write_json(path/"failure.json", {"error": str(exc)})
            print(f"{scale}: {exc}", flush=True)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
