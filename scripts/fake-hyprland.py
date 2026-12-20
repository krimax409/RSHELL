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

SIGNATURE_RE = re.compile(r"agent-fake-[A-Za-z0-9_-]+")


def validate_signature(sig):
    if not isinstance(sig, str) or SIGNATURE_RE.fullmatch(sig) is None:
        raise ValueError("HYPRLAND_INSTANCE_SIGNATURE must match agent-fake-[A-Za-z0-9_-]+")
    if "/" in sig or "\\" in sig or ".." in sig or sig.startswith("."):
        raise ValueError("HYPRLAND_INSTANCE_SIGNATURE must be one safe path component")
    return sig


def is_within(path, base):
    """Return True when canonical path is a strict descendant of canonical base."""
    path = os.path.realpath(path)
    base = os.path.realpath(base)
    try:
        return os.path.commonpath([path, base]) == base and path != base
    except ValueError:
        return False


def resolve_instance(runtime_dir, sig):
    """Validate signature and return normalized paths contained in the runtime base."""
    validate_signature(sig)
    if not runtime_dir or not os.path.isabs(runtime_dir):
        raise ValueError("XDG_RUNTIME_DIR must be an absolute path")
    runtime_real = os.path.realpath(runtime_dir)
    base = os.path.realpath(os.path.join(runtime_dir, "hypr"))
    if not is_within(base, runtime_real):
        raise ValueError("hypr runtime directory escapes XDG_RUNTIME_DIR")
    root = os.path.realpath(os.path.join(base, sig))
    if not is_within(root, base):
        raise ValueError("instance root escapes hypr runtime directory")
    sockets = {
        ".socket.sock": os.path.join(root, ".socket.sock"),
        ".socket2.sock": os.path.join(root, ".socket2.sock"),
    }
    for path in sockets.values():
        if not is_within(path, root):
            raise ValueError("socket path escapes instance root")
    return base, root, sockets


def safe_rmtree(root, base, owns_root):
    """Remove root only when it was created by us and remains inside base."""
    if not owns_root or os.path.islink(root):
        return False
    resolved = os.path.realpath(root)
    if not is_within(resolved, base):
        return False
    shutil.rmtree(resolved, ignore_errors=True)
    return True


root = base = None
sockets = {}
owns_root = False
lock = threading.Lock()
listeners = []
schedule = None
initial = None
state = {}
batch = {"running": False, "sent": 0, "snapshot_after_burst": False}
READS = ("j/clients", "j/monitors", "j/workspaces", "j/activewindow",
         "j/devices", "j/getoption input:kb_layout")



def cleanup(*_):
    try:
        if owns_root:
            safe_rmtree(root, base, owns_root)
        else:
            for path in sockets.values():
                if root and is_within(path, root):
                    try:
                        os.unlink(path)
                    except OSError:
                        pass
    finally:
        os._exit(0)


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
                return json.dumps({**batch, "listeners": len(listeners)})
            if cmd == "bench/reset" and not batch["running"]:
                state.update(copy.deepcopy(initial))
                batch.update(sent=0, snapshot_after_burst=False)
                emit("workspace>>benchmark reset")
                return "ok"
            if cmd == "bench/start" and not batch["running"] and listeners:
                batch.update(running=True, sent=0, snapshot_after_burst=False,
                             reads=dict.fromkeys(READS, 0))
                threading.Thread(target=replay, args=(time.monotonic(),), daemon=True).start()
                return "ok"
        if "reads" in batch and cmd in READS:
            batch["reads"][cmd] += 1
        if cmd == "j/clients":
            # sent already includes the last event once the lock is released.
            # The replay thread may not yet have toggled running on that turn.
            if schedule and batch["sent"] == len(schedule):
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


def notification_fixture_reply(conn, cmd):
    """Emit only fixed toast layer events in the hosted private notification lab."""
    import struct
    runtime = os.path.realpath(os.environ.get("XDG_RUNTIME_DIR", ""))
    lab = os.path.dirname(runtime)
    if (os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("HYPRLAND_INSTANCE_SIGNATURE") != "agent-fake-ui"
            or runtime != os.path.join(lab, "r")
            or os.path.dirname(lab) != "/tmp"
            or not os.path.basename(lab).startswith("rs-ui-")
            or not os.path.isfile(os.path.join(lab, "notification-noctalia"))):
        return "denied"
    owner = os.stat(lab)
    _, uid, _ = struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    if uid != os.getuid() or owner.st_uid != uid or owner.st_mode & 0o777 != 0o700:
        return "denied"
    actions = {"bench/notification/open": "openlayer>>noctalia-notification",
               "bench/notification/close": "closelayer>>noctalia-notification"}
    if cmd not in actions:
        return "unknown request"
    with lock:
        return "ok" if emit(actions[cmd]) else "no listener"


def answer_request(conn):
    try:
        data = conn.recv(65536).decode().strip()
        # SO_PEERCRED callers legitimately connect, inspect and close without
        # making a Hyprland request. A disappearing client is not a server fault.
        if data:
            out = notification_fixture_reply(conn, data) if data.startswith("bench/notification/") else reply(data)
            conn.sendall(out.encode())
    except (BrokenPipeError, ConnectionResetError, UnicodeDecodeError):
        pass


def serve_requests():
    path = os.path.join(root, ".socket.sock")
    srv = socket.socket(socket.AF_UNIX)
    srv.bind(path)
    srv.listen(16)
    while True:
        conn, _ = srv.accept()
        with conn:
            answer_request(conn)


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


def main():
    global root, base, sockets, owns_root, schedule, initial, state
    runtime_dir = os.environ.get("XDG_RUNTIME_DIR", "")
    sig = os.environ.get("HYPRLAND_INSTANCE_SIGNATURE", "")
    try:
        base, root, sockets = resolve_instance(runtime_dir, sig)
        if os.path.exists(root):
            raise ValueError(f"instance root already exists: {root}")
        with open(sys.argv[1]) as f:
            state = json.load(f)
    except (ValueError, OSError, json.JSONDecodeError) as err:
        sys.exit(f"refusing: {err}")
    os.makedirs(root)
    owns_root = True
    schedule = state.get("events")
    initial = copy.deepcopy(state) if schedule is not None else None
    signal.signal(signal.SIGTERM, cleanup)
    signal.signal(signal.SIGINT, cleanup)
    threading.Thread(target=serve_events, daemon=True).start()
    print("fake hyprland at", root, flush=True)
    serve_requests()


if __name__ == "__main__":
    main()
