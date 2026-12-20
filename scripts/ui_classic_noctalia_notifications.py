#!/usr/bin/env python3
"""Real pinned Noctalia provider; translated events are ONLY a private Hyprland lab fixture."""
import argparse
import json
from pathlib import Path
import re
import shlex
import socket
import subprocess
import time

import bench_github as bench
from bench_classic_parity import H, W, commit_png, native_lab_env, observed, rectangle, rgb_count
from gridlines import decode_png
from ui_lab import is_socket, open_lab, pointer_command, stop_group

CONFIG = """[shell]
offline_mode = true
telemetry_enabled = false
polkit_agent = false
clipboard_enabled = false
external_ip_enabled = false
[plugins]
source = []
auto_update = "none"
[bar.default]
position = "top"
start = []
center = ["clock"]
end = []
[wallpaper]
enabled = false
[dock]
enabled = false
[desktop_widgets]
enabled = false
[notification]
enable_daemon = true
position = "top_right"
offset_y = 80
[calendar.reminders]
enabled = false
[osd]
enabled = false
[lockscreen]
enabled = false
[system.monitor]
enabled = false
"""
FREEDESKTOP = "org.freedesktop.Notifications"
BELL = re.compile(r"classic-notifications dnd=(\w+) observed_toast=(true|false) bell_x=([\d.]+)"
                  r" bell_y=([\d.]+) bell_w=([\d.]+) bell_h=([\d.]+) output=(\S+)")
NOC_SURFACE = re.compile(r"\.get_layer_surface\([^\n]*[\x22]noctalia-([^\x22]+)[\x22]")
# New libwayland inserts ANSI escapes between the method and its arguments
# even when redirected (as it did on the hosted runner).
ANSI_CSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")

ARD = "RSHELL managed fixture"  # No host user, history or records are read.


def layer_names(trace):
    return NOC_SURFACE.findall(ANSI_CSI.sub("", trace))


def check_trace_decoder():
    actual_style=(r'zwlr_layer_shell_v1' + "\x1b[35m#11\x1b[36m.get_layer_surface\x1b[0m"
                  + '(new id zwlr_layer_surface_v1#53, wl_surface#50, wl_output#33, 3, "noctalia-notification")')
    unrelated='other_surface.attach(0, "noctalia-notification")'
    if layer_names(actual_style + "\n" + unrelated) != ["notification"]:
        raise RuntimeError("actual colored Wayland trace regression")


def changed_pixels(before, after):
    return sum(max(abs(p[i]-q[i]) for i in range(3)) >= 8
               for left,right in zip(before, after) for p,q in zip(left,right))


def run(args, scale, out):
    out.mkdir(parents=True, exist_ok=False)
    result = {"scale": scale, "backend": "real pinned Noctalia v5.8.0",
              "transport": "real Wayland/D-Bus/Noctalia IPC; Hyprland layer event bridge is synthetic",
              "passed": False}
    with bench.daemon_group() as (group, membership), open_lab(
        args.native, size=(W, H), pointer=args.pointer, keyboard=args.keyboard, artifacts=out,
        fixture="bar-worst", bar={"autohide": False, "seconds": False}, defer_daemon=True,
        output_scale=scale,
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        lab.env["PIPEWIRE_RUNTIME_DIR"] = lab.env["XDG_RUNTIME_DIR"]
        lab.env["PULSE_SERVER"] = "unix:" + lab.env["XDG_RUNTIME_DIR"] + "/unavailable-pulse"
        lab.env["FORCE_COLOR"] = "0"
        config = lab.directory/"config/noctalia"
        config.mkdir()
        (config/"config.toml").write_text(CONFIG)
        state = lab.directory/"state/noctalia"
        state.mkdir()
        (state/".setup-complete").touch()
        driver_paths = {
            "__EGL_VENDOR_LIBRARY_FILENAMES": str(args.egl),
            "LIBGL_DRIVERS_PATH": str(args.egl_dri),
            "LD_LIBRARY_PATH": str(args.egl_dri.parent),
        }
        # The same real Noctalia CLI/daemon under a private per-arm runtime.
        # Reject any accidental path to the host bus or compositor environment.
        wrapper = lab.directory/"notification-noctalia"
        launch = ["#!/bin/sh", "set -eu", "unset HYPRLAND_INSTANCE_SIGNATURE",
                  "export XDG_CURRENT_DESKTOP=sway"] + [
                      f"export {key}={shlex.quote(value)}" for key,value in driver_paths.items()]
        launch.append(f"exec {shlex.quote(str(args.noctalia))} \"$@\"")
        wrapper.write_text("\n".join(launch) + "\n")
        wrapper.chmod(0o700)
        validation = lab.run(wrapper, "config", "validate", config/"config.toml",
                             capture_output=True, text=True)
        if "error:" in validation.stdout.lower():
            raise RuntimeError("actual Noctalia rejected notification fixture")
        lab.env["WAYLAND_DEBUG"] = "client"
        try:
            provider = lab.spawn("noctalia", wrapper)
        finally:
            lab.env.pop("WAYLAND_DEBUG", None)
        noclog = lab.directory/"noctalia.log"
        def noc(*argv):
            return lab.run(wrapper, "msg", *argv, capture_output=True, text=True).stdout.strip()

        def dbus(*argv):
            return lab.run("busctl", f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}", "--timeout=2s",
                           "call", *argv, capture_output=True, text=True).stdout.strip()

        def provider_ready():
            try:
                status = noc("notification-dnd-status")
                reply = dbus("org.freedesktop.DBus", "/org/freedesktop/DBus",
                             "org.freedesktop.DBus", "GetConnectionUnixProcessID", "s", FREEDESKTOP)
                return status in ("on","off") and reply == f"u {provider.pid}"
            except (OSError, subprocess.SubprocessError):
                return False
        lab.wait("DND and actual private Noctalia D-Bus service owner", provider_ready, timeout=16)
        result["provider_pid_matches_private_owner"] = True
        noc("notification-dnd-set", "off")
        if noc("notification-dnd-status") != "off":
            raise RuntimeError("DND initial state is not confirmed")
        alias = str(args.native.absolute())
        lab.shutdown_argv = (alias, "quit", "--classic-lab")
        bench.gated_launch(lab, group, membership, command=(alias,"daemon","--classic-lab"))
        lab.wait("native IPC", lambda: is_socket(lab.ipc))
        log = lab.directory/"daemon.log"
        fifo = lab.directory/"pointer.pipe"
        def current():
            rows = BELL.findall(log.read_text())
            return rows[-1] if rows else None

        def bell(expect, has_toast):
            return lab.wait(f"real RSHELL update: {expect}, {has_toast}",
                            lambda: (row if (row := current()) and row[:2] == (expect,str(has_toast).lower())
                                     else None))

        def surface_count(name):
            return layer_names(noclog.read_text()).count(name)

        def notify(label):
            row = dbus(FREEDESKTOP, "/org/freedesktop/Notifications", FREEDESKTOP, "Notify",
                       "susssasa{sv}i", ARD, "0", "", label, "Private fixture data",
                       "0", "0", "9000")
            if not (match := re.fullmatch(r"u ([1-9]\d*)",row)):
                raise RuntimeError(f"Noctalia did not return a genuine D-Bus id: {row}")
            return int(match[1])

        def layer_receipt():
            # Sway does not expose a Hyprland layer event socket. Translate only
            # after seeing the provider perform its actual Wayland layer request.
            peer = Path(lab.env["XDG_RUNTIME_DIR"])/"hypr"/lab.env["HYPRLAND_INSTANCE_SIGNATURE"]/".socket.sock"
            with socket.socket(socket.AF_UNIX) as conn:
                conn.settimeout(2)
                conn.connect(str(peer))
                conn.sendall(b"bench/notification/open")
                conn.shutdown(socket.SHUT_WR)
                if conn.recv(32).strip() != b"ok":
                    raise RuntimeError("isolated Hyprland event fixture rejected the receipt")

        row = bell("off",False)
        if row[-1] != "HEADLESS-1":
            raise RuntimeError(f"unexpected output: {row[-1]}")
        x,y,w,h = map(float,row[2:6])
        p = (round(x+w/2), H-40+round(y+h/2))
        zone = rectangle((round(x),H-40,round(w),40))
        accent = lambda pixels: rgb_count(pixels, (255,107,26))
        dot = lambda pixels: 12 <= accent(pixels) <= 50
        empty = lambda pixels: accent(pixels) < 5
        commit_png(lab,"native-bell-before",observed(lab,zone,empty))
        # Cover the full horizontal to fit the application's actual default
        # toast anchor, but not the Noctalia bar or RSHELL/HUD at the bottom.
        toast_zone = rectangle((0,60,W,360))
        def raw():
            return lab.run("grim", "-g", toast_zone, "-", capture_output=True).stdout
        original = decode_png(raw())
        initial = surface_count("notification")
        first = notify("RSHELL notification proof 01")
        lab.wait("actual Noctalia toast layer", lambda:surface_count("notification") > initial)
        observed(lab,toast_zone,lambda px:changed_pixels(original,px)>100)
        time.sleep(.40)  # Do not mistake the first toast's reveal for the second.
        toast1 = observed(lab,toast_zone,lambda px:changed_pixels(original,px)>800)
        commit_png(lab,"noctalia-toast-real",toast1)
        layer_delta_first = surface_count("notification")-initial
        for _ in range(layer_delta_first):
            layer_receipt()
        bell("off",True)
        first_dot = observed(lab,zone,dot)
        commit_png(lab,"native-bell-observed",first_dot)

        count_before = surface_count("notification")
        before2 = decode_png(toast1[1])
        second = notify("RSHELL notification proof 02")
        if second == first:
            raise RuntimeError("two different synthetic messages were folded into one notification id")
        toast2 = observed(lab,toast_zone,lambda px:changed_pixels(before2,px)>1200)
        commit_png(lab,"noctalia-toast-overlap",toast2)
        time.sleep(.20)
        overlap_layers = surface_count("notification")-count_before
        for _ in range(overlap_layers):
            layer_receipt()
        bell("off",True)
        same_dot = observed(lab,zone,dot)
        commit_png(lab,"native-bell-overlap",same_dot)
        if decode_png(first_dot[1]) != decode_png(same_dot[1]):
            raise RuntimeError("overlapping Noctalia toasts changed the single dot")
        result["overlap"] = {"true_notification_ids":[first,second],
                             "first_new_layers":layer_delta_first,"second_new_layers":overlap_layers,
                             "rshell_observed_toast_dot":True,"rshell_numeric_badge":False,
                             "dot_rgb_exact":True,"authoritative_unread_verified":False}
        bench.write_json(out/"partial.json",result)

        def control_layers():
            names=layer_names(noclog.read_text())
            return sum(name in ("panel","attached-panel","floating-panel") for name in names)
        def panel_status():
            return json.loads(noc("status"))
        n = control_layers()
        panel_area=rectangle((0,48,W,H-88))
        before_panel=decode_png(lab.run("grim","-g",panel_area,"-",capture_output=True).stdout)
        pointer_command(fifo,("abs",*map(str,p)))
        pointer_command(fifo,("click","left"))
        # RSHELL outgoing command and actual compositor panel from the real
        # provider; the incoming Hyprland route isn't claimed as real here.
        bell("off",False)
        commit_png(lab,"native-bell-cleared",observed(lab,zone,empty))
        lab.wait("real provider control-center status and Wayland role",
                 lambda: control_layers()>n and panel_status().get("activePanelId")=="control-center")
        panel=observed(lab,panel_area,lambda pixels:changed_pixels(before_panel,pixels)>6000)
        commit_png(lab,"noctalia-open-notification-panel",panel)
        result["bell_opened_real_panel"] = True
        result["provider_layer_names"] = layer_names(noclog.read_text())
        bench.write_json(out/"partial.json",result)
        noc("panel-close","control-center")
        lab.wait("real provider panel closed",lambda: panel_status().get("panelOpen") is False)
        # Let the real provider's close animation finish before clicking the bar.
        time.sleep(.35)
        pointer_command(fifo,("abs",*map(str,p)))
        t = bench.monotonic()
        pointer_command(fifo,("click","right"))
        bell("on",False)
        observed(lab,zone,empty)
        if noc("notification-dnd-status")!="on":
            raise RuntimeError("RSHELL right click did not change actual Noctalia DND state")
        result["visible_dnd_confirmation_ms_observer_bound"]=(bench.monotonic()-t)/1e6
        gone=observed(lab,toast_zone,lambda pixels:changed_pixels(original,pixels)<100)
        commit_png(lab,"noctalia-dnd-pre-notify",gone)
        ready=decode_png(gone[1])
        before_dnd=surface_count("notification")
        third=notify("RSHELL notification suppression proof 03")
        deadline=time.monotonic()+.6
        negatives=0
        while time.monotonic()<deadline or negatives<3:
            if changed_pixels(ready,decode_png(raw()))>=100:
                raise RuntimeError("a DND-suppressed message painted new toast pixels")
            negatives+=1
        if third in (first,second) or surface_count("notification")!=before_dnd:
            raise RuntimeError("a DND-suppressed notification opened a real toast layer")
        bell("on",False)
        observed(lab,zone,empty)
        result["third_accepted_without_new_toast_layer"]=True
        result["third_no_toast_samples"]=negatives

        # Stop only the privately spawned fixture service to exercise loss of
        # provider without installing, reading, or touching a live desktop.
        stop_group(lab.services.pop("noctalia"))
        pointer_command(fifo,("click","right"))
        bell("unknown",False)
        result["provider_absence_is_unknown"] = True
        result["passed"]=True
        bench.write_json(out/"result.json",result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("native","noctalia","pointer","keyboard","egl","egl-dri","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    args = parser.parse_args()
    check_trace_decoder()
    bench.hosted_only()
    args.out.mkdir(parents=True, exist_ok=True)
    failures=[]
    for scale in (1.0,1.25):
        try:
            run(args,scale,args.out/str(scale))
        except (OSError, RuntimeError, TimeoutError, ValueError, subprocess.SubprocessError) as err:
            failures.append({"scale":scale,"error":str(err)})
    bench.write_json(args.out/"verdict.json",{"pass":not failures,"failures":failures})
    if failures:
        raise RuntimeError(failures)


if __name__=="__main__":
    main()
