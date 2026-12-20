#!/usr/bin/env python3
"""Verify the installed CLI on the existing authenticated hosted UI lab."""
import argparse
import os
import socket
import struct
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import bench_input
from bench_classic_parity import (
    BASE_REGIONS, SEARCH_FRAME, bench, calibration, commit_png, green,
    native_lab_env, observed, paper, rectangle,
)
from ui_lab import is_socket, open_lab


def socket_owned_by(path, pid):
    if not is_socket(path):
        return False
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(1)
        try:
            conn.connect(str(path))
        except (FileNotFoundError, ConnectionRefusedError):
            return False
        peer, uid, _ = struct.unpack(
            "3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if (peer, uid) != (pid, os.geteuid()):
            raise RuntimeError(f"unexpected daemon socket credentials: pid={peer}, uid={uid}")
    return True


def native_first_input(lab, trace, label, y=0):
    """Same focus/first-glyph/result contract as packaged_entry_smoke."""
    field_badge = rectangle(BASE_REGIONS["menu-badge"], y=y)
    result = rectangle(BASE_REGIONS["result"], y=y)
    observed(lab, field_badge, paper)
    lab.wait("native packaged menu owns keyboard focus",
             lambda: "classic-keyboard-focus generation=" in trace.read_text())
    offset = len(trace.read_text())
    bench_input.key(lab, text="t")
    lab.wait("native packaged menu rendered the first character",
             lambda: SEARCH_FRAME.findall(trace.read_text()[offset:])[-1:] == [("false", "true")])
    bench_input.key(lab, text="elegram")
    commit_png(lab, label+"-first-input", observed(lab, result, green))


def gpui_first_input(lab, cli, label, progress):
    # GPUI does not emit the Native trace. Calibrate per-renderer using the
    # established visual predicate, then check a new menu on its first key.
    badge = rectangle(BASE_REGIONS["menu-badge"])
    field = rectangle(BASE_REGIONS["field"])
    results = rectangle(BASE_REGIONS["result"])
    progress("gpui-calibration")
    first, full = calibration(lab, field)
    progress("hide-for-fresh-menu")
    lab.run(cli, "hide")
    observed(lab, badge, lambda pixels: not paper(pixels))
    lab.run(cli, "show")
    observed(lab, badge, paper)
    progress("gpui-first-glyph")
    bench_input.key(lab, text="t")
    observed(lab, field, first, timeout=1.5)
    progress("gpui-full-query")
    bench_input.key(lab, text="elegram")
    observed(lab, field, full, timeout=1.5)
    commit_png(lab, label+"-first-input", observed(lab, results, green))


def executable_vkeyboard(path):
    try:
        candidate = Path(path).resolve(strict=True)
    except (OSError, RuntimeError, TypeError) as exc:
        raise argparse.ArgumentTypeError("pass the executable vkeyboard fixture built from reviewed source") from exc
    if candidate.name != "vkeyboard" or not candidate.is_file() or not os.access(candidate, os.X_OK):
        raise argparse.ArgumentTypeError("pass the executable vkeyboard fixture built from reviewed source")
    return candidate


def rollback_smoke(native_cli, gpui_cli, output, keyboard):
    keyboard = executable_vkeyboard(keyboard)
    stages = (("native-before", native_cli, ("--classic-lab",)),
              ("gpui-rollback", gpui_cli, ()),
              ("native-restored", native_cli, ("--classic-lab",)))
    results = []
    report = {"modes": results, "pass": False}
    def progress(stage, phase):
        report.update(active_stage=stage, phase=phase)
        bench.write_json(output / "result.json", report)

    progress("fixture", "lab")
    with open_lab(native_cli, pointer=None, keyboard=keyboard, fixture="bar-worst",
                  artifacts=output, defer_daemon=True,
                  bar={"autohide": True, "seconds": False}, menu={"scale": 1.0}) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
        icd = lab.env.get("VK_DRIVER_FILES")
        fonts = lab.env.get("FONTCONFIG_FILE")
        report["software_lab_config"] = {
            "lavapipe_icd_present": bool(icd and Path(icd).name.startswith("lvp_icd") and Path(icd).is_file()),
            "fontconfig_present": bool(fonts and Path(fonts).is_file()),
        }
        badge = rectangle(BASE_REGIONS["menu-badge"])
        for stage, cli, opt in stages:
            progress(stage, "lease")
            if os.path.lexists(lab.ipc):
                raise RuntimeError("previous daemon did not release its IPC path")
            progress(stage, "listen")
            proc = lab.spawn(stage, cli, "daemon", *opt)
            lab.wait(f"{stage} IPC listener", lambda: socket_owned_by(lab.ipc, proc.pid))
            progress(stage, "menu-visible")
            observed(lab, badge, lambda pixels: not paper(pixels))
            lab.run(cli, "show", *opt)
            frame = commit_png(lab, stage + "-visible", observed(lab, badge, paper))
            if opt:
                progress(stage, "native-first-input")
                native_first_input(lab, lab.directory / (stage+".log"), stage)
            else:
                gpui_first_input(lab, cli, stage, lambda phase: progress(stage, phase))
            progress(stage, "quit")
            lab.run(cli, "quit", *opt)
            if proc.wait(timeout=6) != 0 or os.path.lexists(lab.ipc):
                raise RuntimeError(f"{stage} quit failed to exit cleanly and release its socket")
            del lab.services[stage]
            results.append({"stage": stage, "pid": proc.pid, "ipc": lab.ipc.name,
                            "frame": frame, "first_input": True, "clean_exit": True})
            progress(stage, "completed")
    report["pass"] = True
    progress("fixture", "completed")


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--keyboard", type=executable_vkeyboard, required=True, metavar="VKEYBOARD")
    parser.add_argument("--rollback-gpui", type=Path, metavar="START-MENU")
    args = parser.parse_args(argv)
    # Do NOT resolve the symlink: its basename selects the installed command API.
    cli = args.cli.absolute()
    if cli.name != "start-menu":
        parser.error("--cli must use the installed start-menu entry point")
    args.cli = cli
    return args


def main():
    args = parse_args()
    cli = args.cli
    bench.hosted_only()
    args.out.mkdir(parents=True, exist_ok=True)
    if args.rollback_gpui:
        gpui_cli = args.rollback_gpui.absolute()
        if gpui_cli.name != "start-menu" or gpui_cli.samefile(cli):
            raise SystemExit("--rollback-gpui must refer to a distinct installed start-menu")
        rollback_smoke(cli, gpui_cli, args.out, args.keyboard)
        return
    for mode, launch in (("normal", ("daemon",)),
                         ("cold", ("show",)),
                         ("launcher-only", ("daemon", "--no-bar"))):
        with open_lab(cli, pointer=None, keyboard=args.keyboard, fixture="bar-worst",
                      artifacts=args.out / mode, defer_daemon=True,
                      bar={"autohide": False, "seconds": False}) as lab:
            lab.env.update(native_lab_env(lab))
            lab.env["RSHELL_CLASSIC_LAB_TRACE"] = "1"
            lab.shutdown_argv = (cli, "quit", "--classic-lab")
            lab.spawn("daemon", cli, *launch, "--classic-lab")
            lab.wait("installed CLI socket", lambda: is_socket(lab.ipc))
            if mode != "cold":
                lab.run(cli, "show", "--classic-lab")
            badge = rectangle(BASE_REGIONS["menu-badge"],
                              y=40 if mode == "launcher-only" else 0)
            commit_png(lab, "launcher-visible", observed(lab, badge, paper))
            native_first_input(lab, lab.directory/"daemon.log", mode, y=40 if mode == "launcher-only" else 0)
            lab.run(cli, "reload", "--classic-lab")
            lab.run(cli, "hide", "--classic-lab")
            commit_png(lab, "launcher-hidden", observed(lab, badge, lambda pixels: not paper(pixels)))
            lab.run(cli, "toggle", "--classic-lab")
            commit_png(lab, "launcher-toggled", observed(lab, badge, paper))
    bench.write_json(args.out / "result.json", {"modes": ["normal", "cold", "launcher-only"],
                                                "first_input": {"normal": True, "cold": True, "launcher-only": True},
                                                "pass": True})


if __name__ == "__main__":
    main()
