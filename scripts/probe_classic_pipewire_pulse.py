#!/usr/bin/env python3
"""Wire-format smoke for a private PipeWire graph, not a Rust or UI test.

Run on a disposable Linux worker with pipewire/pipewire-pulse, pactl and pacat
on PATH. Never starts WirePlumber, enumerates hardware, or uses a host socket.
"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import stat
import struct
import subprocess
import tempfile

from test_classic_pactl import require, stop, wait_for


CORE = """
context.properties = { core.daemon = true core.name = rshell-qa-core }
context.spa-libs = {
    support.* = support/libspa-support
    audio.convert.* = audioconvert/libspa-audioconvert
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-access }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-link-factory }
]
context.objects = [
    { factory = metadata args = { metadata.name = default } }
    { factory = spa-node-factory
      args = { factory.name = support.node.driver node.name = RSHELL-QA-Driver
               node.group = pipewire.dummy priority.driver = 20000 } }
]
"""


def interrupt(signum, _):
    raise SystemExit(128 + signum)


def index(value):
    if type(value) is str and value.isascii() and value.isdecimal() and len(value) <= 10:
        value = int(value)
    require(type(value) is int and 0 <= value < 2**32-1, "unexpected private index")
    return value


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--require-playback", action="store_true",
                        help="also require real stream routing; an isolated session policy may be needed")
    args = parser.parse_args()
    require(os.getuid() != 0 and os.getuid() == os.geteuid(), "nonroot fixture required")
    tools = {name: shutil.which(name) for name in ("pipewire", "pipewire-pulse", "pw-metadata", "pactl", "pacat")}
    for name, location in tools.items():
        require(location, f"missing {name}")
        tools[name] = str(Path(location).resolve(strict=True))
    for sig in (signal.SIGHUP, signal.SIGTERM):
        signal.signal(sig, interrupt)
    with tempfile.TemporaryDirectory(prefix="rshell-pipewire-qa.", dir="/tmp") as tmp, contextlib.ExitStack() as stack:
        root = Path(tmp)
        for folder in ("home", "config", "cache", "data", "runtime", "runtime/pulse", "no-config", "no-data"):
            (root / folder).mkdir(mode=0o700)
        runtime = root / "runtime"
        pulse_sock = runtime / "pulse/native"
        core_sock = runtime / "rshell-qa-core"
        client_cfg = root / "config/pulse-client.conf"
        client_cfg.write_text("autospawn = no\nenable-shm = no\n")
        env = {
            "PATH": os.defpath, "LC_ALL": "C", "HOME": str(root / "home"),
            "XDG_RUNTIME_DIR": str(runtime), "XDG_CONFIG_HOME": str(root / "config"),
            "XDG_CACHE_HOME": str(root / "cache"), "XDG_DATA_HOME": str(root / "data"),
            "XDG_CONFIG_DIRS": str(root / "no-config"), "XDG_DATA_DIRS": str(root / "no-data"),
            "PIPEWIRE_CONFIG_DIR": str(root), "PIPEWIRE_RUNTIME_DIR": str(runtime),
            "PIPEWIRE_REMOTE": "rshell-qa-core", "PULSE_RUNTIME_PATH": str(runtime / "pulse"),
            "PULSE_CLIENTCONFIG": str(client_cfg),
            "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={root / 'no-system-bus'}",
            "DBUS_SESSION_BUS_ADDRESS": f"unix:path={root / 'no-session-bus'}",
        }
        (root / "rshell-core.conf").write_text(CORE)
        # In 1.0.5 get_envconf_path terminates lookup if an explicit
        # PIPEWIRE_CONFIG_DIR lacks the name. pw-metadata needs its own
        # default client.conf, separate from both daemon -c files.
        (root / "client.conf").write_text(
            "context.modules = [\n"
            " { name = libpipewire-module-protocol-native }\n"
            " { name = libpipewire-module-metadata }\n"
            "]\n"
        )
        (root / "rshell-pulse.conf").write_text(
            "context.modules = [\n"
            " { name = libpipewire-module-protocol-native }\n"
            " { name = libpipewire-module-client-node }\n"
            # PipeWire 1.0.5's stock Pulse config registers these client
            # factories/marshallers. Presence on the core alone is insufficient.
            " { name = libpipewire-module-adapter }\n"
            " { name = libpipewire-module-metadata }\n"
            " { name = libpipewire-module-protocol-pulse\n"
            f'   args = {{ server.address = [ "unix:{pulse_sock}" ] }} }}\n'
            "]\n"
        )

        def start(name, conf):
            log = stack.enter_context((root / f"{name}.log").open("wb"))
            proc = subprocess.Popen([tools[name], "-c", conf], env=env, stdin=subprocess.DEVNULL,
                                    stdout=log, stderr=subprocess.STDOUT)
            stack.callback(stop, proc)
            return proc

        def verify(path, child):
            require(child.poll() is None, "owned PipeWire process exited")
            st = path.lstat()
            require(stat.S_ISSOCK(st.st_mode) and st.st_uid == os.getuid(), "unexpected audio socket")
            require(path.parent.stat().st_mode & 0o777 == 0o700, "audio socket parent not private")
            with socket.socket(socket.AF_UNIX) as con:
                con.settimeout(1)
                con.connect(str(path))
                pid, uid, _ = struct.unpack("3i", con.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
            require((pid, uid) == (child.pid, os.getuid()), "unexpected private audio peer")
            return True

        endpoint = f"--server=unix:{pulse_sock}"

        def run(*cmd, decode=True):
            verify(core_sock, core)
            verify(pulse_sock, pulse)
            out = subprocess.run([tools["pactl"], endpoint, "--format=json", "--", *cmd], env=env,
                                 capture_output=True, timeout=2, check=True).stdout
            return json.loads(out) if decode else out

        def exact_rows(kind, expected):
            rows = run("list", kind)
            require(isinstance(rows, list), f"unexpected {kind} JSON")
            names = {node["name"] for node in rows}
            require(names <= expected, f"unexpected {kind} outside null fixture")
            return rows if names == expected else None

        last_metadata = None

        def private_metadata(*flags):
            nonlocal last_metadata
            verify(core_sock, core)
            last_metadata = subprocess.run(
                [tools["pw-metadata"], "--remote", "rshell-qa-core", *flags],
                env=env, capture_output=True, timeout=2, check=False, text=True,
            )
            last_metadata.check_returncode()
            return last_metadata.stdout

        def default_registry():
            out = private_metadata("--list")
            return any(line.startswith('Found "default" metadata ') and
                       line.rpartition(" ")[-1].isascii() and line.rpartition(" ")[-1].isdigit()
                       for line in out.splitlines())

        def configured_default(output, source):
            # Configured defaults are metadata; we don't install a policy
            # that promotes them to effective defaults in pactl info.
            meta = private_metadata("-n", "default")
            expected = (("default.configured.audio.sink", output),
                        ("default.configured.audio.source", source))
            return all(any(f"key:'{key}'" in line and f'"{value}"' in line
                           for line in meta.splitlines()) for key, value in expected)

        try:
            core = start("pipewire", "rshell-core.conf")
            wait_for(lambda: verify(core_sock, core))
            pulse = start("pipewire-pulse", "rshell-pulse.conf")
            info = wait_for(lambda: run("info"))
            require("PipeWire" in info.get("server_name", ""), "not the stock PipeWire Pulse server")
            require(isinstance(info.get("cookie"), str), "Pulse info cookie not a string")
            # Refuse unexpected devices before loading or writing any settings.
            require(run("list", "sinks") == [] and run("list", "sources") == [] and
                    run("list", "cards") == [], "nonempty graph before null sinks")
            wait_for(default_registry)
            print(json.dumps({"stage": "private-default-registry",
                              "status": last_metadata.returncode,
                              "stdout_tail": last_metadata.stdout[-1200:],
                              "stderr_tail": last_metadata.stderr[-1200:]}, ensure_ascii=True), flush=True)
            for name in ("rshell_qa_a", "rshell_qa_b"):
                run("load-module", "module-null-sink", f"sink_name={name}", "channels=2", decode=False)
            sinks = wait_for(lambda: exact_rows("sinks", {"rshell_qa_a", "rshell_qa_b"}))
            sources = wait_for(lambda: exact_rows("sources", {"rshell_qa_a.monitor", "rshell_qa_b.monitor"}))
            print(json.dumps({"stage": "verified-private-null-graph",
                              "sinks": sorted(n["name"] for n in sinks),
                              "sources": sorted(n["name"] for n in sources)}, ensure_ascii=True), flush=True)
            for suffix in ("a", "b"):
                run("set-default-sink", f"rshell_qa_{suffix}", decode=False)
                run("set-default-source", f"rshell_qa_{suffix}.monitor", decode=False)
                wait_for(lambda: configured_default(f"rshell_qa_{suffix}", f"rshell_qa_{suffix}.monitor"))
            sink = next(row for row in sinks if row["name"] == "rshell_qa_b")
            run("set-sink-mute", "rshell_qa_b", "1", decode=False)
            run("set-sink-volume", "rshell_qa_b", "42%", decode=False)
            def expected_sink():
                row = next(r for r in run("list", "sinks") if r["name"] == "rshell_qa_b")
                return row["mute"] is True and len(row["volume"]) == 2 and \
                    all(ch.get("value_percent") == "42%" for ch in row["volume"].values())

            wait_for(expected_sink)
            run("set-source-mute", "rshell_qa_b.monitor", "1", decode=False)
            run("set-source-volume", "rshell_qa_b.monitor", "51%", decode=False)
            def expected_source():
                row = next(r for r in run("list", "sources") if r["name"] == "rshell_qa_b.monitor")
                return row["mute"] is True and len(row["volume"]) == 2 and all(
                    ch.get("value_percent") == "51%" for ch in row["volume"].values())
            wait_for(expected_source)
            found = {}

            if args.require_playback:
                print("PipeWire fixture stage: raw playback routing, no session manager", flush=True)
                with open("/dev/zero", "rb") as zeros:
                    play = subprocess.Popen([tools["pacat"], endpoint, "--playback", "--raw",
                                             "--device=rshell_qa_b", "--property=application.name=RSHELL-PipeWire-QA"],
                                            env=env, stdin=zeros, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                stack.callback(stop, play)

                def stream():
                    require(play.poll() is None, "owned playback fixture exited")
                    rows = run("list", "sink-inputs")
                    return next((row for row in rows
                                 if row.get("properties", {}).get("application.name") == "RSHELL-PipeWire-QA"), None)

                found = wait_for(stream)
                require(index(found["sink"]) == index(sink["index"]), "stream not routed to the verified null sink")
                stream_index = str(index(found["index"]))
                run("set-sink-input-mute", stream_index, "1", decode=False)
                run("set-sink-input-volume", stream_index, "37%", decode=False)
                fresh_stream = wait_for(stream)
                for row, expected in ((fresh_stream, "37%"),):
                    require(row["mute"] is True and len(row["volume"]) == 2 and
                            all(ch.get("value_percent") == expected for ch in row["volume"].values()),
                            "PipeWire Pulse mute/volume receipt mismatch")
            fresh_info = run("info")
            require(fresh_info["cookie"] == info["cookie"], "cookie changed during one graph lifetime")
            print(json.dumps({"server": info["server_name"], "reported_version": info["server_version"],
                              "cookie_is_zero": info["cookie"] == "0000:0000",
                              "playback_fields": {key: type(found.get(key)).__name__
                                                  for key in ("index", "client", "owner_module", "sink")},
                              "playback_wire_verified": bool(found), "session_policy": "none",
                              "configured_defaults_verified": True,
                              "null_device_volume_and_mute_verified": True,
                              "object_serial_reported": "object.serial" in found.get("properties", {}),
                              "scope": "raw-pactl-only; no physical audio or Rust/UI proof"}))
        except (RuntimeError, subprocess.SubprocessError) as error:
            if last_metadata is not None:
                print(json.dumps({"stage": "last-private-metadata-probe",
                                  "status": last_metadata.returncode,
                                  "stdout_tail": last_metadata.stdout[-1200:],
                                  "stderr_tail": last_metadata.stderr[-1200:]}, ensure_ascii=True), flush=True)
            stderr = getattr(error, "stderr", None)
            if isinstance(stderr, bytes):
                stderr = stderr[-1500:].decode(errors="replace")
            elif isinstance(stderr, str):
                stderr = stderr[-1500:]
            if stderr:
                print(f"failed private command stderr (tail): {stderr.rstrip()}", flush=True)
            for name in ("pipewire", "pipewire-pulse"):
                log = root / f"{name}.log"
                if log.exists():
                    print(f"{name} private log:\n{log.read_text(errors='replace')[-1800:]}")
            raise


if __name__ == "__main__":
    main()
