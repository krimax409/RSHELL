#!/usr/bin/env python3
"""A fake Hyprland IPC for checking the bar in a headless compositor.

    HYPRLAND_INSTANCE_SIGNATURE=agent-fake-NAME fake-hyprland.py FIXTURE.json

Serves `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock` from the
fixture (`clients`, `monitors`, `workspaces`, `activewindow`, `keymap`, `layouts`) and
`.socket2.sock` for events. Dispatches are logged to stdout and applied where it is easy
(focus a window, switch workspace, next layout), followed by the matching event, so
clicks in the bar have a visible effect. `urgent` in the fixture lists addresses that
get an `urgent>>` event 1 s after a client connects to the event socket.
Fixtures with `events` use `bench/reset`, `bench/start` and `bench/status`
for repeatable timed bursts and count events sent to the daemon.
Removes its socket directory on exit.
"""

import copy
import json
import os
import re
import shutil
import signal
import socket
import sys
import threading
import time

sig = os.environ.get("HYPRLAND_INSTANCE_SIGNATURE", "")
if not sig.startswith("agent-fake"):
    sys.exit("refusing: HYPRLAND_INSTANCE_SIGNATURE must start with agent-fake")
root = os.path.join(os.environ["XDG_RUNTIME_DIR"], "hypr", sig)
os.makedirs(root, exist_ok=True)

with open(sys.argv[1]) as f:
    state = json.load(f)
lock = threading.Lock()
listeners = []
# When a benchmark fixture supplies a schedule, its driver starts the same burst
# after warm-up on every cycle. Ordinary headless fixtures keep their startup events.
schedule = state.get("events")
initial = copy.deepcopy(state) if schedule is not None else None
batch = {"running": False, "sent": 0, "snapshot_after_burst": False}


def cleanup(*_):
    shutil.rmtree(root, ignore_errors=True)
    os._exit(0)


signal.signal(signal.SIGTERM, cleanup)
signal.signal(signal.SIGINT, cleanup)


def emit(line):  # callers hold lock
    sent = False
    for conn in list(listeners):
        try:
            conn.sendall((line + "\n").encode())
            sent = True
        except OSError:
            conn.close()
            listeners.remove(conn)
    return sent


def replay(start):
    for event in schedule:
        time.sleep(max(0, start + event["after_ms"] / 1000 - time.monotonic()))
        line = event["line"]
        with lock:
            if line.startswith("windowtitlev2>>"):
                address, _, title = line.removeprefix("windowtitlev2>>").partition(",")
                for client in state["clients"]:
                    if client["address"].removeprefix("0x") == address.removeprefix("0x"):
                        client["title"] = title
                        break
            batch["sent"] += emit(line)
    with lock:
        batch["running"] = False
        print(f"benchmark events: {batch['sent']}/{len(schedule)} sent", flush=True)


def reply(cmd):
    with lock:
        if schedule is not None:
            if cmd == "bench/status":
                return json.dumps(batch)
            if cmd == "bench/reset" and not batch["running"]:
                state.update(copy.deepcopy(initial))
                batch.update(sent=0, snapshot_after_burst=False)
                emit("workspace>>benchmark reset")
                return "ok"
            if cmd == "bench/start" and not batch["running"] and listeners:
                batch.update(running=True, sent=0, snapshot_after_burst=False)
                threading.Thread(target=replay, args=(time.monotonic(),), daemon=True).start()
                return "ok"
        if cmd == "j/clients":
            if schedule and not batch["running"] and batch["sent"] == len(schedule):
                batch["snapshot_after_burst"] = True
            return json.dumps(state["clients"])
        if cmd == "j/monitors":
            return json.dumps(state["monitors"])
        if cmd == "j/workspaces":
            return json.dumps(state["workspaces"])
        if cmd == "j/activewindow":
            return json.dumps({"address": state.get("activewindow", "")})
        if cmd == "j/devices":
            return json.dumps({"keyboards": [{"name": "kbd", "active_keymap": state.get("keymap", "English (US)"), "main": True}]})
        if cmd.startswith("j/getoption input:kb_layout"):
            return json.dumps({"option": "input:kb_layout", "str": ",".join(state.get("layouts", ["us"])), "set": True})
        if cmd.startswith("switchxkblayout"):
            names = {"us": "English (US)", "ru": "Russian", "ua": "Ukrainian", "de": "German"}
            layouts = [names.get(l, l) for l in state.get("layouts", ["us"])]
            cur = state.get("keymap", layouts[0])
            nxt = layouts[(layouts.index(cur) + 1) % len(layouts)] if cur in layouts else layouts[0]
            state["keymap"] = nxt
            print(cmd, flush=True)
            emit(f"activelayout>>kbd,{nxt}")
            return "ok"
        if cmd.startswith("dispatch "):
            expr = cmd[len("dispatch "):]
            print("dispatch", expr, flush=True)
            m = re.search(r'window = "address:(0x[0-9a-f]+)"', expr)
            if m and "focus" in expr:
                state["activewindow"] = m.group(1)
                emit(f"activewindowv2>>{m.group(1)[2:]}")
            m = re.search(r"workspace = (\d+)", expr)
            if m:
                for mon in state["monitors"]:
                    mon["activeWorkspace"] = {"id": int(m.group(1)), "name": m.group(1)}
                emit(f"workspacev2>>{m.group(1)},{m.group(1)}")
            return "ok"
        return "unknown request"


def serve_requests():
    path = os.path.join(root, ".socket.sock")
    srv = socket.socket(socket.AF_UNIX)
    srv.bind(path)
    srv.listen(16)
    while True:
        conn, _ = srv.accept()
        with conn:
            data = conn.recv(65536).decode()
            conn.sendall(reply(data.strip()).encode())


def serve_events():
    path = os.path.join(root, ".socket2.sock")
    srv = socket.socket(socket.AF_UNIX)
    srv.bind(path)
    srv.listen(16)
    while True:
        conn, _ = srv.accept()
        conn.settimeout(0.1)
        with lock:
            listeners.append(conn)
        if schedule is not None:
            continue

        def later():
            time.sleep(1)
            with lock:
                for addr in state.get("urgent", []):
                    emit(f"urgent>>{addr[2:]}")
                if state.get("notification", False):
                    emit("openlayer>>noctalia-notification")

        threading.Thread(target=later, daemon=True).start()


threading.Thread(target=serve_events, daemon=True).start()
print("fake hyprland at", root, flush=True)
serve_requests()
