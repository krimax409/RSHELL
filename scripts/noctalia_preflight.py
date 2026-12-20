"""Private, screenshot-gated competitor smoke. Capture-observed frame timings; no GPU scan-out or RPC-latency claim."""
import argparse
import hashlib
import json
import os
import re
import shlex
import shutil
import socket
import itertools
import statistics
import subprocess
import struct
import math
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import bench_github as b
import bench_proc
import noctalia_smaps

SOFTWARE_GLES = re.compile(r'OpenGL ES vendor="[^"]*" renderer="[^"]*llvmpipe[^"]*" version="[^"]*"', re.I)
from gridlines import read_png
from ui_lab import open_lab, stop_group

# Safety-only overrides common to both Noctalia profiles; not a full live desktop.
OFFLINE = """[shell]
offline_mode = true
telemetry_enabled = false
polkit_agent = false
{shell}
[plugins]
source = []
auto_update = "none"
"""
SLIM = """
[bar.default]
position = "bottom"
thickness = 40
margin_ends = 0
margin_edge = 0
start = ["launcher", "workspaces", "taskbar"]
center = ["clock"]
end = ["tray"]
[wallpaper]
enabled = false
[dock]
enabled = false
[desktop_widgets]
enabled = false
[notification]
enable_daemon = false
[osd]
enabled = false
[lockscreen]
enabled = false
[system.monitor]
enabled = false
"""


def compare(a, c, threshold=10):
    return sum(max(abs(p[i] - q[i]) for i in range(3)) >= threshold
               for row, other in zip(a, c) for p, q in zip(row, other))


SYSTEM_CATALOGS = (Path("/usr/local/share/applications"), Path("/usr/share/applications"))


def verify_catalog_isolation():
    if os.getuid() == 0 or os.geteuid() == 0:
        raise RuntimeError("comparison applications must run unprivileged")
    mount_info = {line.split()[4]: line.split()[5].split(",")
                  for line in Path("/proc/self/mountinfo").read_text().splitlines()}
    result = {}
    for catalog in SYSTEM_CATALOGS:
        if catalog.exists():
            if "ro" not in mount_info.get(str(catalog), ()) or any(catalog.iterdir()):
                raise RuntimeError(f"unmasked system desktop catalog: {catalog}")
            result[str(catalog)] = "empty read-only mount"
        else:
            result[str(catalog)] = "absent"
    return result


def catalog_manifest(env):
    source = Path(env["XDG_DATA_HOME"]) / "applications"
    roots = {Path(p) / "applications" for p in env["XDG_DATA_DIRS"].split(":") if p}
    if roots != {source}:
        raise RuntimeError("XDG desktop entry roots do not match the fixture")
    entries = {}
    home = Path(env["HOME"])
    for entry in sorted(source.glob("*.desktop")):
        canonical = []
        for line in entry.read_text().splitlines():
            if line.startswith("Icon="):
                icon = Path(line.removeprefix("Icon="))
                line = f"Icon={icon.relative_to(home)}; sha256={b.file_digest(icon)}"
            canonical.append(line)
        entries[entry.name] = hashlib.sha256("\n".join(canonical).encode()).hexdigest()
    if len(entries) != 51:
        raise RuntimeError(f"expected exactly 51 fixture desktop entries, found {len(entries)}")
    return entries


def native_lab_env(lab):
    runtime = lab.directory / "r"
    instance = runtime / "hypr" / lab.env["HYPRLAND_INSTANCE_SIGNATURE"]
    result = {}
    for kind, service, paths in (
        ("COMPOSITOR", "sway", [runtime / lab.env["WAYLAND_DISPLAY"]]),
        ("DBUS", "dbus", [runtime / "bus"]),
        ("HYPR", "hypr", [instance / ".socket.sock", instance / ".socket2.sock"]),
    ):
        expected = lab.services[service].pid
        for path in paths:
            with socket.socket(socket.AF_UNIX) as conn:
                conn.settimeout(2)
                conn.connect(str(path))
                pid, uid, _ = struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
                if (pid, uid) != (expected, os.getuid()):
                    raise RuntimeError(f"unverified private {kind} peer")
        result[f"RSHELL_CLASSIC_LAB_{kind}_PID"] = str(expected)
    return result


def f10(lab, argv):
    # Sway was launched before the fixture had identified every endpoint.
    # The script forwards only this newly authenticated private lab context.
    script = lab.directory / "comparison-f10"
    keys = ("RSHELL_LAB_DIR", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
            "HYPRLAND_INSTANCE_SIGNATURE", "XDG_CURRENT_DESKTOP", "XDG_CONFIG_HOME",
            "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_DATA_DIRS",
            "RSHELL_CLASSIC_LAB_COMPOSITOR_PID", "RSHELL_CLASSIC_LAB_DBUS_PID",
            "RSHELL_CLASSIC_LAB_HYPR_PID")
    exports = "".join(f"export {k}={shlex.quote(lab.env[k])}\n" for k in keys if k in lab.env)
    script.write_text("#!/bin/sh\n" + exports + "exec " + shlex.join(argv) +
                      " >>" + shlex.quote(str(lab.directory / "f10.log")) + " 2>&1\n")
    script.chmod(0o700)
    answer = lab.run("swaymsg", "-r", "bindsym", "F10", "exec", str(script),
                     capture_output=True, text=True)
    if not all(v.get("success") for v in json.loads(answer.stdout)):
        raise RuntimeError("private Sway rejected F10")


def sni_pixels(rows):
    palette = {(117,194,181), (146,171,239), (242,190,109), (202,153,214)}
    counts = dict.fromkeys(palette, 0)
    for row in rows:
        for px in row:
            color = tuple(px[:3])
            if color in counts:
                counts[color] += 1
    return {"-".join(map(str,k)): v for k,v in sorted(counts.items())}


def trial(args, role, directory):
    is_noc = role.startswith("noc-")
    binary = args.native
    with b.daemon_group() as (group, membership), open_lab(
        binary, size=b.SIZE, fixture="noctalia-empty-workspace", pointer=None, keyboard=args.keyboard,
        tray=args.tray, tray_count=4, extra_apps=48, artifacts=directory, defer_daemon=True,
        bar={"autohide": False, "seconds": False},
    ) as lab:
        # Cargo and Nix may use distinct Mesa builds; both client paths must be
        # labelled software, and the shared compositor is the same Sway/Pixman.
        def verify_empty_workspace():
            workspaces = json.loads(lab.run("swaymsg", "-r", "-t", "get_workspaces",
                                             capture_output=True, text=True).stdout)
            if [(w["name"], w["output"], w["focused"]) for w in workspaces] != [("1", "HEADLESS-1", True)]:
                raise RuntimeError("comparator requires exactly one focused Sway workspace named 1")
            tree = json.loads(lab.run("swaymsg", "-r", "-t", "get_tree", capture_output=True, text=True).stdout)
            pending = [tree]
            while pending:
                node = pending.pop()
                if node.get("app_id") is not None or node.get("shell") in ("xdg_shell", "xwayland"):
                    raise RuntimeError("comparator forbids xdg/xwayland taskbar test clients")
                pending.extend(node.get("nodes", ()))
                pending.extend(node.get("floating_nodes", ()))

        verify_empty_workspace()
        directory.mkdir(parents=True, exist_ok=True)
        shutil.copy2(lab.directory / "hypr.json", directory / "hypr-fixture.json")
        for cfg in (lab.directory / "config/rshell").glob("*.json"):
            shutil.copy2(cfg, directory / ("fixture-rshell-" + cfg.name))
        catalog = catalog_manifest(lab.env)
        lab.env["PIPEWIRE_RUNTIME_DIR"] = lab.env["XDG_RUNTIME_DIR"]
        lab.env["PULSE_SERVER"] = "unix:" + lab.env["XDG_RUNTIME_DIR"] + "/unavailable-pulse"
        if is_noc:
            lab.env.pop("HYPRLAND_INSTANCE_SIGNATURE", None)
            lab.env["XDG_CURRENT_DESKTOP"] = "sway"
            lab.env["__EGL_VENDOR_LIBRARY_FILENAMES"] = str(args.egl)
            lab.env["LIBGL_DRIVERS_PATH"] = str(args.egl_dri)
            lab.env["LD_LIBRARY_PATH"] = ":".join(filter(None, (str(args.egl_dri.parent), lab.env.get("LD_LIBRARY_PATH"))))
            config = lab.directory / "config/noctalia"
            config.mkdir()
            (config / "config.toml").write_text(
                OFFLINE.format(shell="clipboard_enabled = false\nexternal_ip_enabled = false"
                               if role == "noc-bar-launcher" else "")
                + (SLIM if role == "noc-bar-launcher" else ""))
            shutil.copy2(config / "config.toml", directory / "fixture-noctalia.toml")
            state = lab.directory / "state/noctalia"
            state.mkdir()
            (state / ".setup-complete").touch()
            if "error:" in lab.run(args.noctalia, "config", "validate", config / "config.toml",
                                  capture_output=True, text=True).stdout.lower():
                raise RuntimeError("Noctalia rejected test configuration")
            shim = lab.directory / "noctalia-foreground"
            shim.write_text("#!/bin/sh\nexec " + shlex.quote(str(args.noctalia)) + "\n")
            shim.chmod(0o700)
            lab.binary = shim
        else:
            lab.env.update(native_lab_env(lab))
            lab.env.pop("RSHELL_NATIVE_CENTER", None)
            lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        menuregion = "220,90 716x620" if is_noc else "315,37 45x28"
        barregion = ("0,748 1152x50" if role == "noc-bar-launcher" else "0,0 1152x72") if is_noc else "0,754 1152x46"

        def frame(name, region):
            path = lab.directory / (name + ".png")
            lab.capture(path, region)
            return read_png(path)

        def noc(*words):
            return lab.run(args.noctalia, "msg", *words, capture_output=True, text=True).stdout

        def status():
            try:
                return json.loads(noc("status"))
            except (ValueError, OSError, subprocess.SubprocessError):
                return {}

        def visual_interval(name, region, expected, start):
            last_miss = start
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                if lab.services["daemon"].poll() is not None:
                    raise RuntimeError("application exited during visual observation")
                began = time.monotonic_ns()
                image = frame(name, region)
                ended = time.monotonic_ns()
                if expected(image):
                    return {"last_negative_capture_started_ns": last_miss,
                            "positive_capture_started_ns": began, "positive_capture_finished_ns": ended,
                            "origin_ns": start, "elapsed_upper_ms": (ended - start) / 1e6}
                last_miss = began
                time.sleep(.025)
            raise RuntimeError(f"no expected image: {name}")

        native_cli = (str(args.native),)
        f10(lab, (str(args.noctalia), "msg", "panel-open", "launcher")
            if is_noc else (*native_cli, "show", "--classic-lab"))

        def request_open():
            b.require_ack(lab.directory / "keyboard.sock", json.dumps({"keys": ["F10"]}))

        def launcher_painted(image, closed):
            return (compare(closed, image) > 1500 if is_noc else
                    sum(tuple(px[:3]) == (236, 235, 230) for row in image for px in row) >= 61)

        basebar = frame("no-app-bar", barregion)
        proc = None
        try:
            proc, _, boot = b.gated_launch(lab, group, membership, command=None if is_noc else [*native_cli, "daemon", "--classic-lab"])
            first_bar = None
            if role != "noc-default-private":
                first_bar = visual_interval("fresh-bar", barregion,
                                            lambda img: min(sni_pixels(img).values()) >= 20,
                                            boot["release_ns"])
            # Defaults can paint wallpaper first: no unverified cold-bar time.
            if is_noc:
                lab.wait("Noctalia status with visible bar", lambda: status().get("barVisible"), 20)

                def software_logged():
                    for path in (lab.directory / "daemon.log", lab.directory / "cache/noctalia/noctalia.log"):
                        if path.is_file() and SOFTWARE_GLES.search(path.read_text(errors="replace")):
                            return True
                    return False

                lab.wait("actual software GLES", software_logged, 10)
            else:
                lab.wait("RSHELL IPC ready", lambda: lab.ipc.is_socket(), 20)
                lab.wait("native bar and four SNI pixmaps", lambda: min(sni_pixels(frame("confirmed-rshell-bar", barregion)).values()) >= 20, 15)
            time.sleep(1)

            def sample():
                verify_empty_workspace()
                values = []
                for i in range(3):
                    if i:
                        time.sleep(.2)
                    values.append(bench_proc.sample(group, proc.pid))
                nonnull = all(x[key] is not None for x in values for key in ("pss_kib", "rss_kib"))
                if not nonnull:
                    raise RuntimeError("incomplete process-tree PSS/RSS")
                return {**{k: statistics.median(x[k] for x in values) for k in ("pss_kib", "rss_kib")},
                        "raw": values}

            fresh = sample()
            lab.wait("all four real painted SNI pixmaps",
                     lambda: min(sni_pixels(frame("visible-bar", barregion)).values()) >= 20, 15)
            shownbar = frame("visible-bar", barregion)
            sni = sni_pixels(shownbar)
            if is_noc:
                # Compare against the same product and wallpaper after forcing
                # the bar to hide, not against Sway's blank background.
                noc("bar-hide")
                lab.wait("bar hidden status", lambda: status().get("barVisible") is False)
                time.sleep(.6)
                basebar = frame("hidden-bar", barregion)
                noc("bar-show")
                lab.wait("bar painted again", lambda: compare(basebar, frame("restored-bar", barregion)) > 300)
            if compare(basebar, shownbar) <= 300:
                raise RuntimeError("bar IPC did not have independent visual proof")
            closed = frame("closed", menuregion)
            def observe_open(reference, evidence):
                opening_request_started = time.monotonic_ns()
                def send():
                    request_open()
                    return time.monotonic_ns()

                with ThreadPoolExecutor(max_workers=1) as pool:
                    pending_ack = pool.submit(send)
                    open_frame = visual_interval(evidence, menuregion,
                                                 lambda img: launcher_painted(img, reference),
                                                 opening_request_started)
                    open_frame["ack_return_ns"] = pending_ack.result()
                if is_noc:
                    lab.wait("launcher context confirmed", lambda: status().get("activePanelId") == "launcher")
                return open_frame

            open_frame = observe_open(closed, "opened")
            time.sleep(.5)
            lab.capture(lab.directory / "opened-full.png")
            opened = sample()
            if is_noc:
                noc("panel-close", "launcher")
                lab.wait("launcher closed status", lambda: not status().get("panelOpen", True))
                lab.wait("launcher pixels removed", lambda: compare(closed, frame("reclosed", menuregion)) < 1500)
            else:
                lab.run(*native_cli, "hide", "--classic-lab")
                lab.wait("native launcher pixels removed",
                         lambda: not launcher_painted(frame("reclosed", menuregion), closed))
            time.sleep(3)
            lab.capture(lab.directory / "retained-full.png")
            retained = sample()
            cpu_before = bench_proc.sample(group, proc.pid)
            time.sleep(3)
            cpu_after = bench_proc.sample(group, proc.pid)
            elapsed_ns = cpu_after["t_ns"] - cpu_before["t_ns"]
            cpu_start, cpu_end = cpu_before["cpu_usage_usec"], cpu_after["cpu_usage_usec"]
            if cpu_start is None or cpu_end is None or elapsed_ns <= 0 or cpu_end < cpu_start or (
                    cpu_before["daemon_start_ticks"] != cpu_after["daemon_start_ticks"]):
                raise RuntimeError("invalid idle CPU window")
            closed_again = frame("closed-before-warm", menuregion)
            warm_frame = observe_open(closed_again, "warm-reopened")
            lab.capture(lab.directory / "warm-reopened-full.png")
            if catalog_manifest(lab.env) != catalog:
                raise RuntimeError("desktop catalog changed during trial")
            # All performance measurements above are complete. A second
            # close is a separate, near-equivalent settled diagnostic state.
            logs = [lab.directory / "daemon.log", lab.directory / "cache/noctalia/noctalia.log"]
            render_receipts = [m.group() for path in logs if path.is_file()
                               for m in SOFTWARE_GLES.finditer(path.read_text(errors="replace"))]
            trace = logs[0].read_text(errors="replace")
            renderer = {"application": "Noctalia GLES llvmpipe" if is_noc else "Native Classic wl_shm path",
                        "actual_gles_log": sorted(set(render_receipts)),
                        "native_bar_trace": None if is_noc else next(
                            (line for line in trace.splitlines() if line.startswith("classic-bar ")), None),
                        "compositor_process_version": json.loads(lab.run(
                            "swaymsg", "-r", "-t", "get_version", capture_output=True, text=True).stdout),
                        "compositor_renderer_request": lab.env.get("WLR_RENDERER"),
                        "physical_gpu_or_vram_measured": False}
            diagnosis = None
            if args.diagnose_smaps:
                directory.mkdir(parents=True, exist_ok=True)
                try:
                    if is_noc:
                        noc("panel-close", "launcher")
                        lab.wait("diagnostic launcher closed", lambda: not status().get("panelOpen", True))
                    else:
                        lab.run(*native_cli, "hide", "--classic-lab")
                    lab.wait("diagnostic menu pixels removed",
                             lambda: not launcher_painted(frame("diagnostic-closed", menuregion), closed))
                    time.sleep(3)
                    lab.wait("diagnostic visible bar with four SNI pixmaps",
                             lambda: min(sni_pixels(frame("diagnostic-visible-bar", barregion)).values()) >= 20)
                    diagnosis = noctalia_smaps.sample(group, proc.pid, directory/"smaps")
                except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as err:
                    # Preserve the already completed comparator measurements;
                    # incomplete attribution still fails its own proof below.
                    diagnosis = {"error": str(err), "type": type(err).__name__}
                b.write_json(directory/"smaps-attribution.json", diagnosis)
            graphics_maps = sorted({line.split()[-1] for line in Path(f"/proc/{proc.pid}/maps").read_text().splitlines()
                                    if any(mark in line for mark in ("libvulkan_lvp", "libEGL", "libGLES", "libLLVM", "_dri.so", "libgallium"))})
            if not is_noc:
                lab.run(*native_cli, "quit", "--classic-lab")
                if proc.wait(timeout=6) != 0 or lab.ipc.exists():
                    raise RuntimeError("native installed CLI failed graceful quit")
            return {"role": role, "catalog": catalog, "sni_bar_rgb_counts": sni, "graphics_mappings_not_adapter_proof": graphics_maps,
                    "fresh": fresh, "open": opened, "retained": retained,
                    "renderer_receipt": renderer,
                    "untimed_smaps": "smaps-attribution.json" if diagnosis is not None else None,
                    "smaps_complete": diagnosis is not None and "error" not in diagnosis,
                    "timing": {"first_bar": first_bar, "first_open_frame": open_frame, "warm_reopen_frame": warm_frame, "exec_gate": boot},
                    "idle_cpu": {"window_ns": elapsed_ns, "usec": cpu_end - cpu_start,
                                 "percent_one_core": (cpu_end - cpu_start) * 1e5 / elapsed_ns},
                    "runtime": {"pid": proc.pid, "wayland_display": lab.env["WAYLAND_DISPLAY"]},
                    "evidence": str(directory)}
        finally:
            if proc is not None:
                stop_group(proc)
                lab.services.pop("daemon", None)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("native", "keyboard", "tray", "noctalia", "egl", "egl-dri", "out"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--pairs", type=int, choices=(3, 6), default=6)
    p.add_argument("--native-sha", required=True)
    p.add_argument("--native-tree", required=True)
    p.add_argument("--diagnose-smaps", action="store_true")
    args = p.parse_args()
    if not all(re.fullmatch(r"[a-f0-9]{40}", v) for v in (args.native_sha, args.native_tree)):
        p.error("candidate requires an immutable SHA")
    if not args.native.is_absolute() or args.native.name != "start-menu" or not args.native.is_file():
        p.error("use the exact installed native start-menu alias without resolving the symlink")
    b.hosted_only()
    args.out.mkdir()
    isolation = verify_catalog_isolation()
    cpu = b.command_text("lscpu", "-J")
    if not cpu:
        raise RuntimeError("runner CPU inventory unavailable")
    fields = ("Architecture", "CPU(s)", "Model name", "Thread(s) per core", "Core(s) per socket",
              "Socket(s)", "Hypervisor vendor", "Virtualization type")
    def inventory(items):
        for item in items:
            key = item["field"].strip().rstrip(":")
            if key in fields:
                yield key, item["data"]
            yield from inventory(item.get("children") or ())
    cpu = dict(inventory(json.loads(cpu)["lscpu"]))
    if not all(cpu.get(field) for field in ("Architecture", "CPU(s)", "Model name")):
        raise RuntimeError("runner CPU architecture/count/model absent")
    b.write_json(args.out / "metadata.json", {
        "scope": "capture-observed intervals, not input readiness, GPU presentation or RPC metrics; inspect frames",
        "renderer": "Sway/Pixman; native wl_shm and Noctalia pinned Mesa GLES software",
        "runner": {"lscpu": cpu, "sway": b.command_text("sway", "--version"), "kernel": b.command_text("uname", "-a"),
                   "mesa_ubuntu": b.command_text("dpkg-query", "-W", "mesa-vulkan-drivers"),
                   "mesa_nix": str(args.egl_dri.parent.parent)},
        "rshell_native_sha": args.native_sha,
        "rshell_native_crates_tree": args.native_tree,
        "native_installed_alias": str(args.native),
        "noctalia_sha": "102ad37c506cfa11607b041bb1f32e9c1cac1b36",
        "noctalia_nixpkgs": "23bf3288d87fd6d46b0f2ef6e7050b770839f5d6",
        "fixture": "same 1152x800 Sway/Pixman, one empty workspace, 0 xdg windows, 51 desktop entries, 4 SNI items",
        "default_limits": "offline/plugins off/polkit off; first-run marker; private buses and audio; no real devices/services",
        "native_gpu": False,
        "system_catalogs": isolation,
        "hashes": {role: b.file_digest(getattr(args, role)) for role in ("native", "noctalia")},
    })
    expected_catalog = None
    records = {role: [] for role in ("native-classic", "noc-bar-launcher", "noc-default-private")}
    orders = list(itertools.permutations(records))
    for i in range(args.pairs):
        for position, role in enumerate(orders[(0, 3, 4, 1, 2, 5)[i % 6]]):
            label = f"block-{i+1}-{role}"
            print(label, flush=True)
            record = trial(args, role, args.out / label)
            if expected_catalog is None:
                expected_catalog = record["catalog"]
            elif record["catalog"] != expected_catalog:
                raise RuntimeError("desktop entry contents differ across trial filesystems")
            record.update(block=i + 1, position=position + 1)
            records[role].append(record)
            with (args.out / "raw.jsonl").open("a") as f:
                f.write(json.dumps(record, allow_nan=False) + "\n")

    def distribution(values):
        values = sorted(values)
        return {"n": len(values), "p50": statistics.median(values) if values else None,
                "p95_nearest_rank": values[math.ceil(.95 * len(values))-1] if values else None}
    b.write_json(args.out / "summary.json", {role: {
        "n": len(rows),
        "memory_kib": {phase: {kind: distribution(r[phase][kind] for r in rows)
                                for kind in ("pss_kib", "rss_kib")}
                       for phase in ("fresh", "open", "retained")},
        "cpu_percent_of_one_core_3s": distribution(r["idle_cpu"]["percent_one_core"] for r in rows),
        "capture_upper_bound_ms": {name: distribution(r["timing"][name]["elapsed_upper_ms"]
                                                        for r in rows if r["timing"][name] is not None)
                                   for name in ("first_bar", "first_open_frame", "warm_reopen_frame")},
    } for role, rows in records.items()})
    if args.diagnose_smaps:
        summary = {}
        for role, rows in records.items():
            facts = [json.loads((Path(row["evidence"]) / "smaps-attribution.json").read_text())
                     for row in rows if row["smaps_complete"]]
            groups = sorted({key for snap in facts for key in snap["by_kind"]})
            summary[role] = {"n": len(facts), "expected": len(rows),
                             "pss_kib_median_by_vma_kind": {
                                 key: statistics.median(
                                     snap["by_kind"].get(key, {}).get("pss_kib", 0) for snap in facts)
                                 for key in groups}}
        b.write_json(args.out/"smaps-summary.json", summary)
        if any(s["n"] != s["expected"] for s in summary.values()):
            raise RuntimeError("untimed attribution incomplete; timed comparison remains in summary.json")


if __name__ == "__main__":
    main()
