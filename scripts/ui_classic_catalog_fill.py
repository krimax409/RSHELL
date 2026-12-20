#!/usr/bin/env python3
"""Real private-Wayland cache fill; never launches an installed desktop entry."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import time

import bench_github as bench
import bench_input
import bench_maps
import bench_proc
from bench_classic_parity import BASE_REGIONS, H, W, green, native_lab_env, observed, paper, rectangle
from ui_lab import is_socket, open_lab, pointer_command

COUNT = 600
MIN_COLORS = 161
LEFT, TOP = (W - 640) // 2, H - 40 - 12 - 720
HOME = rectangle((LEFT + 4, TOP + 100, 632, 559))
BADGE = rectangle(BASE_REGIONS["menu-badge"])
RESULT = rectangle(BASE_REGIONS["result"])
BAR = rectangle(BASE_REGIONS["bar"])

# Use non-grayscale RGB with no adjacent palette entries (edge interpolation
# is not proof). Count only solid interiors with at least 16 identical pixels.
PALETTE = tuple((61 + (i % 10)*13, 37 + ((i//10) % 10)*17, 74 + (i//100)*23)
                for i in range(COUNT))
IDS = {color: i for i, color in enumerate(PALETTE)}


def fixture(lab, _mock):
    root = Path(lab.env["XDG_DATA_HOME"])
    # The guarded Classic catalogue accepts only flat fixture SVGs
    # directly under the authenticated private lab directory.
    for i, (red, green_, blue) in enumerate(PALETTE):
        icon = lab.directory / f"fill-icon-{i:04}.svg"
        icon.write_text(f'<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">'
                        f'<rect width="32" height="32" fill="#{red:02x}{green_:02x}{blue:02x}"/></svg>')
        (root / "applications" / f"fill-{i:04}.desktop").write_text(
            f"[Desktop Entry]\nType=Application\nName=Fill {i:04} {['Ångström','Ελληνικά','Кириллица'][i%3]}"
            f"\nExec=/bin/true\nIcon={icon}\n")


def pixel_ids(rows):
    # A contiguous 4x4 interior avoids counting text color, antialias
    # fringes, or coincidental isolated pixels as an icon.
    seen = set()
    for top in range(0, len(rows) - 3, 2):
        row = rows[top]
        for x in range(0, len(row) - 3, 2):
            c = row[x][:3]
            i = IDS.get(c)
            if i is not None and i not in seen and all(
                rows[y][j][:3] == c for y in range(top, top+4) for j in range(x, x+4)
            ):
                seen.add(i)
    return seen


def run(cli, pointer, keyboard, output, scale):
    # The lab copies frame/log leaves on close, not nested diagnostic data.
    output.mkdir(parents=True, exist_ok=True)
    receipts = {"scale": scale, "fixture_entries": COUNT, "passes": [], "samples": {},
                "scope": "single exact native package, no large SNI; observer-sampled peak"}
    with bench.daemon_group() as (group, membership), open_lab(
        cli, size=(W, H), fixture="bar-worst", pointer=pointer, keyboard=keyboard,
        extra_apps=0, output_scale=scale, defer_daemon=True, artifacts=output,
        prepare_fixture=fixture, bar={"autohide": True, "seconds": False},
        menu={"scale": 1.0},
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        daemon, _, _ = bench.gated_launch(lab, group, membership,
                                          command=(cli, "daemon", "--classic-lab"))
        lab.shutdown_argv = (cli, "quit", "--classic-lab")
        lab.wait("native IPC", lambda: is_socket(lab.ipc))
        pointer = lab.directory / "pointer.pipe"
        log = lab.directory / "daemon.log"

        def move(x, y):
            pointer_command(pointer, ("abs", str(x), str(y)))

        def snap(label, *, maps=False):
            row = bench_proc.sample(group, daemon.pid)
            if not row["coverage"]["complete"] or row["pss_kib"] is None or row["rss_kib"] is None:
                raise RuntimeError(f"incomplete whole-tree RSS/PSS: {label}: {row}")
            receipts["samples"][label] = row
            if maps:
                item = bench_maps.sample(group, daemon.pid, raw=output / "maps" / label)
                bench.write_json(output / f"maps-{label}.json", item)
                if not item["available"]:
                    raise RuntimeError(f"unavailable resident mappings: {label}: {item}")
            return row

        def hidden():
            states = re.findall(r"^classic-bar output=HEADLESS-1 visible=(true|false) ",
                                log.read_text(), re.M)
            return states[-1:] == ["false"]

        def launch(*, sample_label=None):
            move(W-4, H-1)
            _, _, bar = bench.frame_at(lab, BAR)
            # Derive the actual START hit position from a real bar frame.
            def ready(rows):
                try:
                    bench_input.paper_plate(rows, scale=scale)
                    return True
                except RuntimeError:
                    return False
            if not ready(bar):
                bar = bench.decode_png(observed(lab, BAR, ready)[1])
            if sample_label:
                snap(sample_label, maps=True)
            x, y = bench_input.paper_plate(bar, scale=scale)
            move(x, y)
            pointer_command(pointer, ("click", "left"))
            observed(lab, BADGE, paper)

        def close():
            bench_input.key(lab, keys=["Escape", "Escape"])
            observed(lab, BADGE, lambda rows: not paper(rows))
            move(10, 10)
            lab.wait("bar hidden after closing catalogue", hidden)
            return time.monotonic()

        # Cold is fully hidden and no app list has yet been rendered.
        lab.wait("native bar starts hidden", hidden)
        time.sleep(2)
        snap("cold-hidden", maps=True)
        for turn in range(1, 4):
            launch(sample_label="fresh-visible" if turn == 1 else None)
            move(LEFT + 470, TOP + 340)
            seen = set()
            checkpoints = []
            memory = []
            for step in range(48):
                if step:
                    pointer_command(pointer, ("scroll", "360"))
                prior = set(seen)
                # The icon worker is async. Wait for actual stable-color
                # evidence with bounded readback, not a synthetic cache call.
                deadline = time.monotonic() + 0.6
                while True:
                    meta, png = observed(lab, HOME, lambda rows: bool(rows))
                    if step in (0, 47):
                        (lab.directory / f"observed-{turn}-step-{step:02}.png").write_bytes(png)
                    on_frame = pixel_ids(bench.decode_png(png))
                    if len(on_frame - prior) >= 4 or time.monotonic() >= deadline:
                        seen.update(on_frame)
                        break
                if len(seen) > len(prior):
                    checkpoints.append({"step": step, "observed": len(seen),
                                        "capture_end_ns": meta["capture_end_ns"],
                                        "sha256_png": hashlib.sha256(png).hexdigest(),
                                        "new_ids": sorted(seen-prior)})
                    # At most 48 screenshots per pass; every claimed ID is
                    # backed by the exact saved frame whose SHA is in the JSON.
                    (lab.directory / f"fill-{turn}-step-{step:02}.png").write_bytes(png)
                mem = bench_proc.sample(group, daemon.pid)
                if not mem["coverage"]["complete"] or mem["pss_kib"] is None or mem["rss_kib"] is None:
                    raise RuntimeError(f"incomplete whole-tree fill sample at pass {turn} step {step}")
                memory.append({"step": step, "sample": mem})
                if len(seen) >= MIN_COLORS:
                    break
            receipts["passes"].append({"pass_index": turn, "observed_ids": sorted(seen),
                                       "checkpoints": checkpoints, "fill_samples": memory,
                                       "sampled_peak_pss_kib": max(x["sample"]["pss_kib"] for x in memory),
                                       "sampled_peak_rss_kib": max(x["sample"]["rss_kib"] for x in memory)})
            if len(seen) < MIN_COLORS:
                raise RuntimeError(f"pass {turn}: only {len(seen)} uniquely rendered file icons")
            snap(f"pass-{turn}-open-filled", maps=turn == 3)
            closed = close()
            if turn != 3:
                time.sleep(max(0, closed + 2 - time.monotonic()))
                snap(f"pass-{turn}-closed-2s")
                continue
            for age in (2, 10, 60, 120):
                time.sleep(max(0, closed + age - time.monotonic()))
                if not hidden():
                    raise RuntimeError(f"target was not hidden after {age}s")
                snap(f"pass-3-closed-{age}s", maps=True)
                receipts["samples"][f"pass-3-closed-{age}s"]["actual_age_s"] = time.monotonic() - closed
            t0 = receipts["samples"]["pass-3-closed-2s"]
            t1 = receipts["samples"]["pass-3-closed-120s"]
            usec = None
            if t0.get("cpu_usage_usec") is not None and t1.get("cpu_usage_usec") is not None:
                usec = t1["cpu_usage_usec"] - t0["cpu_usage_usec"]
            traces = re.findall(r"^classic-motion-frame t_ns=(\d+) surface=\S+ ", log.read_text(), re.M)
            ticks_ns = t1["t_ns"] - t0["t_ns"]
            receipts["hidden_observed"] = {
                "seconds": ticks_ns/1e9, "cpu_usec": usec,
                "cpu_percent_of_one_core": None if usec is None or usec < 0 else usec*1e5/ticks_ns,
                "native_commits": sum(t0["t_ns"] <= int(t) <= t1["t_ns"] for t in traces),
            }
            # A real first character after the full dwell. The rest of the
            # key sequence cannot rescue a dropped 't': exact fixture hit.
            launch()
            query_receipt = "classic-search-frame query_empty=false"
            before = log.read_text().count(query_receipt)
            start = time.monotonic_ns()
            bench_input.key(lab, text="t")
            lab.wait("search frame from the first hardware key alone",
                     lambda: log.read_text().count(query_receipt) > before)
            receipts["first_key_frame_observed_in_log_ms"] = (time.monotonic_ns() - start)/1e6
            bench_input.key(lab, text="elegram")
            frame = observed(lab, RESULT, green)
            (lab.directory / "first-input-after-fill.png").write_bytes(frame[1])
            receipts["first_input_to_green_readback_ms"] = (frame[0]["capture_end_ns"] - start)/1e6
        closed_pss = [receipts["samples"][f"pass-{n}-closed-2s"]["pss_kib"] for n in (1,2,3)]
        receipts["closed_2s_pss_kib"] = closed_pss
        # Research gate, not a universal <=11MiB contract for a larger catalogue.
        receipts["global_sampled_fill_peak_pss_kib"] = max(p["sampled_peak_pss_kib"] for p in receipts["passes"])
        receipts["global_sampled_fill_peak_rss_kib"] = max(p["sampled_peak_rss_kib"] for p in receipts["passes"])
        receipts["plateau_pass"] = max(closed_pss[2] - closed_pss[1],
                                       receipts["samples"]["pass-3-closed-120s"]["pss_kib"] - closed_pss[1]) <= 1024
    bench.write_json(output / "result.json", receipts)
    return receipts["plateau_pass"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("cli", "pointer", "keyboard", "out"):
        parser.add_argument("--"+name, required=True, type=Path)
    args = parser.parse_args()
    bench.hosted_only()
    ok = []
    for scale in (1.0, 1.25):
        out = args.out / str(scale)
        try:
            ok.append(run(str(args.cli.absolute()), args.pointer, args.keyboard, out, scale))
        except (RuntimeError, ValueError, TimeoutError, OSError) as exc:
            out.mkdir(parents=True, exist_ok=True)
            bench.write_json(out / "failure.json", {"scale": scale,
                            "error": f"{type(exc).__name__}: {exc}"})
            ok.append(False)
    return int(not all(ok))


if __name__ == "__main__":
    raise SystemExit(main())
