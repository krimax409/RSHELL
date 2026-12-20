#!/usr/bin/env python3
"""Verify the installed CLI on the existing authenticated hosted UI lab."""
import argparse
import os
import socket
import struct
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from bench_classic_parity import (BASE_REGIONS, bench, commit_png, native_lab_env,
                                  observed, paper, rectangle)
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


def rollback_smoke(native_cli, gpui_cli, output):
    stages = (("native-before", native_cli, ("--classic-lab",)),
              ("gpui-rollback", gpui_cli, ()),
              ("native-restored", native_cli, ("--classic-lab",)))
    results = []
    with open_lab(native_cli, pointer=None, keyboard=None, fixture="bar-worst",
                  artifacts=output, defer_daemon=True,
                  bar={"autohide": True, "seconds": False}, menu={"scale": 1.0}) as lab:
        lab.env.update(native_lab_env(lab))
        badge = rectangle(BASE_REGIONS["menu-badge"])
        for stage, cli, opt in stages:
            if os.path.lexists(lab.ipc):
                raise RuntimeError("previous daemon did not release its IPC path")
            proc = lab.spawn(stage, cli, "daemon", *opt)
            lab.wait(f"{stage} IPC listener", lambda: socket_owned_by(lab.ipc, proc.pid))
            observed(lab, badge, lambda pixels: not paper(pixels))
            lab.run(cli, "show", *opt)
            frame = commit_png(lab, stage + "-visible", observed(lab, badge, paper))
            lab.run(cli, "quit", *opt)
            if proc.wait(timeout=6) != 0 or os.path.lexists(lab.ipc):
                raise RuntimeError(f"{stage} quit failed to exit cleanly and release its socket")
            del lab.services[stage]
            results.append({"stage": stage, "pid": proc.pid, "ipc": lab.ipc.name,
                            "frame": frame, "clean_exit": True})
    bench.write_json(output / "result.json", {"modes": results, "pass": True})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--rollback-gpui", type=Path, metavar="START-MENU")
    args = parser.parse_args()
    # Do NOT resolve the symlink: its basename selects the installed command API.
    cli = args.cli.absolute()
    if cli.name != "start-menu":
        parser.error("--cli must use the installed start-menu entry point")
    bench.hosted_only()
    args.out.mkdir(parents=True, exist_ok=True)
    if args.rollback_gpui:
        gpui_cli = args.rollback_gpui.absolute()
        if gpui_cli.name != "start-menu" or gpui_cli.samefile(cli):
            parser.error("--rollback-gpui must refer to a distinct installed start-menu")
        rollback_smoke(cli, gpui_cli, args.out)
        return
    for mode, launch in (("normal", ("daemon",)),
                         ("cold", ("show",)),
                         ("launcher-only", ("daemon", "--no-bar"))):
        with open_lab(cli, pointer=None, keyboard=None, fixture="bar-worst",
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
            lab.run(cli, "reload", "--classic-lab")
            lab.run(cli, "hide", "--classic-lab")
            commit_png(lab, "launcher-hidden", observed(lab, badge, lambda pixels: not paper(pixels)))
            lab.run(cli, "toggle", "--classic-lab")
            commit_png(lab, "launcher-toggled", observed(lab, badge, paper))
    bench.write_json(args.out / "result.json", {"modes": ["normal", "cold", "launcher-only"],
                                                "pass": True})


if __name__ == "__main__":
    main()
