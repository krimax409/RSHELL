#!/usr/bin/env python3
"""Hosted-only native Center Audio/Media/Power smoke; never uses host services."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import time

import bench_github as bench
import bench_input
import bench_proc
from bench_classic_parity import (
    BASE_REGIONS, H, W, calibration, green, hotkey, native_lab_env,
    observed, paper, rectangle, wait_actual_start,
)
from ui_classic_center_smoke import fixtures, installed_cli
from ui_lab import is_socket, open_lab, pointer_command

COORD = r"(-?\d+(?:\.\d+)?)"


def assert_no_center_workers(pid):
    names = set()
    for entry in (Path("/proc") / str(pid) / "task").iterdir():
        try:
            names.add((entry / "comm").read_text().strip())
        except FileNotFoundError:
            pass  # a thread terminated after enumeration
    if not names:
        raise RuntimeError("could not enumerate private Native workers")
    known = {name[:15] for name in ("classic-center", "classic-mpris", "rshell-audio-page")}
    if names & known:
        raise RuntimeError("a Center worker survived while the Center was closed")


def verify_wrong_bus_peers(lab, cli, peer):
    bad = {**lab.env, "RSHELL_CLASSIC_LAB_DBUS_PID": str(lab.services["sway"].pid)}
    for argv, message in (((cli, "daemon", "--classic-lab"), b"Classic fixture socket owner mismatch"),
                          ((str(peer),), b"private bus peer mismatch")):
        proc = subprocess.run(argv, env=bad, capture_output=True, timeout=4)
        if proc.returncode == 0 or message not in proc.stderr:
            raise RuntimeError("the private Center endpoint did not reject a wrong D-Bus PID")


def test_launcher_after_center(lab, cli, log, move, click):
    badge, field, result = map(rectangle, (BASE_REGIONS["menu-badge"],
                                           BASE_REGIONS["field"], BASE_REGIONS["result"]))
    def key(name):
        bench_input.key(lab, keys=[name])

    def entered(offset):
        observed(lab, badge, paper)
        def focused_present():
            tail = log.read_text()[offset:]
            focused = set(re.findall(r"^classic-keyboard-focus generation=(\d+) ", tail, re.M))
            submitted = set(re.findall(r"^classic-menu generation=(\d+) frame-submitted ", tail, re.M))
            commits = set(re.findall(r"^classic-motion-frame .* surface=menu .* seq=(\d+) ", tail, re.M))
            delivered = set(re.findall(r"^classic-motion-present seq=(\d+) ", tail, re.M))
            return bool(focused & submitted and commits & delivered)
        lab.wait("authenticated ordinary menu frame presented and keyboard focused", focused_present)

    if not is_socket(lab.ipc):
        raise RuntimeError("installed launcher IPC disappeared after closing the Center")
    hotkey(lab, (cli, "toggle", "--classic-lab"))
    offset = len(log.read_text())
    lab.run(cli, "show", "--classic-lab")
    entered(offset)
    first, full = calibration(lab, field)
    key("Escape")
    observed(lab, badge, lambda pixels: not paper(pixels))

    def hidden_bar():
        states = re.findall(r"^classic-bar output=HEADLESS-1 visible=(true|false) ", log.read_text(), re.M)
        return bool(states and states[-1] == "false")

    checks = {}
    for entry in ("START", "F10", "CLI"):
        offset = len(log.read_text())
        if entry == "START":
            move(25, 20)
            lab.wait("settled hidden bar before real START", hidden_bar)
            offset = len(log.read_text())
            move(W//2, H-1)
            line = lab.wait("normal START hit target", lambda: re.search(
                rf"^classic-center-button start x={COORD} y={COORD} w={COORD} h={COORD}$",
                log.read_text()[offset:], re.M))
            x,y,w,h = map(float, line.groups())
            request = bench.monotonic()
            click((round(x+w/2), H-40+round(y+h/2)))
            wait_actual_start(log, request)
        elif entry == "F10":
            key("F10")
        else:
            lab.run(cli, "show", "--classic-lab")
        entered(offset)
        # One real first key after a presented keyboard-focused menu. No
        # readiness delay chosen from measurements and no early-race claim.
        bench_input.key(lab, text="t")
        observed(lab, field, first, timeout=1.5)
        bench_input.key(lab, text="elegram")
        observed(lab, field, full, timeout=1.5)
        observed(lab, result, green, timeout=1.5)
        checks[entry] = True
        key("Escape")
        key("Escape")
        observed(lab, badge, lambda pixels: not paper(pixels))
    return checks

def run(args, scale, output):
    samples = {}
    with bench.daemon_group() as (group, membership), open_lab(
                  args.cli, size=(W, H), fixture="bar-worst", pointer=args.pointer,
                  keyboard=args.keyboard, artifacts=output, defer_daemon=True,
                  output_scale=scale,
                  bar={"autohide": True, "seconds": False, "live_preview": "never"}) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_CENTER="1", RSHELL_CLASSIC_LAB_TRACE="1")
        lab.env.pop("RSHELL_NATIVE_CENTER", None)
        lab.env.pop("PULSE_SERVER", None)
        fixtures(lab.directory)
        cli = installed_cli(args.cli)
        log = lab.directory / "daemon.log"
        peer_log = lab.directory / "mpris-peer.log"
        verify_wrong_bus_peers(lab, cli, args.mpris_peer.resolve())
        lab.spawn("mpris-peer", args.mpris_peer.resolve())
        lab.wait("authenticated private MPRIS ready",
                 lambda: "classic-center-mpris ready" in peer_log.read_text())
        def mpris_property(name):
            return lab.run(
                "busctl", f"--address={lab.env['DBUS_SESSION_BUS_ADDRESS']}", "--timeout=2s",
                "get-property", "org.mpris.MediaPlayer2.rshell_fixture",
                "/org/mpris/MediaPlayer2", "org.mpris.MediaPlayer2.Player", name,
                capture_output=True, text=True,
            ).stdout
        if ('"Paused"' not in mpris_property("PlaybackStatus")
            or "Fixture Track" not in mpris_property("Metadata")
            or mpris_property("CanGoNext").strip() != "b true"
            or mpris_property("CanGoPrevious").strip() != "b false"):
            raise RuntimeError("verified private MPRIS peer returned unexpected data")
        lab.shutdown_argv = (cli, "quit", "--classic-lab")
        daemon, _, _ = bench.gated_launch(lab, group, membership,
                                          command=(cli,"daemon","--classic-lab"))
        lab.wait("native IPC", lambda: is_socket(lab.ipc))
        pointer = lab.directory / "pointer.pipe"

        def move(x, y):
            pointer_command(pointer, ("abs", str(x), str(y)))

        def click(point):
            move(*point)
            pointer_command(pointer, ("click", "left"))

        def enter():
            bench_input.key(lab, keys=["Return"])

        def receipt(pattern, start=0):
            return lab.wait(pattern, lambda: re.search(pattern, log.read_text()[start:], re.M))

        def presented_hit(tab, action, start=0, y_fraction=.5):
            pattern = re.compile(
                rf"^classic-center-hit id=(\d+) seq=(\d+) tab={tab} action={action} "
                rf"x={COORD} y={COORD} w={COORD} h={COORD}$", re.M)
            def match():
                text = log.read_text()
                presented = set(re.findall(r"^classic-motion-present seq=(\d+) ", text, re.M))
                hits = list(pattern.finditer(text[start:]))
                return next((hit for hit in reversed(hits) if hit[2] in presented), None)
            h = lab.wait(f"presented {tab}/{action}", match)
            placement = receipt(rf"^classic-center-placement id={h[1]} x={COORD} y={COORD} w={COORD} h={COORD}$")
            px, py, pw, ph = map(float, placement.groups())
            x, y, w, h = map(float, h.groups()[2:])
            cx, cy = x+w/2, y+h*y_fraction
            point = (round(px+cx), round(H-40+py+cy))
            if not (0 <= cx < pw and 0 <= cy < ph and 0 <= point[0] < W and 0 <= point[1] < H):
                raise RuntimeError(f"{tab}/{action} outside the compositor-placed popup: {point}")
            return point

        def idle(label, *, no_frames=True):
            i = len(log.read_text())
            a = bench_proc.sample(group, daemon.pid)
            time.sleep(2.2)
            b = bench_proc.sample(group, daemon.pid)
            m = bench.phase_metrics(a,b,[a,b])
            if any(m[k] is None for k in ("cpu_tree_cores","pss_kib_median_sampled","rss_kib_median_sampled")):
                raise RuntimeError(f"incomplete whole-tree sample during {label}")
            samples[label] = m
            events = "request|sample|frame" if no_frames else "request|sample"
            if re.search(rf"^classic-center-(?:{events}) ", log.read_text()[i:], re.M):
                raise RuntimeError(f"center had background work during {label}")

        def capture(name):
            lab.capture(lab.directory / (name + ".png"))

        idle("hidden before opening center")
        assert_no_center_workers(daemon.pid)
        move(W//2, H-1)
        panel = receipt(rf"^classic-center-button panel x={COORD} y={COORD} w={COORD} h={COORD}$")
        x, y, w, h = map(float, panel.groups())
        click((round(x+w/2), round(H-40+y+h/2)))

        click(presented_hit("System", "tab-audio"))
        volume = presented_hit("Audio", r"audio-playback-\d+-volume-29")
        capture("center-audio-before")
        click(volume)
        receipt(r"^classic-center-mock-audio set-sink-input-volume 21 29%$")
        click(presented_hit("Audio", r"audio-input-\d+-mute"))
        receipt(r"^classic-center-mock-audio set-source-mute fixture-mic 1$")
        presented_hit("Audio", r"audio-input-\d+-unmute")
        capture("center-audio-after")
        idle("visible audio", no_frames=False)

        mark = len(log.read_text())
        click(presented_hit("Audio", "tab-media"))
        nxt = presented_hit("Media", r"media-\d+-next", mark)
        capture("center-media")
        click(nxt)
        lab.wait("exactly one real MPRIS Next receipt", lambda: peer_log.read_text().count(
            "classic-center-mpris action=Next") == 1)
        if re.search(r"^classic-center-hit .*tab=Media action=media-\d+-previous ", log.read_text(), re.M):
            raise RuntimeError("disabled MPRIS Previous is clickable")
        idle("visible media", no_frames=False)

        mark = len(log.read_text())
        click(presented_hit("Media", "tab-power"))
        choose = presented_hit("Power", "power-choose-sleep", mark, y_fraction=.20)
        capture("center-power")
        # A genuine held confirmation key opens a prompt but does not endorse
        # it. The fixture never contacts logind or calls systemctl.
        bench_input.key(lab, keys=["Down"])
        mark = len(log.read_text())
        bench.require_ack(lab.directory / "keyboard.sock",
                          json.dumps({"hold": "Return", "hold_ms": 750}))
        presented_hit("Power", "power-confirm-sleep", mark)
        if "classic-center-mock-power action=" in log.read_text():
            raise RuntimeError("holding Enter dispatched a power action")
        # Escape cancels the question without closing the Power page.
        mark = len(log.read_text())
        bench_input.key(lab, keys=["Escape"])
        choose = presented_hit("Power", "power-choose-sleep", mark, y_fraction=.20)
        # Changing tabs also invalidates the question.
        mark = len(log.read_text())
        click(choose)
        presented_hit("Power", "power-confirm-sleep", mark)
        mark = len(log.read_text())
        click(presented_hit("Power", "tab-system"))
        presented_hit("System", "tab-power", mark)
        mark = len(log.read_text())
        click(presented_hit("System", "tab-power"))
        choose = presented_hit("Power", "power-choose-sleep", mark, y_fraction=.20)
        mark = len(log.read_text())
        click(choose)
        confirm = presented_hit("Power", "power-confirm-sleep", mark)
        capture("center-power-confirm")
        if confirm == choose:
            raise RuntimeError("first and second power taps share the same position")
        click(choose)
        if "classic-center-mock-power action=" in log.read_text():
            raise RuntimeError("stale tap selected the confirmation action")
        # Confirm view initially focuses Cancel. Enter must not run a power action.
        mark = len(log.read_text())
        enter()
        if "classic-center-mock-power action=" in log.read_text():
            raise RuntimeError("initial confirmation focus ran a power action")
        choose = presented_hit("Power", "power-choose-sleep", mark)
        mark = len(log.read_text())
        click(choose)
        confirm = presented_hit("Power", "power-confirm-sleep", mark)
        mark = len(log.read_text())
        click(confirm)
        receipt(r"^classic-center-mock-power action=Sleep$", mark)
        # One stale second click at confirm coordinates may not dispatch twice.
        click(confirm)
        idle("settled power tab", no_frames=False)
        if re.findall(r"^classic-center-mock-power action=(\w+)$", log.read_text(), re.M) != ["Sleep"]:
            raise RuntimeError("duplicate or unexpected power dispatch")
        mark = len(log.read_text())
        bench_input.key(lab, keys=["Escape"])
        receipt(r"^classic-center-close id=\d+$", mark)
        move(25, 20)
        time.sleep(.65)  # Existing 450 ms bar grace, not part of settled CPU.
        idle("closed center")
        assert_no_center_workers(daemon.pid)
        begin_menu = len(log.read_text())
        first_symbol = test_launcher_after_center(lab, cli, log, move, click)
        assert_no_center_workers(daemon.pid)
        if re.search(r"^classic-center-(?:request|frame|sample|gpu) ", log.read_text()[begin_menu:], re.M):
            raise RuntimeError("normal launcher entries reactivated the closed Center")
        if any(samples[k]["pss_kib_peak_sampled"] > 20*1024 for k in
               ("hidden before opening center", "closed center")):
            raise RuntimeError("center failed the 20 MiB hidden whole-tree budget")
        if peer_log.read_text().count("classic-center-mpris action=Next") != 1:
            raise RuntimeError("unexpected/repeated real MPRIS action")

    bench.write_json(output/"result.json", {
        "scale": scale, "private_mpris_next": 1, "disabled_previous": True,
        "mpris_paused_track": "Fixture Track",
        "audio_mock_playback": 29, "audio_mock_microphone_muted": True,
        "power_mock": ["Sleep"], "cancel_default": True, "stale_double_confirm_rejected": True,
        "no_hidden_sampling_or_center_frames": True, "no_closed_center_workers": True,
        "wrong_private_bus_pid_rejected": {"app": True, "mpris_fixture": True},
        "first_symbol_after_present_and_focus": first_symbol,
        "accounted_tree": "exclusive RSHELL cgroup, fixture players/helpers excluded",
        "cpu_pss_rss_by_phase": samples,
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("cli", "pointer", "keyboard", "mpris-peer", "out"):
        parser.add_argument("--"+name, type=Path, required=True)
    args = parser.parse_args()
    bench.hosted_only()
    failed = False
    for scale in (1., 1.25):
        output = args.out / str(scale)
        output.mkdir(parents=True, exist_ok=True)
        try:
            run(args, scale, output)
        except Exception as exc:
            failed = True
            bench.write_json(output/"failure.json", {"error": str(exc)})
            print(f"{scale}: {exc}", flush=True)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
