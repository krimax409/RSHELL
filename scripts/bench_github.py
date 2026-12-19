#!/usr/bin/env python3
"""Compare two RSHELL binaries on one dedicated GitHub-hosted Linux runner."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import ctypes
import hashlib
import json
import math
import mmap
import os
from pathlib import Path
import platform
import re
import select
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import uuid

sys.dont_write_bytecode = True

import bench_gpu
import bench_maps
import bench_proc
from gridlines import decode_png
from ui_lab import ROOT, SIGNATURE, is_socket, open_lab
from ui_smoke import GREEN, INK, rgb_count

SIZE = (1152, 800)
MIB = 1024 * 1024
CACHE_MODES = ("warm_exec", "evict_exec_only")
PERIOD_S = 0.125
PROBE_PERIOD_S = 1 / 60
GPU_POLICIES = ("default", "vulkan-preferred")
OPT_IN_PAIRS = 4
QUICK_PAIRS = 2
# Keep the sampled crops small enough for frequent capture, but leave room
# for changes in menu layout between the two releases.
BAR = "288,764 576x31"
MENU_BADGE = "220,8 400x130"
SEARCH_ICON = "576,130 288x172"
SUSTAINED_PAIRS = (1, 2)  # Both A/B orders in each cache mode.
SUSTAINED_BURSTS = 4
VISUAL_STATES = {"bar": "0,754 960x46", "menu": "220,8 716x700",
                 "search": SEARCH_ICON}
ACTIONS = ("show", "search", "escape", "hide")
EVENTS = [
    {"after_ms": 100 + i * 12,
     "line": f"windowtitlev2>>0xc0{i % 3},Benchmark title {i}"}
    for i in range(180)
]

GATED_EXEC = """
import os, sys
gate, ready, result = map(int, sys.argv[1:4])
binary = sys.argv[4]
os.set_inheritable(result, False)
os.write(ready, b"R")
os.close(ready)
if os.read(gate, 1) != b"1":
    sys.exit(125)
os.close(gate)
try:
    if len(sys.argv) > 5:
        os.environ["GLIBC_TUNABLES"] = sys.argv[5]
    os.execv(binary, [binary, "daemon"])
except OSError as err:
    os.write(result, str(err).encode())
    sys.exit(126)
"""


def monotonic():
    return time.monotonic_ns()


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2, allow_nan=False) + "\n")


def file_digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def read_optional(path):
    try:
        return Path(path).read_text().strip()
    except OSError:
        return None


def command_text(*cmd):
    try:
        p = subprocess.run(cmd, check=True, capture_output=True, text=True, timeout=15)
        return p.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return None


def hosted_only():
    if (os.geteuid() == 0 or sys.platform != "linux" or
            os.environ.get("GITHUB_ACTIONS") != "true" or
            os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"):
        raise RuntimeError("run the official benchmark as the runner user on GitHub-hosted Linux")


def cgroup_relative(pid):
    row = next((line[3:] for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines()
                if line.startswith("0::")), None)
    if row is None:
        raise RuntimeError("cgroup v2 is required for daemon-tree CPU accounting")
    path = Path(row)
    if not path.is_absolute() or ".." in path.parts:
        raise RuntimeError("unexpected cgroup membership")
    return path


def privileged(*cmd, value=None, timeout=8):
    # Only needed for accounting on the hosted VM. Do not execute RSHELL,
    # its helpers, or this Python program as root.
    return subprocess.run(("/usr/bin/sudo", "-n", *cmd), input=value, check=True,
                          capture_output=True, timeout=timeout)


@contextmanager
def daemon_group():
    root = Path("/sys/fs/cgroup").resolve(strict=True)
    if not (root / "cgroup.controllers").is_file():
        raise RuntimeError("host does not expose a unified cgroup v2 hierarchy")
    own = cgroup_relative("self")
    parent = (root / own.relative_to("/")).resolve(strict=True)
    if not parent.is_relative_to(root):
        raise RuntimeError("runner cgroup is outside the unified hierarchy")
    group = parent / f"rshell-bench-{uuid.uuid4().hex}"
    privileged("/usr/bin/mkdir", "--", str(group))
    try:
        if not (group / "cpu.stat").is_file():
            raise RuntimeError("cgroup CPU accounting is not available")
        yield group, own / group.name
    finally:
        # Never change the runner's parent group or controllers. A private leaf
        # can outlive a crashed daemon if it left a child behind.
        if (group / "cgroup.procs").read_text().strip():
            privileged("/usr/bin/tee", "--", str(group / "cgroup.kill"), value=b"1\n")
        deadline = time.monotonic() + 2
        while True:
            try:
                privileged("/usr/bin/rmdir", "--", str(group))
                break
            except subprocess.CalledProcessError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.05)


def timed_read(fd):
    if not select.select([fd], [], [], 5)[0]:
        raise RuntimeError("daemon exec gate did not respond")
    return os.read(fd, 1024)


def gated_launch(lab, group, membership, *, observer=None, malloc_tunables=None):
    gate_read, gate_write = os.pipe()
    ready_read, ready_write = os.pipe()
    result_read, result_write = os.pipe()
    still_open = {gate_read, gate_write, ready_read, ready_write, result_read, result_write}

    def close(fd):
        os.close(fd)
        still_open.remove(fd)

    try:
        spawn_ns = monotonic()
        daemon = lab.spawn("daemon", sys.executable, "-c", GATED_EXEC,
                           str(gate_read), str(ready_write), str(result_write), str(lab.binary),
                           *(() if malloc_tunables is None else (malloc_tunables,)),
                           pass_fds=(gate_read, ready_write, result_write))
        spawn_return_ns = monotonic()
        for fd in (gate_read, ready_write, result_write):
            close(fd)
        if timed_read(ready_read) != b"R":
            raise RuntimeError("daemon launcher exited before reaching its exec gate")
        privileged("/usr/bin/tee", "--", str(group / "cgroup.procs"),
                   value=f"{daemon.pid}\n".encode())
        if cgroup_relative(daemon.pid) != membership:
            raise RuntimeError("daemon did not join the dedicated accounting cgroup")
        baseline = bench_proc.sample(group, daemon.pid)
        if baseline["cpu_usage_usec"] is None:
            raise RuntimeError("cannot read CPU accounting before exec")
        if observer is not None:
            observer.snapshot("pre_exec", group, daemon.pid)
        release_ns = monotonic()
        os.write(gate_write, b"1")
        close(gate_write)
        error = timed_read(result_read)
        exec_observed_ns = monotonic()
        if error or daemon.poll() is not None:
            raise RuntimeError(f"RSHELL exec failed: {error.decode(errors='replace')}")
        return daemon, baseline, {
            "launcher_spawn_ns": spawn_ns, "launcher_spawn_return_ns": spawn_return_ns,
            "release_ns": release_ns, "exec_observed_ns": exec_observed_ns,
        }
    finally:
        for fd in still_open:
            os.close(fd)


def mincore_pages(fd, size):
    page = mmap.PAGESIZE
    try:
        libc = ctypes.CDLL(None, use_errno=True)
        mincore = libc.mincore
        mincore.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_ubyte))
        mincore.restype = ctypes.c_int
        vec = (ctypes.c_ubyte * math.ceil(size / page))()
        # Get the address of a private mapping without reading any byte from it.
        with mmap.mmap(fd, size, access=mmap.ACCESS_COPY) as mapping:
            view = ctypes.c_char.from_buffer(mapping)
            address = ctypes.addressof(view)
            del view
            if mincore(address, size, vec) != 0:
                err = ctypes.get_errno()
                raise OSError(err, os.strerror(err))
        return {"pages": len(vec), "resident_pages": sum(byte & 1 for byte in vec),
                "page_bytes": page, "reason": None}
    except (OSError, AttributeError) as err:
        return {"pages": math.ceil(size / page), "resident_pages": None,
                "page_bytes": page, "reason": str(err)}


def condition_executable(private_binary, mode):
    with private_binary.open("rb") as stream:
        fd = stream.fileno()
        size = os.fstat(fd).st_size
        reason = None
        if mode == "warm_exec":
            while stream.read(MIB):
                pass
        else:
            try:
                os.fsync(fd)
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
            except (OSError, AttributeError) as err:
                reason = str(err)
        state = mincore_pages(fd, size)
    return dict(mode=mode, scope="private_executable_inode_only", advice_error=reason, **state)


def observe_ipc(lab):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if is_socket(lab.ipc):
            return monotonic()
        if lab.services["daemon"].poll() is not None:
            break
        time.sleep(0.002)
    raise RuntimeError("RSHELL socket did not appear")


def ready_request(path, value):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(4)
        client.connect(str(path))
        client.sendall(value.encode() + b"\n")
        with client.makefile("rb") as stream:
            return stream.readline(4096).decode().strip()


def require_ack(path, value):
    reply = ready_request(path, value)
    if reply != "ok":
        raise RuntimeError(f"private command {value!r} did not acknowledge: {reply}")


def frame_at(lab, region):
    began_ns = monotonic()
    p = subprocess.run(("grim", "-g", region, "-"), env=lab.env, check=True,
                       capture_output=True, timeout=4)
    completed_ns = monotonic()
    return began_ns, completed_ns, decode_png(p.stdout)


def first_frame(lab, label, region, predicate, request_ns, ack_ns=None):
    """Timestamp an observed compositor capture, not the CLI or GPU present clock."""
    until = time.monotonic() + 8
    previous = None
    attempts = 0
    while time.monotonic() < until:
        if lab.services["daemon"].poll() is not None:
            raise RuntimeError(f"daemon exited while waiting for {label}")
        started, completed, rows = frame_at(lab, region)
        attempts += 1
        if predicate(rows):
            return {"label": label, "request_ns": request_ns, "ack_ns": ack_ns,
                    "capture_start_ns": started, "observed_frame_ns": completed,
                    "last_negative_capture_ns": previous, "attempts": attempts,
                    "latency_ms": (completed - request_ns) / 1e6}
        previous = completed
        time.sleep(max(0, PROBE_PERIOD_S - (monotonic() - started) / 1e9))
    lab.capture(lab.directory / "probe-failed.png")
    raise RuntimeError(f"no visible compositor frame for {label}")


class Samples:
    def __init__(self, group, pid, renderer):
        self.group, self.pid, self.renderer = group, pid, renderer
        self.raw = []
        self.end = threading.Event()
        self.thread = threading.Thread(target=self.poll, daemon=True)

    def sample(self, mark=None):
        data = bench_proc.sample(self.group, self.pid)
        data["gpu"] = bench_gpu.sample(data["pids"], self.renderer)
        if mark is not None:
            data["mark"] = mark
        self.raw.append(data)
        return data

    def poll(self):
        while not self.end.wait(PERIOD_S):
            self.sample()

    def close(self):
        self.end.set()
        self.thread.join()


def color_plate(rows):
    return rgb_count(rows, INK) > 60


def green_icon(rows):
    return rgb_count(rows, GREEN) > 60


def user_action(lab, name):
    keyboard = lab.directory / "keyboard.sock"
    command, path, region, predicate = {
        "show": ("toggle", lab.ipc, MENU_BADGE, color_plate),
        "search": ('{"text":"telegram"}', keyboard, SEARCH_ICON, green_icon),
        "escape": ('{"keys":["Escape"]}', keyboard, SEARCH_ICON, lambda rows: not green_icon(rows)),
        "hide": ("toggle", lab.ipc, MENU_BADGE, lambda rows: not color_plate(rows)),
    }[name]
    start = monotonic()
    require_ack(path, command)
    return first_frame(lab, name, region, predicate, start, monotonic())


def usage_delta(start, end, key, *, daemon=False):
    a, b = start.get(key), end.get(key)
    if a is None or b is None or b < a:
        return None
    if daemon and (start.get("daemon_start_ticks") is None or
                   start.get("daemon_start_ticks") != end.get("daemon_start_ticks")):
        return None
    return b - a


def phase_metrics(start, end, points):
    elapsed = end["t_ns"] - start["t_ns"]
    marks = [p for p in points if start["t_ns"] <= p["t_ns"] <= end["t_ns"]]
    usage = usage_delta(start, end, "cpu_usage_usec")
    daemon = usage_delta(start, end, "daemon_cpu_usec", daemon=True)
    values = {"elapsed_ms": elapsed / 1e6,
              "cpu_tree_ms": usage / 1000 if usage is not None else None,
              "cpu_tree_cores": usage * 1000 / elapsed if usage is not None and elapsed > 0 else None,
              "cpu_daemon_cores": daemon * 1000 / elapsed if daemon is not None and elapsed > 0 else None,
              "gpu": bench_gpu.delta(start.get("gpu", {}), end.get("gpu", {}), elapsed)
                     if "gpu" in start and "gpu" in end else {"available": False, "reason": "no endpoint sample"}}
    measured = [point for point in marks if not point.get("launcher_only")]
    coverage = {"eligible": len(measured)}
    for name in ("rss_kib", "pss_kib", "resident_vram_bytes"):
        seen = [(p.get("gpu", {}).get(name) if name == "resident_vram_bytes" else p.get(name))
                for p in measured]
        valid = [x for x in seen if x is not None]
        values[f"{name}_peak_sampled"] = max(valid, default=None)
        values[f"{name}_median_sampled"] = statistics.median(valid) if valid else None
        coverage[name] = len(valid)
    valid_engines = [row["utilization_percent"] for row in values["gpu"].get("engines", [])
                     if row.get("reason") is None and row.get("utilization_percent") is not None]
    values["busiest_gpu_engine_percent"] = max(valid_engines, default=None)
    values["memory_samples"] = coverage
    return values


def capture_visual(lab):
    # Separate from measurements; repeated samples identify blinking/dynamic pixels.
    def frames(state):
        for i in range(3):
            lab.capture(lab.directory / f"visual-{state}-{i}.png", VISUAL_STATES[state])
            if i != 2:
                time.sleep(0.35)

    frames("bar")
    user_action(lab, "show")
    frames("menu")
    user_action(lab, "search")
    frames("search")
    user_action(lab, "escape")
    user_action(lab, "hide")


def pixel_difference(base, candidate):
    """Count exact RGB differences at coordinates stable in both repetitions."""
    frames = (*base, *candidate)
    h, w = len(frames[0]), len(frames[0][0])
    if any(len(frame) != h or any(len(row) != w for row in frame) for frame in frames):
        raise ValueError("visual comparison: mismatched frame dimensions")
    different = unstable = max_channel_delta = 0
    for rows in zip(*frames):
        for pixels in zip(*rows):
            a, b = pixels[:len(base)], pixels[len(base):]
            if any(p != a[0] for p in a[1:]) or any(p != b[0] for p in b[1:]):
                unstable += 1
            elif a[0] != b[0]:
                different += 1
                max_channel_delta = max(max_channel_delta, *(abs(x - y) for x, y in zip(a[0], b[0])))
    return {"pixels": w * h, "stable_pixels": w * h - unstable,
            "different_pixels": different, "max_channel_delta": max_channel_delta}


def visual_pairs(out):
    def frames(directory, state):
        return [decode_png((directory / f"visual-{state}-{i}.png").read_bytes()) for i in range(3)]

    return [
        {"cache": mode, "pair": pair, "state": state,
         **pixel_difference(*(frames(out / "frames" / mode / role / f"pair-{pair:02}", state)
                              for role in ("base", "candidate")))}
        for mode in CACHE_MODES for pair in SUSTAINED_PAIRS for state in VISUAL_STATES
    ]


def configure_gpu_policy(lab_env, policy):
    # The benchmark never inherits a renderer preference or a diagnostic layer.
    # Both sides see the same env; pristine main ignores the new opt-in hint.
    for name in ("RSHELL_GPU_POLICY", "VK_INSTANCE_LAYERS", "VK_LOADER_LAYERS_ENABLE",
                 "VK_LAYER_MESA_OVERLAY_CONFIG"):
        lab_env.pop(name, None)
    if policy != "default":
        lab_env["RSHELL_GPU_POLICY"] = policy


GPU_PROBE_PREFIX = "RSHELL-BENCH-GPU: "
BAR_OPEN = "        let task = cx.open_window(options, move |window, cx| {\n"
GPU_LOG = """            if let Some(gpu) = window.gpu_specs() {
                eprintln!("RSHELL-BENCH-GPU: {}", serde_json::json!({
                    "device": gpu.device_name,
                    "driver": gpu.driver_name,
                    "info": gpu.driver_info,
                    "software": gpu.is_software_emulated,
                }));
            }
"""


def probe_adapters(log, expected_driver):
    rows = [json.loads(line[len(GPU_PROBE_PREFIX):])
            for line in log.splitlines() if line.startswith(GPU_PROBE_PREFIX)]
    if not rows or any(not row["software"] or row["driver"].lower() != expected_driver
                       or not row["device"].lower().startswith("llvmpipe") for row in rows):
        raise RuntimeError(f"expected software adapter {expected_driver!r}, observed {rows!r}")
    return rows


def build_gpu_probe(source, measured, revision, archive, role):
    """Build an instrumentation-only copy after timing; put both inputs back."""
    actual = command_text("git", "-C", str(source), "rev-parse", "HEAD")
    if actual != revision or command_text(
            "git", "-C", str(source), "status", "--porcelain", "--",
            "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "crates") != "":
        raise RuntimeError(f"cannot verify clean source of the {role} GPU probe")
    bar = source / "crates/start-menu/src/bar.rs"
    original = bar.read_bytes()
    marker = BAR_OPEN.encode()
    if original.count(marker) != 1:
        raise RuntimeError(f"cannot identify the bar window of the {role} GPU probe")
    destination = archive / role
    destination.mkdir()
    backup = destination / "measured"
    probe = destination / "start-menu"
    target_dir = measured.parent.parent
    shutil.copy2(measured, backup)
    digest = file_digest(backup)
    try:
        # Change only a post-construction observation in the private CI checkout.
        bar.write_bytes(original.replace(marker, marker + GPU_LOG.encode(), 1))
        # No cross-crate LTO for this observation-only executable. cargo rustc
        # passes the override to the final crate; neither release arm uses it.
        subprocess.run(["cargo", "rustc", "--locked", "--release", "--target-dir", target_dir,
                        "-p", "start-menu", "--bin", "start-menu", "--", "-C", "lto=off"],
                       cwd=source, check=True, timeout=360)
        shutil.copy2(target_dir / "release" / "start-menu", probe)
        if file_digest(probe) == digest:
            raise RuntimeError(f"the {role} GPU probe did not rebuild the executable")
    finally:
        bar.write_bytes(original)
        shutil.copy2(backup, measured)
    if file_digest(measured) != digest:
        raise RuntimeError(f"the {role} benchmark executable changed")
    return probe


def verify_vulkan_presents(args, binary, artifacts):
    # The pinned Vulkan HAL reports the driver's non-empty name; its GLES HAL
    # leaves that field empty. This ICD only exposes Mesa's llvmpipe CPU device.
    # Require both its selected adapter and a visible Wayland frame. The build
    # emitting the adapter is separate from the measure/samples.
    with open_lab(
        binary, size=SIZE, fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray, tray_count=8,
        defer_daemon=True, extra_apps=237, events=EVENTS, artifacts=artifacts,
    ) as lab:
        configure_gpu_policy(lab.env, args.gpu_policy)
        lab.spawn("daemon", binary, "daemon")
        lab.wait("RSHELL socket", lambda: is_socket(lab.ipc))
        first_frame(lab, "Vulkan diagnostic bar", BAR, color_plate, monotonic())
        for name in ACTIONS:
            user_action(lab, name)
    log = artifacts / "daemon.log"
    return {"selected_adapters": probe_adapters(log.read_text(), "llvmpipe"),
            "visible_frames": ("bar", "menu", "search"), "timed": False,
            "artifact": log.relative_to(args.out).as_posix()}


def check_missing_vulkan(args, binary, artifacts):
    # This is not a software benchmark: remove the only available Vulkan ICD in
    # a diagnostic lab, then check whether the ordinary GL fallback is usable.
    try:
        with open_lab(
            binary, size=SIZE, fixture="bar-worst", pointer=args.pointer,
            keyboard=args.keyboard, tray=args.tray, tray_count=8,
            defer_daemon=True, artifacts=artifacts,
        ) as lab:
            configure_gpu_policy(lab.env, args.gpu_policy)
            lab.env["VK_DRIVER_FILES"] = str(lab.directory / "deliberately-missing-icd.json")
            lab.spawn("daemon", binary, "daemon")
            lab.wait("RSHELL socket", lambda: is_socket(lab.ipc))
            first_frame(lab, "fallback bar", BAR, color_plate, monotonic())
            user_action(lab, "show")
            lab.capture(lab.directory / "fallback-menu.png")
            user_action(lab, "hide")
    except (OSError, RuntimeError, subprocess.SubprocessError) as err:
        return {"rendered": False, "reason": str(err), "timed": False}
    try:
        drivers = probe_adapters((artifacts / "daemon.log").read_text(), "")
    except (OSError, KeyError, ValueError, RuntimeError) as err:
        return {"rendered": False, "reason": str(err), "timed": False}
    return {"rendered": True, "selected_adapters": drivers, "timed": False}


def run_trial(args, binary, cache_mode, pair_number, role, position, evidence, *,
              observer=None, malloc_tunables=None, diagnostic_maps=False, idle_settle_s=0):
    # Opening a new session also resets the app's HOME/XDG directories.
    with daemon_group() as (group, membership), open_lab(
        binary, size=SIZE, fixture="bar-worst", pointer=args.pointer,
        keyboard=args.keyboard, tray=args.tray, tray_count=8,
        defer_daemon=True, extra_apps=237, events=EVENTS, artifacts=evidence,
    ) as lab:
        lab.env.pop("START_MENU_DEBUG", None)
        configure_gpu_policy(lab.env, args.gpu_policy)
        if observer is not None:
            observer.configure(lab.env)
        cache = condition_executable(binary, cache_mode)
        daemon, before_exec, boot = gated_launch(lab, group, membership, observer=observer,
                                                 malloc_tunables=malloc_tunables)
        before_exec["mark"] = "startup:start"
        before_exec["launcher_only"] = True
        sampler = Samples(group, daemon.pid, args.renderer)
        sampler.raw.append(before_exec)
        sampler.thread.start()
        phases, inputs, replay = {}, {}, {}
        try:
            with ThreadPoolExecutor(max_workers=1) as pool:
                ipc = pool.submit(observe_ipc, lab)
                boot["bar"] = first_frame(lab, "first-bar", BAR, color_plate, boot["exec_observed_ns"])
                boot["ipc_observed_ns"] = ipc.result()
            if observer is not None:
                phases["startup_bar"] = before_exec, sampler.sample("startup_bar:end")
                observer.snapshot("first_bar", group, daemon.pid, maps=True)
                first_show_start = sampler.sample("first_menu:start")
            show_ns = monotonic()
            require_ack(lab.ipc, "show")
            boot["first_menu"] = first_frame(lab, "first-menu", MENU_BADGE, color_plate,
                                            show_ns, monotonic())
            first_show_end = sampler.sample("startup:end")
            phases["startup"] = before_exec, first_show_end
            if observer is not None:
                phases["first_menu"] = first_show_start, first_show_end
                observer.snapshot("first_menu", group, daemon.pid, maps=True)
            if pair_number == 1:
                lab.capture(lab.directory / "first-menu.png")
            user_action(lab, "hide")

            def phase(name, action):
                if observer is not None:
                    observer.snapshot(f"{name}:start", group, daemon.pid)
                start = sampler.sample(f"{name}:start")
                value = action()
                phases[name] = start, sampler.sample(f"{name}:end")
                if observer is not None:
                    observer.snapshot(f"{name}:end", group, daemon.pid, maps=name == "idle")
                return value

            if idle_settle_s:
                time.sleep(idle_settle_s)
            phase("idle", lambda: time.sleep(args.idle_s))
            inputs["interactive"] = phase("interactive", lambda: [
                user_action(lab, name) for _ in range(args.interactive_cycles) for name in ACTIONS])

            def stress(replay_result):
                hypr = lab.directory / "r" / "hypr" / SIGNATURE / ".socket.sock"
                lab.wait("mock Hyprland event listener",
                         lambda: json.loads(ready_request(hypr, "bench/status"))["listeners"] > 0)
                require_ack(hypr, "bench/start")
                rows = [user_action(lab, name) for _ in range(args.stress_cycles) for name in ACTIONS]

                def finished():
                    status = json.loads(ready_request(hypr, "bench/status"))
                    if not status["running"] and status["sent"] == len(EVENTS) and status["snapshot_after_burst"]:
                        return status
                    return None

                replay_result.update(lab.wait("all mock events sent and the snapshot refreshed", finished))
                return rows

            inputs["stress"] = phase("stress", lambda: stress(replay))
            sustained_replays = []
            if args.mode == "full" and pair_number in SUSTAINED_PAIRS:
                def sustained():
                    rows = []
                    for _ in range(SUSTAINED_BURSTS):
                        result = {}
                        rows.extend(stress(result))
                        sustained_replays.append(result)
                    return rows

                inputs["sustained"] = phase("sustained", sustained)
                phase("post_stress_idle", lambda: time.sleep(args.idle_s))
        finally:
            sampler.close()
        if sampler.raw[-1]["daemon_start_ticks"] != before_exec["daemon_start_ticks"]:
            raise RuntimeError("daemon identity changed during measurement")
        attribution = None
        if diagnostic_maps or (args.mode == "full" and pair_number == 1):
            # Attribution is descriptive, not a latency or peak measurement.
            # Sample only after the timed series and give idle heap trim time to finish.
            time.sleep(0.6)
            closed = bench_maps.sample(group, daemon.pid, raw=evidence / "proc/visible-ready")
            user_action(lab, "show")
            time.sleep(0.3)
            opened = bench_maps.sample(group, daemon.pid, raw=evidence / "proc/menu-open")
            attribution = {"retained_closed": closed, "menu_open": opened}
        if attribution is not None:
            kinds = {stage: snap.get("by_kind", snap.get("reason"))
                     for stage, snap in attribution.items()}
            print(f"PSS attribution [{cache_mode}/{role}]: {json.dumps(kinds, sort_keys=True)}", flush=True)
            user_action(lab, "hide")
        if (diagnostic_maps or args.mode == "full") and pair_number in SUSTAINED_PAIRS:
            capture_visual(lab)
        phases["entire_run"] = before_exec, max(sampler.raw, key=lambda point: point["t_ns"])
        return {
            "pair": pair_number, "role": role, "position": position, "cache": cache,
            "boot": boot, "inputs": inputs, "replay": replay, "sustained_replays": sustained_replays,
            "memory_attribution": attribution,
            "phases": {name: phase_metrics(a, b, sampler.raw) for name, (a, b) in phases.items()},
            "samples": sorted(sampler.raw, key=lambda point: point["t_ns"]),
        }


def machine_info(args):
    record = (Path("/proc/cpuinfo").read_text().split("\n\n", 1)[0])
    fields = dict((line.split(":", 1)[0].strip(), line.split(":", 1)[1].strip())
                  for line in record.splitlines() if ":" in line)
    keys = ("model name", "vendor_id", "cpu family", "model", "stepping", "microcode")
    manifest = os.environ.get("VK_DRIVER_FILES")
    memory = Path("/proc/meminfo").read_text().splitlines()[0]
    packages = ("sway", "grim", "libvulkan1", "mesa-vulkan-drivers", "fonts-dejavu-core")
    return {
        "cpu": {k: fields[k] for k in keys if k in fields},
        "logical_cpus": os.cpu_count(),
        "cpu_affinity": sorted(os.sched_getaffinity(0)),
        "cpu_governor": read_optional("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"),
        "runner_cgroup_cpu_max": read_optional(Path("/sys/fs/cgroup") / cgroup_relative("self").relative_to("/") / "cpu.max"),
        "ram": memory, "kernel": platform.release(), "architecture": platform.machine(),
        "os_release": platform.freedesktop_os_release().get("PRETTY_NAME"),
        "image_os": os.environ.get("ImageOS"), "image_version": os.environ.get("ImageVersion"),
        "runner_environment": os.environ.get("RUNNER_ENVIRONMENT"),
        "renderer": args.renderer, "compositor_renderer": "pixman",
        "vulkan_icd": read_optional(manifest) if manifest and ":" not in manifest else None,
        "vulkan_summary": command_text("vulkaninfo", "--summary"),
        "apt": command_text("dpkg-query", "-W", "-f=${Package} ${Version}\\n", *packages),
        "rustc": command_text("rustc", "-vV"), "resolution": list(SIZE),
    }


def numeric_summary(values):
    data = sorted(v for v in values if v is not None)
    if not data:
        return {"n": 0, "p50": None, "p95": None}
    return {"n": len(data), "p50": statistics.median(data),
            "p95": data[math.ceil(0.95 * len(data)) - 1]}


def trial_metrics(trial):
    boot = trial["boot"]
    boot_zero = boot["exec_observed_ns"]
    result = {
        "boot.launcher_ms": (boot["launcher_spawn_return_ns"] - boot["launcher_spawn_ns"]) / 1e6,
        "boot.release_to_exec_ms": (boot_zero - boot["release_ns"]) / 1e6,
        "boot.exec_to_ipc_ms": (boot["ipc_observed_ns"] - boot_zero) / 1e6,
        "boot.exec_to_bar_ms": boot["bar"]["latency_ms"],
        "boot.exec_to_menu_ms": (boot["first_menu"]["observed_frame_ns"] - boot_zero) / 1e6,
        "boot.first_show_to_menu_ms": boot["first_menu"]["latency_ms"],
        "cache.executable_resident_percent": (
            100 * trial["cache"]["resident_pages"] / trial["cache"]["pages"]
            if trial["cache"]["resident_pages"] is not None else None),
    }
    for phase, info in trial["phases"].items():
        for key in ("elapsed_ms", "cpu_tree_ms", "cpu_tree_cores", "cpu_daemon_cores",
                    "rss_kib_peak_sampled", "pss_kib_peak_sampled", "resident_vram_bytes_peak_sampled",
                    "rss_kib_median_sampled", "pss_kib_median_sampled", "busiest_gpu_engine_percent"):
            result[f"{phase}.{key}"] = info.get(key)
    for phase, rows in trial["inputs"].items():
        for action in ACTIONS:
            result[f"{phase}.{action}_to_frame_ms"] = statistics.median(
                r["latency_ms"] for r in rows if r["label"] == action)
    return result


def compare(trials, cache_modes=CACHE_MODES, expected_pairs=None):
    if len({trial.get("runner_fingerprint") for trial in trials}) > 1:
        raise ValueError("refusing to combine different runner fingerprints")
    report = {}
    for mode in cache_modes:
        pairs = {}
        for trial in trials:
            if trial["cache"]["mode"] == mode:
                pair = pairs.setdefault(trial["pair"], {})
                if trial["role"] in pair:
                    raise ValueError(f"{mode} has duplicate trials in pair {trial['pair']}")
                pair[trial["role"]] = trial_metrics(trial)
        if (not pairs or any(set(pair) != {"base", "candidate"} for pair in pairs.values())
                or (expected_pairs is not None and set(pairs) != set(range(1, expected_pairs + 1)))):
            raise ValueError(f"{mode} has missing A/B trials")
        keys = sorted({key for pair in pairs.values() for version in pair.values() for key in version})
        report[mode] = {}
        for key in keys:
            base = [pair["base"].get(key) for pair in pairs.values()]
            candidate = [pair["candidate"].get(key) for pair in pairs.values()]
            deltas = [b - a if a is not None and b is not None else None for a, b in zip(base, candidate)]
            report[mode][key] = {"base": numeric_summary(base), "candidate": numeric_summary(candidate),
                                 "paired_delta": numeric_summary(deltas)}
    return report


def markdown(directory, meta, summary, count, visual, backend_check=None):
    selected = {
        "boot.exec_to_ipc_ms": "Exec → socket (ms)",
        "boot.exec_to_bar_ms": "Exec → first bar frame (ms)",
        "boot.exec_to_menu_ms": "Exec → first menu frame (ms)",
        "boot.first_show_to_menu_ms": "First show → menu frame (ms)",
        "interactive.show_to_frame_ms": "Warm toggle → menu frame (ms)",
        "interactive.search_to_frame_ms": "Typing → result frame (ms)",
        "idle.cpu_tree_cores": "Idle: daemon tree (cores)",
        "interactive.cpu_tree_cores": "Interaction: daemon tree (cores)",
        "stress.cpu_tree_cores": "Event burst: daemon tree (cores)",
        "stress.cpu_daemon_cores": "Event burst: daemon only (cores)",
        "startup.pss_kib_peak_sampled": "Startup: peak sampled PSS (KiB)",
        "entire_run.pss_kib_peak_sampled": "Entire run: peak sampled PSS (KiB)",
        "entire_run.rss_kib_peak_sampled": "Entire run: peak sampled RSS (KiB)",
        "idle.pss_kib_median_sampled": "Idle: median sampled PSS (KiB)",
        "idle.rss_kib_peak_sampled": "Idle: peak sampled RSS (KiB)",
        "idle.pss_kib_peak_sampled": "Idle: peak sampled PSS (KiB)",
        "stress.rss_kib_peak_sampled": "Event burst: peak sampled RSS (KiB)",
        "stress.pss_kib_peak_sampled": "Event burst: peak sampled PSS (KiB)",
        "sustained.pss_kib_peak_sampled": "Sustained: peak sampled PSS (KiB)",
        "sustained.rss_kib_peak_sampled": "Sustained: peak sampled RSS (KiB)",
        "sustained.pss_kib_median_sampled": "Sustained: median sampled PSS (KiB)",
        "sustained.show_to_frame_ms": "Sustained: toggle → menu frame (ms)",
        "sustained.search_to_frame_ms": "Sustained: typing → result frame (ms)",
        "post_stress_idle.pss_kib_median_sampled": "Post-load idle: median sampled PSS (KiB)",
        "post_stress_idle.rss_kib_median_sampled": "Post-load idle: median sampled RSS (KiB)",
        "stress.resident_vram_bytes_peak_sampled": "Event burst: sampled VRAM (bytes)",
        "stress.busiest_gpu_engine_percent": "Event burst: busiest process DRM engine (%)",
        "cache.executable_resident_percent": "Executable resident pages before exec (%)",
    }

    def stat(values):
        if not values["n"]:
            return "unavailable"
        return f'{values["p50"]:.2f} / {values["p95"]:.2f} ({values["n"]})'

    host = meta["machine"]
    quick = meta["workload"]["mode"] == "quick"
    lines = [("# RSHELL quick iteration (not an official benchmark)" if quick
              else "# RSHELL paired benchmark"), "",
             f'Base: {meta["commits"]["base"]}; candidate: {meta["commits"]["candidate"]}.',
             f'One VM, {count} paired repeats per cache policy. Renderer: {host["renderer"]}.',
             f'GPU selection policy: {meta["workload"]["gpu_policy"]}.',
             f'{host["cpu"].get("model name", "unknown CPU")}, {host["logical_cpus"]} logical CPUs; '
             f'{host["ram"]}; {host["kernel"]}; {SIZE[0]}×{SIZE[1]}.',
             f'Runner fingerprint: `{meta["fingerprint"]}`. See metadata.json for exact settings.',
             "Rows show p50 / nearest-rank p95 (valid observations per column; deltas require a full pair). "
             "With a small n the p95 can be the maximum. Use paired deltas, not comparisons "
             "between different VM fingerprints.",
             ("Lavapipe is CPU software rendering; physical GPU load and VRAM are unavailable."
              if host["renderer"] == "software-lavapipe" else
              "GPU load is process DRM engine time; only supported drivers report VRAM. See raw counters."),
             "Compositor captures bound the first observed frame; this is not GPU scan-out timing. "
             "Only the private executable's cache is conditioned, not the OS, libraries, or fonts.", ""]
    if quick:
        lines.extend(["Two warm-executable pairs; no cold-executable or sustained workload, exact RGB comparison, "
                      "selected-adapter proof or GL fallback check. Use a full run before accepting a change.", ""])
    for mode, entries in summary.items():
        lines.extend([f"## {mode}", "",
                      "| Metric | Base | Candidate | Candidate − base (paired) |",
                      "| --- | ---: | ---: | ---: |"])
        lines.extend(f"| {title} | {stat(entries[key]['base'])} | {stat(entries[key]['candidate'])} | "
                     f"{stat(entries[key]['paired_delta'])} |" for key, title in selected.items() if key in entries)
        lines.append("")
    if visual:
        lines.extend(["## Visual equivalence", "",
                      "Stable RGB pixels compared exactly. Pixels changing within either role are excluded. "
                      "A non-zero count requires reviewing the source frames; this is a cropped comparison.", "",
                      "| Cache | Pair | State | Stable / total | Different | Max RGB channel delta |",
                      "| --- | ---: | --- | ---: | ---: | ---: |"])
        for row in visual:
            lines.append(f"| {row['cache']} | {row['pair']} | {row['state']} | "
                         f"{row['stable_pixels']} / {row['pixels']} | {row['different_pixels']} | "
                         f"{row['max_channel_delta']} |")
        lines.append("")
    if backend_check is not None:
        proof, fallback = backend_check
        lines.extend(["## Renderer validation", "",
                      "Selected adapters and visible frames verified using instrumentation-only builds.",
                      "| Role | Software Vulkan driver | GL frame with Vulkan unavailable |",
                      "| --- | --- | --- |"])
        for role in ("base", "candidate"):
            gl = ("not exercised" if fallback is None else
                  "observed" if fallback[role]["rendered"] else "not verified")
            driver = proof[role]["selected_adapters"][0]["driver"]
            lines.append(f"| {role} | {driver} | {gl} |")
        lines.append("")
    path = directory / "report.md"
    path.write_text("\n".join(lines))
    if summary_path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary_path).open("a") as out:
            out.write(path.read_text() + "\n")


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "candidate", "pointer", "keyboard", "tray", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    for name in ("base-sha", "candidate-sha"):
        parser.add_argument(f"--{name}", required=True)
    parser.add_argument("--renderer", choices=("software-lavapipe", "hardware-drm"),
                        default="software-lavapipe")
    parser.add_argument("--mode", choices=("full", "quick"), default="full")
    parser.add_argument("--pairs", type=int, default=8)
    parser.add_argument("--gpu-policy", choices=(*GPU_POLICIES, "both"),
                        help="GPU profile; hosted software runs both, hardware runs default")
    parser.add_argument("--idle-s", type=float, default=2.0)
    parser.add_argument("--interactive-cycles", type=int, default=4)
    parser.add_argument("--stress-cycles", type=int, default=6)
    args = parser.parse_args(argv)
    if args.mode == "quick":
        if args.renderer != "software-lavapipe" or args.gpu_policy not in (None, "default"):
            parser.error("quick mode is the default software-rendering policy only")
        args.pairs = QUICK_PAIRS
        args.idle_s, args.interactive_cycles, args.stress_cycles = 1.0, 2, 2
        args.gpu_policy = "default"
    if args.gpu_policy is None:
        args.gpu_policy = "both" if args.renderer == "software-lavapipe" else "default"
    if args.renderer != "software-lavapipe" and args.gpu_policy != "default":
        parser.error("this Vulkan preference experiment is verified on hosted Lavapipe only")
    if not (2 <= args.pairs <= 30 and 1 <= args.idle_s <= 30 and
            1 <= args.interactive_cycles <= 30 and 1 <= args.stress_cycles <= 60):
        parser.error("exercise limits: pairs 2–30, idle 1–30 s, interactive cycles 1–30, stress cycles 1–60")
    for sha in (args.base_sha, args.candidate_sha):
        if re.fullmatch(r"[a-f0-9]{40}", sha) is None:
            parser.error("record the full base and candidate commit SHAs")
    if args.base_sha == args.candidate_sha:
        parser.error("base and candidate must be different commits")
    for key in ("base", "candidate", "pointer", "keyboard", "tray"):
        path = getattr(args, key).resolve()
        if not path.is_file() or not os.access(path, os.X_OK):
            parser.error(f"{key} must name a built executable")
        setattr(args, key, path)
    return args


def preflight():
    """Confirm real CPU accounting includes a short-lived grandchild, without touching host limits."""
    hosted_only()
    child = (
        "import os,sys,time; sys.stdin.buffer.read(1); pid=os.fork();\n"
        "if pid == 0:\n"
        "    until=time.process_time()+0.030\n"
        "    while time.process_time()<until: pass\n"
        "    os._exit(0)\n"
        "os.waitpid(pid,0)\n"
    )
    with daemon_group() as (group, membership):
        proc = subprocess.Popen((sys.executable, "-c", child), stdin=subprocess.PIPE)
        try:
            privileged("/usr/bin/tee", "--", str(group / "cgroup.procs"), value=f"{proc.pid}\n".encode())
            if cgroup_relative(proc.pid) != membership:
                raise RuntimeError("runner cannot put a process into the accounting leaf")
            before = bench_proc.sample(group, proc.pid)
            proc.communicate(input=b"1", timeout=5)
            if proc.returncode:
                raise RuntimeError("accounting probe child exited unsuccessfully")
            after = bench_proc.sample(group, proc.pid)
            usage = usage_delta(before, after, "cpu_usage_usec")
            if usage is None or usage < 10000:
                raise RuntimeError("runner cgroup did not account for a short-lived grandchild")
            print(f"This runner accounts for short-lived descendants (probe: {usage} µs)")
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=5)


def trial_order(pairs, cache_modes=CACHE_MODES):
    for i in range(pairs):
        order = ("base", "candidate") if i % 2 == 0 else ("candidate", "base")
        modes = cache_modes if i % 2 == 0 else cache_modes[::-1]
        for mode in modes:
            for position, role in enumerate(order, 1):
                yield i + 1, mode, position, role


def main():
    if sys.argv[1:] == ["--preflight"]:
        preflight()
        return
    args = parse_args()
    hosted_only()
    if args.renderer == "software-lavapipe":
        vk = os.environ.get("VK_DRIVER_FILES", "")
        if not re.fullmatch(r"/[^:]+/lvp_icd[^/]*\.json", vk) or not Path(vk).is_file():
            raise RuntimeError("software mode requires VK_DRIVER_FILES pointing only to Lavapipe's ICD")
    machine = machine_info(args)
    profiles = [args]
    if args.gpu_policy == "both":
        # Keep the canonical report at the artifact root and put the optional
        # low-memory profile in a separate directory; both use this VM.
        profiles = [
            argparse.Namespace(**(vars(args) | {"gpu_policy": "default"})),
            argparse.Namespace(**(vars(args) | {"gpu_policy": "vulkan-preferred",
                                                "out": args.out / "vulkan-preferred",
                                                "pairs": min(args.pairs, OPT_IN_PAIRS)})),
        ]
    results = [(profile, compare_profile(profile, machine)) for profile in profiles]
    if args.mode == "quick":
        meta, summary, visual = results[0][1]
        markdown(args.out, meta, summary, args.pairs, visual)
        return
    with tempfile.TemporaryDirectory(prefix="rshell-driver-proof-") as work:
        probes = {}
        if args.renderer == "software-lavapipe":
            root = Path(os.environ["RUNNER_TEMP"]).resolve()
            for role, src in (("base", root / "rshell-baseline"), ("candidate", ROOT)):
                measured = getattr(args, role)
                if not measured.is_relative_to(root) or measured.name != "start-menu":
                    raise RuntimeError("the GPU probe requires the workflow's private release targets")
                rev = getattr(args, f"{role}_sha")
                probes[role] = build_gpu_probe(src, measured, rev, Path(work), role)
        for profile, result in results:
            finalize_profile(profile, *result, probes)


def compare_profile(args, machine):
    args.out.mkdir(parents=True, exist_ok=False)
    full = args.mode == "full"
    cache_modes = CACHE_MODES if full else ("warm_exec",)
    meta = {
        "schema": 4, "machine": machine,
        "fingerprint": hashlib.sha256(json.dumps(machine, sort_keys=True).encode()).hexdigest(),
        "commits": {"base": args.base_sha, "candidate": args.candidate_sha},
        "build": {"base_sha256": file_digest(args.base), "candidate_sha256": file_digest(args.candidate),
                  "profile": "release", "timed": False, "separate_targets": True},
        "workflow": {k: os.environ.get(k) for k in ("GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT",
                                                   "GITHUB_SHA", "GITHUB_REF")},
        "workload": {"mode": args.mode, "cache_modes": cache_modes, "pairs": args.pairs,
                     "fixture": "bar-worst", "gpu_policy": args.gpu_policy,
                     "fixture_sha256": file_digest(ROOT / "scripts/fixtures/bar-worst.json"),
                     "catalog_size": 240, "tray_items": 8,
                     "idle_s": args.idle_s, "interactive_cycles": args.interactive_cycles,
                     "stress_cycles": args.stress_cycles, "events": EVENTS,
                     "sustained_pairs": SUSTAINED_PAIRS if full else (),
                     "sustained_bursts": SUSTAINED_BURSTS if full else 0,
                     "visual_crops": VISUAL_STATES if full else {},
                     "sample_period_s": PERIOD_S, "capture_period_s": PROBE_PERIOD_S,
                     "probe": {"bar": BAR, "menu": MENU_BADGE, "search": SEARCH_ICON}},
        "cache_scope": "per-trial conditioning of a private executable copy, no global cache manipulation",
        "adapter_proof": "required" if full else "not checked; quick iteration",
        "gpu": ("unavailable: software rendering on CPU" if args.renderer == "software-lavapipe"
                else "process DRM fdinfo only; see per-sample reasons and limitations"),
    }
    write_json(args.out / "metadata.json", meta)
    trials = []
    with tempfile.TemporaryDirectory(prefix="rshell-bench-bins-") as work:
        binaries = {}
        for role in ("base", "candidate"):
            binary = Path(work) / role / "start-menu"
            binary.parent.mkdir()
            shutil.copy2(getattr(args, role), binary)
            binaries[role] = binary
        for pair, mode, position, role in trial_order(args.pairs, cache_modes):
            print(f"pair {pair}/{args.pairs} {mode} #{position} {role}", flush=True)
            evidence = args.out / "frames" / mode / role / f"pair-{pair:02}"
            trial = run_trial(args, binaries[role], mode, pair, role, position, evidence)
            trial["runner_fingerprint"] = meta["fingerprint"]
            trials.append(trial)
            with (args.out / "trials.jsonl").open("a") as raw:
                raw.write(json.dumps(trial, ensure_ascii=False, allow_nan=False) + "\n")
    summary = compare(trials, cache_modes, expected_pairs=args.pairs)
    write_json(args.out / "summary.json", summary)
    visual = visual_pairs(args.out) if full else []
    if full:
        write_json(args.out / "visual.json", visual)
    return meta, summary, visual


def finalize_profile(args, meta, summary, visual, probes):
    backend_check = None
    if args.renderer == "software-lavapipe":
        proof = {role: verify_vulkan_presents(args, probes[role],
                                            args.out / "vulkan-proof" / role)
                 for role in ("base", "candidate")}
        write_json(args.out / "vulkan-proof.json", proof)
        backend_check = proof, None
    if args.gpu_policy == "vulkan-preferred":
        fallback = {role: check_missing_vulkan(args, probes[role],
                                               args.out / "missing-vulkan" / role)
                    for role in ("base", "candidate")}
        write_json(args.out / "missing-vulkan.json", fallback)
        if fallback["base"]["rendered"] and not fallback["candidate"]["rendered"]:
            raise RuntimeError("GL fallback rendered on main but not on the Vulkan-preferred candidate")
        backend_check = proof, fallback
    # Raw samples remain available on a failure; publish the paired verdict only
    # after checking that both sides really used the declared software renderer.
    markdown(args.out, meta, summary, args.pairs, visual, backend_check)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, AssertionError, ValueError, subprocess.SubprocessError) as err:
        if isinstance(err, subprocess.CalledProcessError) and err.stderr:
            detail = err.stderr.decode(errors="replace") if isinstance(err.stderr, bytes) else err.stderr
            print(detail.strip(), file=sys.stderr)
        sys.exit(f"RSHELL benchmark: {err}")
