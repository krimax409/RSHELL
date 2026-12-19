"""Private one-output Wayland smoke, never connects to an inherited session."""
import argparse, errno, io, json, os, pathlib, re, select, socket, statistics, subprocess, sys, tempfile, time
from contextlib import ExitStack
from PIL import Image

BACKGROUND = (0x21, 0x42, 0x63)
START = (0x38, 0x66, 0xA8)
# Includes a control pixel above the layer and a START pixel inside it.
PROBE = "8,438 1x10"
FOOT_APP_ID = "rshell-proof-focus"
# A real PTY reader, not IPC injection. Raw input preserves leaks such as
# Enter, Escape, or terminal cursor sequences instead of swallowing them.
TERM_READER = """import os, pathlib, sys, tty
tty.setraw(0)
with pathlib.Path(sys.argv[1]).open('wb', buffering=0) as capture:
    pathlib.Path(sys.argv[2]).touch()
    while data := os.read(0, 256):
        capture.write(data)
"""


def wait(fn, timeout=4, label=None):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        result = fn()
        if result is not None and result is not False:
            return result
        time.sleep(.005)
    raise RuntimeError(f"timeout: {label or fn!r}")

def probe(bin_dir, binaries, runtime, stack, count, dwell, diagnostics):
    env = {k:v for k,v in os.environ.items() if not k.startswith(("WAYLAND_", "WLR_", "SWAY", "XDG_", "DISPLAY", "DBUS_", "I3SOCK"))}
    env.update(XDG_RUNTIME_DIR=str(runtime), WLR_BACKENDS="headless", WLR_RENDERER="pixman", WLR_HEADLESS_OUTPUTS="1", WLR_LIBINPUT_NO_DEVICES="1")
    def tool(name):
        return str(bin_dir / name)
    def spawn(name, argv, **kwargs):
        log = stack.enter_context((runtime / f"{name}.log").open("w+"))
        proc = subprocess.Popen(argv, env=env, stderr=log, **kwargs)
        def reap():
            if proc.poll() is None: proc.terminate()
            try: proc.wait(timeout=2)
            except subprocess.TimeoutExpired: proc.kill(); proc.wait()
        stack.callback(reap)
        return proc, log
    config = runtime / "sway.conf"
    config.write_text(
        "xwayland disable\noutput HEADLESS-1 mode 640x480\ninput type:keyboard xkb_layout us\n"
        "focus_follows_mouse no\n"
        f'for_window [app_id="{FOOT_APP_ID}"] floating enable, border none, '
        "resize set width 300 px height 120 px, move position 25 px 24 px\n"
    )
    sway, sway_log = spawn("sway", [tool("sway"), "--config", str(config)])
    def display():
        if sway.poll() is not None:
            sway_log.seek(0)
            raise RuntimeError(sway_log.read())
        return next((p.name for p in runtime.glob("wayland-*") if re.fullmatch(r"wayland-\d+",p.name) and p.is_socket()), None)
    env.update(WAYLAND_DISPLAY=wait(display), RSHELL_SHM_SPIKE_COMPOSITOR_PID=str(sway.pid), RSHELL_SHM_SPIKE_TRACE="1", RSHELL_SHM_SPIKE_DWELL_MS=str(dwell))
    # Pixman must composite the transparent bar over an actual stable client.
    # An unpainted black output is not a suitable reference for damage tests.
    background, _ = spawn("swaybg", [tool("swaybg"), "-c", "#214263"])
    observed = diagnostics.setdefault("samples", [])
    stage = "initial-background"
    def capture(geometry=None):
        args = [tool("grim")]
        if geometry:
            args += ["-g", geometry]
        return subprocess.check_output(args + ["-"], env=env, stderr=subprocess.PIPE, timeout=2)
    diagnostics["full_frame"] = capture
    def snap():
        if background.poll() is not None:
            raise RuntimeError("swaybg exited before capture")
        png = capture(PROBE)
        diagnostics["last_png"] = png
        with Image.open(io.BytesIO(png)) as image:
            rgb = image.convert("RGB")
            if rgb.size != (1, 10):
                raise RuntimeError(f"expected 1x10 logical probe at 1x, got {rgb.size}")
            control, bar_pixel = rgb.getpixel((0, 0)), rgb.getpixel((0, 9))
        # Keep a rolling tail across retries (avoid bloating long successful runs).
        observed.append({"t_ns":time.monotonic_ns(), "stage":stage, "control_rgb":control, "bar_rgb":bar_pixel})
        if len(observed) > 512:
            del observed[:len(observed)-512]
        return control, bar_pixel
    def seen(color):
        return snap() == (BACKGROUND, color)
    wait(lambda: seen(BACKGROUND), label="calibrated swaybg color at both sites before the bar")
    pipe = runtime / "pointer.pipe"
    os.mkfifo(pipe)
    pointer, log = spawn("pointer", [str(binaries / "examples/vpointer"), str(pipe), "640", "480"])
    wait(lambda: "vpointer: ready" in (runtime / "pointer.log").read_text())
    def connect_fifo():
        try:
            return os.open(pipe, os.O_WRONLY | os.O_NONBLOCK)
        except OSError as err:
            if err.errno != errno.ENXIO:
                raise
            return None
    fifo = wait(connect_fifo, label="private pointer FIFO reader")
    stack.callback(os.close, fifo)
    def input_(command):
        os.write(fifo, (command+"\n").encode())
    input_("abs 30 380")
    keyboard, _ = spawn("keyboard", [tool("wtype"), "-s", "60000"])
    # One real xdg_toplevel receives focus by normal compositor policy on
    # mapping. Never use swaymsg focus, synthetic restore, or click the target.
    env["SWAYSOCK"] = str(wait(lambda: next(
        (p for p in runtime.glob("sway-ipc.*.sock") if p.is_socket()), None),
        label="private Sway IPC socket"))
    term_bytes = runtime / "foot-pty.log"
    term_ready = runtime / "foot-pty.ready"
    foot, _ = spawn("foot", [tool("foot"), f"--app-id={FOOT_APP_ID}",
                            "--title=RSHELL Wayland focus witness", "--",
                            sys.executable, "-u", "-c", TERM_READER, str(term_bytes), str(term_ready)])
    wayland_focus = diagnostics.setdefault("wayland_focus", {})
    def tree_target():
        if foot.poll() is not None:
            raise RuntimeError(f"foot focus witness exited with status {foot.returncode}")
        root = json.loads(subprocess.check_output([tool("swaymsg"), "-r", "-t", "get_tree"],
                                                  env=env, stderr=subprocess.PIPE, timeout=2))
        def walk(node):
            if node.get("app_id") == FOOT_APP_ID:
                return node
            return next((found for child in node.get("nodes", []) + node.get("floating_nodes", [])
                         if (found := walk(child)) is not None), None)
        target = walk(root)
        if target is None:
            return None
        rect = target["rect"]
        if rect["y"] < 0 or rect["y"] + rect["height"] >= 400:
            raise RuntimeError(f"focus witness overlaps the bar/probe: {rect}")
        return target
    def read_terminal():
        return term_bytes.read_bytes() if term_bytes.exists() else b""
    def focus_diagnostics():
        return {"foot_tree":tree_target(), "foot_received_hex":read_terminal().hex()}
    diagnostics["focus_observer"] = focus_diagnostics
    def require_foot_focus(label, expected_id=None):
        def focused_target():
            target = tree_target()
            if target and target.get("focused"):
                return target
            return None
        target = wait(focused_target, label=label)
        if expected_id is not None:
            assert target["id"] == expected_id, f"keyboard returned to different xdg target: {target}"
        return target
    def terminal_sequence(expected, label):
        def exact():
            received = read_terminal()
            if not expected.startswith(received):
                raise RuntimeError(f"{label}: expected bytes {expected!r}, received {received!r}")
            return received == expected
        wait(exact, label=label)
    def type_terminal(symbol, expected, label):
        subprocess.run([tool("wtype"), symbol], env=env, check=True, timeout=2)
        terminal_sequence(expected, label)
    wait(term_ready.is_file, label="focus witness PTY raw reader ready")
    initial_target = require_foot_focus("foot holds initial normal Sway focus")
    focus_id = initial_target["id"]
    wayland_focus.update(target_id=focus_id, app_id=FOOT_APP_ID, rect=initial_target["rect"])
    type_terminal("a", b"a", "real initial symbol reaches foot")
    wayland_focus["before_search_bytes"] = "a"
    action = stack.enter_context(socket.socket(socket.AF_UNIX))
    action.bind(str(runtime / "action.sock"))
    action.listen()
    action.settimeout(2)
    # Do not let a full diagnostic pipe throttle a compositor client.
    trace_file = stack.enter_context((runtime / "bar-events.log").open("w+b", buffering=0))
    bar, _ = spawn("bar", [str(binaries / "rshell-native-shm-spike")], stdout=trace_file)
    buffered = b""
    offset = 0
    trace = diagnostics.setdefault("trace", [])
    def pump():
        nonlocal buffered, offset
        chunk = os.pread(trace_file.fileno(), 65536, offset)
        offset += len(chunk)
        buffered += chunk
        while b"\n" in buffered:
            line, buffered = buffered.split(b"\n", 1)
            trace.append((time.monotonic_ns(), line.decode()))
    diagnostics["drain"] = pump
    def next_line(prefix, since=0):
        pump()
        if bar.poll() is not None:
            raise RuntimeError((runtime / "bar.log").read_text())
        return next(((ts, line) for ts,line in trace[since:] if line.startswith(prefix)), None)
    def require_focus_idle(since=0):
        pump()
        events = [line for _, line in trace[since:] if line.startswith("keyboard-enter")]
        assert not events, f"keyboard focus acquired before Search click: {events}"
    def require_zero_commits(since, label):
        pump()
        commits = [line for _, line in trace[since:] if line.startswith("commit")]
        assert not commits, f"{label} had {len(commits)} extra commits: {commits[:4]}"
        return 0
    def require_focus_release(since, after_ns, label):
        def release():
            pump()
            commits = [line for _, line in trace[since:] if line.startswith("commit visible=true")
                       and "keyboard=None" in line and timestamp(line) >= after_ns]
            if not commits:
                return None
            disabled_ns = timestamp(commits[0])
            return next((line for _,line in trace[since:] if line.startswith("keyboard-leave")
                         and "editing=false grace=false" in line and timestamp(line) >= disabled_ns), None)
        return wait(release, label=label)
    def timestamp(line):
        match = re.search(r" t_ns=(\d+)(?: |$)", line)
        if not match:
            raise RuntimeError(f"missing CLOCK_MONOTONIC timestamp: {line}")
        return int(match.group(1))
    def cmd_received():
        with action.accept()[0] as peer:
            return peer.makefile("r").readline().strip()
    stage = "initial-hidden"
    hidden = wait(lambda: next_line("commit visible=false"), label="first hidden commit")[1]
    wait(lambda: seen(BACKGROUND), label="first hidden frame retains calibrated background")
    expected_surface = hidden.split("surface=")[1]
    def metrics():
        proc = pathlib.Path("/proc") / str(bar.pid)
        stats = (proc / "stat").read_text().rsplit(")", 1)[1].split()
        if (proc / "task" / str(bar.pid) / "children").read_text().strip():
            raise RuntimeError("native spike unexpectedly has a child")
        maps = {"tree_processes": 1}
        for line in (proc / "smaps_rollup").read_text().splitlines():
            if line.startswith(("Pss:", "Rss:")):
                k, n, _ = line.split()
                maps[k[:-1] + "_kib"] = int(n)
        maps["cpu_ticks"] = int(stats[11]) + int(stats[12])
        return maps
    # Allow any one-time setup event to settle, then watch a full idle second.
    time.sleep(.15)
    pump()
    idle_since = len(trace)
    idle_before = metrics()
    time.sleep(1)
    idle_after = metrics()
    hidden_idle_extra_commits = require_zero_commits(idle_since, "settled hidden idle")
    require_focus_idle()
    stage = "brief-contact"
    # Short contact must never reveal or dispatch.
    input_("abs 18 479")
    brush = wait(lambda: next_line("pointer-enter"), label="brief contact pointer-enter")[1]
    input_("abs 18 380")
    leave = wait(lambda: next_line("pointer-leave"), label="brief contact pointer-leave")[1]
    brush_ms = (timestamp(leave)-timestamp(brush))/1e6
    if not 0 <= brush_ms < dwell:
        raise RuntimeError(f"brush was not shorter than {dwell} ms: {brush_ms:.3f} ms")
    time.sleep(.11)
    assert seen(BACKGROUND) and next_line("commit visible=true") is None, "brush revealed the bar"
    completed = diagnostics.setdefault("completed_start_cycles", [])
    diagnostics["hidden_idle"] = {"start":idle_before, "end":idle_after,
                                  "extra_commits":hidden_idle_extra_commits}
    visible_idle_extra_commits = None
    for n in range(1, count+1):
        stage = f"cycle-{n}-reveal"
        pump()
        since = len(trace)
        edge = time.monotonic_ns()
        input_("abs 18 479")
        def frame():
            pump()
            matches = seen(START)
            now = time.monotonic_ns()
            pump()
            return now if matches else None
        pixel = wait(frame, label=stage)
        _, commit = wait(lambda: next_line("commit visible=true", since))
        _, enter = wait(lambda: next_line("pointer-enter", since))
        enter_ns, commit_ns = timestamp(enter), timestamp(commit)
        assert edge <= enter_ns <= commit_ns <= pixel
        assert commit.split("surface=")[1] == expected_surface
        require_focus_idle(since)
        stage = f"cycle-{n}-first-click"
        stamp = time.monotonic_ns()
        input_("click left")
        assert cmd_received() == "show"
        received_ns = time.monotonic_ns()
        _, event = wait(lambda: next_line("pointer-start serial=", since))
        assert int(event.rsplit("=",1)[1]) > 0
        record = {"cycle":n, "enter_to_commit_ms":(commit_ns-enter_ns)/1e6,
                  "enter_to_readback_ms":(pixel-enter_ns)/1e6, "request_to_readback_ms":(pixel-edge)/1e6,
                  "readback_to_click_ms":(stamp-pixel)/1e6,
                  "click_to_ipc_ms":(received_ns-stamp)/1e6, "shown":metrics(), "verified_hide":False}
        completed.append(record)
        require_focus_idle(since)
        if n == 1:
            time.sleep(.15)
            pump()
            visible_idle_since = len(trace)
            time.sleep(.5)
            visible_idle_extra_commits = require_zero_commits(visible_idle_since, "settled visible idle")
            diagnostics["visible_idle_extra_commits"] = visible_idle_extra_commits
            require_focus_idle(since)
        stage = f"cycle-{n}-hide"
        post_click = len(trace)
        input_("abs 18 380")
        _, leave = wait(lambda: next_line("pointer-leave", post_click), label=f"{stage} real pointer-leave")
        _, hide = wait(lambda: next_line("commit visible=false", post_click), label=f"{stage} hidden commit")
        assert hide.split("surface=")[1] == expected_surface
        assert timestamp(hide) > timestamp(leave)
        wait(lambda: seen(BACKGROUND), label=f"{stage} calibrated background (control and bar site)")
        record["verified_hide"] = True
        require_focus_idle(since)
    # One real pointer click plus one R and one Enter, no retries.
    stage = "search-reveal"
    pump()
    since = len(trace)
    input_("abs 130 479")
    wait(lambda: seen(START), label=stage)
    _, search_shown = wait(lambda: next_line("commit visible=true", since), label="Search reveal on existing surface")
    assert search_shown.split("surface=")[1] == expected_surface
    assert "keyboard=None" in search_shown
    require_focus_idle()
    stage = "search-first-click-focus"
    search_click_ns = time.monotonic_ns()
    input_("click left")
    _, search_click = wait(lambda: next_line("pointer-search serial=", since), label=stage)
    _, focus = wait(lambda: next_line("keyboard-enter serial=", since), label="compositor grants Search focus")
    assert search_click_ns <= timestamp(search_click) <= timestamp(focus) and "editing=true" in focus
    def exclusive_commit():
        pump()
        return next((line for _,line in trace[since:] if line.startswith("commit visible=true")
                     and "keyboard=Exclusive" in line), None)
    grab = wait(exclusive_commit, label="Search requests keyboard exactly after real click")
    assert timestamp(search_click) <= timestamp(grab) <= timestamp(focus)
    stage = "search-single-key-sequence"
    subprocess.run([tool("wtype"), "r", "-k", "Return"], env=env, check=True, timeout=2)
    assert cmd_received() == "reload"
    search_action_ns = time.monotonic_ns()
    _, key = wait(lambda: next_line("key serial=", since), label="real first search key")
    assert "decoded=Letter('R')" in key and timestamp(key) >= timestamp(focus), key
    assert not select.select([action], [], [], 0.05)[0], "search delivered an extra IPC action"
    stage = "search-after-selection-focus-return"
    def submit_key():
        pump()
        return next((line for _, line in trace[since:] if line.startswith("key serial=")
                     and "decoded=Submit " in line), None)
    submit = wait(submit_key, label="real Return selects Search result")
    require_focus_release(since, timestamp(submit), "release exclusive focus after selection, not the earlier keymap churn")
    require_foot_focus("same foot regained normal focus after selection", focus_id)
    type_terminal("b", b"ab", "real post-selection symbol reaches same foot")
    wayland_focus["after_selection_bytes"] = "ab"
    stage = "search-after-selection-hide"
    input_("abs 130 380")
    wait(lambda: seen(BACKGROUND), label=stage)
    # This is the warmed budget: after real Search, selection, focus release,
    # pointer departure, and a compositor readback of hidden pixels.
    stage = "post-search-warmed-hidden-idle"
    time.sleep(.15)
    pump()
    warmed_since = len(trace)
    warmed_before = metrics()
    time.sleep(1)
    warmed_after = metrics()
    warmed_extra_commits = require_zero_commits(warmed_since, stage)
    require_focus_idle(warmed_since)
    assert seen(BACKGROUND), "post-Search hidden idle lost calibrated background"
    diagnostics["warmed_hidden_idle_after_search"] = {
        "start": warmed_before, "end": warmed_after, "extra_commits": warmed_extra_commits,
        "duration_s":1, "proc_clk_tck":os.sysconf("SC_CLK_TCK")}
    stage = "search-escape-keysym"
    pump()
    escape_since = len(trace)
    input_("abs 130 479")
    wait(lambda: seen(START), label="Escape check: reveal")
    input_("click left")
    wait(lambda: next_line("pointer-search serial=", escape_since), label="Escape check: actual Search click")
    wait(lambda: next_line("keyboard-enter serial=", escape_since), label="Escape check: real keyboard focus")
    subprocess.run([tool("wtype"), "-k", "Escape"], env=env, check=True, timeout=2)
    _, escape = wait(lambda: next_line("key serial=", escape_since), label="Escape check: actual key")
    assert "decoded=Escape " in escape, escape
    require_focus_release(escape_since, timestamp(escape), "Escape check: focus released after actual Escape")
    require_foot_focus("same foot regained normal focus after Escape", focus_id)
    type_terminal("c", b"abc", "real post-Escape symbol reaches same foot")
    assert not select.select([action], [], [], 0.05)[0], "Escape dispatched an IPC action"
    assert read_terminal() == b"abc", "Search keys leaked to the previous client"
    wayland_focus["after_escape_bytes"] = "abc"
    input_("abs 130 380")
    wait(lambda: seen(BACKGROUND), label="Escape check: layer hides")
    def stats(values):
        x = list(values)
        return {"n": len(x), "median": round(statistics.median(x),3), "p95_nearest_rank": round(sorted(x)[(95*len(x)+99)//100 - 1],3), "samples": [round(v,3) for v in x]}
    return {"dwell_ms": dwell,
            "actual_enter_to_commit_ms": stats(r["enter_to_commit_ms"] for r in completed),
            "actual_enter_to_grim_readback_upper_bound_ms": stats(r["enter_to_readback_ms"] for r in completed),
            "pointer_request_to_grim_readback_upper_bound_ms": stats(r["request_to_readback_ms"] for r in completed),
            "click_to_fixture_ipc_ms": stats(r["click_to_ipc_ms"] for r in completed), "same_surface": expected_surface,
            "first_click_verified": count, "short_contact_cancelled": True, "brush_ms":brush_ms,
            "known_background_rgb": BACKGROUND, "probe_geometry":PROBE, "samples": observed,
            "search_pointer_keyboard_focus_single_shot": "reload",
            "search_first_key_decoded":"R", "search_escape_releases_focus":True,
            "warmed_hidden_idle_after_search":diagnostics["warmed_hidden_idle_after_search"],
            "wayland_focus":wayland_focus,
            "search_click_to_focus_ms":(timestamp(focus)-search_click_ns)/1e6,
            "first_search_key_to_fixture_receipt_upper_bound_ms":(search_action_ns-timestamp(key))/1e6,
            "hidden_idle_extra_commits":hidden_idle_extra_commits,
            "visible_idle_extra_commits":visible_idle_extra_commits,
            "idle_start_1s": idle_before, "idle_end_1s": idle_after,
            "proc_clk_tck": os.sysconf("SC_CLK_TCK"), "shown_process_metrics": [r["shown"] for r in completed],
            "completed_start_cycles":completed,
            "trace": trace}

def main():
    p = argparse.ArgumentParser()
    p.add_argument("--tools", type=pathlib.Path, required=True)
    p.add_argument("--binaries", type=pathlib.Path, required=True)
    p.add_argument("--count", type=int, default=20)
    p.add_argument("--dwell", type=int, choices=(40, 60, 80), default=80)
    p.add_argument("--report", type=pathlib.Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="rshell-shm-lab-") as directory, ExitStack() as stack:
        root = pathlib.Path(directory)
        diagnostics = {}
        try:
            result = probe(args.tools.resolve(), args.binaries.resolve(), root, stack, args.count, args.dwell, diagnostics)
        except Exception as error:
            drain = diagnostics.pop("drain", None)
            capture = diagnostics.pop("full_frame", None)
            focus_observer = diagnostics.pop("focus_observer", None)
            last_png = diagnostics.pop("last_png", None)
            try:
                if drain:
                    drain()
            except Exception as exc:
                diagnostics["trace_drain_error"] = str(exc)
            if focus_observer:
                try:
                    diagnostics["focus_failure_observation"] = focus_observer()
                except Exception as exc:
                    diagnostics["focus_observer_error"] = str(exc)
            if last_png:
                args.report.with_suffix(".probe.png").write_bytes(last_png)
            try:
                if capture:
                    args.report.with_suffix(".output.png").write_bytes(capture())
            except Exception as exc:
                diagnostics["full_capture_error"] = str(exc)
            diagnostics.update(error=str(error), probe_geometry=PROBE,
                               known_background_rgb=BACKGROUND,
                               logs={log.name:log.read_text() for log in root.glob("*.log")})
            args.report.write_text(json.dumps(diagnostics, indent=2)+"\n")
            print(json.dumps({**diagnostics, "samples":diagnostics.get("samples", [])[-12:]}, indent=2))
            raise
        args.report.write_text(json.dumps(result, indent=2)+"\n")
        print(json.dumps({k:v for k,v in result.items() if k not in ("trace", "samples")}, indent=2))
if __name__ == "__main__":
    main()
