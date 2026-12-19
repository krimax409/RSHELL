#!/usr/bin/env python3
"""Same-job Wayland A/B for guarded private-lab listener/worker or regular daemon."""
import argparse
import itertools
import json
import os
from pathlib import Path
import shlex
import re
import subprocess
import threading
import time

import bench_live_edge_capture as edge
import bench_github as bench
import bench_input
import bench_proc
from ui_lab import is_socket, open_lab, pointer_command


def command(raw):
    if not isinstance(raw, list) or not raw or any(not isinstance(x, str) or not x for x in raw):
        raise ValueError("commands must be nonempty JSON argv arrays")
    if not Path(raw[0]).is_absolute() or not os.access(raw[0], os.X_OK):
        raise ValueError("command executable must be an absolute runnable file")
    return raw


def local_runtime(lab, name):
    if not name or Path(name).name != name or name in (".", ".."):
        raise ValueError("readiness/health files must be single runtime names")
    return lab.directory / "r" / name


def snapshot_switches(group):
    # This is a context-switch proxy, not kernel scheduler wakeup events.
    found = {}
    for pid in bench_proc._members(group):
        try:
            for task in (Path("/proc") / str(pid) / "task").iterdir():
                t = int(task.name)
                identity = bench_proc._stat(Path("/proc"), t)[0]
                stats = dict(line.split(":", 1) for line in (task / "status").read_text().splitlines() if ":" in line)
                if bench_proc._stat(Path("/proc"), t)[0] == identity:
                    found[(pid, t, identity)] = [int(stats[k]) for k in
                                                ("voluntary_ctxt_switches", "nonvoluntary_ctxt_switches")]
        except (OSError, KeyError, ValueError):
            continue
    return found


def switch_metrics(start, end, seconds):
    shared = start.keys() & end.keys()
    delta = [sum(end[k][i] - start[k][i] for k in shared) for i in range(2)]
    if not shared or min(delta) < 0:
        return {"available": False}
    return {"available": True, "matched_threads": len(shared), "start_threads": len(start),
            "end_threads": len(end), "exact_wakeups": None,
            "voluntary_switches_per_s": delta[0] / seconds,
            "involuntary_switches_per_s": delta[1] / seconds}


def install_hotkey(lab, argv):
    script = lab.directory / "bench-f10"
    script.write_text("#!/bin/sh\nexec " + shlex.join(argv) + "\n")
    script.chmod(0o700)
    out = lab.run("swaymsg", "-r", "bindsym", "F10", "exec", str(script),
                  capture_output=True, text=True)
    if not all(x.get("success") for x in json.loads(out.stdout)):
        raise RuntimeError("private Sway did not install F10")


def trial(args, arm, n, config):
    run_dir = args.out / f"block-{n:03}" / arm
    run_dir.mkdir(parents=True, exist_ok=False)
    result = {"block": n, "arm": arm, "events": []}
    argv, hotkey = config["launch"], config["hotkey"]
    w, h = bench.SIZE
    def compositor(lab, fixture, sway):
        return ["python3", "-B", str(args.compositor_wrapper), "--fixture", str(fixture),
                "--log", str(lab.directory / "hypr.log"), "--", "sway", "--config", str(sway)]

    def prepare(lab, fixture):
        if not args.target_output:
            return
        data = json.loads(fixture.read_text())
        primary, secondary = data["monitors"]
        active_id = primary["activeWorkspace"]["id"]
        primary["focused"], secondary["focused"] = False, True
        primary["activeWorkspace"], secondary["activeWorkspace"] = secondary["activeWorkspace"], primary["activeWorkspace"]
        for workspace in data["workspaces"]:
            if workspace["id"] == active_id:
                workspace["monitor"] = secondary["name"]
        for client in data["clients"]:
            if client["workspace"]["id"] == active_id:
                client["monitor"] = secondary["id"]
                if "at" in client:
                    client["at"][0] += w
        fixture.write_text(json.dumps(data))

    with bench.daemon_group() as (group, membership), open_lab(
        argv[0], size=(w, h), fixture="bar-worst", pointer=args.pointer, keyboard=args.keyboard,
        tray=args.tray, tray_count=8, extra_apps=237, defer_daemon=True,
        bar={"autohide": True, "live_preview": "auto"},
        output_scale=args.scale, second_output=args.outputs > 1,
        artifacts=run_dir, keyboard_preload=True, prepare_fixture=prepare,
        compositor_wrapper=compositor if args.compositor_wrapper is not None else None,
    ) as lab:
        bench.configure_gpu_policy(lab.env, "default")
        lab.env.pop("START_MENU_DEBUG", None)
        lab.env.update(config.get("env", {}))
        # Never route a child to an external session or a live-user worker.
        for key in ("RSHELL_LIVE_SLEEP_DIR", "WAYLAND_SOCKET", "DISPLAY"):
            if key in lab.env:
                raise RuntimeError(f"unsafe or unsupported lab environment ({key})")
        wake_health = None
        original_env = lab.env
        launch_env = original_env.copy()
        if config.get("live_guard"):
            scope = lab.directory / "r" / "rshell-live-sleep-bench"
            scope.mkdir(mode=0o700)
            if config.get("expect_off", False):
                wake_health = scope / "health"
            # Outer private-lab validation remains in open_lab. Do not pass
            # its legacy IPC override sentinel to guarded listener/worker.
            launch_env.pop("RSHELL_LAB_DIR", None)
            launch_env["RSHELL_LIVE_SLEEP_DIR"] = str(scope)
            launch_env["RSHELL_LIVE_SLEEP_HYPRLAND_PID"] = str(lab.services["sway"].pid)
        ready = config.get("ready_socket")
        try:
            lab.env = launch_env
            daemon, _, boot = bench.gated_launch(lab, group, membership, command=argv)
        finally:
            lab.env = original_env
        lab.wait("private application/guarded listener ready",
                 lambda: is_socket(local_runtime(lab, ready) if ready else lab.ipc))
        r = lab.run("swaymsg", "-r", "-t", "get_outputs", capture_output=True, text=True)
        outputs = sorted((o for o in json.loads(r.stdout) if o["active"]), key=lambda o: o["rect"]["x"])
        if len(outputs) != args.outputs or any(o["scale"] != args.scale for o in outputs):
            raise RuntimeError(f"wrong live topology: {outputs}")
        selected = outputs[args.target_output]
        status = json.loads(lab.run("swaymsg", "-r", "focus", "output", selected["name"],
                                    capture_output=True, text=True).stdout)
        if not all(x.get("success") for x in status):
            raise RuntimeError("cannot select intended compositor output")
        x, y = selected["rect"]["x"], selected["rect"]["y"]
        if (selected["rect"]["width"], selected["rect"]["height"]) != (w, h):
            raise RuntimeError("unexpected compositor logical output dimensions")
        pointer = lab.directory / "pointer.pipe"
        away, edge_at = (x + 25, y + 20), (x + w // 2, y + h - 1)
        bar, menu = f"{x},{y+754} {w}x46", f"{x+220},{y+8} 400x130"
        field, search = f"{x+310},{y+95} 190x28", f"{x+576},{y+130} 288x172"
        result.update(boot=boot, outputs=outputs, edge_at=edge_at)
        install_hotkey(lab, hotkey)
        lab.shutdown_argv = config.get("shutdown", [*hotkey[:-1], "quit"])

        def hidden():
            edge.move(lab, *away)
            edge.wait_frame(lab, menu, lambda p: not bench.color_plate(p))
            edge.wait_frame(lab, bar, lambda p: not bench.color_plate(p))
            off = wake_health or (local_runtime(lab, config["off_file"]) if config.get("off_file") else None)
            if off:
                lab.wait("guarded worker actually asleep", lambda: off.is_file() and off.read_text().strip() == "off",
                         timeout=args.off_timeout)

        hidden()
        fresh_request = bench.monotonic()
        edge.move(lab, *edge_at)

        def contains_start(rows):
            try:
                bench_input.paper_plate(rows, scale=args.scale)
                return True
            except RuntimeError:
                return False

        first_bar = edge.wait_frame(lab, bar, contains_start)
        result["fresh"] = {"pointer_request_ns": fresh_request, "content": first_bar}
        refs = edge.capture(lab, "gate-reference-bar", bar)
        sx, sy = bench_input.paper_plate(refs, scale=args.scale)
        click_at = x + sx, y + sy
        start = f"{click_at[0]-12},{click_at[1]-13} 24x7"
        edge.wait_frame(lab, start, bench.color_plate)

        def visual_checkpoint(label, region):
            if args.visual:
                for frame in range(3):
                    lab.capture(lab.directory / f"visual-{label}-{frame}.png", region)
                    if frame < 2:
                        time.sleep(.15)

        # Fixed region excludes the wall clock on the far right; tray behavior
        # and search focus are gated independently, not inferred from RGB.
        visual_checkpoint("bar", f"{x},{y+754} 958x46")
        edge.move(lab, *click_at)
        pointer_command(pointer, ("click", "left"))
        edge.wait_frame(lab, menu, bench.color_plate)
        visual_checkpoint("menu", f"{x+240},{y+120} 640x580")
        glyph, full = edge.calibrate_text(lab, field) if args.scale == 1 else (None, None)
        bench_input.key(lab, keys=["Escape", "Escape"])
        hidden()

        idle0 = bench_proc.sample(group, daemon.pid)
        ctx0 = snapshot_switches(group)
        time.sleep(args.idle_s)
        idle1 = bench_proc.sample(group, daemon.pid)
        ctx1 = snapshot_switches(group)
        seconds = (idle1["t_ns"] - idle0["t_ns"]) / 1e9
        result["idle"] = {**bench.phase_metrics(idle0, idle1, [idle0, idle1]),
                          "scheduler": switch_metrics(ctx0, ctx1, seconds),
                          "pids": idle1["pids"], "coverage": idle1["coverage"],
                          "off_confirmed": bool(wake_health or config.get("off_file"))}

        def write_evidence(index, items):
            for i, raw in enumerate(items):
                (lab.directory / f"gate-{index:02}-{i}.png").write_bytes(raw)

        for idx, lane in enumerate(itertools.chain.from_iterable(
                ("edge-click", "hotkey") if i % 2 == 0 else ("hotkey", "edge-click") for i in range(args.repeats))):
            if args.block_pauses and idx:
                time.sleep(args.block_pauses)
            ev = {"lane": lane}
            result["events"].append(ev)
            evidence = []
            sampler = bench.Samples(group, daemon.pid, "software-lavapipe")
            a = sampler.sample("initial")
            sampler.thread.start()
            try:
                if lane == "edge-click":
                    ev["pointer_request_ns"] = bench.monotonic()
                    edge.move(lab, *edge_at)
                    ev["content"] = edge.wait_frame(lab, start, bench.color_plate, evidence=evidence)
                    edge.move(lab, *click_at)
                    ev["action_request_ns"] = bench.monotonic()
                    pointer_command(pointer, ("click", "left"))
                else:
                    ev["action_request_ns"] = bench.monotonic()
                    bench_input.key(lab, keys=["F10"])
                # If an early delay is requested, send exactly once without a visual menu gate.
                if args.first_key_delay_ms is None:
                    ev["menu"] = edge.wait_frame(lab, menu, bench.color_plate, evidence=evidence)
                else:
                    wait = ev["action_request_ns"] + int(args.first_key_delay_ms * 1e6) - bench.monotonic()
                    if wait > 0:
                        time.sleep(wait / 1e9)
                ev["key_request_ns"] = bench.monotonic()
                if glyph is not None:
                    bench_input.key(lab, text="t")
                    ev["first_glyph"] = edge.wait_frame(lab, field, glyph, timeout=1.5, evidence=evidence)
                    bench_input.key(lab, text="elegram")
                    ev["full_query"] = edge.wait_frame(lab, field, full, timeout=1.5, evidence=evidence)
                else:
                    bench_input.key(lab, text="telegram")
                ev["result"] = edge.wait_frame(lab, search, bench.green_icon, timeout=2, evidence=evidence)
            except (OSError, RuntimeError, subprocess.SubprocessError) as err:
                ev["miss"] = str(err)
                try:
                    edge.capture(lab, f"gate-{idx:02}-miss", f"{x},{y} {w}x{h}")
                except (OSError, RuntimeError, subprocess.SubprocessError) as err2:
                    ev["capture_error"] = str(err2)
            finally:
                b = sampler.sample("final")
                sampler.close()
                ev["active"] = bench.phase_metrics(a, b, sampler.raw)
                ev["samples"] = sampler.raw
                write_evidence(idx, evidence)
                bench.write_json(run_dir / "gate-partial.json", result)
            bench_input.key(lab, keys=["Escape", "Escape"])
            hidden()

        result["brush"] = []
        for ms in args.brush_ms:
            seen, workers, mem = [], [], []
            stop = threading.Event()
            base_pids = set(bench_proc._members(group))

            def poll():
                while not stop.is_set():
                    try:
                        workers.append((bench.monotonic(), sorted(bench_proc._members(group) - base_pids)))
                        mem.append(bench_proc.sample(group, daemon.pid))
                        a, b, pixels = bench.frame_at(lab, start)
                        seen.append({"begin_ns": a, "end_ns": b, "content": bench.color_plate(pixels)})
                    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as err:
                        seen.append({"error": str(err)})
                        return

            before = len((lab.directory / "daemon.log").read_bytes())
            observer = threading.Thread(target=poll, daemon=True)
            brush_start = bench_proc.sample(group, daemon.pid)
            observer.start()
            try:
                enter = bench.monotonic()
                edge.move(lab, *edge_at)
                until = enter + ms * 1_000_000
                time.sleep(max(0, (until - bench.monotonic()) / 1e9))
                leave = bench.monotonic()
                edge.move(lab, *away)
                time.sleep(.45)
                hidden()
            finally:
                stop.set()
                observer.join()
            brush_end = bench_proc.sample(group, daemon.pid)
            result["brush"].append(dict(
                planned_ms=ms, enter_request_ns=enter, leave_request_ns=leave,
                observed_request_ms=(leave - enter) / 1e6,
                sampled_visible=any(f.get("content") for f in seen),
                sampled_extra_pids=any(p for _, p in workers),
                observations=seen, worker_samples=workers,
                accounting=bench.phase_metrics(brush_start, brush_end, [brush_start, *mem, brush_end]),
                trace=read_trace(lab.directory / "daemon.log", offset=before)))
            bench.write_json(run_dir / "gate-partial.json", result)

        if args.tray:
            edge.move(lab, *edge_at)
            edge.wait_frame(lab, start, bench.color_plate)
            initial, updated = (117, 194, 181), (238, 40, 250)
            original = edge.capture(lab, "gate-tray-original", bar)
            mask = [(px, py) for py, row in enumerate(original) for px, rgb in enumerate(row)
                    if rgb[:3] == initial]
            if len(mask) < 24:
                raise RuntimeError("tray fixture has no visible inline Sync pixels")
            def change(on):
                lab.run("busctl", f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}", "--timeout=2s",
                        "call", "org.kde.StatusNotifierWatcher", "/Item0", "org.kde.StatusNotifierItem",
                        "BenchSetIcon", "b", str(on).lower(), capture_output=True, text=True)
            def same_spots(rows, rgb):
                return sum(rows[py][px][:3] == rgb for px, py in mask)
            def activations():
                row = lab.run(
                    "busctl", f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}", "--timeout=2s",
                    "call", "org.kde.StatusNotifierWatcher", "/Item0", "org.kde.StatusNotifierItem",
                    "BenchActivations", capture_output=True, text=True).stdout.split()
                if len(row) != 2 or row[0] != "u":
                    raise RuntimeError(f"unrecognized fixture counter: {row}")
                return int(row[1])

            try:
                change(True)
                changed = edge.wait_frame(lab, bar, lambda rows: same_spots(rows, updated) >= 16)
                new = edge.capture(lab, "gate-tray-updated", bar)
                points = [(px, py) for px, py in mask if new[py][px][:3] == updated]
                if len(points) < 16:
                    raise RuntimeError("tray input location has no updated SNI pixels")
                count = activations()
                local_x = sum(px for px, _ in points) / len(points)
                local_y = sum(py for _, py in points) / len(points)
                edge.move(lab, x + round(local_x / args.scale),
                          y + 754 + round(local_y / args.scale))
                pointer_command(pointer, ("click", "left"))
                lab.wait("exactly one real SNI activation", lambda: activations() == count + 1, timeout=2)
                result["tray"] = {"visible_update": changed,
                                  "activate_count_delta": activations() - count}
                bench.write_json(run_dir / "gate-partial.json", result)
            finally:
                # The reference was captured with the pointer at the edge,
                # not over a tray control. Reestablish the same geometry and
                # hover state before comparing RGB after the action.
                edge.move(lab, *edge_at)
                change(False)
            try:
                restored = edge.wait_frame(lab, bar, lambda rows: same_spots(rows, initial) >= 9 * len(mask) // 10)
            except RuntimeError:
                edge.capture(lab, "gate-tray-restore-miss", bar)
                raise
            edge.capture(lab, "gate-tray-restored", bar)
            result["tray"]["restored"] = restored
            bench.write_json(run_dir / "gate-partial.json", result)
            if args.tray_residency_proof:
                # The checkpoint starts on the same real pointer-away action
                # for every arm. Do not wait for off before sampling it.
                left_ns = bench.monotonic()
                edge.move(lab, *away)
                deadline = left_ns + 4_000_000_000
                time.sleep(max(0, (deadline - bench.monotonic()) / 1e9))
                sample = bench_proc.sample(group, daemon.pid)
                health = scope / "health" if config.get("live_guard") else None
                health_value = health.read_text().strip() if health and health.is_file() else None
                frame_begin = bench.monotonic()
                visible = bench.color_plate(edge.capture(lab, "gate-tray-four-seconds-away", start))
                worker_off = (health_value == "off" and sample["coverage"]["complete"]
                              and sample["pids"] == [daemon.pid]) if health else None
                result["tray"]["four_seconds_away"] = {
                    "pointer_away_request_ns": left_ns, "deadline_ns": deadline,
                    "memory_sample_ns": sample["t_ns"], "frame_capture_begin_ns": frame_begin,
                    "frame_capture_end_ns": bench.monotonic(), "start_visible": visible,
                    "worker_off": worker_off, "listener_health": health_value,
                    "pss_kib": sample["pss_kib"], "rss_kib": sample["rss_kib"],
                    "pids": sample["pids"], "coverage": sample["coverage"], "reasons": sample["reasons"],
                }
                bench.write_json(run_dir / "gate-partial.json", result)
            else:
                hidden()

        # The public START click above is a functional action. For the primary
        # output additionally verify a real non-destructive task action.
        if args.target_output == 0:
            log = lab.directory / config.get("dispatch_log", "hypr.log")
            expected = 'dispatch hl.dsp.focus({window = "address:0xc00"})'
            previous = log.read_text().splitlines().count(expected)
            edge.move(lab, *edge_at)
            edge.wait_frame(lab, start, bench.color_plate)
            edge.move(lab, click_at[0] + 48, y + h - 23)
            pointer_command(pointer, ("click", "left"))
            lab.wait("one safe mock task focus", lambda: log.read_text().splitlines().count(expected)
                     == previous + 1, timeout=2)
            result["safe_action"] = expected
            if args.tray_residency_proof:
                checkpoint = result["tray"]["four_seconds_away"]
                woke = bench_proc.sample(group, daemon.pid)
                checkpoint["safe_replay_pids"] = woke["pids"]
                checkpoint["safe_replay_worker_present"] = (
                    woke["coverage"]["complete"] and any(pid != daemon.pid for pid in woke["pids"])
                    if config.get("live_guard") else None)
                bench.write_json(run_dir / "gate-partial.json", result)
                if config.get("require_post_tray_off") and not (
                        checkpoint["worker_off"] is True and not checkpoint["start_visible"]
                        and checkpoint["pss_kib"] is not None and checkpoint["rss_kib"] is not None
                        and checkpoint["safe_replay_worker_present"] is True):
                    raise RuntimeError("fixed arm failed post-tray off → wake proof (checkpoint preserved)")
        trace = read_trace(lab.directory / "daemon.log")
        result["trace"] = trace
        for ev in [result["fresh"], *result["events"]]:
            if "pointer_request_ns" not in ev or "content" not in ev:
                continue
            ev["wayland_enter_ns"] = unique_enter(
                trace, ev["pointer_request_ns"], ev["content"]["capture_end_ns"])
            ev["enter_provenance"] = "listener monotonic trace" if ev["wayland_enter_ns"] is not None else "unavailable"
        bench.write_json(run_dir / "gate-partial.json", result)
    return result


def read_trace(path, offset=0):
    events = []
    with path.open("rb") as stream:
        stream.seek(offset)
        for line in stream:
            if not line.startswith(b"rshell-wake "):
                continue
            try:
                row = json.loads(line[len(b"rshell-wake "):])
            except (UnicodeError, ValueError):
                continue
            if type(row.get("t_ns")) is int and isinstance(row.get("event"), str):
                events.append(row)
    return events


def unique_enter(trace, low, high):
    events = [e["t_ns"] for e in trace if e["event"] == "edge_enter" and low <= e["t_ns"] <= high]
    return events[0] if len(events) == 1 else None


def summaries(rows):
    results = {}
    for arm in sorted({r["arm"] for r in rows}):
        rs = [r for r in rows if r["arm"] == arm]
        row = dict(trial_count=len(rs), complete_trials=sum("error" not in r for r in rs))
        checkpoints = [r["tray"]["four_seconds_away"] for r in rs
                       if "four_seconds_away" in r.get("tray", {})]
        if checkpoints:
            row["post_tray_4s"] = {
                "checkpoints": len(checkpoints),
                "start_visible": sum(c["start_visible"] for c in checkpoints),
                "worker_off": sum(c["worker_off"] is True for c in checkpoints),
                "worker_status_unavailable": sum(c["worker_off"] is None for c in checkpoints),
                "safe_task_dispatches": sum(bool(r.get("safe_action")) for r in rs),
                "pss_kib": bench.numeric_summary(c["pss_kib"] for c in checkpoints),
                "rss_kib": bench.numeric_summary(c["rss_kib"] for c in checkpoints),
            }
        row["hidden_idle"] = {
            k: bench.numeric_summary(r.get("idle", {}).get(k) for r in rs)
            for k in ("cpu_tree_cores", "rss_kib_median_sampled", "pss_kib_median_sampled",
                      "rss_kib_peak_sampled", "pss_kib_peak_sampled")
        }
        row["hidden_idle"]["observed_off_trials"] = sum(bool(r.get("idle", {}).get("off_confirmed")) for r in rs)
        row["hidden_idle"]["voluntary_switches_per_s"] = bench.numeric_summary(
            r.get("idle", {}).get("scheduler", {}).get("voluntary_switches_per_s") for r in rs)
        brushes = [b for r in rs for b in r.get("brush", [])]
        row["brush"] = {
            str(ms): {"attempts": len(sub), "sampled_visible": sum(b["sampled_visible"] for b in sub),
                      "sampled_extra_pids": sum(b["sampled_extra_pids"] for b in sub),
                      "trace_spawn": sum(any(e["event"] == "spawn" for e in b["trace"]) for b in sub),
                      **{k: bench.numeric_summary(b.get("accounting", {}).get(k) for b in sub)
                         for k in ("cpu_tree_ms","pss_kib_peak_sampled","rss_kib_peak_sampled")}}
            for ms in sorted({b["planned_ms"] for b in brushes})
            if (sub := [b for b in brushes if b["planned_ms"] == ms])
        }
        first = [r["fresh"] for r in rs if "fresh" in r]
        row["first_unprimed_edge_request_ms"] = bench.numeric_summary(
            (e["content"]["capture_end_ns"] - e["pointer_request_ns"]) / 1e6 for e in first)
        row["first_unprimed_actual_enter_ms"] = bench.numeric_summary(
            (e["content"]["capture_end_ns"] - e["wayland_enter_ns"]) / 1e6
            for e in first if e.get("wayland_enter_ns") is not None)
        for lane in ("edge-click", "hotkey"):
            all_events = [e for r in rs for e in r.get("events", []) if e["lane"] == lane]
            stats = {"attempts": len(all_events), "misses": sum(bool(e.get("miss")) for e in all_events)}
            pairs = dict(edge_request=("content", "pointer_request_ns"),
                         edge_enter=("content", "wayland_enter_ns"),
                         action_menu=("menu", "action_request_ns"),
                         edge_first_glyph=("first_glyph", "pointer_request_ns"),
                         action_first_glyph=("first_glyph", "action_request_ns"),
                         key_first_glyph=("first_glyph", "key_request_ns"),
                         action_full_query=("full_query", "action_request_ns"),
                         action_result=("result", "action_request_ns"))
            for k, (end, start) in pairs.items():
                stats[k + "_ms"] = bench.numeric_summary(
                    (e[end]["capture_end_ns"] - e[start]) / 1e6 for e in all_events
                    if end in e and e.get(start) is not None)
            stats["last_absent_capture_since_actual_enter_ms"] = bench.numeric_summary(
                (e["content"]["last_absent_capture"][0] - e["wayland_enter_ns"]) / 1e6
                for e in all_events if e.get("wayland_enter_ns") is not None
                and e.get("content", {}).get("last_absent_capture")
                and e["content"]["last_absent_capture"][0] >= e["wayland_enter_ns"])
            for k in ("cpu_tree_cores", "pss_kib_peak_sampled", "rss_kib_peak_sampled"):
                stats["active." + k] = bench.numeric_summary(e.get("active", {}).get(k) for e in all_events)
            row[lane] = stats
        results[arm] = row
    return results


def compare_visuals(out, control, arms, blocks):
    def frames(block, label, scope):
        paths = [out / f"block-{block:03}" / label / f"visual-{scope}-{i}.png"
                 for i in range(3)]
        return [bench.decode_png(p.read_bytes()) for p in paths] if all(p.is_file() for p in paths) else None

    result = []
    for block in range(1, blocks + 1):
        for scope in ("bar", "menu"):
            reference = frames(block, control, scope)
            if reference is None:
                continue
            for arm in arms:
                if arm == control:
                    continue
                actual = frames(block, arm, scope)
                if actual is not None:
                    result.append(dict(block=block, scope=scope, base=control, arm=arm,
                                       **bench.pixel_difference(reference, actual)))
    return result


def block_order(arms, block):
    shift = ((block - 1) // 2) % len(arms)
    rotated = arms[shift:] + arms[:shift]
    return rotated if block % 2 else tuple(reversed(rotated))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for k in ("config", "pointer", "keyboard", "tray", "out", "compositor-wrapper"):
        parser.add_argument("--" + k, type=lambda s: Path(s).resolve(),
                            required=k not in {"tray", "compositor-wrapper"})
    parser.add_argument("--pairs", type=int, default=2, choices=range(1, 21))
    parser.add_argument("--repeats", type=int, default=3, choices=range(1, 17))
    parser.add_argument("--outputs", type=int, choices=(1, 2), default=1)
    parser.add_argument("--target-output", type=int, choices=(0, 1), default=0)
    parser.add_argument("--scale", type=float, choices=(1., 1.25), default=1.)
    parser.add_argument("--idle-s", type=float, default=4.)
    parser.add_argument("--off-timeout", type=float, default=16.)
    parser.add_argument("--block-pauses", type=float, default=0.)
    parser.add_argument("--first-key-delay-ms", type=int, choices=(0, 8, 16, 33, 50, 67))
    parser.add_argument("--brush-ms", type=int, action="append", default=[])
    parser.add_argument("--visual", action="store_true")
    parser.add_argument("--tray-residency-proof", action="store_true",
                        help="focused SNI lane: fixed four-second checkpoint then safe task replay")
    args = parser.parse_args()
    if args.target_output >= args.outputs or not 1 <= args.idle_s <= 120 or not 1 <= args.off_timeout <= 120:
        parser.error("require an existing output and 1–120s idle/off time")
    if args.scale != 1 and args.first_key_delay_ms is not None:
        parser.error("first-glyph pixel calibration is only validated at 1×")
    if args.tray_residency_proof and (not args.tray or args.outputs != 1 or args.scale != 1):
        parser.error("--tray-residency-proof requires the 1× primary output and a tray fixture")
    if any(not 1 <= ms <= 200 for ms in args.brush_ms):
        parser.error("brush duration must be in 1..200 ms")
    args.renderer = "software-lavapipe"
    spec = json.loads(args.config.read_text())
    if (not isinstance(spec, dict) or not 2 <= len(spec) <= 8
            or any(not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9-]{0,24}", label) for label in spec)):
        parser.error("config requires 2–8 uniquely labeled safe arm names")
    for profile in spec.values():
        command(profile["launch"]); command(profile["hotkey"])
        if "shutdown" in profile:
            command(profile["shutdown"])
        elif profile["hotkey"][-1] != "toggle":
            parser.error("non-standard hotkey command requires explicit shutdown argv")
        env = profile.get("env", {})
        allowed = {"RSHELL_LIVE_SLEEP_POLICY", "RSHELL_LIVE_SLEEP_DWELL_MS", "RSHELL_LIVE_SLEEP_TRACE"}
        if any(not (k in allowed or k.startswith("RSHELL_EDGE_TEST_")) or not isinstance(v, str)
               for k, v in env.items()):
            parser.error("environment overrides are limited to test/policy values")
        log_name = profile.get("dispatch_log", "hypr.log")
        if Path(log_name).name != log_name or not log_name.endswith(".log"):
            parser.error("mock dispatch log must be a private .log basename")
        if profile.get("require_post_tray_off") and (not args.tray_residency_proof or not profile.get("live_guard")):
            parser.error("post-tray off requirement only applies to guarded arms in the focused lane")
        if profile.get("live_guard") and args.compositor_wrapper is None:
            parser.error("live guard requires the isolated same-peer compositor wrapper")
    bench.hosted_only()
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.match("lvp_icd*.json") or not icd.is_file():
        parser.error("set VK_DRIVER_FILES to a Lavapipe ICD")
    args.out.mkdir(parents=True, exist_ok=False)
    digests = {k: bench.file_digest(p) for k, p in vars(args).items()
               if isinstance(p, Path) and p.is_file()}
    for arm, profile in spec.items():
        for k in ("launch", "hotkey", "shutdown"):
            for arg in profile.get(k, []):
                p = Path(arg)
                if p.is_absolute() and p.is_file():
                    digests[f"{arm}:{k}:{arg}"] = bench.file_digest(p)
    bench.write_json(args.out / "metadata.json", dict(
        machine=bench.machine_info(args), hashes=digests, configuration=spec,
        topology=[args.outputs, args.target_output, args.scale], repeats=args.repeats,
        pairs=args.pairs, brush_ms=args.brush_ms, first_key_delay_ms=args.first_key_delay_ms,
        tray_residency_wait_s=4 if args.tray_residency_proof else None,
        measurement=("one same-job paired crossover; rotated blocks and reversed consecutive order; "
                     "capture-end is a post-readback upper bound; "
                     "actual compositor edge enters only reported with unique listener trace; "
                     "context switches not kernel wakeups; no physical VRAM") ))
    rows = []
    for n in range(1, args.pairs + 1):
        for arm in block_order(tuple(spec), n):
            print(f"live Wayland gate: block {n}/{args.pairs}, arm {arm}", flush=True)
            try:
                row = trial(args, arm, n, spec[arm])
            except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as err:
                p = args.out / f"block-{n:03}" / arm / "gate-partial.json"
                row = json.loads(p.read_text()) if p.is_file() else {"block": n, "arm": arm, "events": []}
                row["error"] = str(err)
            rows.append(row)
            with (args.out / "trials.jsonl").open("a") as out:
                out.write(json.dumps(row, allow_nan=False) + "\n")
    bench.write_json(args.out / "summary.json", summaries(rows))
    if args.visual:
        control = "stock" if "stock" in spec else next(iter(spec))
        bench.write_json(args.out / "visual-pairs.json",
                         compare_visuals(args.out, control, tuple(spec), args.pairs))
    return int(any("error" in r or any(e.get("miss") for e in r["events"]) for r in rows))


if __name__ == "__main__":
    raise SystemExit(main())
