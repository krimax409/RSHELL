#!/usr/bin/env python3
"""Exercise the actual start-menu binary with private Wayland and D-Bus sessions."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from gridlines import read_png

ROOT = Path(__file__).resolve().parent.parent
GREEN = (8, 245, 130)
INK = (236, 235, 230)
WIDTH, HEIGHT = 1152, 800


def rgb_count(rows, color, tolerance=12):
    r, g, b = color
    return sum(abs(px[0] - r) <= tolerance and abs(px[1] - g) <= tolerance and
               abs(px[2] - b) <= tolerance for row in rows for px in row)


def wait_for(description, check, timeout=8):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(0.06)
    raise RuntimeError(f"timed out waiting for {description}")


def is_socket(path):
    try:
        return stat.S_ISSOCK(path.stat().st_mode)
    except FileNotFoundError:
        return False


def smoke(directory, binary):
    # A short pathname avoids the Linux sockaddr_un path limit. mkdtemp sets
    # 0700, and a fresh directory can never contain a real user's sockets.
    runtime = directory / "r"
    runtime.mkdir(mode=0o700)
    env = os.environ.copy()
    for key in ("DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "I3SOCK", "START_MENU_NO_BAR",
                "START_MENU_PREVIEW", "DBUS_STARTER_ADDRESS", "DBUS_STARTER_BUS_TYPE",
                "NOTIFY_SOCKET", "XDG_CURRENT_DESKTOP", "XDG_SESSION_ID"):
        env.pop(key, None)
    env.update(HOME=str(directory), XDG_RUNTIME_DIR=str(runtime),
               XDG_CONFIG_HOME=str(directory / "config"), XDG_STATE_HOME=str(directory / "state"),
               XDG_CACHE_HOME=str(directory / "cache"), XDG_DATA_HOME=str(directory / "data"),
               XDG_DATA_DIRS=str(directory / "data"), XDG_CONFIG_DIRS=str(directory / "config"),
               XDG_SESSION_TYPE="wayland", WAYLAND_DISPLAY="rshell-smoke-unbound",
               HYPRLAND_INSTANCE_SIGNATURE="agent-fake-smoke",
               WLR_BACKENDS="headless", WLR_RENDERER="pixman", WLR_HEADLESS_OUTPUTS="1",
               WLR_LIBINPUT_NO_DEVICES="1", LIBGL_ALWAYS_SOFTWARE="1")
    env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={runtime / 'bus'}"
    # Fail closed if a future test accidentally invokes a power action.
    env["DBUS_SYSTEM_BUS_ADDRESS"] = f"unix:path={runtime / 'no-system-bus'}"
    stubs = directory / "bin"
    stubs.mkdir()
    for utility in ("systemctl", "loginctl", "systemd-run", "hyprctl", "hyprshutdown"):
        path = stubs / utility
        path.write_text("#!/bin/sh\nexit 125\n")
        path.chmod(0o700)
    noctalia = stubs / "noctalia"
    noctalia.write_text("#!/bin/sh\n[ \"$*\" = 'msg notification-dnd-status' ] || exit 125\nprintf 'false\\n'\n")
    noctalia.chmod(0o700)
    env["PATH"] = f"{stubs}:{env['PATH']}"

    apps = directory / "data/applications"
    apps.mkdir(parents=True)
    icon = directory / "telegram.svg"
    icon.write_text('<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">'
                    '<rect width="32" height="32" fill="#08f582"/></svg>')
    # Use an id not in the stock pinned list. We check the right-hand dossier,
    # where the home screen can't accidentally mimic the search result.
    (apps / "sample-telegram.desktop").write_text(
        f"[Desktop Entry]\nType=Application\nName=Telegram\nExec=/bin/true\nIcon={icon}\n")
    (apps / "sample-notes.desktop").write_text(
        "[Desktop Entry]\nType=Application\nName=Notes\nExec=/bin/true\n")
    config = directory / "config/rshell"
    config.mkdir(parents=True)
    (config / "bar.json").write_text('{"live_preview":"never"}\n')

    bus_config = directory / "dbus.conf"
    bus_config.write_text(f"""<busconfig>
  <type>session</type>
  <listen>{env["DBUS_SESSION_BUS_ADDRESS"]}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/>
  </policy>
</busconfig>""")
    sway_config = directory / "sway.conf"
    sway_config.write_text(f"xwayland disable\noutput HEADLESS-1 mode {WIDTH}x{HEIGHT}\n")

    with ExitStack() as stack:
        def spawn(name, *args):
            log = stack.enter_context((directory / f"{name}.log").open("w"))
            child = subprocess.Popen(args, env=env, stdout=log, stderr=subprocess.STDOUT)
            stack.callback(stop, child)
            return child

        def run(*args, **kwargs):
            return subprocess.run(args, env=env, check=True, timeout=6, **kwargs)

        def stop(child):
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=3)

        def picture(label, region):
            output = directory / f"{label}.png"
            run("grim", "-g", region, output)
            return read_png(output)

        def capture_crop(label, predicate, region):
            def observed():
                rows = picture(label, region)
                return predicate(rows)
            wait_for(label, observed)

        spawn("bus", "dbus-daemon", "--nofork", f"--config-file={bus_config}")
        wait_for("the private D-Bus socket", lambda: is_socket(runtime / "bus"))
        spawn("sway", "sway", "--config", sway_config)
        socket = wait_for("the headless Wayland socket", lambda: next(
            (path for path in runtime.glob("wayland-*") if re.fullmatch(r"wayland-\d+", path.name)
             and is_socket(path)), None))
        env["WAYLAND_DISPLAY"] = socket.name

        fake = runtime / "hypr/agent-fake-smoke/.socket.sock"
        spawn("hypr", sys.executable, "-B", ROOT / "scripts/fake-hyprland.py",
              ROOT / "scripts/fixtures/bar-normal.json")
        wait_for("mock Hyprland", lambda: is_socket(fake))

        def ready():
            result = subprocess.run([binary, "reload"], env=env, timeout=6, capture_output=True)
            return result.returncode == 0

        daemon = spawn("daemon", binary, "daemon")
        ipc = runtime / f"rshell-start-menu-{socket.name}.sock"
        wait_for("the daemon socket", lambda: is_socket(ipc) and ready())
        # Crop away the clock and pointer. The first active tab is the bar's
        # own full-contrast ink, not a cursor or wall clock update.
        capture_crop("bar", lambda rows: rgb_count(rows, INK) > 30, f"0,{HEIGHT-35} 240x31")
        menu = "260,40 620x680"
        dossier = "580,120 285x530"
        blank = picture("closed", menu)
        run(binary, "show")
        capture_crop("shown", lambda rows: rgb_count(rows, INK) > rgb_count(blank, INK) + 60,
                     menu)
        # Keep the virtual keyboard connected until the frame is inspected.
        keyboard = spawn("keyboard", "wtype", "-s", "150", "telegram", "-s", "5000")
        capture_crop("search", lambda rows: rgb_count(rows, GREEN) > 60, dossier)
        stop(keyboard)
        run(binary, "hide")
        capture_crop("hidden", lambda rows: rows == blank, menu)
        run(binary, "toggle")
        capture_crop("toggled", lambda rows: rgb_count(rows, INK) > rgb_count(blank, INK) + 60,
                     menu)
        run(binary, "quit")
        if daemon.wait(timeout=6) != 0 or ipc.exists():
            raise RuntimeError("quit did not shut down the daemon and unlink its socket")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/debug/start-menu")
    a = parser.parse_args()
    binary = a.bin.resolve()
    for tool in (str(binary), "sway", "grim", "wtype", "dbus-daemon"):
        if not shutil.which(tool):
            parser.error(f"not executable or not in PATH: {tool}")
    if os.getuid() == 0:
        parser.error("run as a regular user; sway will not run as root")
    with tempfile.TemporaryDirectory(prefix="rs-smoke-", dir="/tmp") as work:
        directory = Path(work)
        try:
            smoke(directory, binary)
        except (OSError, RuntimeError, subprocess.SubprocessError) as err:
            for log in sorted(directory.glob("*.log")):
                print(f"--- {log.name} ---\n{log.read_text(errors='replace')[-6000:]}", file=sys.stderr)
            print(f"headless smoke: {err}", file=sys.stderr)
            return 1
    print("headless smoke passed: bar, show, keyboard search, hide, toggle, quit")
    return 0


if __name__ == "__main__":
    sys.exit(main())
