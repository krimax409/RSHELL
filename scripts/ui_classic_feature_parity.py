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
import bench_maps
import bench_proc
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
        # The peer never grabs the keyboard: this direct edit must arrive as Other.
        previous = peer.read_text().count("text-change-cause=1")
        bench_input.key(lab, text="x")
        lab.wait("IME sees external hardware text edit",
                 lambda: peer.read_text().count("text-change-cause=1") > previous)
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
    return {"preedit": True, "unicode": True, "delete_bytes": 2, "focus_loss": True, "fallback": True, "external_cause": True}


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
    bell = rectangle((int(float(x)), H-40, int(float(w)), 40))
    provider = lab.directory / "notification-noctalia.log"
    calls = lambda op: provider.read_text().count(op) if provider.exists() else 0
    badge = lambda pixels: rgb_count(pixels, (255, 107, 26)) >= 40
    observed(lab, bell, lambda pixels: not badge(pixels))
    for count in (1, 2):
        event("open")
        row("off", count)
    commit_png(lab, "notifications-unread-two", observed(lab, bell, badge))
    move(*pos)
    state_path.write_text(json.dumps({"dnd": False, "open_error": True}))
    opens = calls("panel-toggle control-center notifications")
    pointer_command(pointer, ("click", "left"))
    lab.wait("failing notification open reached actual provider process",
             lambda: calls("panel-toggle control-center notifications") == opens + 1)
    row("off", 2)
    state_path.write_text(json.dumps({"dnd": False}))
    pointer_command(pointer, ("click", "left"))
    row("off", 0)
    commit_png(lab, "notifications-marked-read", observed(lab, bell, lambda pixels: not badge(pixels)))
    pointer_command(pointer, ("click", "right"))
    row("on", 0)
    queries = calls("notification-dnd-status")
    # The fixture reads DND before recording the query. Wait for this
    # single notification to be processed under confirmed DND, rather
    # than racing a second layer event with the provider error below.
    event("open")
    lab.wait("visible DND resynchronized from the provider", lambda: calls("notification-dnd-status") > queries)
    row("on", 0)
    state_path.write_text(json.dumps({"dnd": True, "query_error": True, "toggle_error": True}))
    pointer_command(pointer, ("click", "right"))
    row("unknown", 0)
    return {"unread_increment": True, "failed_open_preserves_count": True,
            "successful_open_clears": True, "dnd_toggle_and_suppression": True, "backend_error": True}


def preview(lab, group, daemon, source, move, *, scale, one_shot=False, profile_threads=False):
    log = lab.directory / "daemon.log"
    pattern = re.compile(rf"classic-preview-target x={COORD} y={COORD} w={COORD} h={COORD}")
    coords = lab.wait("real preview target on visible bar", lambda: pattern.search(log.read_text()))
    x, y, w, h = map(float, coords.groups())
    pos = (int(x + w/2), H - 40 + int(y + h/2))
    region = rectangle((0, 455, W, H - 495))
    bar_region = rectangle(BASE_REGIONS["bar"])
    def bar_pixels(rows):
        try:
            bench_input.paper_plate(rows, scale=scale)
            return True
        except RuntimeError:
            return False
    def hover_after_edge():
        # The previous action can close the preview while the pointer is over
        # the card. Do not send input 20 px above a hidden 2 px edge.
        move(W-4, H-1)
        observed(lab, bar_region, bar_pixels)
        move(*pos)
    def colors(rows, color):
        return rgb_count(rows, color) >= 80
    before = pulse_sample(group, daemon)
    if "classic-preview-start" in log.read_text():
        raise RuntimeError("preview captured before hovering the task")
    # Genuine input over the task, then a different part of the same bar. All
    # deadlines must expire without even starting capture on this short pass.
    move(*pos)
    time.sleep(.10)
    move(W-4, H-20)
    time.sleep(.45)
    if "classic-preview-start" in log.read_text():
        raise RuntimeError("short task hover started capture before the 400 ms dwell")
    started = time.monotonic_ns()
    move(*pos)
    first = observed(lab, region, lambda rows: colors(rows, A))
    commit_png(lab, "preview-color-a", first)
    ident, control = source["window"]
    static_live = None
    if "damage-on-change" not in (lab.directory / "preview-target.log").read_text():
        raise RuntimeError("preview test source must support a genuinely still Wayland surface")
    if not one_shot:
        # No client-side corner animation: wait beyond the former deadline.
        receipts = log.read_text().count("classic-preview-frame")
        static_live = pulse_sample(group, daemon, seconds=.85)
        if not colors(bench.frame_at(lab, region)[2], A):
            raise RuntimeError("live preview disappeared while the source was unchanged")
        if log.read_text().count("classic-preview-frame") != receipts:
            raise RuntimeError("live preview repainted an unchanged thumbnail")
    control.write_text("B\n")
    if one_shot:
        read = log.read_text()
        if read.count("classic-preview-frame") != 1 or "classic-preview-start live=false" not in read:
            raise RuntimeError("never mode should capture exactly one frame")
        for _ in range(5):
            time.sleep(.15)
            if not colors(bench.frame_at(lab, region)[2], A):
                raise RuntimeError("one-shot preview updated or disappeared on source damage")
        if log.read_text().count("classic-preview-frame") != 1:
            raise RuntimeError("one-shot preview captured another frame after source damage")
        move(W-4, H-20)
        observed(lab, region, lambda rows: not colors(rows, A) and not colors(rows, B))
        return {"snapshot": True, "short_hover_no_capture": True, "no_recapture": True,
                "first_color_ms": (first[0]["capture_end_ns"]-started)/1e6}
    second = observed(lab, region, lambda rows: colors(rows, B))
    commit_png(lab, "preview-color-b", second)
    placement = re.compile(r"classic-preview-placement x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)")
    px, py, pw, ph = map(int, placement.findall(log.read_text())[-1])
    # The compositor's configured popup gives a precise crop well inside the
    # image, not the title, letterbox, original source, or surrounding desktop.
    spot = rectangle((px + pw//2 - 16, H-40 + py + 26 + (ph-26)//2 - 16, 32, 32))
    def solid(rows, color):
        return rgb_count(rows, color) >= .9 * sum(map(len, rows))
    paced = []
    for tag, color in (("A", A), ("B", B), ("A", A), ("B", B)):
        t = bench.monotonic()
        control.write_text(tag + "\n")
        frame = observed(lab, spot, lambda pixels: solid(pixels, color))
        paced.append({"color": tag, "source_request_ns": t, **frame[0]})
    done = threading.Event()
    changes = []
    def animate():
        # Avoid locking an alternating source to observer readback or a 60 Hz
        # compositor cadence: intervals retain ~20 updates/s but vary phase.
        jitter = (.041, .058, .047, .067, .038, .054, .049)
        while not done.wait(jitter[len(changes) % len(jitter)]):
            color = "A" if len(changes) % 2 == 0 else "B"
            tmp = control.with_suffix(".tmp")
            tmp.write_text(color + "\n")
            tmp.replace(control)
            changes.append(time.monotonic_ns())
    driver = threading.Thread(target=animate)
    sampler = bench.Samples(group, daemon.pid, "software")
    frame_colors = []
    a = sampler.sample()
    thread_start = bench_maps.thread_activity(group) if profile_threads else None
    sampler.thread.start()
    driver.start()
    try:
        until = time.monotonic() + 3
        while time.monotonic() < until:
            _, timestamp, pixels = bench.frame_at(lab, spot)
            for color in (A, B):
                if solid(pixels, color) and (not frame_colors or frame_colors[-1][1] != color):
                    frame_colors.append((timestamp, color))
    finally:
        done.set()
        driver.join()
        thread_end = bench_maps.thread_activity(group) if profile_threads else None
        b = sampler.sample()
        sampler.close()
    active = bench.phase_metrics(a, b, sampler.raw)
    if thread_start is not None and thread_end is not None:
        active["thread_cpu_profile"] = bench_maps.thread_activity_delta(thread_start, thread_end)
        active["thread_cpu_profile"]["clock_ticks_per_second"] = bench_proc._HZ
    bench.write_json(lab.directory / "preview-stress.log", {
        "region": spot, "phase": active, "static_live": static_live,
        "first_color_ms": (first[0]["capture_end_ns"]-started)/1e6,
        "source_update_ns": changes, "rendered_color_observations": frame_colors, "paced_proof": paced,
    })
    if len(changes) < 15 or len(frame_colors) < 4:
        raise RuntimeError(f"not enough observed changes during stress: source={len(changes)}, pixels={len(frame_colors)}")
    if not (node := target_node(lab)) or not node.get("focused"):
        raise RuntimeError("hover preview stole Wayland keyboard focus from the source")
    move(W-4, H-20)
    lab.wait("capture stopped on pointer departure", lambda: "classic-preview-stop" in log.read_text())
    observed(lab, region, lambda rows: not colors(rows, A) and not colors(rows, B))
    receipts = log.read_text().count("classic-preview-frame")
    after = pulse_sample(group, daemon)
    if log.read_text().count("classic-preview-frame") != receipts:
        raise RuntimeError("new preview frame after settled cancellation")
    # Use the actual xdg_popup placement and real pointer events, not direct
    # dispatch to either application action. Wayland draws the card while the
    # private Hypr request peer records action and target without touching host windows.
    def observe_card(mark):
        try:
            return observed(lab, region, lambda rows: colors(rows, A) or colors(rows, B))
        except TimeoutError as err:
            lab.capture(lab.directory / f"preview-missing-{mark}.png", region)
            raise RuntimeError(f"preview missing at {mark}: {err}") from err
    def click_card(kind):
        hypr_log = lab.directory / "hypr.log"
        command = f'dispatch hl.dsp.{kind}({{window = "address:0xcafe"}})'
        count = hypr_log.read_text().count(command)
        hover_after_edge()
        shown = observe_card(f"before-{kind}")
        commit_png(lab, f"preview-card-{kind}", shown)
        placements = re.findall(r"classic-preview-placement x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)", log.read_text())
        if not placements:
            raise RuntimeError("preview did not get xdg_popup placement")
        px, py, w, h = map(int, placements[-1])
        pt = (px+w-15, H-40+py+12) if kind == "window.close" else (px+w//2, H-40+py+h//2)
        move(*pt)
        # The card must remain visible as the pointer crosses from its bar icon.
        observe_card(f"pointer-on-{kind}")
        pointer_command(lab.directory / "pointer.pipe", ("click", "left"))
        lab.wait(f"preview native pointer {kind} delivered to the verified task",
                 lambda: hypr_log.read_text().count(command) == count + 1)
        observed(lab, region, lambda rows: not colors(rows, A) and not colors(rows, B))
    click_card("focus")
    click_card("window.close")
    # Destroy the real target while still hovering, without changing its task
    # metadata or moving the pointer. The last thumbnail must disappear.
    hover_after_edge()
    observe_card("before-source-loss")
    control.write_text("quit\n")
    target = lab.services.pop("preview-target")
    if target.wait(timeout=4) != 0:
        raise RuntimeError("test source did not close normally")
    lab.wait("native notices its vanished capture target",
             lambda: "classic-preview-unavailable:" in log.read_text(), timeout=6)
    observed(lab, region, lambda rows: not colors(rows, A) and not colors(rows, B))
    move(10, 10)
    def hidden():
        states = re.findall(r"^classic-bar output=HEADLESS-1 visible=(true|false) ", log.read_text(), re.M)
        return bool(states) and states[-1] == "false"
    lab.wait("native bar fully hidden after its preview", hidden)
    hidden_after = pulse_sample(group, daemon)
    return {"identifier": ident, "source_rect": source["rect"], "target_loss": True,
            "card_focus_and_close_request": True, "short_hover_no_capture": True, "first_color_ms": (first[0]["capture_end_ns"]-started)/1e6,
            "source_update_ns": changes, "rendered_color_observations": frame_colors,
            "paced_proof": paced, "readback_region": spot,
            "before": before, "static_live": static_live, "active": active, "after": after, "hidden_after": hidden_after}


def damage_union(rects, width, height, count):
    """Report successfully covered pixels, not sum of overlapping rectangles."""
    if len(rects) != count or not rects:
        return None
    if any(w <= 0 or h <= 0 or x < 0 or y < 0 or x+w > width or y+h > height
           for x,y,w,h in rects):
        return None
    xs = sorted({v for x,_,w,_ in rects for v in (x,x+w)})
    area = 0
    for a,b in zip(xs,xs[1:]):
        ys = sorted((y,y+h) for x,y,w,h in rects if x <= a and x+w >= b)
        bottom = 0
        for start,end in ys:
            area += (b-a)*max(0,end-max(bottom,start))
            bottom = max(bottom,end)
    return area


def preview_damage(lab, group, daemon, source, move):
    """Observe actual preview pixels and retain raw compositor damage receipts."""
    log = lab.directory / "daemon.log"
    source_log = lab.directory / "preview-target.log"
    target = re.compile(rf"classic-preview-target x={COORD} y={COORD} w={COORD} h={COORD}")
    damage = re.compile(r"classic-preview-damage width=(\d+) height=(\d+) transform=(-?\d+)"
                        r" requested_full=(true|false) full_rect=(true|false) count=(\d+) rects=(\[.*\])")
    hits = lab.wait("preview target", lambda: target.search(log.read_text()))
    x, y, w, h = map(float, hits.groups())
    move(int(x + w/2), H - 40 + int(y + h/2))
    layout = re.compile(r"^classic-preview-placement x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)$", re.M)
    placed = lab.wait("authenticated preview card Wayland placement", lambda: layout.search(log.read_text()))
    px, py, pw, ph = map(int, placed.groups())
    assert source["rect"] == [960,360] and pw >= 200 and ph >= 100
    # Crop only the image-bearing card body, not the compositor desktop or source.
    crop = rectangle((px+8, H-40+py+32, pw-16, ph-40))
    first = observed(lab, crop, lambda rows: rgb_count(rows, A) >= 500)
    commit_png(lab, "damage-initial", first)
    _, control = source["window"]
    events = []
    for n, (command, color) in enumerate(
        [("16", (255, 215, 0)), ("64", (59, 255, 45)), ("128", (96, 95, 255)),
         ("split", (255, 120, 0))], 1
    ):
        before = len(damage.findall(log.read_text()))
        control.write_text(command + "\n")
        lab.wait("real fixture surface commit",
                 lambda: f"partial commit {n} rects=" in source_log.read_text())
        def observed_change(rows):
            old, new = rgb_count(rows, A), rgb_count(rows, color)
            if old < 500 or new < 8:
                return False
            if command != "split":
                return True
            mid = len(rows[0]) // 2
            return rgb_count([r[:mid] for r in rows], color) >= 8 and rgb_count([r[mid:] for r in rows], color) >= 8
        image = observed(lab, crop, observed_change)
        commit_png(lab, f"damage-{command}", image)
        fresh = damage.findall(log.read_text())[before:]
        if not fresh:
            raise RuntimeError(f"no compositor damage receipt for {command}")
        for w, h, transform, requested_full, full_rect, count, rects in fresh:
            w,h,count,rects = int(w),int(h),int(count),json.loads(rects)
            area = damage_union(rects,w,h,count)
            events.append(dict(step=command, width=w, height=h, transform=int(transform),
                               requested_full=requested_full == "true", full_rect=full_rect == "true",
                               count=count, rects=rects, union_area_pixels=area,
                               coverage_fraction=(area/(w*h) if area is not None and w*h else None)))
    initial = damage.findall(log.read_text())
    if not initial:
        raise RuntimeError("initial full-frame damage receipt missing")
    w,h,transform,requested_full,_,count,rects = initial[0]
    w,h = int(w),int(h)
    assert requested_full == "true" and damage_union(json.loads(rects),w,h,int(count)) == w*h
    # The crop is centred well inside the source's 64px patch at either
    # scale; full body screenshots additionally support exact cohort comparison.
    spot = rectangle((px + pw//2 - 4, H-40 + py + 26 + (ph-26)//2 - 4, 8, 8))
    palette = {"S0": (17, 222, 164), "S1": (247, 51, 92)}
    def solid(rows, color):
        return rgb_count(rows, color) >= .9 * sum(map(len, rows))

    paced = []
    for n, tag in enumerate(["S0", "S1"] * 3):
        pending = control.with_suffix(".tmp")
        pending.write_text(tag + "\n")
        t = bench.monotonic()
        pending.replace(control)
        frame = observed(lab, spot, lambda pixels: solid(pixels, palette[tag]))
        proof = f"damage-stress-paced-{n}-{tag}"
        commit_png(lab, proof, observed(lab, crop, lambda rows: rgb_count(rows, palette[tag]) >= 40))
        paced.append({"color": tag, "source_request_ns": t, "proof": proof, **frame[0]})

    done = threading.Event()
    changes, readbacks = [], []
    def animate():
        jitter = (.041, .058, .047, .067, .038, .054, .049)
        while not done.wait(jitter[len(changes) % len(jitter)]):
            tag = "S0" if len(changes) % 2 == 0 else "S1"
            tmp = control.with_suffix(".tmp")
            tmp.write_text(tag + "\n")
            tmp.replace(control)
            changes.append((time.monotonic_ns(), tag))

    # Capture thread exists after six successful reads. Keep the same process
    # group and stopwatch definitions as the unchanged full-source lane.
    driver = threading.Thread(target=animate)
    sampler = bench.Samples(group, daemon.pid, "software")
    a = sampler.sample()
    ta = bench_maps.thread_activity(group)
    first_trace = len(damage.findall(log.read_text()))
    first_commit = source_log.read_text().count("partial commit 5 ") + source_log.read_text().count("partial commit 6 ")
    sampler.thread.start()
    driver.start()
    try:
        until = time.monotonic() + 3
        while time.monotonic() < until:
            _, timestamp, pixels = bench.frame_at(lab, spot)
            for tag, color in palette.items():
                if solid(pixels, color) and (not readbacks or readbacks[-1][1] != tag):
                    readbacks.append((timestamp, tag))
    finally:
        done.set()
        driver.join()
        tb = bench_maps.thread_activity(group)
        b = sampler.sample()
        sampler.close()
    active = bench.phase_metrics(a, b, sampler.raw)
    active["thread_cpu_profile"] = bench_maps.thread_activity_delta(ta, tb)
    source_text = source_log.read_text()
    commits = source_text.count("partial commit 5 ") + source_text.count("partial commit 6 ") - first_commit
    pending = damage.findall(log.read_text())[first_trace:]
    if len(changes) < 40 or commits < 25 or len(readbacks) < 5 or not pending:
        raise RuntimeError(f"too few real stress observations: writes={len(changes)}, commits={commits}, colors={len(readbacks)}, damage={len(pending)}")
    if len({tag for _, tag in readbacks}) != 2:
        raise RuntimeError("both 64px stress states were not presented")

    move(10, 10)
    lab.wait("native bar fully hidden after damage stress", lambda: re.findall(
        r"^classic-bar output=HEADLESS-1 visible=(true|false) ", log.read_text(), re.M)[-1:] == ["false"])
    lab.wait("live capture stopped after stress", lambda: "classic-preview-stop" in log.read_text())
    hidden_after = pulse_sample(group, daemon)
    resize_modes = re.findall(r"^classic-preview-resize mode=(full|partial|fallback)$", log.read_text(), re.M)
    stress = dict(active=active, hidden_after=hidden_after, source_update_ns=changes,
                  source_commits=commits, rendered_color_observations=readbacks, paced_proof=paced,
                  readback_region=spot, resize_modes=resize_modes)
    bench.write_json(lab.directory / "preview-damage-stress.log", stress)
    return dict(observed=[16, 64, 128, "split"], compositor_damage=events, initial_transform=int(transform),
                source_rect=source["rect"], preview_readback_region=crop,
                initial_full=True, fixture_damage_buffer=True, stress=stress)


def run(args, cfg, case, scale):
    output = args.out / str(scale) / case
    source = {}
    def prepare(lab, mock):
        if case in ("preview", "preview-static", "preview-damage"):
            fixture_mode = "--partial-damage" if case == "preview-damage" else "--damage-on-change"
            source["window"] = prepare_source(lab, mock, args.preview_target, fixture_mode)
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
        bar={"autohide": True, "live_preview": "always" if case in ("preview", "preview-damage") else "never"},
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        if case == "preview-damage":
            lab.env["RSHELL_CLASSIC_LAB_TRACE_DAMAGE"] = "1"
        daemon, _, _ = bench.gated_launch(lab, group, membership, command=expand(cfg["launch"], lab))
        lab.wait("installed start-menu IPC", lambda: is_socket(lab.ipc))
        lab.shutdown_argv = expand(cfg["quit"], lab)
        pointer = lab.directory / "pointer.pipe"
        def move(x, y):
            pointer_command(pointer, ("abs", str(x), str(y)))
        if case == "ime":
            result = ime(lab, cfg, args.ime_peer)
        else:
            move(W-4 if case.startswith("preview") else W//2, H-1)
            if case == "notifications":
                result = notifications(lab, pointer, move)
            elif case == "tray":
                region = rectangle(BASE_REGIONS["bar"])
                # The pointer FIFO acknowledges its command, not the actual
                # painted frame or the asynchronous DBus icon registration.
                observed(lab, region, lambda rows: rgb_count(rows, (117, 194, 181)) >= 24)
                result = tray_menu_action(lab, pointer, move, 0, 0, scale, region, keyboard=True)
            elif case == "preview-damage":
                result = preview_damage(lab, group, daemon, source, move)
            else:
                result = preview(lab, group, daemon, source, move, scale=scale, one_shot=case == "preview-static",
                             profile_threads=getattr(args, "profile_threads", False))
    # `open_lab` creates the artifact directory and copies observations
    # at exit. Only publish success after its orderly daemon shutdown.
    bench.write_json(output / "result.json", {"case": case, "scale": scale, **result})


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("config", "out", "pointer", "keyboard", "tray", "ime-peer", "preview-target"):
        p.add_argument("--"+name, type=Path, required=True)
    p.add_argument("--cases", nargs="+", choices=("ime", "notifications", "tray", "preview", "preview-static", "preview-damage"), required=True)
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
