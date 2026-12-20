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
import re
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



CONFIGURED_UPDATE = re.compile(
    r"update: id:0 key:'(default\.configured\.audio\.(?:sink|source))' "
    r"value:'([^']*)' type:'Spa:String:JSON'"
)


def configured_node_matches(metadata, node_name):
    # Compare one exact JSON object per configured core key. Don't accept an
    # effective default, another subject, ambiguous events, or a substring.
    seen = set()
    for line in metadata.splitlines():
        match = CONFIGURED_UPDATE.fullmatch(line)
        if match is None:
            continue
        key, value = match.groups()
        try:
            fields = json.loads(value, object_pairs_hook=list)
        except json.JSONDecodeError:
            return False
        if key in seen or fields != [("name", node_name)]:
            return False
        seen.add(key)
    return seen == {"default.configured.audio.sink", "default.configured.audio.source"}


def monitor_alias(sink, source):
    node = sink["name"]
    alias = f"{node}.monitor"
    # Pulse 1.0.5 exports both views of the same PipeWire node. Verify
    # both directions, including the shared native index, before writing.
    require(
        source["name"] == alias and sink.get("monitor_source") == alias
        and source.get("monitor_source") == node
        and index(source["index"]) == index(sink["index"]),
        f"{alias} is not the verified monitor of {node}",
    )
    return alias


PLAYBACK_NAME = "RSHELL-PipeWire-QA"
NULL_NODES = {"RSHELL-QA-Driver", "rshell_qa_a", "rshell_qa_b"}
STEREO = ("FL", "FR")


def props(obj):
    return obj.get("info", {}).get("props", {})


def stereo_roster(graph, pulse_row, play_pid):
    """Authorize only the two named null sinks and the attested owned stream."""
    require(isinstance(graph, list), "unexpected private native graph JSON")
    objects = lambda kind: [o for o in graph if o.get("type") == f"PipeWire:Interface:{kind}"]
    require(not objects("Device"), "unexpected hardware/device in private native graph")
    nodes = objects("Node")
    require(len(nodes) <= len(NULL_NODES) + 1, "unexpected native node count")
    serial = pulse_row.get("properties", {}).get("object.serial")
    own_nodes = {}
    playback = None
    for node in nodes:
        obj = props(node)
        name = obj.get("node.name")
        if name in NULL_NODES:
            require(name not in own_nodes, "duplicate private fixture node")
            if name != "RSHELL-QA-Driver":
                require(obj.get("media.class") == "Audio/Sink", "private null node is not a sink")
            own_nodes[name] = node
        else:
            require(playback is None and obj.get("media.class") == "Stream/Output/Audio",
                    "unexpected node in private native graph")
            # Bind the actual Pactl stream to the native object by the
            # reported serial, or by the owned pacat pid and exact app name.
            serial_matches = serial is not None and str(serial) == str(obj.get("object.serial"))
            pid_matches = (obj.get("application.name") == PLAYBACK_NAME
                           and str(obj.get("application.process.id")) == str(play_pid))
            require(serial_matches or (serial is None and pid_matches), "unverified playback graph node")
            playback = node
    if playback is None or own_nodes.keys() != NULL_NODES:
        return None

    sink = own_nodes["rshell_qa_b"]
    ports = {"out": {}, "in": {}}
    for obj in objects("Port"):
        attrs = props(obj)
        node = attrs.get("node.id")
        direction = attrs.get("port.direction")
        if (str(node), direction) not in ((str(playback["id"]), "out"), (str(sink["id"]), "in")):
            continue
        channel = attrs.get("audio.channel")
        require(channel in STEREO and channel not in ports[direction],
                "unknown, duplicate or unlabelled private stereo port")
        ports[direction][channel] = index(obj["id"])
    return {"out": playback, "in": sink}, ports, objects("Link")


def stereo_plan(graph, pulse_row, play_pid):
    """Return exact output/input global port IDs and already present links."""
    roster = stereo_roster(graph, pulse_row, play_pid)
    if roster is None:
        return None
    nodes, ports, links = roster
    playback, sink = (index(nodes[key]["id"]) for key in ("out", "in"))
    if any(set(channel_ports) != set(STEREO) for channel_ports in ports.values()):
        return None
    expected = tuple((ports["out"][ch], ports["in"][ch]) for ch in STEREO)
    require(all(out and inp and out != inp for out, inp in expected), "invalid private port IDs")
    present = {}
    for link in links:
        info = link.get("info", {})
        pair = index(info["output-port-id"]), index(info["input-port-id"])
        require(pair in expected and pair not in present and
                index(info["output-node-id"]) == playback and index(info["input-node-id"]) == sink,
                "unexpected link in private native graph")
        present[pair] = info.get("state")
    return expected, present


def configured_port_request(roster, side):
    """Build one authorized test-only request, or return no operation."""
    nodes, ports, links = roster
    if set(ports[side]) == set(STEREO):
        return None
    require(not ports[side] and not links, "refusing to alter a partial or already linked stereo graph")
    item = nodes[side]
    node_id = index(item["id"])
    obj = props(item)
    serial = index(obj.get("object.serial"))
    require(node_id > 0 and serial > 0, "missing private native node identity")
    direction = {"in": "Input", "out": "Output"}[side]
    params = item.get("info", {}).get("params", {})
    available = [record["mode"] for record in params.get("EnumPortConfig", [])
                 if record.get("direction") == direction and "mode" in record]
    require(any(mode == "dsp" or isinstance(mode, dict) and "dsp" in mode.values()
                for mode in available), "attested node did not advertise DSP PortConfig for its direction")
    current = [record for record in params.get("PortConfig", []) if record.get("direction") == direction]
    require(len(current) == 1 and type(current[0].get("monitor")) is bool and
            type(current[0].get("control")) is bool, "can't preserve current private port flags")
    request = {
        "direction": direction, "mode": "dsp", "monitor": current[0]["monitor"],
        "control": current[0]["control"],
        "format": {"mediaType": "audio", "mediaSubtype": "raw", "format": "F32P",
                   "rate": 48000, "channels": 2, "position": list(STEREO)},
    }
    return node_id, serial, request


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--require-playback", action="store_true",
                        help="also require real stream routing through verified private stereo ports")
    parser.add_argument("--test-bin", type=Path,
                        help="also run the guarded ignored Rust adapter test on the proven private route")
    args = parser.parse_args()
    if args.test_bin and not args.require_playback:
        parser.error("--test-bin requires --require-playback")
    if args.test_bin:
        args.test_bin = args.test_bin.resolve(strict=True)
    require(os.getuid() != 0 and os.getuid() == os.geteuid(), "nonroot fixture required")
    names = ("pipewire", "pipewire-pulse", "pw-metadata", "pactl")
    if args.require_playback:
        names += ("pacat", "pw-dump", "pw-link", "pw-cli")
    tools = {name: shutil.which(name) for name in names}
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
            require(names <= expected and len(rows) == len(names),
                    f"unexpected or duplicate {kind} outside null fixture")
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
            for node in ("rshell_qa_a", "rshell_qa_b"):
                sink = next(row for row in sinks if row["name"] == node)
                source = next(row for row in sources if row["name"] == f"{node}.monitor")
                alias = monitor_alias(sink, source)
                run("set-default-sink", node, decode=False)
                run("set-default-source", alias, decode=False)
                # PipeWire 1.0.5 do_set_default resolves the Pulse alias,
                # then writes PW_KEY_NODE_NAME, without the .monitor suffix.
                wait_for(lambda: configured_node_matches(private_metadata("-n", "default"), node))
                print(json.dumps({"stage": "verified-configured-null-defaults",
                                  "sink": node, "pulse_source_alias": alias,
                                  "source_configured_node": node,
                                  "effective_defaults_verified": False}), flush=True)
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
            rust_adapter_verified = False


            if args.require_playback:
                print("PipeWire fixture stage: manual private stereo links, no session manager", flush=True)
                require(run("list", "cards") == [], "nonempty card list before private playback")
                with open("/dev/zero", "rb") as zeros:
                    play = subprocess.Popen(
                        [tools["pacat"], endpoint, "--playback", "--raw",
                         "--channels=2", "--rate=48000", "--channel-map=front-left,front-right",
                         "--device=rshell_qa_b", f"--property=application.name={PLAYBACK_NAME}"],
                        env=env, stdin=zeros, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                    )
                stack.callback(stop, play)

                def stream():
                    require(play.poll() is None, "owned playback fixture exited")
                    rows = run("list", "sink-inputs")
                    if not rows:
                        return None
                    require(len(rows) == 1 and rows[0].get("properties", {}).get("application.name")
                            == PLAYBACK_NAME, "unexpected playback streams in private fixture")
                    return rows[0]

                def native(tool, *cmd):
                    verify(core_sock, core)
                    verify(pulse_sock, pulse)
                    return subprocess.run(
                        [tools[tool], "--remote", "rshell-qa-core", *cmd], env=env,
                        capture_output=True, timeout=2, check=True,
                    ).stdout

                unlinked = wait_for(stream)

                def graph_snapshot():
                    return json.loads(native("pw-dump"))

                def plan():
                    return stereo_plan(graph_snapshot(), unlinked, play.pid)

                first = wait_for(lambda: stereo_roster(graph_snapshot(), unlinked, play.pid))
                origin, before, _ = first
                identities = {side: (index(obj["id"]), props(obj).get("object.serial"))
                              for side, obj in origin.items()}
                print(json.dumps({"stage": "attested-private-port-roster",
                                  "nodes": identities, "ports": before}), flush=True)
                for side in ("in", "out"):
                    # Re-attest both exact nodes, no cards, no outside
                    # devices, and both core & Pulse peers before any write.
                    require(run("list", "cards") == [], "nonempty card list before private PortConfig")
                    live = stream()
                    require(live is not None and index(live["index"]) == index(unlinked["index"]),
                            "private Pulse stream identity changed before PortConfig")
                    if unlinked.get("properties", {}).get("object.serial") is not None:
                        require(live.get("properties", {}).get("object.serial")
                                == unlinked["properties"]["object.serial"], "private stream serial changed")
                    fresh = stereo_roster(graph_snapshot(), unlinked, play.pid)
                    require(fresh is not None and all(
                        (index(obj["id"]), props(obj).get("object.serial")) == identities[role]
                        for role, obj in fresh[0].items()), "private native node identity changed")
                    configured = configured_port_request(fresh, side)
                    if configured is not None:
                        node_id, serial, request = configured
                        native("pw-cli", "set-param", str(node_id), "PortConfig", json.dumps(request))
                        print(json.dumps({"stage": "requested-private-stereo-PortConfig",
                                          "node_id": node_id, "serial": serial,
                                          "direction": request["direction"]}), flush=True)
                try:
                    expected, _ = wait_for(plan)
                except RuntimeError as err:
                    # Only inspect the authenticated synthetic graph.
                    now = stereo_roster(graph_snapshot(), unlinked, play.pid)
                    print(json.dumps({"stage": "unresolved-private-port-roster",
                                      "ports": now[1] if now is not None else None}), flush=True)
                    raise RuntimeError(f"no verified private stereo port plan: {err}") from err
                for out_port, in_port in expected:
                    current = plan()
                    require(current is not None and current[0] == expected, "private port mapping changed")
                    if (out_port, in_port) not in current[1]:
                        native("pw-link", "--linger", str(out_port), str(in_port))

                def active_links():
                    active = plan()
                    require(active is not None and active[0] == expected, "private port mapping changed")
                    return set(active[1]) == set(expected) and all(state == "active" for state in active[1].values())

                wait_for(active_links)
                print(json.dumps({"stage": "verified-active-private-stereo-links",
                                  "pairs": expected}), flush=True)

                def routed():
                    row = stream()
                    if row is None:
                        return None
                    require(index(row["index"]) == index(unlinked["index"]), "private stream identity changed")
                    reported_sink = row.get("sink")
                    # An unconnected or still-pending stream may report
                    # PA_INVALID_INDEX; never replace it with an expected ID.
                    if reported_sink is None or str(reported_sink) == str(2**32-1):
                        return None
                    require(index(reported_sink) == index(sink["index"]), "foreign Pulse sink for private stream")
                    return row

                found = wait_for(routed)
                stream_index = str(index(found["index"]))
                run("set-sink-input-mute", stream_index, "1", decode=False)
                run("set-sink-input-volume", stream_index, "37%", decode=False)
                def confirmed_stream_volume(percent):
                    row = routed()
                    return row and row["mute"] is True and len(row["volume"]) == 2 and all(
                        ch.get("value_percent") == f"{percent}%" for ch in row["volume"].values())
                wait_for(lambda: confirmed_stream_volume(37))
                for delta, expected_percent in (("+5%", 42), ("-5%", 37)):
                    run("set-sink-input-volume", stream_index, delta, decode=False)
                    wait_for(lambda: confirmed_stream_volume(expected_percent))
                run("set-sink-input-mute", stream_index, "0", decode=False)
                wait_for(lambda: (row := routed()) and row["mute"] is False)
                require(active_links() and run("list", "cards") == [], "private route or no-card guard lost")
                found = routed()
                require(found is not None, "Pulse route disappeared after playback controls")
                if args.test_bin:
                    serial = found.get("properties", {}).get("object.serial")
                    require(serial is not None and str(serial).isascii() and str(serial).isdecimal()
                            and int(serial) > 0, "Rust adapter gate requires the actual stream serial")
                    # Seed a 2:1 imbalance on this already proven null route.
                    # The Rust adapter, not this script, performs the +5 and mute writes.
                    run("set-sink-input-volume", stream_index, "39322", "19661", decode=False)

                    def seeded():
                        row = routed()
                        if row is None or row.get("mute") is not False:
                            return False
                        require(row.get("channel_map") == "front-left,front-right", "unexpected private stereo map")
                        return all(abs(index(row["volume"][channel]["value"]) - expected) <= 2
                                   for channel, expected in (("front-left", 39322), ("front-right", 19661)))

                    wait_for(seeded)
                    verify(core_sock, core)
                    verify(pulse_sock, pulse)
                    test_env = dict(env, RSHELL_PULSE_QA_ROOT=str(root), RSHELL_PULSE_QA_PID=str(pulse.pid),
                                    RSHELL_PIPEWIRE_QA_CORE_PID=str(core.pid),
                                    RSHELL_PIPEWIRE_QA_SINK_INDEX=str(index(sink["index"])),
                                    RSHELL_PIPEWIRE_QA_STREAM_INDEX=stream_index,
                                    RSHELL_PIPEWIRE_QA_OBJECT_SERIAL=str(serial))
                    test_filter = "classic_audio::tests::real_pactl_private_pipewire_audio"
                    # libtest exits zero if the filter matches zero tests. Verify
                    # the exact ignored case exists before accepting its verdict.
                    listed = subprocess.run(
                        [str(args.test_bin), "--ignored", "--exact", "--list", test_filter],
                        env=test_env, stdin=subprocess.DEVNULL, capture_output=True,
                        timeout=5, check=True, text=True,
                    )
                    require(f"{test_filter}: test" in listed.stdout.splitlines(),
                            "requested native binary lacks the exact PipeWire adapter test")
                    subprocess.run(
                        [str(args.test_bin), "--ignored", "--exact", test_filter, "--nocapture"],
                        env=test_env, stdin=subprocess.DEVNULL, timeout=30, check=True,
                    )
                    require(active_links() and run("list", "cards") == [], "private route or no-card guard lost")
                    found = routed()
                    require(found is not None and found["mute"] is False, "Rust route or mute postcondition failed")
                    rust_adapter_verified = True

            fresh_info = run("info")
            require(fresh_info["cookie"] == info["cookie"], "cookie changed during one graph lifetime")
            print(json.dumps({"server": info["server_name"], "reported_version": info["server_version"],
                              "cookie_is_zero": info["cookie"] == "0000:0000",
                              "playback_fields": {key: type(found.get(key)).__name__
                                                  for key in ("index", "client", "owner_module", "sink")},
                              "playback_wire_verified": bool(found), "rust_adapter_verified": rust_adapter_verified,
                              "session_policy": "none",
                              "configured_defaults_verified": True,
                              "null_device_volume_and_mute_verified": True,
                              "object_serial_reported": "object.serial" in found.get("properties", {}),
                              "scope": ("raw Pactl plus exact Rust adapter; no hardware/UI/policy proof"
                                        if rust_adapter_verified else "raw-pactl-only; no physical audio or Rust/UI proof")}))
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
