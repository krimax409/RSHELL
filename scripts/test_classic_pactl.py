#!/usr/bin/env python3
"""Real Pactl validation against owned, temporary null devices only.

Hosted prerequisites: Ubuntu pulseaudio + pulseaudio-utils, Python 3, nonroot.
Pass a freshly built native Rust test binary with --test-bin; --probe-only
checks the private Pulse wire format and commands without building Rust.
"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import signal
import socket
import stat
import struct
import subprocess
import tempfile
import time


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def wait_for(check, *, timeout=4):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            value = check()
            if value:
                return value
        except (FileNotFoundError, ConnectionRefusedError, subprocess.CalledProcessError):
            pass
        time.sleep(0.04)
    raise RuntimeError("private PulseAudio fixture did not become ready")


def stop(proc):
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=2)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=2)


def interrupt(signum, _):
    raise SystemExit(128 + signum)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--probe-only", action="store_true")
    mode.add_argument("--test-bin", type=Path)
    args = parser.parse_args()
    require(os.getuid() != 0 and os.getuid() == os.geteuid(), "nonroot fixture required")
    if args.test_bin:
        args.test_bin = args.test_bin.resolve(strict=True)
    for sig in (signal.SIGHUP, signal.SIGTERM):
        signal.signal(sig, interrupt)
    # Ignore ambient TMPDIR, user audio/session vars, config, auth and autospawn.
    with tempfile.TemporaryDirectory(prefix="rshell-pulse-qa.", dir="/tmp") as tmp, contextlib.ExitStack() as stack:
        root = Path(tmp)
        for directory in ("home", "config", "cache", "runtime", "runtime/pulse", "missing", "config/pulse"):
            (root / directory).mkdir(mode=0o700)
        cookie = root / "auth"
        cookie.write_bytes(os.urandom(256))
        cookie.chmod(0o600)
        client = root / "config/pulse/client.conf"
        client.write_text("autospawn = no\nenable-shm = no\n")
        sock = root / "runtime/pulse/native"
        env = {
            "PATH": os.defpath, "LC_ALL": "C", "HOME": str(root / "home"),
            "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={root / 'no-system-bus'}",
            "DBUS_SESSION_BUS_ADDRESS": f"unix:path={root / 'no-session-bus'}",
            "XDG_CONFIG_HOME": str(root / "config"), "XDG_CACHE_HOME": str(root / "cache"),
            "XDG_RUNTIME_DIR": str(root / "runtime"), "PULSE_RUNTIME_PATH": str(root / "runtime/pulse"),
            "PULSE_CLIENTCONFIG": str(client), "PULSE_COOKIE": str(cookie),
        }
        config = root / "server.pa"
        config.write_text(
            "load-module module-null-sink sink_name=rshell_qa_a channels=2\n"
            "load-module module-null-sink sink_name=rshell_qa_b channels=2\n"
            "set-default-sink rshell_qa_a\nset-default-source rshell_qa_a.monitor\n"
            f"load-module module-native-protocol-unix socket={sock} auth-cookie={cookie}\n"
        )
        with (root / "daemon.log").open("wb") as daemon_log:
            daemon = subprocess.Popen(
                ["pulseaudio", "--daemonize=no", "--use-pid-file=no", "--disable-shm=yes",
                 "--exit-idle-time=-1", "--log-target=stderr", "-nF", str(config)],
                env=env, stdin=subprocess.DEVNULL, stdout=daemon_log, stderr=subprocess.STDOUT,
            )
        stack.callback(stop, daemon)

        def verified():
            require(daemon.poll() is None, "owned PulseAudio daemon exited")
            st = sock.lstat()
            require(stat.S_ISSOCK(st.st_mode) and st.st_uid == os.getuid(), "unexpected audio socket")
            require(sock.parent.stat().st_mode & 0o777 == 0o700, "audio socket parent not private")
            with socket.socket(socket.AF_UNIX) as con:
                con.settimeout(1)
                con.connect(str(sock))
                pid, uid, _ = struct.unpack("3i", con.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
            require((pid, uid) == (daemon.pid, os.getuid()), "audio peer is not our daemon")
            return True

        endpoint = f"--server=unix:{sock}"

        def pactl(*cmd, decode=True):
            verified()
            data = subprocess.run(
                ["pactl", endpoint, "--format=json", "--", *cmd], env=env, check=True,
                timeout=2, stdin=subprocess.DEVNULL, capture_output=True,
            ).stdout
            return json.loads(data) if decode else None

        try:
            info = wait_for(lambda: pactl("info"))
        except (RuntimeError, subprocess.CalledProcessError):
            # Private daemon only; no host configuration or credentials are read.
            print((root / "daemon.log").read_text(errors="replace")[-2000:])
            raise
        require(info["server_name"] == "pulseaudio", "not the stock PulseAudio server")
        require(info["default_sink_name"] == "rshell_qa_a", "unexpected default sink")
        require(info["default_source_name"] == "rshell_qa_a.monitor", "unexpected default source")
        require(isinstance(info["cookie"], str) and len(info["cookie"]) == 9, "unexpected generation format")
        require({row["name"] for row in pactl("list", "sinks")} == {"rshell_qa_a", "rshell_qa_b"}, "unexpected sink list")
        require({row["name"] for row in pactl("list", "sources")} ==
                {"rshell_qa_a.monitor", "rshell_qa_b.monitor"}, "unexpected source list")
        with open("/dev/zero", "rb") as zeros:
            playback = subprocess.Popen(
                ["pacat", endpoint, "--playback", "--raw", "--device=rshell_qa_a",
                 "--property=application.name=RSHELL-Pulse-QA",
                 "--property=application.id=org.rshell.PulseQA"],
                env=env, stdin=zeros, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
        stack.callback(stop, playback)

        def playing():
            rows = pactl("list", "sink-inputs")
            return next((row for row in rows
                         if row["properties"].get("application.name") == "RSHELL-Pulse-QA"), None)

        stream = wait_for(playing)
        # Stock pactl v17 encodes the client index as decimal text (or
        # JSON null for an unowned stream), whereas synthetic or newer
        # response formats may use a JSON integer. This fixture owns it.
        client = stream["client"]
        if isinstance(client, str) and client.isascii() and len(client) <= 10 and client.isdecimal():
            client = int(client)
        require(type(client) is int and 0 <= client < 0xffffffff,
                "playback lacks a valid stable client index")
        require(isinstance(stream["mute"], bool), "playback mute is not boolean")
        require(len(stream["volume"]) == 2 and
                all(x["value_percent"].endswith("%") for x in stream["volume"].values()),
                "playback channel percentages are missing")
        if args.probe_only:
            for cmd in (
                ("set-default-sink", "rshell_qa_b"),
                ("set-default-source", "rshell_qa_b.monitor"),
                ("set-sink-mute", "rshell_qa_b", "1"),
                ("set-sink-volume", "rshell_qa_b", "42%"),
                ("set-sink-input-mute", str(stream["index"]), "1"),
                ("set-sink-input-volume", str(stream["index"]), "37%"),
            ):
                pactl(*cmd, decode=False)
            fresh = pactl("info")
            require(fresh["cookie"] == info["cookie"], "generation changed in one server lifetime")
            require((fresh["default_sink_name"], fresh["default_source_name"]) ==
                    ("rshell_qa_b", "rshell_qa_b.monitor"), "default did not change")
            sink = next(row for row in pactl("list", "sinks") if row["name"] == "rshell_qa_b")
            require(sink["mute"] and all(ch["value_percent"] == "42%" for ch in sink["volume"].values()),
                    "sink mute or volume did not change")
            stream = playing()
            require(stream["mute"] and all(ch["value_percent"] == "37%" for ch in stream["volume"].values()),
                    "playback mute or volume did not change")
        else:
            verified()
            env.update(RSHELL_PULSE_QA_ROOT=str(root), RSHELL_PULSE_QA_PID=str(daemon.pid))
            test = "classic_audio::tests::real_pactl_private_null_audio"
            subprocess.run([str(args.test_bin), "--ignored", "--exact", test, "--nocapture"],
                           env=env, timeout=30, check=True, stdin=subprocess.DEVNULL)
            # Missing runtime branch is a fresh process, never mutates global env in Rust.
            env.update(XDG_RUNTIME_DIR=str(root / "missing"), RSHELL_PULSE_QA_MISSING="1")
            subprocess.run([str(args.test_bin), "--ignored", "--exact", test, "--nocapture"],
                           env=env, timeout=12, check=True, stdin=subprocess.DEVNULL)
        print(json.dumps({"server": info["server_name"], "version": info["server_version"],
                          "private_null_sinks": 2, "private_monitor_sources": 2,
                          "playback_channels": 2, "rust_backend": not args.probe_only}))


if __name__ == "__main__":
    main()
