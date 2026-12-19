#!/usr/bin/env python3
"""Compare All grid frames, navigation, drag and tree memory in paired labs."""
import argparse
import hashlib
import json
from pathlib import Path
import time

import bench_github as bench
import bench_proc
from bench_residency import plan
from gridlines import read_png
from ui_lab import open_lab, pointer_command

# 1152x800, zoom 1, visible bar. Crop out search/caret, footer/clock and cursor.
BODY = "257,145 638x530"


def pixels(path):
    return b"".join(bytes(channel for pixel in row for channel in pixel[:3])
                    for row in read_png(path))


def run(args, binary, count, role, pair):
    folder = args.out / str(count) / str(pair) / role
    with bench.daemon_group() as (group, membership), open_lab(
        binary, size=(1152, 800), fixture="bar-normal", extra_apps=count-3,
        pointer=args.pointer, keyboard=args.keyboard, tray=args.tray,
        tray_count=4, defer_daemon=True, artifacts=folder,
    ) as lab:
        bench.configure_gpu_policy(lab.env, "default")
        lab.env.pop("START_MENU_DEBUG", None)
        daemon, _, _ = bench.gated_launch(lab, group, membership)
        lab.wait("RSHELL socket", lambda: bench.is_socket(lab.ipc))
        record = {"role": role, "pair": pair, "apps": count, "phases": {}}

        def snap(label, command, old=None):
            path = lab.directory / f"{label}.png"
            started = time.monotonic_ns()
            command()
            previous = b""
            changed = 0

            def stable():
                nonlocal previous, changed
                lab.capture(path, BODY)
                frame = pixels(path)
                if old is not None and frame == old:
                    return False
                if not changed:
                    changed = time.monotonic_ns()
                same = frame == previous
                previous = frame
                return same

            lab.wait(label, stable, timeout=12)
            memory = bench_proc.sample(group, daemon.pid)
            if not memory["coverage"]["complete"]:
                raise RuntimeError(f"incomplete daemon tree accounting: {memory['reasons']}")
            record["phases"][label] = {
                "pixel_sha256": hashlib.sha256(previous).hexdigest(),
                "first_changed_crop_ms": (changed - started) / 1e6,
                "memory": memory,
            }
            return previous

        def key(*keys):
            lab.run("ui-lab", "key", *keys)

        def ptr(*words):
            pointer_command(lab.directory / "pointer.pipe", tuple(map(str, words)))

        lab.wait("all tray items", lambda: "tray: 4 item(s)" in lab.run(
            binary, "tray-dump", capture_output=True, text=True).stdout)
        bench.user_action(lab, "show")
        home = snap("home", lambda: key("Home"))
        near = snap("near", lambda: key("Tab"), home)
        page = snap("page", lambda: key("Page_Down"), near)
        far = snap("far", lambda: key("End"), page)
        restored = snap("restored", lambda: key("Home"), far)
        if restored != home:
            raise RuntimeError("Home did not restore the initial scroll and keyboard selection")
        # A wheel event, not just keyboard reveal, must materialize the new viewport.
        ptr("abs", 870, 440)
        wheel = snap("wheel", lambda: ptr("scroll", 1200), home)
        ptr("abs", 20, 20)
        snap("wheel-restored", lambda: key("Home"), wheel)
        # Second cell of the first All row is an unpinned fixture app.
        snap("near-drag-source", lambda: key("Tab"), home)
        ptr("abs", 432, 192)
        time.sleep(0.10)
        ptr("down", "left")
        ptr("abs", 446, 192)
        time.sleep(0.10)
        ptr("abs", 620, 132)
        # Existing drag autoscroll reveals the pinned shelf above the All header.
        time.sleep(0.65)
        ptr("abs", 610, 207)
        time.sleep(0.15)
        ptr("up", "left")
        state = lab.directory / "state/rshell/start-menu.json"
        added = ["sample-extra-0", "sample-extra-00", "sample-telegram"]
        lab.wait("real app drag appended an unpinned app", lambda: (
            len(pins := json.loads(state.read_text())["pinned"]) == 3
            and isinstance(pins[-1], str)
            and (pins[-1] in added or pins[-1].startswith("sample-extra-"))
        ))
        record["pinned_after_drag"] = json.loads(state.read_text())["pinned"]
        ptr("abs", 20, 20)
        snap("after-drag", lambda: key("Home"))
        lab.shutdown()
        return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "candidate", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--pairs", type=int, default=3)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    bench.hosted_only()
    results = []
    for count in (240, 1003):
        for pair, role in plan(args.pairs):
            binary = getattr(args, role).resolve()
            results.append(run(args, binary, count, role, pair))
            (args.out / "raw.json").write_text(json.dumps(results, indent=2))
    by_key = {(entry["apps"], entry["pair"], entry["role"]): entry for entry in results}
    for count in (240, 1003):
        for pair in range(1, args.pairs + 1):
            base, candidate = [by_key[count, pair, role] for role in ("base", "candidate")]
            if base["pinned_after_drag"] != candidate["pinned_after_drag"]:
                raise RuntimeError(f"drag result differs in {count} apps, pair {pair}")
            for phase in base["phases"]:
                if base["phases"][phase]["pixel_sha256"] != candidate["phases"][phase]["pixel_sha256"]:
                    raise RuntimeError(f"pixel difference in {count} apps, pair {pair}, phase {phase}")


if __name__ == "__main__":
    main()
