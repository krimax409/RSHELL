"""Private, screenshot-gated competitor smoke. Capture-observed frame timings; no GPU scan-out or RPC-latency claim."""
import argparse
import hashlib
import json
import os
import re
import shlex
import socket
import itertools
import statistics
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import bench_github as b
import bench_proc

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


def trial(args, role, directory):
    is_noc = role.startswith("noc-")
    binary = args.candidate if role == "rshell-candidate" else args.rshell
    with b.daemon_group() as (group, membership), open_lab(
        binary, size=b.SIZE, fixture="noctalia-empty-workspace", pointer=None, keyboard=args.keyboard,
        tray=args.tray, tray_count=4, extra_apps=48, artifacts=directory, defer_daemon=True,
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
            b.configure_gpu_policy(lab.env, "default")
        menuregion = "220,90 716x620" if is_noc else b.MENU_BADGE
        barregion = ("0,748 1152x50" if role == "noc-bar-launcher" else "0,0 1152x72") if is_noc else b.BAR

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

        def request_open():
            if not is_noc:
                b.require_ack(lab.ipc, "show")
            else:
                path = Path(lab.env["XDG_RUNTIME_DIR"]) / f'noctalia-{lab.env["WAYLAND_DISPLAY"]}.sock'
                with socket.socket(socket.AF_UNIX) as peer:
                    peer.settimeout(4)
                    peer.connect(str(path))
                    peer.sendall(b"panel-open launcher")
                    peer.shutdown(socket.SHUT_WR)
                    reply = peer.makefile("rb").read(4096)
                    if reply.startswith(b"error:"):
                        raise RuntimeError(reply.decode(errors="replace"))

        basebar = frame("no-app-bar", barregion)
        proc = None
        try:
            proc, _, boot = b.gated_launch(lab, group, membership)
            first_bar = None
            if role != "noc-default-private":
                first_bar = visual_interval("fresh-bar", barregion,
                                            lambda img: compare(basebar, img) > 300,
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
                lab.wait("RSHELL bar pixels", lambda: b.color_plate(frame("confirmed-rshell-bar", barregion)), 15)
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
            shownbar = frame("visible-bar", barregion)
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
                                                 lambda img: compare(reference, img) > 1500,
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
                b.user_action(lab, "hide")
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
            graphics_maps = sorted({line.split()[-1] for line in Path(f"/proc/{proc.pid}/maps").read_text().splitlines()
                                    if any(mark in line for mark in ("libvulkan_lvp", "libEGL", "libGLES", "libLLVM", "_dri.so", "libgallium"))})
            return {"role": role, "catalog": catalog, "graphics_mappings_not_adapter_proof": graphics_maps,
                    "fresh": fresh, "open": opened, "retained": retained,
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
    for name in ("rshell", "candidate", "keyboard", "tray", "noctalia", "egl", "egl-dri", "out"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--pairs", type=int, choices=(3, 6), default=3)
    p.add_argument("--candidate-sha", required=True)
    args = p.parse_args()
    if not re.fullmatch(r"[a-f0-9]{40}", args.candidate_sha):
        p.error("candidate requires an immutable SHA")
    b.hosted_only()
    args.out.mkdir()
    isolation = verify_catalog_isolation()
    b.write_json(args.out / "metadata.json", {
        "scope": "capture-observed intervals, not input readiness, GPU presentation or RPC metrics; inspect frames",
        "renderer": "Sway/Pixman; distinct Ubuntu Vulkan/EGL and nixpkgs Mesa GLES software builds",
        "runner": {"sway": b.command_text("sway", "--version"), "kernel": b.command_text("uname", "-a"),
                   "mesa_ubuntu": b.command_text("dpkg-query", "-W", "mesa-vulkan-drivers"),
                   "mesa_nix": str(args.egl_dri.parent.parent)},
        "rshell_base_sha": "8439b24db879cda7c422192b96815b939005518d",
        "rshell_candidate_sha": args.candidate_sha,
        "noctalia_sha": "102ad37c506cfa11607b041bb1f32e9c1cac1b36",
        "noctalia_nixpkgs": "23bf3288d87fd6d46b0f2ef6e7050b770839f5d6",
        "fixture": "same 1152x800 Sway/Pixman, one empty workspace, 0 xdg windows, 51 desktop entries, 4 SNI items",
        "default_limits": "offline/plugins off/polkit off; first-run marker; private buses and audio; no real devices/services",
        "native_gpu": False,
        "system_catalogs": isolation,
        "hashes": {role: b.file_digest(getattr(args, role)) for role in ("rshell", "candidate", "noctalia")},
    })
    expected_catalog = None
    for profile in ("noc-bar-launcher", "noc-default-private"):
        orders = list(itertools.permutations(("rshell-base", "rshell-candidate", profile)))
        for i in range(args.pairs):
            order = orders[(0, 3, 4, 1, 2, 5)[i % 6]]
            for position, role in enumerate(order):
                label = f"{profile}-pair-{i + 1}-{role}"
                print(label, flush=True)
                record = trial(args, role, args.out / label)
                if expected_catalog is None:
                    expected_catalog = record["catalog"]
                elif record["catalog"] != expected_catalog:
                    raise RuntimeError("desktop entry contents differ across trial filesystems")
                record.update(profile=profile, block=i + 1, position=position + 1)
                with (args.out / "raw.jsonl").open("a") as f:
                    f.write(json.dumps(record, allow_nan=False) + "\n")


if __name__ == "__main__":
    main()
