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
ORDERS = tuple(itertools.permutations(ROLES))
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


def scenario(args, role, block):
    binary = getattr(args, f"{role}_app", None) or getattr(args, f"{role}_edge")
    worker = getattr(args, f"{role}_worker", None)
    width, height = bench.SIZE
    x0 = args.target_output * width
    broad_bar = f"{x0},{height-46} {width}x46"
    menu = f"{x0+220},8 400x130"
    search = f"{x0+576},130 288x172"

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
        prepare_fixture=prepare, artifacts=out,
    ) as lab:
        lab.env.pop("START_MENU_DEBUG", None)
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
        move(lab, *click_at)
        pointer_command(pointer, ("click", "left"))
        wait_frame(lab, menu, bench.color_plate)
        bench_input.key(lab, text="telegram")
        wait_frame(lab, search, bench.green_icon)
        bench_input.key(lab, keys=["Escape", "Escape"])
        move(lab, *away)
        wait_frame(lab, menu, lambda rows: not bench.color_plate(rows))
        for i in range(args.outputs):
            wait_frame(lab, f"{i*width},{height-46} {width}x46", lambda rows: not bench.color_plate(rows))

        attempts = []
        for wake in range(args.wakes):
            if (role == "v1" or (role == "improved" and args.improved_control)) and wake == 0:
                bench.require_ack(control, "sleep")
                lab.wait("worker absent", lambda: not lab.ipc.exists())
            idle0 = bench_proc.sample(group, daemon.pid)
            if wake == 0:
                time.sleep(args.idle_s)
            idle1 = bench_proc.sample(group, daemon.pid)
            maps = bench_maps.sample(group, daemon.pid, raw=out / "proc-hidden") if wake == 0 else None
            sampler = bench.Samples(group, daemon.pid, "software-lavapipe")
            initial = sampler.sample("wake:before")
            sampler.thread.start()
            evidence = []
            event = {"wake": wake, "hidden_idle": bench.phase_metrics(idle0, idle1, [idle0, idle1]),
                     "hidden_maps": maps, "click_at": click_at, "edge_at": edge}
            try:
                event["edge_ns"] = bench.monotonic()
                move(lab, *edge)
                event["edge_fifo_return_ns"] = bench.monotonic()
                ch = wait_frame(lab, tight, plate, evidence=evidence)
                event["first_start_pixels"] = ch
                move(lab, *click_at)
                event["click_ns"] = bench.monotonic()
                pointer_command(pointer, ("click", "left"))
                event["click_fifo_return_ns"] = bench.monotonic()
                event["first_menu_pixels"] = wait_frame(lab, menu, bench.color_plate, timeout=1.5, evidence=evidence)
                event["keyboard_ns"] = bench.monotonic()
                bench_input.key(lab, text="telegram")
                event["keyboard_helper_ack_ns"] = bench.monotonic()
                event["first_confirmed_search_pixels"] = wait_frame(lab, search, bench.green_icon, timeout=1.5, evidence=evidence)
                event["miss"] = None
            except RuntimeError as err:
                event["miss"] = str(err)
            finally:
                final = sampler.sample("wake:after")
                sampler.close()
            for i, raw in enumerate(evidence):
                (lab.directory / f"wake-{wake}-first-{i}.png").write_bytes(raw)
            event["active"] = bench.phase_metrics(initial, final, sampler.raw)
            event["active_samples"] = sampler.raw
            capture(lab, f"wake-{wake}-menu-or-miss", f"{x0},0 {width}x{height}")
            bench_input.key(lab, keys=["Escape", "Escape"])
            move(lab, *click_at)
            # Sample observed ready-visible idle separately (never fold into wake).
            try:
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
        return {"role": role, "block": block, "boot": boot, "outputs": active,
                "calibration_edge_ns": before_cal, "calibration_first_bar": first_cal, "wakes": attempts}


def summary(rows):
    result = {}
    for role in ROLES:
        result[role] = {}
        for wake in sorted({i["wake"] for r in rows for i in r["wakes"]}):
            events = [i for r in rows if r["role"] == role for i in r["wakes"] if i["wake"] == wake]
            measures = {"n": len(events), "misses": sum(bool(e["miss"]) for e in events)}
            for end in ("first_start_pixels", "first_menu_pixels", "first_confirmed_search_pixels"):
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
                            required=name not in {"improved-app", "improved-edge", "improved-worker"})
    parser.add_argument("--improved-env", action="append", default=[], metavar="KEY=VALUE")
    parser.add_argument("--improved-control", action="store_true", help="use explicit edge-control sleep on candidate")
    parser.add_argument("--pairs", type=int, default=6, choices=range(1, 25))
    parser.add_argument("--wakes", type=int, default=2, choices=range(1, 9))
    parser.add_argument("--idle-s", type=float, default=4)
    parser.add_argument("--visible-idle-s", type=float, default=1)
    parser.add_argument("--scale", type=float, choices=(1., 1.25), default=1)
    parser.add_argument("--outputs", type=int, choices=(1, 2), default=1)
    parser.add_argument("--target-output", type=int, choices=(0, 1), default=0)
    args = parser.parse_args()
    if args.target_output >= args.outputs or not 1 <= args.idle_s <= 120 or not 1 <= args.visible_idle_s <= 120:
        parser.error("require an existing output and 1–120 s idle")
    if bool(args.improved_app) == bool(args.improved_edge) or bool(args.improved_edge) != bool(args.improved_worker):
        parser.error("pass --improved-app OR (--improved-edge AND --improved-worker)")
    settings = [item.split("=", 1) for item in args.improved_env]
    if any(len(pair) != 2 or not pair[0].startswith(("RSHELL_", "START_MENU_")) for pair in settings):
        parser.error("use only RSHELL_ or START_MENU_ candidate options")
    args.improved_env = settings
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
        "blocks": args.pairs, "order": ORDERS, "wakes": args.wakes, "hidden_idle_s": args.idle_s,
        "meaning": "edge→search includes paced tester screenshots and helper IPC; capture-end is an upper bound. FIFO-return and keyboard-helper ack are not compositor delivery timestamps.",
        "visible_idle_s": args.visible_idle_s,
        "limits": "sampled frames cannot prove absence of all sub-capture-period flicker; START pixels alone are not readiness",
    })
    rows = []
    for block in range(1, args.pairs + 1):
        for role in ORDERS[(block - 1) % len(ORDERS)]:
            print(f"edge profile {args.outputs}x {args.scale}: block {block}/{args.pairs} {role}", flush=True)
            row = scenario(args, role, block)
            rows.append(row)
            with (args.out / "trials.jsonl").open("a") as out:
                out.write(json.dumps(row, allow_nan=False) + "\n")
    bench.write_json(args.out / "summary.json", summary(rows))
    visual = []
    for block in range(1, args.pairs + 1):
        for wake in range(args.wakes):
            def frames(role):
                return [read_png(args.out / f"block-{block:02d}" / role /
                                 f"wake-{wake}-settled-{i}.png") for i in range(3)]
            for role in ROLES[1:]:
                try:
                    visual.append({"block": block, "wake": wake, "against": role,
                                   **bench.pixel_difference(frames("stock"), frames(role))})
                except FileNotFoundError:
                    visual.append({"block": block, "wake": wake, "against": role,
                                   "unavailable": "a settled frame is missing"})
    bench.write_json(args.out / "visual.json", visual)


if __name__ == "__main__":
    main()
