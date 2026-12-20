#!/usr/bin/env python3
"""The old context action can click through after Escape; preserve a live A/B repro."""
import argparse
import json
import os
from pathlib import Path
import time

import bench_input
from bench_github import hosted_only
from bench_classic_parity import BASE_REGIONS, H, W, PAPER, native_lab_env, observed, paper, rectangle, rgb_count
from ui_lab import is_socket, open_lab, pointer_command
from gridlines import decode_png


def paper_fraction(rows):
    return rgb_count(rows, PAPER) / sum(len(row) for row in rows)


def run(cli, pointer, keyboard, output, scale, expect):
    output.mkdir(parents=True, exist_ok=False)
    left, top = (W - 640) // 2, H - 40 - 12 - 720
    panel = rectangle((left, top, 640, 720))
    x, y = 60, 150
    header = rectangle((left + x + 12, top + y + 4, 150, 18))
    field = rectangle((left + 80, top + 55, 190, 32))
    badge = rectangle(BASE_REGIONS["menu-badge"])
    launch = "classic-launch app=sample-terminal "
    with open_lab(
        cli, size=(W, H), fixture="bar-worst", pointer=pointer, keyboard=keyboard,
        extra_apps=0, defer_daemon=True, artifacts=output, output_scale=scale,
        bar={"autohide": True, "seconds": False}, menu={"scale": 1.0},
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        lab.spawn("daemon", cli, "show", "--classic-lab")
        lab.shutdown_argv = (cli, "quit", "--classic-lab")
        lab.wait("native socket", lambda: is_socket(lab.ipc))
        hl = lab.directory / "daemon.log"

        def trace():
            return hl.read_text()

        def move(px, py):
            pointer_command(lab.directory / "pointer.pipe", ("abs", str(left + px), str(top + py)))

        def button(op, side="left"):
            pointer_command(lab.directory / "pointer.pipe", (op, side))

        observed(lab, badge, paper)
        lab.wait("launcher keyboard focus", lambda: "classic-keyboard-focus generation=" in trace())
        bench_input.key(lab, text="terminal")
        observed(lab, field, lambda rows: rgb_count(rows, PAPER) >= 20)
        move(x, y)
        button("click", "right")
        lab.wait("this menu belongs to Terminal", lambda: "classic-menu-context-open app=sample-terminal" in trace())
        visible = observed(lab, header, lambda rows: paper_fraction(rows) > .70)
        move(100, 185)
        # GPUI-colored Open row and underlying result overlap at this exact
        # logical point. Wait for hover frames to settle, then require a new
        # RSHELL frame after the actual LMB press.
        time.sleep(.25)
        before_press = trace().count("frame-submitted t_ns=")
        button("down")
        lab.wait("held button caused an app frame",
                 lambda: trace().count("frame-submitted t_ns=") > before_press)
        lab.capture(lab.directory / "held-open-action.png", panel)
        bench_input.key(lab, keys=["Escape"])
        dismissed = observed(lab, header, lambda rows: paper_fraction(rows) < .30)
        assert launch not in trace(), "the act of pressing/Escape must not launch"
        lab.capture(lab.directory / "escape-while-held.png", panel)
        button("up")
        if expect == "repro":
            lab.wait("old release clicks through to the underlying result", lambda: launch in trace())
            observed(lab, badge, lambda rows: not paper(rows))
            assert trace().count(launch) == 1
        else:
            # The old daemon loses its menu; the fixed one still reacts to an
            # independent keyboard event after the release.
            time.sleep(.25)
            assert launch not in trace(), "Escape still allowed a stale mouse release through"
            observed(lab, badge, paper)
            bench_input.key(lab, keys=["Escape"])
            observed(lab, field, lambda rows: rgb_count(rows, PAPER) < 20)
            observed(lab, badge, paper)
            assert launch not in trace(), "a delayed release launched the app"
            lab.capture(lab.directory / "release-kept-menu.png", panel)
    (output / "escape-regression.json").write_text(json.dumps({
        "scale": scale,
        "role": expect,
        "held_lmb_confirmed_by_new_frame": True,
        "escape_dismissal_observed": True,
        "actual_release": True,
        "header_visible_fraction": paper_fraction(decode_png(visible[1])),
        "header_dismissed_fraction": paper_fraction(decode_png(dismissed[1])),
        "clicked_through": expect == "repro",
        "keyboard_still_works": expect == "verify",
    }, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("cli", "pointer", "keyboard", "out"):
        parser.add_argument("--"+name, type=Path, required=True)
    parser.add_argument("--scale", type=float, choices=(1., 1.25), required=True)
    parser.add_argument("--expect", choices=("repro", "verify"), required=True)
    args = parser.parse_args()
    hosted_only()
    cli = args.cli.absolute()
    if not os.access(cli, os.X_OK):
        parser.error("requires executable installed native entrypoint")
    run(cli, args.pointer.resolve(strict=True), args.keyboard.resolve(strict=True),
        args.out, args.scale, args.expect)


if __name__ == "__main__":
    main()
