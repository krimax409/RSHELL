#!/usr/bin/env python3
"""Pair A/B on a real Wayland window capture, with mock Hyprland IPC."""
import argparse
import json
import os
from pathlib import Path
import time

import bench_github as bench
from bench_residency import plan
from gridlines import read_png
from ui_lab import is_socket, open_lab, pointer_command
from ui_smoke import rgb_count

TARGET = "rshell-live-preview-target"
A = (239, 36, 181)
B = (18, 218, 234)
PROTOCOLS = ("ext_foreign_toplevel_list_v1",
             "ext_foreign_toplevel_image_capture_source_manager_v1",
             "ext_image_copy_capture_manager_v1")


def target_node(lab):
    result = lab.run("swaymsg", "-t", "get_tree", capture_output=True, text=True)
    queue = [json.loads(result.stdout)]
    while queue:
        node = queue.pop()
        if node.get("app_id") == TARGET and node.get("foreign_toplevel_identifier"):
            return node
        queue.extend(node.get("nodes", ()))
        queue.extend(node.get("floating_nodes", ()))
    return None


def prepare_source(lab, mock, fixture):
    registry = lab.run("wayland-info", capture_output=True, text=True).stdout
    (lab.directory / "wayland-registry.log").write_text(registry)
    missing = [name for name in PROTOCOLS if name not in registry]
    if missing:
        raise RuntimeError(f"compositor lacks per-window capture: {missing}")
    control = lab.directory / "target-color"
    control.write_text("A\n")
    lab.spawn("preview-target", fixture, control)
    lab.wait("xdg-toplevel with a foreign-toplevel identifier", lambda: target_node(lab))
    lab.run("swaymsg", f'[app_id="{TARGET}"] floating enable, border none, move position 40 px 40 px',
            capture_output=True, text=True)

    def geometry():
        node = target_node(lab)
        if node:
            r = node["rect"]
            # Keep the original colored surface entirely above the card assertion.
            if (r["width"] > 358 and r["height"] > 202 and
                    0 <= r["x"] <= 120 and 0 <= r["y"] <= 80 and
                    r["y"] + r["height"] < 455):
                return node
        return None

    node = lab.wait("positioned source outside the preview crop", geometry)
    rect = node["rect"]
    contents = json.loads(mock.read_text())
    workspace = {"id": 1, "name": "1"}
    contents["workspaces"] = [dict(workspace, monitor="HEADLESS-1", windows=1)]
    contents["clients"] = [{
        "address": "0xcafe", "mapped": True, "hidden": False, "class": TARGET,
        "initialClass": TARGET, "title": node["name"], "stableId": node["foreign_toplevel_identifier"],
        "workspace": workspace, "monitor": 0, "fullscreen": 0, "pid": node["pid"],
        "at": [rect["x"], rect["y"]], "size": [rect["width"], rect["height"]],
    }]
    contents["activewindow"] = "0xcafe"
    contents["urgent"] = []
    mock.write_text(json.dumps(contents))
    return node["foreign_toplevel_identifier"], control


def trial(args, role, number, scale):
    found = {}

    def prepare(lab, mock):
        found["identifier"], found["control"] = prepare_source(lab, mock, args.fixture)

    binary = args.binary
    with bench.daemon_group() as (group, membership), open_lab(
        binary, size=bench.SIZE, pointer=args.pointer, keyboard=args.keyboard, defer_daemon=True,
        tray_count=0, bar={"autohide": True, "live_preview": "always"}, output_scale=scale,
        artifacts=args.out / "frames" / f"{scale:g}x" / role / f"pair-{number:02}", prepare_fixture=prepare,
    ) as lab:
        bench.configure_gpu_policy(lab.env, "default")
        lab.env.pop("RSHELL_HIDDEN_BAR_MODE", None)
        if role == "candidate":
            lab.env["RSHELL_HIDDEN_BAR_MODE"] = "hybrid"
        daemon, _, boot = bench.gated_launch(lab, group, membership)
        lab.wait("RSHELL socket", lambda: is_socket(lab.ipc))
        width, height = lab.size
        stable_id = found["identifier"]
        log = lab.directory / "daemon.log"
        lab.wait("first warm still image", lambda: f"preview: {stable_id} ->" in log.read_text())
        pointer_command(lab.directory / "pointer.pipe", ("abs", str(width // 2), str(height - 1)))
        bench.first_frame(lab, "bar revealed at edge", bench.BAR, bench.color_plate, time.monotonic_ns())
        region = f"{width // 2 - 205},460 460x272"

        def colors(name):
            path = lab.directory / f"{name}.png"
            lab.capture(path, region)
            rows = read_png(path)
            return rgb_count(rows, A), rgb_count(rows, B)

        def absent(name):
            return max(colors(name)) < 60

        if not absent("before-hover"):
            raise RuntimeError("capture colors already present in preview crop with no hover")
        sampler = bench.Samples(group, daemon.pid, "software-lavapipe")
        pre_idle = sampler.sample("warm_idle:start")
        sampler.thread.start()
        phases = {}
        fifo = lab.directory / "pointer.pipe"
        try:
            time.sleep(1)
            phases["warm_idle"] = (pre_idle, sampler.sample("warm_idle:end"))
            # With one task, centered section = Start(40) + gap(6) + task(44).
            # Its first task cell center is 23 pixels right of the output midpoint.
            start = sampler.sample("hover:start")
            pointer_command(fifo, ("abs", str(width // 2 + 23), str(height - 20)))
            lab.wait("real live stream started",
                     lambda: f"preview: live {stable_id} start (poll false)" in log.read_text())
            lab.wait("first image in open preview", lambda: colors("preview-a")[0] > 1000)
            end = sampler.sample("hover:first-visible")
            phases["first_preview"] = (start, end)
            # No pointer movement or IPC reopen between frames A and B.
            start = sampler.sample("changed:start")
            update = found["control"].with_suffix(".next")
            update.write_text("B\n")
            update.replace(found["control"])
            lab.wait("second color in the same live card",
                     lambda: (lambda counts: counts[1] > 1000 and counts[0] < 60)(colors("preview-b")))
            phases["color_update"] = (start, sampler.sample("changed:visible"))
            start = sampler.sample("live_hold:start")
            time.sleep(1)
            phases["live_hold"] = (start, sampler.sample("live_hold:end"))
            if not (node := target_node(lab)) or not node.get("focused"):
                raise RuntimeError("hover preview stole keyboard focus from its source")
            pointer_command(fifo, ("abs", "20", "20"))
            lab.wait("preview gone after pointer left", lambda: absent("after-leave"))
            start = sampler.sample("closed:start")
            time.sleep(1)
            phases["after_close"] = (start, sampler.sample("closed:end"))
        finally:
            sampler.close()
        measured = {key: bench.phase_metrics(a, b, sampler.raw) for key, (a, b) in phases.items()}
        for key, numbers in measured.items():
            if numbers["pss_kib_median_sampled"] is None or numbers["cpu_tree_ms"] is None:
                raise RuntimeError(f"missing complete daemon accounting in {key}")
        return {"role": role, "pair": number, "scale": scale, "phases": measured, "samples": sampler.raw,
                "digest": bench.file_digest(binary)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "pointer", "keyboard", "fixture", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--app-sha", required=True)
    parser.add_argument("--pairs", type=int, choices=range(1, 9), default=2)
    args = parser.parse_args()
    args.renderer = "software-lavapipe"
    bench.hosted_only()
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.match("lvp_icd*.json") or not icd.is_file():
        parser.error("set VK_DRIVER_FILES to a Lavapipe ICD")
    for name in ("binary", "pointer", "keyboard", "fixture", "out"):
        setattr(args, name, getattr(args, name).resolve())
    args.out.mkdir(parents=True, exist_ok=False)
    bench.write_json(args.out / "metadata.json", {
        "scope": "Real Wayland per-window SHM capture: Sway 1.12 with mock Hyprland IPC; not native GPU",
        "machine": bench.machine_info(args), "sway_actual": bench.command_text("sway", "--version"),
        "app_sha": args.app_sha, "binary_sha256": bench.file_digest(args.binary),
        "note": "Tests real visible live updates, not off-screen cached-only display.",
    })
    trials = []
    for scale in (1.0, 1.25):
        for number, role in plan(args.pairs):
            print(f"Live preview: {scale:g}x pair {number}/{args.pairs} {role}", flush=True)
            result = trial(args, role, number, scale)
            trials.append(result)
            with (args.out / "trials.jsonl").open("a") as out:
                out.write(json.dumps(result, allow_nan=False) + "\n")
    fields = ("elapsed_ms", "cpu_tree_cores", "pss_kib_median_sampled", "rss_kib_median_sampled")
    values = {f"{scale:g}x": {
        phase: {field: {
            role: bench.numeric_summary([r["phases"][phase][field] for r in trials
                                         if r["role"] == role and r["scale"] == scale])
            for role in ("base", "candidate")} for field in fields}
        for phase in trials[0]["phases"]} for scale in (1.0, 1.25)}
    bench.write_json(args.out / "summary.json", values)


if __name__ == "__main__":
    main()
