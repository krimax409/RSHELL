"""Private D-Bus proof for the complete renderer-free SNI transport process."""
import argparse
from contextlib import ExitStack
import json
import os
import pathlib
import select
import subprocess
import tempfile
import time

DEST = "org.kde.StatusNotifierWatcher"
IFACE = "org.kde.StatusNotifierItem"


def wait_line(process, expected):
    if not select.select([process.stdout], [], [], 6)[0]:
        raise RuntimeError(f"timed out waiting for {expected!r}; status={process.poll()}")
    got = process.stdout.readline().decode().strip()
    if not got.startswith(expected):
        raise RuntimeError(f"wanted {expected!r}; received {got!r}; status={process.poll()}")
    return got


def point(pid):
    proc = pathlib.Path("/proc") / str(pid)
    def read_pid(pid):
        stats = (pid / "stat").read_text().rsplit(")", 1)[1].split()
        mem = {}
        for line in (pid / "smaps_rollup").read_text().splitlines():
            if line.startswith(("Pss:", "Rss:")):
                key, value, _ = line.split()
                mem[key.rstrip(":").lower() + "_kib"] = int(value)
        mem["cpu_ticks"] = int(stats[11]) + int(stats[12])
        mem["threads"] = int(stats[17])
        return mem
    children = set()
    for task in (proc / "task").iterdir():
        children.update((task / "children").read_text().split())
    if children:
        raise RuntimeError(f"transport probe spawned unexpected resident children: {children}")
    result = read_pid(proc)
    result["processes"] = 1
    return result


def proof(root, binaries, stack, wait_seconds, mode):
    logs = {}
    env = {k:v for k,v in os.environ.items() if not k.startswith(("DBUS_", "WAYLAND_", "DISPLAY", "SWAY"))}
    def start(name, cmd, **kwargs):
        logs[name] = stack.enter_context((root / (name + ".log")).open("wb"))
        process = subprocess.Popen(cmd, stderr=logs[name], env=env, **kwargs)
        def stop():
            if process.poll() is None:
                process.terminate()
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        stack.callback(stop)
        return process
    address = f"unix:path={root / 'bus'}"
    dbus = start("bus", ["dbus-daemon", "--session", "--nofork", "--print-address=1", f"--address={address}"],
                 stdout=subprocess.PIPE)
    assert wait_line(dbus, address).split(",")[0] == address
    env.update(DBUS_SESSION_BUS_ADDRESS=address, RSHELL_SNI_PROOF_BUS=address, GRIDLINES_PRIVATE_BUS="1")
    fixture = start("watcher", [binaries / "gridlines_tray", "8", "--serve"])
    def dbus_call(method, *args):
        return subprocess.check_output(["dbus-send", f"--bus={address}", "--print-reply", "--reply-timeout=2000",
                                        f"--dest={DEST}", "/Item0", f"{IFACE}.{method}", *args],
                                       env=env, text=True, timeout=3)
    begin = time.monotonic()
    while True:
        try:
            assert "uint32 0" in dbus_call("BenchActivations")
            break
        except subprocess.CalledProcessError:
            if time.monotonic()-begin > 4 or fixture.poll() is not None:
                raise
            time.sleep(.025)
    control = mode == "control"
    argv = [binaries / "sni_probe"] + (["--control"] if control else [])
    probe = start("consumer", argv, stdout=subprocess.PIPE, stdin=subprocess.PIPE, bufsize=0)
    def send(command):
        probe.stdin.write((command+"\n").encode())
    if control:
        lines = [wait_line(probe, "control transport_started=false")]
    else:
        lines = [wait_line(probe, "snapshot count=8")]
        send("activate")
        lines.append(wait_line(probe, "activation request_id=1704 root=None"))
        assert "uint32 1" in dbus_call("BenchActivations")
        dbus_call("BenchSetIcon", "boolean:true")
        send("verify-icon")
        lines.append(wait_line(probe, "new-icon count=8"))
    time.sleep(.15)
    before = point(probe.pid)
    started = time.monotonic()
    time.sleep(wait_seconds)
    after = point(probe.pid)
    elapsed = time.monotonic()-started
    ticks_per_second = os.sysconf("SC_CLK_TCK")
    expected_calls = 0 if control else 1
    assert f"uint32 {expected_calls}" in dbus_call("BenchActivations")
    send("quit")
    assert probe.wait(timeout=3) == 0
    return {"mode":mode, "proof":lines, "fixture_activation_count":expected_calls, "probe_pid":probe.pid,
            "warm_idle_before":before, "warm_idle_after":after, "sample_seconds":elapsed,
            "cpu_percent_of_one_core":100*(after["cpu_ticks"]-before["cpu_ticks"])/ticks_per_second/elapsed,
            "clk_tck":ticks_per_second, "excluded_fixtures":"private dbus-daemon and existing SNI fixture (separate lab processes)",
            "scope":"entire identical-ELF standalone process including all threads; backend started only in transport mode (no GPU/Wayland/UI)"}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--examples", type=pathlib.Path, required=True)
    parser.add_argument("--report", type=pathlib.Path, required=True)
    parser.add_argument("--idle-seconds", type=float, default=4)
    parser.add_argument("--mode", choices=("transport", "control"), default="transport")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="rshell-sni-proof-") as directory, ExitStack() as stack:
        root = pathlib.Path(directory)
        try:
            result = proof(root, args.examples.resolve(), stack, args.idle_seconds, args.mode)
        except Exception as error:
            args.report.write_text(json.dumps({"error":str(error), "logs":{
                path.name:path.read_text(errors="replace") for path in root.glob("*.log")
            }}, indent=2)+"\n")
            raise
        args.report.write_text(json.dumps(result, indent=2)+"\n")
        print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
