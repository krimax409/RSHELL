#!/usr/bin/env python3
"""Explicit private headless fixture; leaves the production SO_PEERCRED checks intact."""
import argparse
import ctypes
import os
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--log", type=Path, required=True)
    parser.add_argument("sway", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.sway[1:] if args.sway[:1] == ["--"] else args.sway
    if len(command) != 3 or Path(command[0]).name != "sway" or command[1] != "--config":
        parser.error("requires -- sway --config <private file>")
    runtime = Path(os.environ["XDG_RUNTIME_DIR"])
    lab = runtime.parent
    signature = os.environ.get("HYPRLAND_INSTANCE_SIGNATURE", "")
    if (not runtime.is_absolute() or runtime.resolve() != runtime or runtime.name != "r"
            or runtime.stat().st_uid != os.geteuid()
            or stat.S_IMODE(runtime.stat().st_mode) != 0o700
            or not re.fullmatch(r"agent-fake-[A-Za-z0-9_-]+", signature)
            or not all(p.is_absolute() and p.resolve().is_relative_to(lab) for p in
                       [args.fixture, args.log, Path(command[2])])
            or lab.stat().st_uid != os.geteuid()
            or stat.S_IMODE(lab.stat().st_mode) & 0o077):
        parser.error("refusing nonprivate or unexpected fixture runtime")
    env = os.environ.copy()
    for key in ("SWAYSOCK", "WAYLAND_SOCKET", "WAYLAND_DISPLAY", "DISPLAY"):
        env.pop(key, None)
    if env.get("WLR_BACKENDS") not in (None, "headless"):
        parser.error("the test must use a private headless compositor")
    env.update(WLR_BACKENDS="headless", WLR_LIBINPUT_NO_DEVICES="1")
    root = runtime / "hypr" / signature
    root.mkdir(mode=0o700, parents=True, exist_ok=False)
    listeners = []
    helper = None
    try:
        # Bind and listen in THIS process: SO_PEERCRED is our PID even after exec
        # of Sway, while the otherwise identical mock handles only record/reply.
        for name in (".socket.sock", ".socket2.sock"):
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            listeners.append(listener)
            listener.bind(str(root / name))
            listener.listen(16)
        fds = tuple(s.fileno() for s in listeners)
        parent = os.getpid()
        libc = ctypes.CDLL(None, use_errno=True)

        def stop_with_compositor():
            if libc.prctl(1, signal.SIGTERM, 0, 0, 0) != 0 or os.getppid() != parent:
                os._exit(125)

        with args.log.open("xb") as log:
            helper = subprocess.Popen(
                [sys.executable, "-B", str(Path(__file__).with_name("fake-hyprland.py")),
                 str(args.fixture), "--prebound", *map(str, fds)],
                stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
                pass_fds=fds, preexec_fn=stop_with_compositor, env=env,
            )
        # Python sockets default to CLOEXEC; only the helper keeps them open.
        os.execvpe(command[0], command, env)
    finally:
        if helper is not None:
            helper.terminate()
            helper.wait(timeout=3)
        for listener in listeners:
            listener.close()
        if root.is_dir():
            shutil.rmtree(root)


if __name__ == "__main__":
    main()
