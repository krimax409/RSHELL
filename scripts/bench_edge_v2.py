#!/usr/bin/env python3
"""Same-host crossover: stock warm autohide, v1 guarded sleeper, new candidate."""
import argparse
import itertools
import json
import os
import subprocess
from pathlib import Path
import time

import bench_github as bench
import bench_input
import bench_maps
import bench_proc
from gridlines import decode_png, read_png
from ui_lab import open_lab, pointer_command

ROLES = ("stock", "v1", "improved")
INK = (236, 235, 230)


def move(lab, x, y):
    pointer_command(lab.directory / "pointer.pipe", ("abs", str(x), str(y)))


def wait_frame(lab, region, expected, *, timeout=4, evidence=None):
    misses = []
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        start = bench.monotonic()
        raw = subprocess.run(("grim", "-g", region, "-"), env=lab.env, check=True,
                             capture_output=True, timeout=4).stdout
        end = bench.monotonic()
        rows = decode_png(raw)
        decoded = bench.monotonic()
        if expected(rows):
            if evidence is not None:
                evidence.append(raw)
            return {"capture_begin_ns": start, "capture_end_ns": end, "decoded_ns": decoded,
                    "last_absent_capture": misses[-1] if misses else None,
                    "attempts": len(misses) + 1}
        misses.append([start, end])
    raise RuntimeError(f"expected frame not observed in {region}; {len(misses)} captures")


def capture(lab, name, region):
    path = lab.directory / f"{name}.png"
    lab.capture(path, region)
    return read_png(path)


def text_samples_match(samples, wanted, rejected):
    """Learn stable RGB differences against each negative, omitting blinking pixels."""
    normalized = {tag: [tuple(px[:3] for row in frame for px in row) for frame in frames]
                  for tag, frames in samples.items()}
    positive = normalized[wanted]
    masks = []
    for tag in rejected:
        negative = normalized[tag]
        mask = [(i, color) for i, color in enumerate(positive[0])
                if all(frame[i] == color for frame in positive[1:])
                and all(frame[i] != color for frame in negative)]
        if len(mask) < 12:
            raise RuntimeError(f"search-field calibration cannot distinguish {wanted!r} from {tag!r}")
        masks.append(mask)

    def matches(rows):
        fmt = tuple(px[:3] for row in rows for px in row)
        return len(fmt) == len(positive[0]) and all(
            10 * sum(fmt[i] == rgb for i, rgb in mask) >= 9 * len(mask) for mask in masks)

    if any(matches(frame) != (tag == wanted) for tag, frames in samples.items() for frame in frames):
        raise RuntimeError(f"search-field calibration yielded a false match for {wanted!r}")
    return matches


def calibrate_text(lab, region):
    # Fixed crop of the Classic preset label, not the caret or result count.
    # Calibration is untimed. Capture multiple phases of the caret blink.
    samples = {}
    for q in ("", "r", "t", "telegrm", "telegram"):
        if q:
            bench_input.key(lab, text=q)
        time.sleep(.17)
        frames = []
        for i in range(3):
            frames.append(capture(lab, f"field-{q or 'empty'}-{i}", region))
            if i < 2:
                time.sleep(.28)
        samples[q] = frames
        if q:
            bench_input.key(lab, keys=["Escape"])
            time.sleep(.14)
    # Naively matching only Telegram's green icon could accept a typo.
    return (text_samples_match(samples, "t", ("", "r", "telegrm", "telegram")),
            text_samples_match(samples, "telegram", ("", "r", "t", "telegrm")))


def check_focus_target(lab, fixture, target_name, x0, away, edge, click_at, tight, plate, menu, search):
    """Check compositor tree AND actual keyboard delivery, outside timing."""
    control = lab.directory / "focus-target-color"
    control.write_text("A\n")
    lab.env["RSHELL_TEST_WL_KEYBOARD_FOCUS"] = "1"
    try:
        proc = lab.spawn("focus-target", fixture, control)
    finally:
        lab.env.pop("RSHELL_TEST_WL_KEYBOARD_FOCUS", None)
    log = lab.directory / "focus-target.log"

    def node():
        reply = lab.run("swaymsg", "-t", "get_tree", "-r", capture_output=True, text=True)
        todo = [json.loads(reply.stdout)]
        while todo:
            current = todo.pop()
            if current.get("app_id") == "rshell-live-preview-target" and current.get("pid") == proc.pid:
                return current
            todo.extend(current.get("nodes", ()))
            todo.extend(current.get("floating_nodes", ()))
        return None

    def trace():
        return [s.removeprefix("focus-probe: ") for s in log.read_text().splitlines()
                if s.startswith("focus-probe: ")]

    ident = lab.wait("xdg test toplevel in Sway tree", node)["id"]
    for command in ("floating enable", "border none", f"move container to output {target_name}",
                    f"move absolute position {x0+28} px 343 px", "focus"):
        reply = lab.run("swaymsg", "-r", f"[con_id={ident}] {command}", capture_output=True, text=True)
        if not all(row.get("success") for row in json.loads(reply.stdout)):
            raise RuntimeError(f"Sway rejected placement/focus command: {reply.stdout}")
    positioned = lab.wait("fixture kept away from menu probes and bar",
                          lambda: (n := node()) and x0 <= n["rect"]["x"] < x0 + 100
                          and n["rect"]["y"] >= 330 and n["rect"]["y"] + n["rect"]["height"] < 749
                          and n)

    def verify_key(stage):
        focused = node()
        if not focused or not focused.get("focused"):
            raise RuntimeError(f"{stage}: ordinary test app is not focused in Sway tree")
        prior = trace().count("press")
        bench_input.key(lab, keys=["F8"])
        lab.wait(f"{stage}: real F8 delivered to xdg toplevel", lambda: trace().count("press") > prior, timeout=2)

    move(lab, *away)
    lab.wait("keyboard entered ordinary fixture", lambda: "enter" in trace())
    verify_key("before edge")
    parked_trace = trace().count("leave")
    wait_frame(lab, menu, lambda rows: not bench.color_plate(rows))
    wait_frame(lab, search, lambda rows: not bench.green_icon(rows))
    move(lab, *edge)
    wait_frame(lab, tight, plate)
    if trace().count("leave") != parked_trace:
        raise RuntimeError("dwell/parked overlay stole real Wayland keyboard focus before click")
    verify_key("after edge, before START")
    capture(lab, "focus-proof-before-start", f"{x0},0 1152x800")
    move(lab, *click_at)
    pointer_command(lab.directory / "pointer.pipe", ("click", "left"))
    wait_frame(lab, menu, bench.color_plate)
    lab.wait("keyboard left ordinary fixture after real START click",
             lambda: trace().count("leave") > parked_trace, timeout=2)
    bench_input.key(lab, text="telegram")
    wait_frame(lab, search, bench.green_icon)
    capture(lab, "focus-proof-menu-search", f"{x0},0 1152x800")
    before_close = trace().count("enter")
    bench_input.key(lab, keys=["Escape", "Escape"])
    wait_frame(lab, menu, lambda rows: not bench.color_plate(rows))
    lab.wait("Wayland keyboard returned to ordinary fixture",
             lambda: trace().count("enter") > before_close, timeout=2)
    verify_key("after Escape")
    capture(lab, "focus-proof-restored", f"{x0},0 1152x800")
    move(lab, *away)
    control.write_text("quit\n")
    if proc.wait(timeout=3):
        raise RuntimeError("focus fixture exited unsuccessfully")
    lab.services.pop("focus-target")
    return {"node_id": ident, "geometry": positioned["rect"], "output": target_name,
            "keyboard_trace": trace(), "test": "the ordinary xdg receives F8 before/after edge and after Escape"}


def scenario(args, role, block):
    binary = getattr(args, f"{role}_app", None) or getattr(args, f"{role}_edge")
    worker = getattr(args, f"{role}_worker", None)
    width, height = bench.SIZE
    x0 = args.target_output * width
    broad_bar = f"{x0},{height-46} {width}x46"
    menu = f"{x0+220},8 400x130"
    search = f"{x0+576},130 288x172"
    # Stable tiny crops identified from 24 actual frames of the Classic preset.
    # Require the positives and their preceding negatives anew during calibration.
    timed_menu = f"{x0+325},45 16x16" if args.tight_menu else menu
    timed_search = f"{x0+731},234 16x16" if args.tight_menu else search
    field = f"{x0+310},95 190x28"

    def prepare(lab, fixture):
        info = json.loads(fixture.read_text())
        for i, monitor in enumerate(info["monitors"]):
            monitor["focused"] = i == args.target_output
        # The old helper always supplied a fixed primary-only mock focus.
        # Move the known active workspace/tasks to the output under test.
        old = info["monitors"][0]["activeWorkspace"]
        if args.target_output:
            target = info["monitors"][args.target_output]
            target["activeWorkspace"] = old
            info["monitors"][0]["activeWorkspace"] = {"id": 100, "name": "100"}
            for ws in info["workspaces"]:
                if ws["id"] == old["id"]:
                    ws["monitor"] = target["name"]
                elif ws["id"] == 100:
                    ws["monitor"] = info["monitors"][0]["name"]
            for client in info["clients"]:
                if client["workspace"]["id"] == old["id"]:
                    client["monitor"] = target["id"]
                    if "at" in client:
                        client["at"][0] += x0
        fixture.write_text(json.dumps(info))

    out = args.out / f"block-{block:02d}" / role
    with bench.daemon_group() as (group, membership), open_lab(
        binary, size=bench.SIZE, fixture="bar-worst", pointer=args.pointer, keyboard=args.keyboard,
        tray=args.tray, tray_count=8, extra_apps=237, defer_daemon=True,
        bar={"autohide": True}, output_scale=args.scale, second_output=args.outputs == 2,
        prepare_fixture=prepare, artifacts=out, keyboard_preload=args.first_key_delay_ms is not None,
    ) as lab:
        for name in ("START_MENU_DEBUG", "RSHELL_HIDDEN_BAR_MODE", "RSHELL_HIDDEN_BAR_TRACE",
                     "RSHELL_EXPERIMENT_PREPARED_LAUNCHER"):
            lab.env.pop(name, None)
        bench.configure_gpu_policy(lab.env, "default")
        if worker:
            lab.env["RSHELL_EDGE_TEST_WORKER"] = str(worker)
        if role == "v1":
            lab.env["RSHELL_EDGE_TEST_GUARDED"] = "1"
        if role == "improved":
            for k, v in args.improved_env:
                lab.env[k] = v
        control = lab.directory / "r/edge-control"
        pointer = lab.directory / "pointer.pipe"
        away = (x0 + 20, 20)
        edge = (x0 + width // 2, height - 1)
        move(lab, *away)
        daemon, _, boot = bench.gated_launch(lab, group, membership)
        if worker:
            lab.wait("native SHM strips", lambda: bench.is_socket(control))
        else:
            lab.wait("application IPC", lambda: bench.is_socket(lab.ipc))
        outputs_json = json.loads(lab.run("swaymsg", "-t", "get_outputs", "-r",
                                          capture_output=True, text=True).stdout)
        active = sorted((o for o in outputs_json if o["active"]), key=lambda o: o["rect"]["x"])
        if len(active) != args.outputs or any(o["scale"] != args.scale for o in active):
            raise RuntimeError(f"unexpected compositor output topology: {active}")
        if active[args.target_output]["rect"]["x"] != x0:
            raise RuntimeError(f"unexpected target output geometry: {active[args.target_output]}")
        target_name = active[args.target_output]["name"]
        focus = lab.run("swaymsg", "-r", "focus", "output", target_name,
                        capture_output=True, text=True)
        if not all(item.get("success") for item in json.loads(focus.stdout)):
            raise RuntimeError(f"Sway rejected focus output {target_name}: {focus.stdout}")
        def workspace_focus():
            status = lab.run("swaymsg", "-t", "get_workspaces", "-r",
                             capture_output=True, text=True)
            return any(w["focused"] and w["output"] == target_name for w in json.loads(status.stdout))
        lab.wait(f"Sway focus on target output {target_name}", workspace_focus)
        probe_socket = lab.directory / "r/frame-probe"
        if args.frame_probe:
            lab.spawn("frame-probe", args.frame_probe, probe_socket)
            lab.wait("persistent capture socket", lambda: bench.is_socket(probe_socket))

        def paced(region, test, *, color, minimum, timeout=1.5, evidence):
            if not args.frame_probe:
                return wait_frame(lab, region, test, timeout=timeout, evidence=evidence)
            x, y, w, h = [int(n) for n in region.replace(",", " ").replace("x", " ").split()]
            began = bench.monotonic()
            try:
                payload = json.loads(bench.ready_request(
                    probe_socket, f"wait {target_name} {x-x0} {y} {w} {h} {color} "
                                  f"{minimum} {int(timeout*1000)} ge"))
                if "error" in payload:
                    raise RuntimeError(payload["error"])
                observed = int(payload["observed_frame_ns"])
                if not began <= observed <= bench.monotonic():
                    raise RuntimeError("native capture timestamp outside the request interval")
                return dict(payload, capture_end_ns=observed, probe_request_ns=began)
            except (OSError, ValueError, KeyError) as err:
                raise RuntimeError(f"persistent frame probe failed; no timed fallback: {err}") from err

        # Calibrate once and retain the reference frame; a moving START will
        # not be followed after the clock starts. No click retries.
        before_cal = bench.monotonic()
        move(lab, *edge)
        first_cal = wait_frame(lab, broad_bar, bench.color_plate)
        time.sleep(0.18)  # Deliberate calibration only, never a timed wake.
        refs = [capture(lab, f"reference-{i}", broad_bar) for i in range(3)]
        sx, sy = bench_input.paper_plate(refs[-1], scale=args.scale)
        click_at = (x0 + sx, sy)
        tight = f"{click_at[0]-12},{click_at[1]-13} 24x7"

        def plate(rows):
            return sum(c[:3] == INK for line in rows for c in line) / sum(map(len, rows)) >= .70

        if not plate(capture(lab, "reference-start", tight)):
            raise RuntimeError("START probe not supported by calibrated reference")
        if args.tight_menu:
            wait_frame(lab, timed_menu, lambda r: not bench.color_plate(r))
        move(lab, *click_at)
        pointer_command(pointer, ("click", "left"))
        wait_frame(lab, menu, bench.color_plate)
        if args.tight_menu:
            wait_frame(lab, timed_menu, bench.color_plate)
            wait_frame(lab, timed_search, lambda r: not bench.green_icon(r))
        if args.first_key_delay_ms is not None:
            one_glyph, full_query = calibrate_text(lab, field)
        bench_input.key(lab, text="telegram")
        wait_frame(lab, search, bench.green_icon)
        if args.tight_menu:
            wait_frame(lab, timed_search, bench.green_icon)
        bench_input.key(lab, keys=["Escape", "Escape"])
        move(lab, *away)
        wait_frame(lab, menu, lambda rows: not bench.color_plate(rows))
        for i in range(args.outputs):
            wait_frame(lab, f"{i*width},{height-46} {width}x46", lambda rows: not bench.color_plate(rows))

        attempts = []
        log_path = lab.directory / "daemon.log"
        def trace_offset():
            trace_route = args.require_prepared or args.require_no_prepared
            return log_path.stat().st_size if trace_route and role == "improved" else None
        for wake in range(args.wakes):
            if (role == "v1" or (role == "improved" and args.improved_control)) and wake == 0:
                bench.require_ack(control, "sleep")
                lab.wait("worker absent", lambda: not lab.ipc.exists())
            idle0 = bench_proc.sample(group, daemon.pid)
            time.sleep(args.idle_s if wake == 0 else .25)
            idle1 = bench_proc.sample(group, daemon.pid)
            maps = bench_maps.sample(group, daemon.pid, raw=out / "proc-hidden") if wake == 0 else None
            sampler = bench.Samples(group, daemon.pid, "software-lavapipe")
            initial = sampler.sample("wake:before")
            sampler.thread.start()
            evidence = []
            event = {"wake": wake, "hidden_idle": bench.phase_metrics(idle0, idle1, [idle0, idle1]),
                     "hidden_maps": maps, "click_at": click_at, "edge_at": edge}
            trace_before = trace_offset()
            try:
                event["edge_ns"] = bench.monotonic()
                move(lab, *edge)
                event["edge_fifo_return_ns"] = bench.monotonic()
                ch = paced(tight, plate, color="ecebe6", minimum=118, evidence=evidence)
                event["first_start_pixels"] = ch
                move(lab, *click_at)
                event["click_ns"] = bench.monotonic()
                pointer_command(pointer, ("click", "left"))
                event["click_fifo_return_ns"] = bench.monotonic()
                if args.first_key_delay_ms is None:
                    event["first_menu_pixels"] = paced(timed_menu, bench.color_plate, color="ecebe6", minimum=61, evidence=evidence)
                    event["keyboard_ns"] = bench.monotonic()
                    bench_input.key(lab, text="telegram")
                    event["keyboard_helper_ack_ns"] = bench.monotonic()
                else:
                    # No menu observation, focus polling, or retry gates the first key.
                    wait_ns = event["click_ns"] + int(args.first_key_delay_ms * 1e6) - bench.monotonic()
                    if wait_ns > 0:
                        time.sleep(wait_ns / 1e9)
                    event["keyboard_ns"] = bench.monotonic()
                    event["first_key_attempted"] = True
                    bench_input.key(lab, text="t")
                    event["keyboard_helper_ack_ns"] = bench.monotonic()
                    event["first_glyph_pixels"] = wait_frame(lab, field, one_glyph, timeout=1.5, evidence=evidence)
                    event["remaining_keys_ns"] = bench.monotonic()
                    bench_input.key(lab, text="elegram")
                    event["full_query_pixels"] = wait_frame(lab, field, full_query, timeout=1.5, evidence=evidence)
                event["first_confirmed_search_pixels"] = paced(timed_search, bench.green_icon, color="08f582", minimum=61, evidence=evidence)
                event["miss"] = None
            except RuntimeError as err:
                event["miss"] = str(err)
            finally:
                final = sampler.sample("wake:after")
                sampler.close()
            if trace_before is not None:
                with log_path.open("rb") as stream:
                    stream.seek(trace_before)
                    event["prepared_trace"] = [line.decode(errors="replace") for line in stream
                                               if line.startswith(b"rshell-hidden: prepared ")]
                event["prepared_activated"] = any("prepared activate " in line
                                                  for line in event["prepared_trace"])
            for i, raw in enumerate(evidence):
                (lab.directory / f"wake-{wake}-first-{i}.png").write_bytes(raw)
            event["active"] = bench.phase_metrics(initial, final, sampler.raw)
            event["active_samples"] = sampler.raw
            capture(lab, f"wake-{wake}-menu-or-miss", f"{x0},0 {width}x{height}")
            bench_input.key(lab, keys=["Escape", "Escape"])
            # Sample an independent ready-visible phase, not the keyboard focus
            # transition. A pointer already inside the menu cannot supply a new
            # bar entrance until the menu really closed and the old bar hid.
            try:
                move(lab, *away)
                wait_frame(lab, menu, lambda rows: not bench.color_plate(rows))
                wait_frame(lab, tight, lambda rows: not plate(rows))
                # Hover the edge, not the START plate (which changes color).
                move(lab, *edge)
                wait_frame(lab, tight, plate, timeout=1.5)
                visible0 = bench_proc.sample(group, daemon.pid)
                time.sleep(args.visible_idle_s)
                visible1 = bench_proc.sample(group, daemon.pid)
                event["visible_idle"] = bench.phase_metrics(visible0, visible1, [visible0, visible1])
                event["visible_maps"] = bench_maps.sample(
                    group, daemon.pid, raw=out / f"proc-visible-{wake}")
                settled = [capture(lab, f"wake-{wake}-settled-{i}", broad_bar) for i in range(3)]
                event["stable_visual"] = bench.pixel_difference(refs, settled)
            except RuntimeError as err:
                event["visible_probe_error"] = str(err)
            move(lab, *away)
            wait_frame(lab, broad_bar, lambda rows: not bench.color_plate(rows))
            attempts.append(event)
            bench.write_json(out / "partial.json", attempts)
        tray_probe = None
        if args.tray_probe:
            # This fixture implements NewIcon, not a clickable DBusMenu.
            move(lab, *edge)
            wait_frame(lab, tight, plate)
            # The full tray has eight items, but overflow hides Item7. Item0
            # (Sync) is inlined on both outputs; learn its actual texel locations
            # from an untimed frame rather than assuming a DPI-dependent rectangle.
            initial_rgb, changed_rgb = (117, 194, 181), (238, 40, 250)
            item = "/Item0"

            def color_count(rows, rgb):
                return sum(p[:3] == rgb for row in rows for p in row)

            wait_frame(lab, broad_bar, lambda pixels: color_count(pixels, initial_rgb) >= 24
                       and color_count(pixels, changed_rgb) == 0)
            baseline = capture(lab, "tray-proof-original", broad_bar)
            original = [(x, y) for y, row in enumerate(baseline) for x, px in enumerate(row)
                        if px[:3] == initial_rgb]
            if len(original) < 24 or color_count(baseline, changed_rgb):
                raise RuntimeError(f"SNI {item} missing or dirty baseline")

            def change_tray(changed):
                lab.run("busctl", f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}",
                        "--timeout=2s", "call", "org.kde.StatusNotifierWatcher", item,
                        "org.kde.StatusNotifierItem", "BenchSetIcon", "b", str(changed).lower(),
                        capture_output=True, text=True)

            def overlap(pixels, color):
                return sum(pixels[y][x][:3] == color for x, y in original)

            change_tray(True)
            changed = wait_frame(lab, broad_bar, lambda pixels: overlap(pixels, changed_rgb) >= 16)
            changed_frame = capture(lab, "tray-proof-changed", broad_bar)
            change_tray(False)
            restored = wait_frame(lab, broad_bar, lambda pixels: (
                10 * overlap(pixels, initial_rgb) >= 9 * len(original) and
                color_count(pixels, changed_rgb) == 0))
            restored_frame = capture(lab, "tray-proof-restored", broad_bar)
            tray_probe = {"item": item, "baseline_texels": len(original),
                          "changed_texels_in_same_location": overlap(changed_frame, changed_rgb),
                          "restored_texels_in_same_location": overlap(restored_frame, initial_rgb),
                          "observed_change": changed, "observed_restore": restored}
            move(lab, *away)
            wait_frame(lab, broad_bar, lambda pixels: not bench.color_plate(pixels))

        brush = None
        if args.brush_probe:
            if role == "v1" or (role == "improved" and args.improved_control):
                bench.require_ack(control, "sleep")
                lab.wait("worker absent before brush replay", lambda: not lab.ipc.exists())
            sampler = bench.Samples(group, daemon.pid, "software-lavapipe")
            initial = sampler.sample("brush:before")
            sampler.thread.start()
            try:
                begin = bench.monotonic()
                move(lab, *edge)
                time.sleep(.022)
                send_leave = bench.monotonic()
                move(lab, *away)
                deadline = time.monotonic() + .35
                while time.monotonic() < deadline:
                    _, _, frame = bench.frame_at(lab, tight)
                    if plate(frame):
                        raise RuntimeError("brush replay exposed START")
                final = sampler.sample("brush:after")
            finally:
                sampler.close()
            brush = {"submitted_dwell_ms": (send_leave-begin)/1e6,
                     "metrics": bench.phase_metrics(initial, final, sampler.raw),
                     "pid_samples": [r["pids"] for r in sampler.raw],
                     "scope": "sampled repetition, may miss a transient between captures"}

        focus_target = None
        if args.focus_target:
            if role == "v1" or (role == "improved" and args.improved_control):
                bench.require_ack(control, "sleep")
                lab.wait("worker absent before focus QA", lambda: not lab.ipc.exists())
            focus_target = check_focus_target(lab, args.focus_target, target_name, x0,
                                              away, edge, click_at, tight, plate, menu, search)
            wait_frame(lab, broad_bar, lambda pixels: not bench.color_plate(pixels))
        popup_probe = None
        if args.popup_probe:
            # START is 40 logical px wide, followed by a 6 px gap and the
            # 44 px first task cell. The fixture's visible tasks keep source order.
            task_at = (click_at[0] + 20 + 6 + 22, height - 23)
            popup_crop = f"{max(x0, task_at[0]-242)},520 484x229"
            full_output = f"{x0},0 {width}x{height}"
            dispatch_log = lab.directory / "hypr.log"
            expected = 'dispatch hl.dsp.focus({window = "address:0xc00"})'
            popup_probe = {"task_position": task_at, "popup_crop": popup_crop,
                           "kind": "task context popup, not tray", "escape": {"dismissed": False}}
            stage = "opening"
            try:
                move(lab, *edge)
                wait_frame(lab, tight, plate)
                baseline = capture(lab, "task-context-before", popup_crop)

                def new_paper(pixels):
                    return [(x, y) for y, row in enumerate(pixels) for x, p in enumerate(row)
                            if p[:3] == INK and baseline[y][x][:3] != INK]

                before = dispatch_log.read_text().splitlines()
                move(lab, *task_at)
                pointer_command(pointer, ("click", "right"))
                popup_probe["popup"] = wait_frame(lab, popup_crop, lambda p: len(new_paper(p)) >= 400, timeout=2)
                opened_rows = capture(lab, "task-context-grabbed", popup_crop)
                paper_mask = new_paper(opened_rows)
                if len(paper_mask) < 400:
                    raise RuntimeError("popup vanished before exact opening evidence could be captured")
                popup_probe["new_paper_pixels"] = len(paper_mask)

                def dismissed(pixels):
                    return sum(pixels[y][x][:3] == INK for x, y in paper_mask) <= len(paper_mask) // 20

                # Escape is recorded separately even if the compositor does
                # not give keyboard focus to a child of a pointer-only layer.
                stage = "Escape"
                bench_input.key(lab, keys=["Escape"])
                try:
                    escape = wait_frame(lab, popup_crop, dismissed, timeout=2)
                except RuntimeError as err:
                    popup_probe["escape"]["error"] = str(err)
                    capture(lab, "task-context-escape-still-open", full_output)
                    stage = "outside click"
                    move(lab, *away)
                    pointer_command(pointer, ("click", "left"))
                    popup_probe["outside_click"] = wait_frame(lab, popup_crop, dismissed, timeout=2)
                    capture(lab, "task-context-outside-dismissed", full_output)
                else:
                    popup_probe["escape"] = {"dismissed": True, **escape}
                    capture(lab, "task-context-escape-dismissed", full_output)

                after_dismiss = dispatch_log.read_text().splitlines()
                if any(line.startswith("dispatch ") for line in after_dismiss[len(before):]):
                    raise RuntimeError("opening or dismissal unexpectedly dispatched a mock action")

                # A pointer move away can let autohide run. Deliberately
                # establish a fresh visible bar before verifying a single
                # real left click (no input retry and no popup action).
                stage = "safe left task click"
                move(lab, *edge)
                wait_frame(lab, tight, plate)
                move(lab, *task_at)
                pointer_command(pointer, ("click", "left"))
                lab.wait("left click sent the expected task focus dispatch",
                         lambda: dispatch_log.read_text().splitlines().count(expected)
                         == after_dismiss.count(expected) + 1, timeout=2)
                sent = [line for line in dispatch_log.read_text().splitlines()[len(after_dismiss):]
                        if line.startswith("dispatch ")]
                if sent != [expected]:
                    raise RuntimeError(f"unexpected mock task dispatches: {sent!r}")
                popup_probe["focus_dispatch"] = expected
                capture(lab, "task-context-safe-task-click", full_output)
                if args.popup_require_escape and not popup_probe["escape"]["dismissed"]:
                    stage = "Escape requirement"
                    raise RuntimeError("real Escape did not dismiss the task popup; outside click and task action recorded separately")
                move(lab, *away)
                wait_frame(lab, broad_bar, lambda pixels: not bench.color_plate(pixels))
            except (OSError, RuntimeError, subprocess.SubprocessError) as err:
                popup_probe["error"] = {"stage": stage, "message": str(err)}
                try:
                    capture(lab, "task-context-failed", full_output)
                except (OSError, RuntimeError, subprocess.SubprocessError) as capture_err:
                    popup_probe["capture_error"] = str(capture_err)
                raise
            finally:
                bench.write_json(out / "popup-qa.json", popup_probe)
        visual_trace = None
        if args.audit_frames:
            # Separate sequence: never run broad capture/decode alongside the
            # paced input path or count its capture time as application latency.
            if role == "v1" or (role == "improved" and args.improved_control):
                bench.require_ack(control, "sleep")
                lab.wait("worker absent before visual audit", lambda: not lab.ipc.exists())
            began = bench.monotonic()
            move(lab, *edge)
            recorded = []
            for i in range(args.audit_frames):
                before = bench.monotonic()
                raw = subprocess.run(("grim", "-g", broad_bar, "-"), env=lab.env,
                                     check=True, capture_output=True, timeout=4).stdout
                after = bench.monotonic()
                rows = decode_png(raw)
                recorded.append((before, after, bench.color_plate(rows), raw))
            first = next((i for i, frame in enumerate(recorded) if frame[2]), len(recorded))
            visual_trace = {"edge_request_ns": began,
                "observations": [{"capture_begin_ns": pre, "capture_end_ns": post, "has_bar": has_bar}
                                 for pre, post, has_bar, _ in recorded],
                "sampled_blank_after_first": sum(not frame[2] for frame in recorded[first:]),
                "first_visible_observed": first < len(recorded)}
            for i, (_, _, _, raw) in enumerate(recorded):
                (lab.directory / f"visual-audit-{i:02d}.png").write_bytes(raw)
            bench.write_json(out / "visual-trace.json", visual_trace)
            if role == "improved" and (not visual_trace["first_visible_observed"]
                                       or visual_trace["sampled_blank_after_first"]):
                raise RuntimeError("no stable bar reveal in sampled frames; see visual-trace.json")
            move(lab, *away)
            wait_frame(lab, broad_bar, lambda rows: not bench.color_plate(rows))
        return {"role": role, "block": block, "boot": boot, "outputs": active,
                "calibration_edge_ns": before_cal, "calibration_first_bar": first_cal,
                "wakes": attempts, "visual_trace": visual_trace,
                "tray_probe": tray_probe, "brush": brush, "focus_target": focus_target,
                "popup_probe": popup_probe}


def summary(rows):
    result = {}
    for role in ROLES:
        result[role] = {}
        for wake in sorted({i["wake"] for r in rows for i in r["wakes"]}):
            events = [i for r in rows if r["role"] == role for i in r["wakes"] if i["wake"] == wake]
            measures = {"n": len(events), "misses": sum(bool(e["miss"]) for e in events)}
            if any("prepared_activated" in e for e in events):
                measures["prepared_activated"] = sum(e.get("prepared_activated", False) for e in events)
            one_shot = [e for e in events if e.get("first_key_attempted")]
            if one_shot:
                measures["first_key_attempts"] = len(one_shot)
                measures["first_glyph_misses"] = sum("first_glyph_pixels" not in e for e in one_shot)
                measures["full_query_misses_after_glyph"] = sum(
                    "first_glyph_pixels" in e and "full_query_pixels" not in e for e in one_shot)
                measures["click_submit_to_key_request_ms"] = bench.numeric_summary(
                    (e["keyboard_ns"] - e["click_ns"]) / 1e6 for e in one_shot)
                measures["key_request_to_first_glyph_ms"] = bench.numeric_summary(
                    (e["first_glyph_pixels"]["capture_end_ns"] - e["keyboard_ns"]) / 1e6
                    for e in one_shot if "first_glyph_pixels" in e)
            for end in ("first_start_pixels", "first_menu_pixels", "first_glyph_pixels",
                        "full_query_pixels", "first_confirmed_search_pixels"):
                measures[end + "_since_edge_ms"] = bench.numeric_summary(
                    [(e[end]["capture_end_ns"] - e["edge_ns"]) / 1e6 for e in events if end in e])
            for phase in ("hidden_idle", "visible_idle", "active"):
                for key in ("cpu_tree_cores", "pss_kib_median_sampled", "rss_kib_median_sampled",
                            "pss_kib_peak_sampled", "rss_kib_peak_sampled"):
                    measures[f"{phase}.{key}"] = bench.numeric_summary(
                        e.get(phase, {}).get(key) for e in events)
            result[role][str(wake)] = measures
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("stock-app", "v1-edge", "v1-worker", "improved-app", "improved-edge",
                 "improved-worker", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{name}", type=lambda value: Path(value).resolve(),
                            required=name not in {"improved-app", "improved-edge", "improved-worker",
                                                  "v1-edge", "v1-worker"})
    parser.add_argument("--resident-qa-only", action="store_true",
                        help="run only the two resident policies on the same exact binary; not a three-way benchmark")
    parser.add_argument("--focus-target", type=lambda value: Path(value).resolve(),
                        help="opt-in untimed real xdg keyboard test; build the patched live-preview-target fixture")
    parser.add_argument("--tight-menu", action="store_true", help="calibrated 16px probes for menu/search, separate from broad profile")
    parser.add_argument("--frame-probe", type=lambda value: Path(value).resolve(),
                        help="optional persistent screencopy helper (only 1×); no timed fallback")
    parser.add_argument("--first-key-delay-ms", type=float, choices=(0., 8., 16., 33., 50., 67.),
                        help="opt-in Classic no-retry timing lane: click→one key without a menu screenshot gate")
    parser.add_argument("--improved-env", action="append", default=[], metavar="KEY=VALUE")
    parser.add_argument("--improved-control", action="store_true", help="use explicit edge-control sleep on candidate")
    parser.add_argument("--pairs", type=int, default=6, choices=range(1, 25))
    parser.add_argument("--fail-improved-miss", action="store_true",
                        help="report all data, then fail if improved missed a first click or search")
    preparation = parser.add_mutually_exclusive_group()
    preparation.add_argument("--require-prepared", action="store_true",
                             help="log the wake route; require a successful opt-in prepared activation")
    preparation.add_argument("--require-no-prepared", action="store_true",
                             help="log the wake route; fail if the hybrid starts any speculative preparation")
    parser.add_argument("--wakes", type=int, default=2, choices=range(1, 9))
    parser.add_argument("--popup-probe", action="store_true",
                        help="outside timing: real first-task popup, Escape outcome, dismissal and safe mock focus")
    parser.add_argument("--popup-require-escape", action="store_true",
                        help="fail popup QA when Escape does not dismiss; preserve independent pointer evidence")
    parser.add_argument("--tray-probe", action="store_true", help="prove live SNI icon refresh in an untimed phase")
    parser.add_argument("--brush-probe", action="store_true", help="sample separate short dwell cancellation")
    parser.add_argument("--audit-frames", type=int, default=0, choices=range(0, 61),
                        metavar="0..60", help="separate wide-capture visual audit, not a latency sample")
    parser.add_argument("--idle-s", type=float, default=4)
    parser.add_argument("--visible-idle-s", type=float, default=1)
    parser.add_argument("--scale", type=float, choices=(1., 1.25), default=1)
    parser.add_argument("--outputs", type=int, choices=(1, 2), default=1)
    parser.add_argument("--target-output", type=int, choices=(0, 1), default=0)
    args = parser.parse_args()
    if args.popup_require_escape and not args.popup_probe:
        parser.error("--popup-require-escape needs --popup-probe")
    if args.target_output >= args.outputs or not 1 <= args.idle_s <= 120 or not 1 <= args.visible_idle_s <= 120:
        parser.error("require an existing output and 1–120 s idle")
    if bool(args.improved_app) == bool(args.improved_edge) or bool(args.improved_edge) != bool(args.improved_worker):
        parser.error("pass --improved-app OR (--improved-edge AND --improved-worker)")
    if args.resident_qa_only:
        if args.improved_app != args.stock_app or args.improved_control or args.v1_edge or args.v1_worker:
            parser.error("resident QA requires the same resident ELF and no sleeper controls")
        if not (args.focus_target or args.tray_probe or args.popup_probe or args.brush_probe
                or args.audit_frames or args.first_key_delay_ms is not None):
            parser.error("resident QA requires a functional or first-key probe")
        roles = ("stock", "improved")
    else:
        if not (args.v1_edge and args.v1_worker):
            parser.error("the official three-way crossover requires --v1-edge and --v1-worker")
        roles = ROLES
    orders = tuple(itertools.permutations(roles))
    if args.frame_probe and args.scale != 1:
        parser.error("persistent screencopy parity is not established at fractional scale; use grim")
    settings = [item.split("=", 1) for item in args.improved_env]
    if any(len(pair) != 2 or not pair[0].startswith(("RSHELL_", "START_MENU_")) for pair in settings):
        parser.error("use only RSHELL_ or START_MENU_ candidate options")
    args.improved_env = settings
    if (args.require_prepared or args.require_no_prepared) and dict(settings).get("RSHELL_HIDDEN_BAR_TRACE") != "1":
        parser.error("specify RSHELL_HIDDEN_BAR_TRACE=1 when asserting a preparation route")
    args.renderer = "software-lavapipe"
    bench.hosted_only()
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.match("lvp_icd*.json") or not icd.is_file():
        parser.error("set VK_DRIVER_FILES to a Lavapipe ICD")
    args.out.mkdir(parents=True, exist_ok=False)
    digests = {key: bench.file_digest(path) for key, path in vars(args).items()
               if isinstance(path, Path) and key != "out"}
    bench.write_json(args.out / "metadata.json", {
        "machine": bench.machine_info(args), "elf_sha256": digests,
        "scale": args.scale, "outputs": args.outputs, "target_output": args.target_output,
        "blocks": args.pairs, "order": orders, "wakes": args.wakes, "hidden_idle_s": args.idle_s,
        "resident_same_elf_qa_only": args.resident_qa_only,
        "repeat_early_hidden_idle_s": .25,
        "meaning": "edge→search includes paced tester screenshots and helper IPC; capture-end is an upper bound. FIFO-return and keyboard-helper ack are not compositor delivery timestamps.",
        "visible_idle_s": args.visible_idle_s,
        "first_key_delay_ms": args.first_key_delay_ms,
        "first_key_meaning": "one-shot real key; actual submit offset recorded. Glyph uses grim post-readback upper bound; includes helper ACK and Python. No layer focus or hardware timestamp.",
        "visual_audit_frames": args.audit_frames,
        "tray_probe": args.tray_probe, "brush_probe": args.brush_probe,
        "popup_probe": args.popup_probe,
        "improved_explicit_sleep": args.improved_control,
        "frame_probe": "persistent screencopy" if args.frame_probe else "grim",
        "menu_probe_profile": "tight-calibrated" if args.tight_menu else "standard-broad",
        "first_frame_artifacts": "raw timed first PNGs under grim; native helper provides timestamps, with separate diagnostic PNGs",

        "limits": "sampled frames cannot prove absence of all sub-capture-period flicker; START pixels alone are not readiness",
    })
    rows = []
    for block in range(1, args.pairs + 1):
        for role in orders[(block - 1) % len(orders)]:
            print(f"edge profile {args.outputs}x {args.scale}: block {block}/{args.pairs} {role}", flush=True)
            try:
                row = scenario(args, role, block)
            except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as err:
                # A fixture failure (wrong output, unsupported scale, init)
                # cannot be turned into good latency, but preserve all other arms.
                row = {"role": role, "block": block, "wakes": [], "setup_error": str(err)}
                print(f"{role} block {block}: trial incomplete: {err}", flush=True)
            rows.append(row)
            with (args.out / "trials.jsonl").open("a") as out:
                out.write(json.dumps(row, allow_nan=False) + "\n")
    failed = [dict(block=r["block"], role=r["role"], error=r["setup_error"])
              for r in rows if "setup_error" in r]
    result = summary(rows)
    result["incomplete_trials"] = failed
    popup_escape = []
    if args.popup_probe:
        for block in range(1, args.pairs + 1):
            values = {row["role"]: row["popup_probe"]["escape"]["dismissed"]
                      for row in rows if row["block"] == block and row.get("popup_probe")}
            popup_escape.append({"block": block, "dismissed": values,
                                 "regression_vs_stock": values.get("stock") is True
                                 and values.get("improved") is False})
        result["task_popup_escape_by_block"] = popup_escape
    bench.write_json(args.out / "summary.json", result)
    visual = []
    for block in range(1, args.pairs + 1):
        for wake in range(args.wakes):
            def frames(role):
                return [read_png(args.out / f"block-{block:02d}" / role /
                                 f"wake-{wake}-settled-{i}.png") for i in range(3)]
            for role in roles[1:]:
                try:
                    visual.append({"block": block, "wake": wake, "against": role,
                                   **bench.pixel_difference(frames("stock"), frames(role))})
                except FileNotFoundError:
                    visual.append({"block": block, "wake": wake, "against": role,
                                   "unavailable": "a settled frame is missing"})
    bench.write_json(args.out / "visual.json", visual)
    if failed:
        raise SystemExit(1)
    if any(row["regression_vs_stock"] for row in popup_escape):
        raise SystemExit(4)
    if args.require_prepared and not any(event.get("prepared_activated") and not event["miss"]
                                         for row in rows if row["role"] == "improved"
                                         for event in row["wakes"]):
        print("No successful timed wake used an activated prepared launcher", flush=True)
        raise SystemExit(3)
    if args.require_no_prepared and any(event.get("prepared_trace") for r in rows if r["role"] == "improved"
                                        for event in r["wakes"]):
        print("The resident fallback unexpectedly started a prepared launcher", flush=True)
        raise SystemExit(5)
    if args.fail_improved_miss and any(event["miss"] for r in rows if r["role"] == "improved"
                                       for event in r["wakes"]):
        raise SystemExit(2)


if __name__ == "__main__":
    main()
