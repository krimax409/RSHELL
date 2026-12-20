#!/usr/bin/env python3
"""Compare real launcher context and drag interactions on the isolated hosted Wayland lab."""
import argparse
import json
import os
import time
from pathlib import Path

import bench_input
from bench_github import hosted_only
from bench_classic_parity import BASE_REGIONS, H, W, native_lab_env, observed, paper, rectangle, rgb_count, PAPER
from gridlines import decode_png
from ui_lab import is_socket, open_lab, pointer_command


def run(cli, pointer, keyboard, artifacts, scale, baseline):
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

        left, top = (W - 640) // 2, H - 40 - 12 - 720
        menu_frame = rectangle((left, top, 640, 720))
        folder_header = rectangle((left + 135, top + 104, 170, 20))

        def point(x, y):
            pointer_command(lab.directory / "pointer.pipe",
                            ("abs", str(left + x), str(top + y)))

        def right(x, y):
            point(x, y)
            pointer_command(lab.directory / "pointer.pipe", ("click", "right"))

        def context_pixels(x, y):
            return rectangle((left + x + 12, top + y + 4, 150, 18))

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
        if baseline:
            area = context_pixels(70, 165)
            right(70, 165)
            for _ in range(3):
                time.sleep(.15)
                frame = lab.run("grim", "-g", area, "-", capture_output=True).stdout
                assert rgb_count(decode_png(frame), PAPER) < 70, "baseline unexpectedly displayed the flyout"
            expect(initial)
            lab.capture(lab.directory / "baseline-right-click.png", menu_frame)
            assert trace_count("classic-launch ") == 0
            (artifacts / "launcher-interactions.json").write_text(json.dumps({
                "role": "baseline", "scale": scale,
                "right_click_missing": True, "pins_unchanged": True, "no_launch": True,
            }, indent=2))
            stop()
            return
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
        point(80, 165)
        button("click")
        observed(lab, folder_header, paper)
        move((165, 215), (300, 215))
        lab.capture(lab.directory / "folder-moving-tile.png", menu_frame)
        button("up")
        reordered_inside = {"name": "Папка", "apps": ["sample-notes", "sample-telegram"]}
        expect([reordered_inside, "sample-terminal"])
        observed(lab, folder_header, paper)
        move((270, 215), (37, 165))
        button("up")
        shelf = ["sample-telegram", "sample-notes", "sample-terminal"]
        expect(shelf)
        shown()
        assert trace_count("classic-launch ") == 0, trace()
        lab.capture(lab.directory / "shelf-after-extraction.png", menu_frame)

        right(270, 165)
        lab.wait("native opens the exact app context",
                 lambda: "classic-menu-context-open app=sample-terminal" in trace())
        observed(lab, context_pixels(270, 165), paper)
        lab.capture(lab.directory / "native-right-click.png", menu_frame)
        point(70, 165)  # Underlying first pin; this click must dismiss, not launch.
        button("click")
        observed(lab, context_pixels(270, 165), lambda rows: not paper(rows))
        assert trace_count("classic-launch ") == 0, trace()
        expect(shelf)

        right(270, 165)
        observed(lab, context_pixels(270, 165), paper)
        point(293, 245)
        button("click")
        expect(shelf[:-1])

        bench_input.key(lab, text="terminal")
        observed(lab, rectangle((left + 80, top + 55, 190, 32)),
                 lambda rows: rgb_count(rows, PAPER) >= 20)
        right(62, 165)  # First search result, not a pinned tile.
        lab.wait("search row opens its own app context",
                 lambda: trace_count("classic-menu-context-open app=sample-terminal") == 3)
        observed(lab, context_pixels(62, 165), paper)
        bench_input.key(lab, keys=["Escape"])
        observed(lab, context_pixels(62, 165), lambda rows: not paper(rows))
        bench_input.key(lab, keys=["Menu"])
        lab.wait("keyboard context key on the selected result",
                 lambda: trace_count("classic-menu-context-open app=sample-terminal") == 4)
        bench_input.key(lab, keys=["End", "Return"])
        expect(shelf)
        assert trace_count("classic-launch ") == 0, trace()

        bench_input.key(lab, keys=["Menu"])
        lab.wait("context ready for the deliberate open",
                 lambda: trace_count("classic-menu-context-open app=sample-terminal") == 5)
        bench_input.key(lab, keys=["Return"])
        lab.wait("explicit Open launches exactly once",
                 lambda: trace_count("classic-launch app=sample-terminal ") == 1)
        assert trace_count("classic-launch ") == 1, trace()
        observed(lab, badge, lambda rows: not paper(rows))
        stop()
        start()
        assert contents()["pinned"] == shelf
        assert contents()["recent"] == []  # Classic lab does not persist recent history.
        lab.capture(lab.directory / "launcher-after-restart.png", menu_frame)
        (artifacts / "launcher-interactions.json").write_text(json.dumps(
            {"role": "candidate", "scale": scale, "short_click": True, "escape_cancel": True,
             "outside_cancel": True, "restart_order": True, "center_groups": True,
             "inside_folder_reorder": True, "extracted_folder_member": True,
             "right_click_and_keyboard": True, "click_dismisses_without_launch": True,
             "context_pin_unpin_and_open": True, "extra_launches": 0, "pinned": shelf},
            indent=2,
        ))
        stop()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--pointer", type=Path, required=True)
    parser.add_argument("--keyboard", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--scale", type=float, choices=[1.0, 1.25], default=1.0)
    parser.add_argument("--baseline", action="store_true")
    args = parser.parse_args()
    hosted_only()
    args.out.mkdir(parents=True, exist_ok=False)
    # Retain argv[0] as the real installed start-menu user entrypoint.
    alias = args.cli.absolute()
    if not os.access(alias, os.X_OK):
        parser.error("packaged start-menu is not executable")
    run(alias, args.pointer.resolve(strict=True),
        args.keyboard.resolve(strict=True), args.out, args.scale, args.baseline)


if __name__ == "__main__":
    main()
