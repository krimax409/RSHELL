"""Private native catalogue smoke: real Wayland input + external Exec witness."""
import argparse
import io
import json
import os
import pathlib
import re
import shlex
import subprocess
import tempfile
import time
from contextlib import ExitStack
from PIL import Image

BACKGROUND = (0x21, 0x42, 0x63)
BAR = (0x38, 0x66, 0xA8)
TRAY_BOUNDS = "620,456 8x8"
ORIGINAL_TRAY = (117, 194, 181)
CHANGED_TRAY = (238, 40, 250)
TRAY_DEST = "org.kde.StatusNotifierWatcher"
TRAY_IFACE = "org.kde.StatusNotifierItem"


def wait(f, description, timeout=5):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := f():
            return result
        time.sleep(0.005)
    raise RuntimeError(f"timeout waiting for {description}")


def run(tools, binaries, runtime, stack, diagnostics, output_percent, repeats, early_f10, tray_fixture, without_tray):
    for folder in ("catalog", "catalog/applications", "home", "empty", "state", "state/rshell", "bin"):
        (runtime / folder).mkdir(mode=0o700)
    for app, display_name in (("report", "Report"), ("writer", "Writer")):
        executable = runtime / "bin" / app
        executable.write_text(
            "#!/bin/sh\n"
            f'printf "%s:%s\\n" "{app}" "$1" >> "$XDG_RUNTIME_DIR/launched"\n'
        )
        executable.chmod(0o700)
        (runtime / "catalog/applications" / f"{app}.desktop").write_text(
            f'[Desktop Entry]\nType=Application\nName={display_name}\n'
            f'Comment=Native fixture {display_name}\nExec="{executable}" "verified argument"\n')
    # A host-like absolute Exec is parsed but cannot launch or appear in results.
    (runtime / "catalog/applications/reject.desktop").write_text(
        "[Desktop Entry]\nType=Application\nName=Rejected Host Command\nExec=/bin/false\n")
    (runtime / "state/rshell/start-menu.json").write_text(
        json.dumps({"version": 3, "pinned": ["writer"], "recent": []}))
    env = {k: v for k, v in os.environ.items() if not k.startswith(
        ("WAYLAND_", "WLR_", "SWAY", "XDG_", "DISPLAY", "DBUS_", "I3SOCK"))}
    env.update(XDG_RUNTIME_DIR=str(runtime), WLR_BACKENDS="headless", WLR_RENDERER="pixman",
               WLR_HEADLESS_OUTPUTS="1", WLR_LIBINPUT_NO_DEVICES="1")
    env.pop("LD_PRELOAD", None)

    def launch(label, args, custom_env=None):
        output = stack.enter_context((runtime / f"{label}.log").open("w+b", buffering=0))
        proc = subprocess.Popen(args, env=custom_env or env, stdout=output, stderr=output)

        def stop():
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        stack.callback(stop)
        return proc, output

    def tool(name):
        return str(tools / name)

    config = runtime / "sway.conf"
    mode = "640x480" if output_percent == 100 else "800x600"
    scale = output_percent / 100
    config.write_text(f"xwayland disable\noutput HEADLESS-1 mode {mode} scale {scale}\n"
                      "input type:keyboard xkb_layout us\n")
    sway, sway_log = launch("sway", [tool("sway"), "--config", str(config)])

    def wayland():
        if sway.poll() is not None:
            raise RuntimeError(os.pread(sway_log.fileno(), 65536, 0).decode())
        return next((p.name for p in runtime.glob("wayland-*")
                     if re.fullmatch(r"wayland-\d+", p.name) and p.is_socket()), None)
    env.update(WAYLAND_DISPLAY=wait(wayland, "private Wayland"),
               RSHELL_SHM_SPIKE_COMPOSITOR_PID=str(sway.pid), RSHELL_SHM_SPIKE_TRACE="1")
    env["SWAYSOCK"] = str(wait(lambda: next(iter(runtime.glob("sway-ipc.*.sock")), None),
                               "private Sway IPC"))
    def read_output():
        outputs = json.loads(subprocess.check_output([tool("swaymsg"), "-r", "-t", "get_outputs"],
                                                     env=env, timeout=2))
        return next((output for output in outputs if output["name"] == "HEADLESS-1"
                     and output["scale"] == scale and output["rect"]["width"] == 640
                     and output["rect"]["height"] == 480
                     and output["current_mode"]["width"] == int(640 * scale)
                     and output["current_mode"]["height"] == int(480 * scale)), None)
    observed = wait(read_output, "configured logical geometry and Sway scale")
    diagnostics["output"] = {"sway_scale": observed["scale"], "logical_rect": observed["rect"],
                             "physical_mode": observed["current_mode"],
                             "true_fractional_client_viewport": False}
    if output_percent == 125:
        # The compositor's fractional scaling of swaybg's one-pixel solid
        # source visibly blends it with the desktop at the outer edges.
        # Avoid that unrelated path: use an equivalently solid, mode-sized raster.
        wallpaper = runtime / "known-background.png"
        Image.new("RGB", (observed["current_mode"]["width"], observed["current_mode"]["height"]),
                  BACKGROUND).save(wallpaper)
        background_argv = [tool("swaybg"), "-i", str(wallpaper), "-m", "stretch"]
    else:
        background_argv = [tool("swaybg"), "-c", "#214263"]
    background, background_log = launch("background", background_argv)


    def capture(geometry=None):
        args = [tool("grim")]
        if geometry:
            args += ["-g", geometry]
        return subprocess.check_output(args + ["-"], env=env, stderr=subprocess.PIPE, timeout=2)

    def capture_failure(path):
        diagnostics["sway_log"] = os.pread(sway_log.fileno(), 65536, 0).decode(errors="replace")
        diagnostics["background_log"] = os.pread(background_log.fileno(), 65536, 0).decode(errors="replace")
        diagnostics["background_status"] = background.poll()
        for filename in ("sni-bus.log", "sni-fixture.log"):
            path = runtime / filename
            if path.exists():
                diagnostics[filename] = path.read_text(errors="replace")[-4096:]
        data = capture()
        path.write_bytes(data)
        diagnostics["failure_png"] = {"bytes": len(data), "name": path.name}

    diagnostics["_capture_failure"] = capture_failure

    def image(geometry):
        return Image.open(io.BytesIO(capture(geometry))).convert("RGB")

    def color(expected, geometry="8,447 8x8"):
        if background.poll() is not None:
            raise RuntimeError("private swaybg exited before a calibrated frame")
        crop = image(geometry)
        if crop.width < 4 or crop.height < 4:
            raise RuntimeError(f"capture {geometry}: expected a valid interior, got {crop.size}")
        cx, cy = crop.width // 2, crop.height // 2
        center = [crop.getpixel((x, y)) for y in (cy - 1, cy) for x in (cx - 1, cx)]
        diagnostics.setdefault("color_probes", {})[geometry] = {
            "size_px": crop.size, "center_rgb": center,
            "palette_size": len(set(crop.getdata())), "expected_rgb": expected,
        }
        return all(pixel == expected for pixel in center)

    # Calibrate both a control patch and the future bar patch before the app is
    # mapped. Keep exact RGB; avoid the fractional geometry rounding of 1×1.
    control = "8,412 8x8"
    wait(lambda: color(BACKGROUND, control) and color(BACKGROUND),
         "calibrated swaybg before mapping the native surface")
    pipe = runtime / "pointer.pipe"
    os.mkfifo(pipe, 0o600)
    launch("pointer", [str(binaries / "examples/vpointer"), str(pipe), "640", "480"])
    wait(lambda: "vpointer: ready" in (runtime / "pointer.log").read_text(), "pointer ready")
    fifo = os.open(pipe, os.O_WRONLY | os.O_NONBLOCK)
    stack.callback(os.close, fifo)

    def pointer(command):
        os.write(fifo, (command + "\n").encode())
    pointer("abs 30 380")
    launch("keyboard", [tool("wtype"), "-s", "60000"])

    executable = str(binaries / "rshell-native-shm-spike")
    actual_env = dict(env, PATH=str(runtime / "bin"), HOME=str(runtime / "home"),
                      XDG_DATA_HOME=str(runtime / "catalog"), XDG_DATA_DIRS=str(runtime / "empty"),
                      XDG_CONFIG_HOME=str(runtime / "empty"), XDG_STATE_HOME=str(runtime / "state"))
    with_tray = bool(tray_fixture and not without_tray)
    diagnostics["mode"] = "catalog-tray" if with_tray else "catalog"
    diagnostics["same_environment_private_sni_fixture"] = bool(tray_fixture)
    def tray_call(method, *args):
        return subprocess.check_output(
            [tool("dbus-send"), f"--bus={bus_address}", "--print-reply", "--reply-timeout=2000",
             f"--dest={TRAY_DEST}", "/Item0", f"{TRAY_IFACE}.{method}", *args],
            env=env, stderr=subprocess.PIPE, text=True, timeout=3,
        )
    if tray_fixture:
        bus_path = runtime / "sni-bus"
        bus_address = f"unix:path={bus_path}"
        bus, bus_log = launch("sni-bus", [tool("dbus-daemon"), "--session", "--nofork", f"--address={bus_address}"])
        def socket_ready():
            if bus.poll() is not None:
                raise RuntimeError(os.pread(bus_log.fileno(), 4096, 0).decode())
            return bus_path.is_socket()
        wait(socket_ready, "strict private SNI D-Bus socket")
        actual_env.update(DBUS_SESSION_BUS_ADDRESS=bus_address, RSHELL_SHM_SPIKE_DBUS_PID=str(bus.pid))
        watcher_env = dict(env, DBUS_SESSION_BUS_ADDRESS=bus_address, GRIDLINES_PRIVATE_BUS="1")
        fixture, fixture_log = launch("sni-fixture", [str(tray_fixture), "8", "--serve"], watcher_env)
        def watcher_ready():
            if fixture.poll() is not None:
                raise RuntimeError(os.pread(fixture_log.fileno(), 4096, 0).decode())
            try:
                return "uint32 0" in tray_call("BenchActivations")
            except subprocess.CalledProcessError:
                return False
        wait(watcher_ready, "registered private fixture before combined client")
        refused = subprocess.run([executable, "--catalog-tray"],
                                 env=dict(actual_env, RSHELL_SHM_SPIKE_DBUS_PID=str(os.getpid())),
                                 timeout=2, capture_output=True)
        assert refused.returncode != 0 and b"server peer" in refused.stderr
        assert not (runtime / "native-show.sock").exists()
        diagnostics["sni_rejected_wrong_dbus_pid"] = True
    bar, bar_output = launch("bar", [executable, f"--{diagnostics['mode']}"], actual_env)

    def log():
        text = os.pread(bar_output.fileno(), 1000000, 0).decode(errors="replace")
        diagnostics["trace"] = text
        if bar.poll() is not None:
            raise RuntimeError(text)
        return text

    def line(starts, since=0):
        return next((text for text in log()[since:].splitlines() if text.startswith(starts)), None)

    def result_frame():
        return image("333,451 150x16").tobytes()

    def timestamp(trace_line):
        return int(re.search(r" t_ns=(\d+)(?: |$)", trace_line)[1])

    def visible_at():
        return time.monotonic_ns() if color(BAR) else None

    def accepted_letter(letter, since, not_before=0):
        # A keyboard device can emit 'keymap loaded' before delivery of the
        # actual wl_keyboard.key. Record only the expected decoded key event.
        return next((raw for raw in log()[since:].splitlines()
                     if raw.startswith("key serial=")
                     and f"decoded=Letter('{letter}')" in raw
                     and timestamp(raw) >= not_before), None)

    def observed_change(baseline, since, letter):
        if result_frame() != baseline and (accepted := accepted_letter(letter, since)):
            return timestamp(accepted), time.monotonic_ns()
        return None

    def type_key(*keys):
        subprocess.run([tool("wtype"), *keys], env=env, timeout=2, check=True)

    def launches():
        path = runtime / "launched"
        return path.read_text().splitlines() if path.is_file() else []

    def timeline(tag, trigger, expected_prompt):
        anchor = timestamp(trigger)
        record = {"trigger": trigger, "anchor_ns": anchor, "path": expected_prompt,
                  "idle_keyboard_enters": [], "pre_intent_active_enters": []}
        diagnostics.setdefault("keyboard_focus_transfers", []).append(record)

        def post_intent_enter():
            entries = [event for event in log()[tag:].splitlines() if event.startswith("keyboard-enter ")]
            record["idle_keyboard_enters"] = [event for event in entries if "editing=false" in event.split()]
            record["pre_intent_active_enters"] = [event for event in entries
                                                  if "editing=true" in event.split() and timestamp(event) < anchor]
            return next((event for event in entries if "editing=true" in event.split()
                         and timestamp(event) >= anchor), None)

        record["accepted"] = wait(post_intent_enter, expected_prompt)
        return record["accepted"]

    def idle_effort(pid):
        proc = pathlib.Path(f"/proc/{pid}")
        # comm can contain whitespace; count fields only after its final ')'.
        fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
        status = dict(line.split(":", 1) for line in (proc / "status").read_text().splitlines() if ":" in line)
        return dict(t_ns=time.monotonic_ns(), cpu_ticks=int(fields[11]) + int(fields[12]),
                    voluntary_switches=int(status["voluntary_ctxt_switches"]),
                    involuntary_switches=int(status["nonvoluntary_ctxt_switches"]))

    def metrics(pid):
        children = {child for task in pathlib.Path(f"/proc/{pid}/task").iterdir()
                    for child in (task / "children").read_text().split()}
        assert not children, f"unsettled child processes {children}"
        return {key.rstrip(":"): int(value.split()[0])
                for key, value in (x.split(maxsplit=1) for x in pathlib.Path(
                    f"/proc/{pid}/smaps_rollup").read_text().splitlines() if x.startswith(("Pss:", "Rss:")))}

    wait(lambda: line("commit visible=false"), "initial transparent commit")
    wait(lambda: color(BACKGROUND), "initial calibrated background")
    if with_tray:
        wait(lambda: line("tray-snapshot revision=1"), "transport delivered initial actual SNI pixmap", timeout=9)
    diagnostics["hidden_kib"] = metrics(bar.pid)
    wait(lambda: (runtime / "native-show.sock").is_socket(), "F10 socket")
    # Reject the same socket/tree if the expected compositor identity is wrong.
    wrong = subprocess.run([executable, "--private-show", str(runtime), env["WAYLAND_DISPLAY"], str(os.getpid())],
                           env=env, timeout=2, capture_output=True)
    assert wrong.returncode != 0 and not line("hotkey-intent")
    binding = shlex.join([executable, "--private-show", str(runtime), env["WAYLAND_DISPLAY"], str(sway.pid)])
    subprocess.run([tool("swaymsg"), f"bindsym F10 exec {binding}"],
                   env=env, timeout=2, check=True, stdout=subprocess.DEVNULL)

    samples = diagnostics.setdefault("latency_samples", [])
    tag = len(log())
    f10_req = time.monotonic_ns()
    type_key("-k", "F10")
    f10 = wait(lambda: line("hotkey-intent", tag), "actual F10 binder private datagram")
    first = timeline(tag, f10, "F10 gets real keyboard focus")
    f10_seen = wait(visible_at, "F10 visible pixels")
    writer = result_frame()
    diagnostics["editing_kib"] = metrics(bar.pid)
    tag = len(log())
    key_request = time.monotonic_ns()
    type_key("r")
    accepted, glyph_seen = wait(lambda: observed_change(writer, tag, 'R'),
                                "real key changes native search pixels")
    samples.append(dict(kind="F10", request_ns=f10_req, intent_ns=timestamp(f10),
                        search_focus_ns=timestamp(first), bar_seen_ns=f10_seen,
                        first_key_request_ns=key_request, first_key_accepted_ns=accepted, result_seen_ns=glyph_seen))
    report_frame = result_frame()
    type_key("-k", "Return")
    wait(lambda: launches() == ["report:verified argument"], "external desktop Exec from Enter")
    wait(lambda: color(BACKGROUND), "return to hidden after hotkey Search")

    tag = len(log())
    pointer("abs 18 479")
    enter = wait(lambda: line("pointer-enter", tag), "real pointer edge enter")
    edge_seen = wait(visible_at, "edge reveals real native bar")
    assert line("keyboard-enter", tag) is None, "edge dwell stole keyboard"
    pointer("click left")
    click = wait(lambda: line("pointer-start", tag), "first START click")
    second = timeline(tag, click, "START gets real keyboard focus")
    # Report is now the most recent result. Find Writer again, then click its
    # actual rendered result; the second action must use the changed selection.
    wait(lambda: result_frame() == report_frame, "START shows initial recent Report")
    tag = len(log())
    key_request = time.monotonic_ns()
    type_key("w")
    accepted, glyph_seen = wait(lambda: observed_change(report_frame, tag, 'W'), "START search renders Writer")
    assert result_frame() == writer
    samples.append(dict(kind="START", edge_enter_ns=timestamp(enter), bar_seen_ns=edge_seen,
                        click_ns=timestamp(click), search_focus_ns=timestamp(second),
                        first_key_request_ns=key_request, first_key_accepted_ns=accepted, result_seen_ns=glyph_seen))
    pointer("abs 360 461")
    pointer("click left")
    wait(lambda: launches() == ["report:verified argument", "writer:verified argument"],
         "external desktop Exec from first result click")
    pointer("abs 18 380")
    wait(lambda: color(BACKGROUND), "return to hidden after pointer launch")
    if with_tray:
        # Keep the pointer identically at the edge for baseline and restore,
        # away from the RGB crop. The actual click necessarily overlaps it.
        pointer("abs 624 479")
        wait(lambda: color(ORIGINAL_TRAY, TRAY_BOUNDS), "actual original SNI pixmap RGB before the click")
        original_pixels = image(TRAY_BOUNDS).tobytes()
        pointer("abs 18 380")
        wait(lambda: color(BACKGROUND) and color(BACKGROUND, TRAY_BOUNDS), "original SNI hidden again")
        tag = len(log())
        tray_call("BenchSetIcon", "boolean:true")
        hidden_changed = wait(lambda: line("tray-snapshot revision=2 visible=false", tag),
                              "hidden real SNI NewIcon updates retained state")
        assert color(BACKGROUND, TRAY_BOUNDS), "hidden pixels changed after real NewIcon"
        assert not line("commit", tag), "NewIcon triggered a hidden redraw"
        pointer("abs 624 479")
        tray_enter = wait(lambda: line("pointer-enter", tag), "tray edge reaches existing native layer")
        wait(lambda: color(CHANGED_TRAY, TRAY_BOUNDS), "actual changed SNI pixmap RGB in first visible frame")
        pointer("abs 624 460")
        pointer("click left")
        tray_click = wait(lambda: line("tray-activate request_id=1 ", tag), "first real left tray click")
        assert int(re.search(r" serial=(\d+)", tray_click)[1]) > 0
        terminal = wait(lambda: line("tray-terminal request_id=1 root=None ", tag),
                        "matching terminal D-Bus Activate response")
        assert "uint32 1" in tray_call("BenchActivations"), "fixture did not receive exactly one Activate"
        pointer("abs 624 479")
        tray_call("BenchSetIcon", "boolean:false")
        visible_changed = wait(lambda: line("tray-snapshot revision=3 visible=true", tag),
                               "visible real SNI NewIcon triggers native redraw")
        wait(lambda: image(TRAY_BOUNDS).tobytes() == original_pixels,
             "exact original SNI RGB patch restored under matching pointer state")
        diagnostics["sni"] = dict(hidden_new_icon=hidden_changed, reveal=tray_enter, click=tray_click,
                                  terminal=terminal, visible_new_icon=visible_changed, fixture_activations=1,
                                  rendered_rgb=[CHANGED_TRAY, ORIGINAL_TRAY], same_rgb_patch=True,
                                  matched_patch_rgb_bytes=len(original_pixels))
        pointer("abs 18 380")
        wait(lambda: color(BACKGROUND) and color(BACKGROUND, TRAY_BOUNDS), "bar actually hidden after tray use")
    idle_tag = len(log())
    idle0 = idle_effort(bar.pid)
    time.sleep(4)
    idle1 = idle_effort(bar.pid)
    assert not line("commit", idle_tag), "spurious Wayland commits during four-second settled hidden idle"
    diagnostics["hidden_idle"] = dict(begin=idle0, end=idle1, ticks_per_second=os.sysconf("SC_CLK_TCK"),
                                      wayland_commits=0, tree_processes=1, after_tray=with_tray)
    diagnostics["hidden_kib_4s_after_launches"] = metrics(bar.pid)
    if tray_fixture and not with_tray:
        assert not line("tray-snapshot"), "catalog-only control unexpectedly used SNI"
        assert "uint32 0" in tray_call("BenchActivations")
    for i in range(repeats):
        tag = len(log())
        if i % 2:
            pointer("abs 18 479")
            enter = wait(lambda: line("pointer-enter", tag), "repeat edge enter")
            visible = wait(visible_at, "repeat edge pixels")
            assert line("keyboard-enter", tag) is None
            pointer("click left")
            click = wait(lambda: line("pointer-start", tag), "repeat START click")
            sample = dict(kind="START", edge_enter_ns=timestamp(enter),
                          bar_seen_ns=visible, click_ns=timestamp(click))
            trigger = click
        else:
            requested = time.monotonic_ns()
            type_key("-k", "F10")
            intent = wait(lambda: line("hotkey-intent", tag), "repeat F10")
            sample = dict(kind="F10", request_ns=requested, intent_ns=timestamp(intent),
                          bar_seen_ns=wait(visible_at, "repeat F10 pixels"))
            trigger = intent
        focused = timeline(tag, trigger, "repeat actual focus")
        wait(lambda: result_frame() == writer, "repeat initial recent Writer")
        tag = len(log())
        key_request = time.monotonic_ns()
        type_key("r")
        accepted, glyph_seen = wait(lambda: observed_change(writer, tag, 'R'), "repeat actual result pixels")
        assert result_frame() == report_frame
        sample.update(search_focus_ns=timestamp(focused), first_key_request_ns=key_request,
                      first_key_accepted_ns=accepted,
                      result_seen_ns=glyph_seen)
        samples.append(sample)
        type_key("-k", "Escape")
        pointer("abs 18 380")
        wait(lambda: color(BACKGROUND), "repeat Escape and hidden")
    for _ in range(3 if early_f10 else 0):
        tag = len(log())
        request = time.monotonic_ns()
        # One virtual keyboard and a prescribed delay. In particular do not
        # wait for wl_keyboard.enter before submitting the first character.
        type_key("-k", "F10", "-s", "33", "r")
        intent = wait(lambda: line("hotkey-intent", tag), "early F10 binder")
        focused = timeline(tag, intent, "early F10 actual focus")
        seen = wait(visible_at, "early F10 pixels")
        accepted = None
        observed = None
        deadline = time.monotonic() + 0.5
        while time.monotonic() < deadline:
            key = accepted_letter("R", tag, not_before=timestamp(intent))
            if key:
                accepted = timestamp(key)
                if result_frame() == report_frame:
                    observed = time.monotonic_ns()
                    break
            time.sleep(0.005)
        diagnostics.setdefault("early_f10", []).append(dict(request_ns=request, intent_ns=timestamp(intent),
            key_delay_requested_ms=33, bar_seen_ns=seen, search_focus_ns=timestamp(focused),
            accepted_key_ns=accepted, result_seen_ns=observed, miss=observed is None))
        type_key("-k", "Escape")
        wait(lambda: color(BACKGROUND), "early F10 Escape returns hidden")
    commits = [s for s in log().splitlines() if s.startswith("commit")]
    assert len({line.split("surface=")[1] for line in commits}) == 1
    diagnostics["output"]["integer_client_buffer_scales"] = sorted({
        int(re.search(r" scale=(\d+)", line)[1]) for line in commits})
    diagnostics.update(launches=launches(), single_surface=True, compositor="Sway/pixman",
                       f10=f10, f10_first_keyboard_enter=first, pointer_enter=enter,
                       start_click=click, start_first_keyboard_enter=second)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tools", type=pathlib.Path, required=True)
    parser.add_argument("--binaries", type=pathlib.Path, required=True)
    parser.add_argument("--report", type=pathlib.Path, required=True)
    parser.add_argument("--output-percent", type=int, choices=(100, 125), default=100)
    parser.add_argument("--repeat", type=int, choices=range(21), default=0,
                        help="additional alternated F10/START input probes, not extra launches")
    parser.add_argument("--early-f10", action="store_true", help="separate unpaced 33 ms first-key probe")
    parser.add_argument("--catalog-tray-fixture", type=pathlib.Path,
                        help="absolute compiled shared gridlines_tray binary; enables the private combined trial")
    parser.add_argument("--without-tray", action="store_true",
                        help="matched control: start identical private bus and fixture, but do not start tray in the client")
    args = parser.parse_args()
    if args.without_tray and not args.catalog_tray_fixture:
        parser.error("--without-tray requires --catalog-tray-fixture for a matched environment")
    diagnostics = {}
    try:
        # Keep socket paths short even in a deeply nested runner checkout.
        with tempfile.TemporaryDirectory(prefix="rshell-shm-lab-", dir="/tmp") as tmp, ExitStack() as stack:
            try:
                run(args.tools.resolve(), args.binaries.resolve(), pathlib.Path(tmp), stack, diagnostics,
                    args.output_percent, args.repeat, args.early_f10,
                    args.catalog_tray_fixture.resolve() if args.catalog_tray_fixture else None, args.without_tray)
            except Exception:
                if grab := diagnostics.get("_capture_failure"):
                    try:
                        grab(args.report.with_suffix(".failure.png"))
                    except (OSError, subprocess.SubprocessError) as err:
                        diagnostics["failure_capture_error"] = str(err)
                        if getattr(err, "stderr", None):
                            diagnostics["failure_capture_stderr"] = err.stderr.decode(errors="replace")
                raise
    except Exception as exc:
        diagnostics["failure"] = str(exc)
        raise
    finally:
        diagnostics.pop("_capture_failure", None)
        args.report.write_text(json.dumps(diagnostics, indent=2) + "\n")


if __name__ == "__main__":
    main()
