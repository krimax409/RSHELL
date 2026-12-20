#!/usr/bin/env python3
"""Capture actual legacy GPUI for visual comparison, with the Native preview fixture."""
import argparse
from pathlib import Path

import bench_github as bench
from bench_classic_parity import H, W, commit_png, observed, rectangle, rgb_count
from ui_lab import is_socket, open_lab, pointer_command
from ui_live_preview import A, B, prepare_source, target_node


def run(args, scale):
    def prepare(lab, mock):
        source["id"], source["control"] = prepare_source(lab, mock, args.preview_target, "--damage-on-change")

    source = {}
    folder = args.out / str(scale) / "gpui"
    with open_lab(
        args.gpui, size=(W, H), fixture="bar-worst", pointer=args.pointer, keyboard=args.keyboard,
        defer_daemon=True, artifacts=folder, prepare_fixture=prepare, output_scale=scale,
        bar={"autohide": False, "live_preview": "always"},
    ) as lab:
        bench.configure_gpu_policy(lab.env, "default")
        lab.spawn("daemon", args.gpui, "daemon")
        lab.wait("legacy GPUI socket", lambda: is_socket(lab.ipc))
        log = lab.directory / "daemon.log"
        lab.wait("GPUI warmed capture of this exact Wayland target",
                 lambda: f'preview: {source["id"]} ->' in log.read_text(), timeout=12)
        # One task: the existing GPUI live-preview test locates it 23 px
        # past center. Real client geometry is entirely above the crop.
        pos = (W // 2 + 23, H - 20)
        region = rectangle((pos[0] - 230, 455, 460, H - 495))
        fifo = lab.directory / "pointer.pipe"
        def show(name, color):
            shot = observed(lab, region, lambda rows: rgb_count(rows, color) > 1000)
            commit_png(lab, name, shot)
        observed(lab, region, lambda rows: rgb_count(rows, A) == 0 and rgb_count(rows, B) == 0)
        pointer_command(fifo, ("abs", str(pos[0]), str(pos[1])))
        lab.wait("GPUI started a live capture for the same toplevel",
                 lambda: f'preview: live {source["id"]} start (poll false)' in log.read_text())
        show("gpui-reference-a", A)
        update = source["control"].with_suffix(".next")
        update.write_text("B\n")
        update.replace(source["control"])
        show("gpui-reference-b", B)
        if not (node := target_node(lab)) or not node.get("focused"):
            raise RuntimeError("legacy preview stole focus from the source")
    bench.write_json(folder / "result.json", {"renderer": "legacy GPUI", "scale": scale,
                                              "sway_actual": bench.command_text("sway", "--version"),
                                              "binary": bench.file_digest(args.gpui),
                                              "live_frames": True, "source_focus_kept": True})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("gpui", "pointer", "keyboard", "preview-target", "out"):
        parser.add_argument("--" + name, type=lambda s: Path(s).resolve(), required=True)
    args = parser.parse_args()
    bench.hosted_only()
    for scale in (1., 1.25):
        run(args, scale)


if __name__ == "__main__":
    main()
