#!/usr/bin/env python3
"""Exercise Native Classic pins inside the existing authenticated CI-only Wayland lab."""
import argparse
import json
import os
from pathlib import Path

import bench_input
from bench_github import hosted_only
from bench_classic_parity import BASE_REGIONS, H, W, native_lab_env, observed, paper, rectangle
from ui_lab import is_socket, open_lab, pointer_command


def run(cli, pointer, keyboard, artifacts, scale):
    with open_lab(
        cli, size=(W, H), fixture="bar-worst", pointer=pointer, keyboard=keyboard,
        extra_apps=0, defer_daemon=True, artifacts=artifacts, output_scale=scale,
        bar={"autohide": True, "seconds": False}, menu={"scale": 1.0},
    ) as lab:
        lab.env.update(native_lab_env(lab))
        state = lab.directory / "state/rshell/start-menu.json"
        initial = ["sample-notes", "sample-terminal"]
        updated = ["sample-telegram", *initial]
        reordered = ["sample-terminal", "sample-telegram", "sample-notes"]
        badge = rectangle(BASE_REGIONS["menu-badge"])

        def point(x, y):
            pointer_command(lab.directory / "pointer.pipe",
                            ("abs", str((W - 640) // 2 + x), str(H - 40 - 12 - 720 + y)))

        def button(op):
            pointer_command(lab.directory / "pointer.pipe", (op, "left"))

        def trace():
            return (lab.directory / "daemon.log").read_text()

        def trace_count(event):
            return sum(line.startswith(event) for line in trace().splitlines())

        def contents():
            return json.loads(state.read_text())

        def expect(pins):
            lab.wait("persistent pinned order", lambda: contents()["pinned"] == pins)
            assert contents()["recent"] == []

        def shown():
            observed(lab, badge, paper)
            lab.wait("launcher focus", lambda: "classic-keyboard-focus generation=" in trace())

        def stop():
            proc = lab.services["daemon"]
            lab.run(cli, "quit", "--classic-lab")
            assert proc.wait(timeout=6) == 0
            del lab.services["daemon"]
            lab.wait("old daemon socket removed", lambda: not lab.ipc.exists())

        def start():
            lab.shutdown_argv = (cli, "quit", "--classic-lab")
            lab.spawn("daemon", cli, "show", "--classic-lab")
            lab.wait("guarded native IPC", lambda: is_socket(lab.ipc))
            shown()

        def move(src, dest):
            started = trace_count("classic-pinned-drag-start")
            point(*src)
            button("down")
            point(*dest)
            lab.wait("pointer motion established a drag",
                     lambda: trace_count("classic-pinned-drag-start") == started + 1)

        assert contents()["pinned"] == initial
        start()
        point(70, 165)
        button("down")
        point(73, 165)
        button("up")
        observed(lab, badge, lambda rows: not paper(rows))
        lab.wait("short pointer motion activates the original pin exactly once",
                 lambda: trace_count("classic-launch app=sample-notes ") == 1)
        lab.run(cli, "show", "--classic-lab")
        shown()
        move((160, 315), (37, 165))
        bench_input.key(lab, keys=["Escape"])
        button("up")
        shown()
        expect(initial)
        move((160, 315), (620, 8))
        button("up")
        shown()
        expect(initial)
        move((160, 315), (37, 165))
        button("up")
        expect(updated)
        shown()
        move((270, 165), (37, 165))
        button("up")
        expect(reordered)
        shown()
        assert trace_count("classic-launch ") == 1, trace()
        stop()
        start()
        expect(reordered)
        move((70, 165), (315, 165))
        button("up")
        expect(["sample-telegram", "sample-notes", "sample-terminal"])
        shown()
        # The centre of a tile creates a folder with the same keys/order
        # as GPUI, not a launch or a before/after approximation.
        move((170, 165), (75, 165))
        group = {"name": "Папка", "apps": ["sample-telegram", "sample-notes"]}
        button("up")
        expect([group, "sample-terminal"])
        shown()
        assert trace_count("classic-launch ") == 0, trace()
        lab.capture(lab.directory / "pinned-drag-final.png")
        (lab.directory / "pinned-drag.json").write_text(json.dumps(
            {"scale": scale, "short_click": True, "escape_cancel": True,
             "outside_cancel": True, "restart_order": True, "center_groups": True,
             "extra_launches": 0, "pinned": contents()["pinned"]},
            indent=2,
        ))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--pointer", type=Path, required=True)
    parser.add_argument("--keyboard", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--scale", type=float, choices=[1.0, 1.25], default=1.0)
    args = parser.parse_args()
    hosted_only()
    args.out.mkdir(parents=True, exist_ok=False)
    # Retain argv[0] as the real installed start-menu user entrypoint.
    alias = args.cli.absolute()
    if not os.access(alias, os.X_OK):
        parser.error("packaged start-menu is not executable")
    run(alias, args.pointer.resolve(strict=True),
        args.keyboard.resolve(strict=True), args.out, args.scale)


if __name__ == "__main__":
    main()
