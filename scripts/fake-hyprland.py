#!/usr/bin/env python3
"""A fake Hyprland IPC for checking the bar in a headless compositor.

    HYPRLAND_INSTANCE_SIGNATURE=agent-fake-NAME fake-hyprland.py FIXTURE.json

Serves `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock` from the
fixture (`clients`, `monitors`, `workspaces`, `activewindow`, `keymap`, `layouts`) and
`.socket2.sock` for events. Dispatches are logged to stdout and applied where it is easy
(focus a window, switch workspace, next layout), followed by the matching event, so
clicks in the bar have a visible effect. `urgent` in the fixture lists addresses that
get an `urgent>>` event 1 s after a client connects to the event socket.
Removes its socket directory on exit.
"""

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


def cleanup(*_):
    shutil.rmtree(root, ignore_errors=True)
    os._exit(0)


signal.signal(signal.SIGTERM, cleanup)
signal.signal(signal.SIGINT, cleanup)


def emit(line):
    for conn in list(listeners):
        try:
            conn.sendall((line + "\n").encode())
        except OSError:
            listeners.remove(conn)


def reply(cmd):
    with lock:
        if cmd == "j/clients":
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
            names = {"us": "English (US)", "ru": "Russian"}
            layouts = [names.get(l, l) for l in state.get("layouts", ["us"])]
            cur = state.get("keymap", layouts[0])
            nxt = layouts[(layouts.index(cur) + 1) % len(layouts)] if cur in layouts else layouts[0]
            state["keymap"] = nxt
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
        listeners.append(conn)

        def later():
            time.sleep(1)
            for addr in state.get("urgent", []):
                emit(f"urgent>>{addr[2:]}")
            if state.get("notification", False):
                emit("openlayer>>noctalia-notification")

        threading.Thread(target=later, daemon=True).start()


threading.Thread(target=serve_events, daemon=True).start()
print("fake hyprland at", root, flush=True)
serve_requests()
