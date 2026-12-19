"""Attribute idle cost to real thumbnail prewarm with one exact RSHELL executable."""
import argparse
import json
import os
from pathlib import Path
import re
import time

import bench_github as bench
import bench_maps
from bench_residency import plan
from ui_lab import open_lab, pointer_command
from ui_live_preview import PROTOCOLS, TARGET

PAIRS = 4
SOURCES = 8
IDLE_SECONDS = 22
CAPTURED = re.compile(r"^preview: (.+) -> (\d+)x(\d+)$", re.MULTILINE)


def find_source(lab, pid):
    result = lab.run("swaymsg", "-t", "get_tree", capture_output=True, text=True)
    queue = [json.loads(result.stdout)]
    while queue:
        node = queue.pop()
        if (node.get("app_id") == TARGET and node.get("pid") == pid
                and node.get("foreign_toplevel_identifier")):
            return node
        queue.extend(node.get("nodes", ()))
        queue.extend(node.get("floating_nodes", ()))
    return None


def prepare_windows(lab, mock, fixture):
    registry = lab.run("wayland-info", capture_output=True, text=True).stdout
    (lab.directory / "wayland-registry.log").write_text(registry)
    if missing := [key for key in PROTOCOLS if key not in registry]:
        raise RuntimeError(f"capture protocol unavailable: {missing}")
    workspace = {"id": 1, "name": "1"}
    pids = []
    for i in range(SOURCES):
        control = lab.directory / f"target-color-{i}"
        control.write_text("A\n")
        p = lab.spawn(f"source-{i}", fixture, control)
        node = lab.wait(f"real source {i} mapped", lambda: find_source(lab, p.pid))
        # A staircase keeps a sliver of every 960x360 source on screen/outside the next source.
        x, y = 16 + i * 18, 30 + i * 16
        replies = lab.run("swaymsg", "-r",
                          f'[con_id={node["id"]}] floating enable, border none, move position {x} px {y} px',
                          capture_output=True, text=True)
        if not all(row.get("success") for row in json.loads(replies.stdout)):
            raise RuntimeError(f"could not stagger managed source {i}: {replies.stdout}")
        pids.append((p.pid, x, y))
    clients = []
    for i, (pid, x, y) in enumerate(pids):
        def geometry():
            node = find_source(lab, pid)
            if node and abs(node["rect"]["x"] - x) <= 1 and abs(node["rect"]["y"] - y) <= 1:
                return node
            return None
        node = lab.wait(f"geometry of fixture source {i}", geometry)
        rect = node["rect"]
        if rect["width"] < 358 or rect["height"] < 202:
            raise RuntimeError(f"preview source too small: {rect}")
        clients.append({
            "address": f"0xa{i + 10:x}", "mapped": True, "hidden": False, "class": TARGET,
            "initialClass": TARGET, "title": f"Preview source {i+1}", "stableId": node["foreign_toplevel_identifier"],
            "workspace": workspace, "monitor": 0, "fullscreen": 0, "pid": node["pid"],
            "at": [rect["x"], rect["y"]], "size": [rect["width"], rect["height"]],
        })
    if len({c["stableId"] for c in clients}) != SOURCES:
        raise RuntimeError("expected one unique Wayland identifier per source window")
    snapshot = json.loads(mock.read_text())
    snapshot["workspaces"] = [dict(workspace, monitor="HEADLESS-1", windows=len(clients))]
    snapshot["monitors"][0]["activeWorkspace"] = dict(workspace)
    snapshot["clients"] = clients
    snapshot["activewindow"] = clients[-1]["address"]
    snapshot["urgent"] = []
    mock.write_text(json.dumps(snapshot))
    return clients


def trial(args, scale, pair, side):
    seen = []

    def fixture(lab, mock):
        seen.extend(prepare_windows(lab, mock, args.fixture))

    enabled = side == "candidate"
    out = args.out / "frames" / f"{scale:g}x" / side / f"pair-{pair:02}"
    with bench.daemon_group() as (group, membership), open_lab(
        args.binary, size=bench.SIZE, pointer=args.pointer, keyboard=args.keyboard, defer_daemon=True,
        tray=args.tray, tray_count=4, fixture="bar-worst", extra_apps=48,
        bar={"autohide": True, "live_preview": "always"},
        output_scale=scale, artifacts=out, prepare_fixture=fixture,
    ) as lab:
        bench.configure_gpu_policy(lab.env, "default")
        lab.env.pop("RSHELL_HIDDEN_BAR_MODE", None)
        if enabled:
            lab.env["RSHELL_HIDDEN_BAR_MODE"] = "hybrid"
        lab.env.pop("RSHELL_BENCH_PREVIEW_SNAPSHOT", None)
        if args.cache_snapshot:
            lab.env["RSHELL_BENCH_PREVIEW_SNAPSHOT"] = "1"
        # Keep identical debug mode in both arms: the per-window capture traces
        # are how we confirm that prewarm happened, outside the UI state guesses.
        daemon, _, boot = bench.gated_launch(lab, group, membership)
        lab.wait("RSHELL socket", lambda: bench.is_socket(lab.ipc))
        pointer_command(lab.directory / "pointer.pipe", ("abs", "20", "20"))
        bench.user_action(lab, "show")
        bench.user_action(lab, "hide")
        bench.first_frame(lab, "hidden bar before sample", bench.BAR,
                          lambda rows: not bench.color_plate(rows), time.monotonic_ns())
        time.sleep(0.8)
        log = lab.directory / "daemon.log"
        before_log = log.read_text()
        sampler = bench.Samples(group, daemon.pid, "software-lavapipe")
        start = sampler.sample("quiet:start")
        sampler.thread.start()
        try:
            time.sleep(IDLE_SECONDS)
            end = sampler.sample("quiet:end")
        finally:
            sampler.close()
        if bench.color_plate(bench.frame_at(lab, bench.BAR)[2]) or bench.color_plate(
                bench.frame_at(lab, bench.MENU_BADGE)[2]):
            raise RuntimeError("bar or menu visible at end of hidden interval")
        lab.capture(lab.directory / "ready.png")
        during_log = log.read_text()[len(before_log):]
        if "bar: shown -> true" in during_log:
            raise RuntimeError("bar revealed during the hidden sampling interval")
        captured = CAPTURED.findall(during_log)
        captures = {k: (int(w), int(h)) for k, w, h in captured}
        known = {c["stableId"] for c in seen}
        if not set(captures).issubset(known):
            raise RuntimeError("unexpected source was captured outside the private fixture")
        if len(captures) < 4:
            raise RuntimeError(f"only {len(captures)} real sources captured; cannot infer a multi-window cost")
        breakdown = bench_maps.sample(group, daemon.pid, raw=out / "proc")
        if not breakdown.get("available"):
            raise RuntimeError(f"could not read complete maps: {breakdown}")
        metrics = bench.phase_metrics(start, end, sampler.raw)
        if metrics["pss_kib_median_sampled"] is None or metrics["cpu_tree_ms"] is None:
            raise RuntimeError("missing complete PSS or CPU accounting")
        cache_snapshot = None
        if args.cache_snapshot:
            # Leave both the time series and final smaps observation pristine.
            offset = log.stat().st_size
            prefix = "rshell-preview-cache-snapshot: "
            bench.require_ack(lab.ipc, "preview-cache-snapshot")

            def read_snapshot():
                for line in log.read_bytes()[offset:].decode(errors="replace").splitlines():
                    if line.startswith(prefix):
                        return json.loads(line[len(prefix):])
                return None

            cache_snapshot = lab.wait("preview cache snapshot", read_snapshot)
            if (cache_snapshot["windows"] != 1
                    or cache_snapshot["sampled_windows"] != 1
                    or cache_snapshot["shown_windows"] != 0
                    or cache_snapshot["raw_count"] + cache_snapshot["packed_count"] < 4):
                raise RuntimeError(f"incomplete hidden thumbnail cache: {cache_snapshot}")
            if not enabled and cache_snapshot["packed_count"]:
                raise RuntimeError("unpatched policy unexpectedly retains packed thumbnails")
        return {"scale": scale, "pair": pair, "role": side, "prewarm_enabled": True, "compaction_enabled": enabled,
                "source_rectangles": [{k: c[k] for k in ("at", "size", "stableId")} for c in seen],
                "successful_windows": len(captures), "nth_capture_log_lines": len(captured),
                "raw_thumb_payload_bytes_formula": sum(w * h * 4 for w, h in captures.values()),
                "capture_dimensions": captures, "metrics": metrics, "cache_snapshot": cache_snapshot,
                "raw_memory_samples": sampler.raw, "mapping_at_end": breakdown,
                "binary_sha256": bench.file_digest(args.binary)}


def summarize(trials):
    keys = ("pss_kib_median_sampled", "pss_kib_peak_sampled", "rss_kib_median_sampled",
            "rss_kib_peak_sampled", "cpu_tree_cores")
    out = {}
    for scale in sorted({row["scale"] for row in trials}):
        subset = [row for row in trials if row["scale"] == scale]
        roles = {role: [row for row in subset if row["role"] == role]
                 for role in ("base", "candidate")}
        out[f"{scale}x"] = {"off": {}, "on": {}, "paired_on_minus_off": {}}
        values = out[f"{scale}x"]
        for key in keys:
            a = [r["metrics"][key] for r in roles["base"]]
            b = [r["metrics"][key] for r in roles["candidate"]]
            for label, series in (("off", a), ("on", b),
                                  ("paired_on_minus_off", [y - x for x, y in zip(a, b, strict=True)])):
                values[label][key] = bench.numeric_summary(series)
        for key in ("successful_windows", "nth_capture_log_lines", "raw_thumb_payload_bytes_formula"):
            for label, role in (("off", "base"), ("on", "candidate")):
                values[label][key] = bench.numeric_summary(r[key] for r in roles[role])
        kinds = set().union(*(row["mapping_at_end"]["by_kind"] for row in subset))
        values["paired_on_minus_off"]["sampled_maps_pss_kib"] = {
            k: bench.numeric_summary(
                b["mapping_at_end"]["by_kind"].get(k, {}).get("pss_kib", 0)
                - a["mapping_at_end"]["by_kind"].get(k, {}).get("pss_kib", 0)
                for a, b in zip(roles["base"], roles["candidate"], strict=True))
            for k in sorted(kinds)
        }
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "pointer", "keyboard", "tray", "fixture", "out"):
        parser.add_argument(f"--{name}", type=lambda value: Path(value).resolve(), required=True)
    parser.add_argument("--app-sha", required=True)
    parser.add_argument("--scales", nargs="+", type=float, choices=(1.0, 1.25, 2.0), default=(1.0, 1.25, 2.0))
    parser.add_argument("--pairs", type=int, choices=range(1, 9), default=PAIRS)
    parser.add_argument("--cache-snapshot", action="store_true",
                        help="read retained last-seen bytes after all memory and timing samples")
    args = parser.parse_args()
    args.renderer = "software-lavapipe"
    bench.hosted_only()
    icd = Path(os.environ.get("VK_DRIVER_FILES", ""))
    if not icd.is_absolute() or not icd.match("lvp_icd*.json") or not icd.is_file():
        raise RuntimeError("set VK_DRIVER_FILES to a Lavapipe ICD")
    args.out.mkdir(parents=True, exist_ok=False)
    bench.write_json(args.out / "metadata.json", {
        "scope": "Attribution only: a diagnostic config toggle in a real Wayland thumbnail capture lab, not a feature-equivalence claim.",
        "machine": bench.machine_info(args), "sway_actual": bench.command_text("sway", "--version"),
        "app_sha": args.app_sha, "binary_sha256": bench.file_digest(args.binary),
        "pairs_per_scale": args.pairs, "scales": args.scales, "window_count": SOURCES, "quiet_idle_s": IDLE_SECONDS,
        "workload": "Autohidden bar, menu warmed and closed, no hover; live prewarm enabled in both arms. Identical low-rate animated source windows in both arms.",
        "cache_snapshot_after_measurement": args.cache_snapshot,
        "debug": "Same debug enabled both arms; nonzero capture logging overhead possible during CPU observation.",
        "formula": "Last captured dimensions × 4 bytes per unique window; not a direct allocation counter.",
    })
    trials = []
    for pair, role in plan(args.pairs):
        for scale in (args.scales if pair % 2 else args.scales[::-1]):
            print(f"preview prewarm {scale}x pair {pair}/{args.pairs} {role}", flush=True)
            result = trial(args, scale, pair, role)
            trials.append(result)
            with (args.out / "trials.jsonl").open("a") as out:
                out.write(json.dumps(result, allow_nan=False) + "\n")
    bench.write_json(args.out / "summary.json", summarize(trials))


if __name__ == "__main__":
    main()
