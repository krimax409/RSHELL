"""Diagnostic-only Hyprland backend receipts; restricted output, no new mode."""
from pathlib import Path
import os
import re
import socket
import stat
import struct
import subprocess

REQUIRED=("wl_compositor","wl_seat","wl_shm","xdg_wm_base","zwp_linux_dmabuf_v1")
ERRORS={
    "parent-connect":r"wl_display_connect failed",
    "required-global-missing":r"Wayland backend cannot start: Missing protocols",
    "dmabuf-init":r"Wayland backend cannot start: zwp_linux_dmabuf_v1 init failed",
    "dmabuf-node":r"drmGetDeviceFromDevId failed|zwp_linux_dmabuf_v1: no node name",
    "allocator":r"no allocator available|Failed to create an allocator",
    "aq-start":r"m_pAqBackend couldn't start|CBackend::create\(\) failed",
    "nested-bind":r"All candidates failed, trying wl_display_add_socket_auto|m_szWLDisplaySocket was null",
    "egl":r"eglInitialize failed|EGL_NOT_INITIALIZED|failed to initialize EGL|eglGetPlatformDisplay failed",
}
EXENAMES={"Hyprland",".Hyprland-wrapped","Hyprland-wrapped"}


def classify_logs(raw):
    return [label for label,pat in ERRORS.items() if re.search(pat,raw,re.I)]


def parent_capabilities(env):
    node_counts={"nodes":0,"opened_rw":0}
    for path in Path("/dev/dri").glob("*"):
        if not re.fullmatch(r"(card|renderD)\d+",path.name):
            continue
        node_counts["nodes"]+=1
        try:
            fd=os.open(path,os.O_RDWR|os.O_CLOEXEC)
        except OSError:
            continue
        else:
            node_counts["opened_rw"]+=1
            os.close(fd)
    try:
        version=subprocess.run(["wayland-info"],env=env,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,
                               text=True,check=False,timeout=5)
        names=set(re.findall(r"^\s*interface:\s*'([^']+)'",version.stdout,re.M))
        globals_seen={name:name in names for name in REQUIRED} if version.returncode==0 else None
    except (OSError,subprocess.TimeoutExpired):
        globals_seen=None
    return {"outer_globals":globals_seen,"drm":node_counts}


def socket_state(path,pid):
    try:
        m=path.lstat()
        if not stat.S_ISSOCK(m.st_mode):
            return "not-socket"
        if m.st_uid!=os.getuid():
            return "other-owner"
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(.3)
            s.connect(os.fspath(path))
            u_pid,u_uid,_=struct.unpack("3i",s.getsockopt(socket.SOL_SOCKET,socket.SO_PEERCRED,12))
        if u_uid!=os.getuid():
            return "other-peer-uid"
        if u_pid!=pid:
            return "same-uid-different-pid"
        exe=Path(os.readlink(f"/proc/{u_pid}/exe"))
        if exe.name not in EXENAMES or not exe.is_relative_to("/nix/store"):
            return "correct-pid-unexpected-executable"
        return "authenticated"
    except OSError:
        return "connect-or-stat-failed"


def startup_receipt(lab,runtime,outer_name,fake_signature,proc,outer):
    raw_inputs=[lab.directory/"hyprland.log"]
    ipc=[]
    excluded_fake=0
    for where in (runtime/"hypr").glob("*"):
        if where.name==fake_signature:
            excluded_fake+=1
            continue
        if where.is_dir() and where.stat().st_uid==os.getuid():
            ipc.append(socket_state(where/".socket.sock",proc.pid))
            raw_inputs.append(where/"hyprland.log")
    nested=[socket_state(p,proc.pid) for p in runtime.glob("wayland-*")
            if p.name!=outer_name and re.fullmatch(r"wayland-\d+",p.name)]
    raw=""
    for path in raw_inputs:
        try:
            with path.open("rb") as f:
                f.seek(-min(path.stat().st_size,262144),os.SEEK_END)
                raw+=f.read().decode(errors="replace")
        except OSError:
            pass
    return {**outer,"process_exit_code_or_signal":proc.poll(),
            "private_nested_socket_statuses":sorted(nested),"private_hypr_ipc_statuses":sorted(ipc),
            "excluded_fixture_count":excluded_fake,"markers":classify_logs(raw)}
