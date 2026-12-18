"""Private, screenshot-gated competitor smoke. Not a release latency benchmark."""
import argparse
import json
import re
import shlex
import statistics
import subprocess
import time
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


def trial(args, role, directory):
    is_noc = role != "rshell"
    with b.daemon_group() as (group, membership), open_lab(
        args.rshell, size=b.SIZE, fixture="noctalia-empty-workspace", pointer=None, keyboard=args.keyboard,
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

        basebar = frame("no-app-bar", barregion)
        proc = None
        try:
            proc, _, _ = b.gated_launch(lab, group, membership)
            # Guard capture/routing independently from the IPC acknowledgment.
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
                lab.wait("RSHELL bar pixels", lambda: b.color_plate(frame("fresh-bar", barregion)), 15)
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
            if is_noc:
                noc("panel-open", "launcher")
                lab.wait("launcher context confirmed", lambda: status().get("activePanelId") == "launcher")
                lab.wait("launcher pixels changed", lambda: compare(closed, frame("opened", menuregion)) > 1500)
            else:
                b.user_action(lab, "show")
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
            return {"role": role, "fresh": fresh, "open": opened, "retained": sample(),
                    "evidence": str(directory)}
        finally:
            if proc is not None:
                stop_group(proc)
                lab.services.pop("daemon", None)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("rshell", "keyboard", "tray", "noctalia", "egl", "egl-dri", "out"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--pairs", type=int, choices=(1, 2, 3, 4), default=3)
    args = p.parse_args()
    b.hosted_only()
    args.out.mkdir()
    b.write_json(args.out / "metadata.json", {
        "scope": "preflight; different rendered UX; manually review screenshots before using memory",
        "rshell_sha": "0e35fd1aed27c971c3fc1c995447fdadfe9fc35c",
        "noctalia_sha": "102ad37c506cfa11607b041bb1f32e9c1cac1b36",
        "noctalia_nixpkgs": "23bf3288d87fd6d46b0f2ef6e7050b770839f5d6",
        "fixture": "same 1152x800 Sway/Pixman, one empty workspace, 0 xdg windows, 51 desktop entries, 4 SNI items",
        "default_limits": "offline/plugins off/polkit off; first-run marker; private buses and audio; no real devices/services",
        "native_gpu": False,
        "hashes": {role: b.file_digest(getattr(args, role)) for role in ("rshell", "noctalia")},
    })
    for mode in ("noc-default-private", "noc-bar-launcher"):
        for i in range(args.pairs):
            order = ("rshell", mode) if i % 2 == 0 else (mode, "rshell")
            for role in order:
                label = f"{mode}-pair-{i + 1}-{role}"
                print(label, flush=True)
                record = trial(args, role, args.out / label)
                with (args.out / "raw.jsonl").open("a") as f:
                    f.write(json.dumps(record, allow_nan=False) + "\n")


if __name__ == "__main__":
    main()
