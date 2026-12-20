#!/usr/bin/env python3
"""Hosted-only nested Hyprland blur calibration, none of the user's session."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import socket
import struct
import subprocess
import zlib

from bench_github import hosted_only
from gridlines import decode_png
from ui_lab import open_lab,is_socket
from startup_diag import parent_capabilities,startup_receipt
from launcher_ab import run as launcher_run

PIN="11cbc6c577b84ffb1edf4df3fc5b6128c3ae6947"
D=Path(__file__).resolve().parent


def stripe_png(w=1152,h=800):
    def chunk(t,data):
        t=t.encode()
        return struct.pack(">I",len(data))+t+data+struct.pack(">I",zlib.crc32(t+data))
    row=b"\0"+b"".join(bytes([18 if (x//8)%2 else 238])*3 for x in range(w))
    return (b"\x89PNG\r\n\x1a\n"+chunk("IHDR",struct.pack(">IIBBBBB",w,h,8,2,0,0,0))+
            chunk("IDAT",zlib.compress(row*h))+chunk("IEND",b""))


def roi(rows, edges):
    h,w=len(rows),len(rows[0])
    x0,y0,x1,y1=edges
    patch=[row[int(w*x0):int(w*x1)] for row in rows[int(h*y0):int(h*y1)]]
    vals=[sum(p[:3])/3 for row in patch for p in row]
    changes=[abs(sum(a[:3])-sum(b[:3]))/3 for row in patch for a,b in zip(row,row[1:])]
    return {"span":round(max(vals)-min(vals),3),"adjacent_luma":round(sum(changes)/len(changes),3)}


def measure(paths):
    rows={k:decode_png(p.read_bytes()) for k,p in paths.items()}
    sizes={k:(len(v[0]),len(v)) for k,v in rows.items()}
    if len(set(sizes.values()))!=1 or min(sizes["base"])<400:
        raise RuntimeError("screencopy geometry mismatch")
    inner=(.44,.43,.56,.57)
    outer=(.02,.08,.08,.20)
    metrics={k:roi(v,inner) for k,v in rows.items()}
    exact_outside=lambda v:[r[int(len(r)*outer[0]):int(len(r)*outer[2])]
                            for r in v[int(len(v)*outer[1]):int(len(v)*outer[3])]]
    outside=[exact_outside(v) for v in rows.values()]
    base,off,on=[metrics[k]["adjacent_luma"] for k in ("base","off","on")]
    # These are calibration floors, not GPUI-vs-Native equality tolerances.
    # No blur claim without a real blur-off translucent layer and blur-on control.
    ok=base>=6 and off>=base*.17 and off<=base*.43 and on<=off*.60 and outside[0]==outside[1]==outside[2]
    return {"size_px":sizes["base"],"inside":metrics,"outside_exact_rgb":outside[0]==outside[1]==outside[2],
            "blur_control_proved":ok}


def run(args,scale,output,mark):
    mark("host-binaries")
    # Reuse the already guarded, private headless Sway and D-Bus fixture.
    hypr=shutil.which("Hyprland")
    ctl=shutil.which("hyprctl")
    if not hypr or not ctl:
        raise RuntimeError("missing pinned Hyprland binaries")
    mark("private-sway")
    with open_lab("/bin/false",size=(1200,800),fixture="bar-worst",pointer=args.pointer,
                  keyboard=args.keyboard,artifacts=output,defer_daemon=True,
                  bar={"autohide":True,"seconds":False,"live_preview":"never"}) as host:
        host_bg=host.directory/"hypr-stripes.png"
        host_bg.write_bytes(stripe_png(1200,800))
        config=host.directory/"hyprland.lua"
        lua=(D/"hyprland-blur.lua").read_text().replace("scale = 1",f"scale = {scale}")
        config.write_text(lua)
        runtime=Path(host.env["XDG_RUNTIME_DIR"])
        upstream=host.env["WAYLAND_DISPLAY"]
        fake_signature=host.env["HYPRLAND_INSTANCE_SIGNATURE"]
        env=host.env
        for key in ("SWAYSOCK","HYPRLAND_INSTANCE_SIGNATURE","DISPLAY"):
            env.pop(key,None)
        env.update(WAYLAND_DISPLAY=str(runtime/upstream),GALLIUM_DRIVER="llvmpipe",
                   LIBGL_ALWAYS_SOFTWARE="1",AQ_NO_MODIFIERS="1")
        mark("verify-lua")
        outer=parent_capabilities(dict(env,WAYLAND_DISPLAY=upstream))
        verify=subprocess.run([hypr,"--verify-config","--config",config],env=env,
                              capture_output=True,timeout=8)
        outer["lua_config_valid"]=verify.returncode==0
        (output/"startup.json").write_text(json.dumps(outer,indent=2)+"\n")
        if not outer["lua_config_valid"]:
            raise RuntimeError("pinned Hyprland did not validate the synthetic Lua config")
        mark("nested-hyprland-socket")
        proc=host.spawn("hyprland",hypr,"--config",config)
        expected=proc.pid
        def peer(path):
            if not is_socket(path):
                return None
            try:
                with socket.socket(socket.AF_UNIX) as s:
                    s.settimeout(.75)
                    s.connect(os.fspath(path))
                    pid,uid,_=struct.unpack("3i",s.getsockopt(socket.SOL_SOCKET,socket.SO_PEERCRED,12))
                if uid!=os.getuid():
                    return None
                exe=Path(os.readlink(f"/proc/{pid}/exe"))
                if not exe.is_relative_to("/nix/store") or exe.name not in (
                        "Hyprland",".Hyprland-wrapped","Hyprland-wrapped"):
                    return None
                # A packaged watchdog may fork the executable that owns the sockets.
                ancestor=pid
                while ancestor>1 and ancestor!=expected:
                    row=Path(f"/proc/{ancestor}/stat").read_text().rsplit(")",1)[1].split()
                    ancestor=int(row[1])
                return pid if ancestor==expected else None
            except (OSError,ValueError,IndexError):
                return None
        def nested_socket():
            hits=[(p.name,pid) for p in runtime.glob("wayland-*") if p.name!=upstream
                  and re.fullmatch(r"wayland-\d+",p.name) and (pid:=peer(p))]
            return hits[0] if len(hits)==1 else None
        try:
            env["WAYLAND_DISPLAY"], compositor_pid=host.wait("private Hyprland Wayland socket",nested_socket,timeout=12)
        finally:
            result=startup_receipt(host,runtime,upstream,fake_signature,proc,outer)
            (output/"startup.json").write_text(json.dumps(result,indent=2)+"\n")
        def instance():
            matches=[p.name for p in (runtime/"hypr").glob("*")
                     if p.name!=fake_signature and peer(p/".socket.sock")==compositor_pid]
            return matches[0] if len(matches)==1 else None
        mark("nested-hyprland-ipc")
        env["HYPRLAND_INSTANCE_SIGNATURE"]=host.wait("private Hyprland IPC",instance,timeout=8)
        def request(*parts): return host.run(ctl,"-j",*parts,capture_output=True,text=True).stdout
        mark("pinned-version")
        version=json.loads(request("version"))
        if version.get("commit")!=PIN:
            raise RuntimeError("configured Hyprland binary does not match pinned commit")
        mark("lua-config")
        errors=request("configerrors").strip()
        if errors not in ("","[]","{}"):
            raise RuntimeError("Hyprland rejected synthetic blur configuration")
        mark("scale")
        monitors=json.loads(request("monitors"))
        if len(monitors)!=1 or abs(monitors[0]["scale"]-scale)>.005:
            raise RuntimeError("requested nested output scale not active")
        mark("sharp-screencopy")
        host.spawn("stripes","swaybg","-i",host_bg,"-m","stretch")
        def shot(k):
            p=host.directory/(k+".png")
            host.capture(p)
            return p
        def stripeshown():
            p=shot("base")
            return p if roi(decode_png(p.read_bytes()),(.44,.43,.56,.57))["adjacent_luma"]>=6 else None
        stock=host.wait("sharp stripe fixture through nested screencopy",stripeshown,timeout=10)
        values={"base":stock}
        for mode in ("off","on"):
            tag=f"rshell-blur-control-{mode}"
            mark("control-"+mode+"-map")
            host.spawn("control",args.control.resolve(),tag)
            host.wait("control root surface mapped",lambda: tag in request("layers"),timeout=6)
            host.wait("control buffer committed",lambda:"control-committed" in
                      (host.directory/"control.log").read_text(),timeout=6)
            def capture_visible():
                p=shot(mode)
                v=roi(decode_png(p.read_bytes()),(.44,.43,.56,.57))
                return p if v["span"]<100 else None
            mark("control-"+mode+"-pixels")
            values[mode]=host.wait("captured composited control pixels",capture_visible,timeout=10)
            proc=host.services.pop("control")
            proc.terminate()
            proc.wait(timeout=4)
            host.wait("control layer removed",lambda:tag not in request("layers"))
        mark("roi")
        result=measure(values)
        for k,p in values.items(): shutil.copyfile(p,output/p.name)
        assessment={"scale":scale,"hyprland":PIN,"graphics":"nested Wayland; Mesa software requested",**result}
        (output/"preflight.json").write_text(json.dumps(assessment,indent=2)+"\n")
        if result["blur_control_proved"] and args.stock:
            args.hyprctl=ctl
            args.fixture_signature=fake_signature
            args.compositor_pid=compositor_pid
            launcher=launcher_run(host,args,request,config,output,mark)
            assessment["launcher"]=launcher
            assessment["launcher_complete"]=all(
                lane.get("show_hide",False) for lane in launcher.values())
            if assessment["launcher_complete"] and args.gpui:
                from launcher_ab import compare_background
                try:
                    assessment["common_background"]=compare_background(output)
                except (RuntimeError,ValueError,OSError):
                    assessment["common_background"]={"proven":False,"error_code":"no-common-background-roi"}
        return assessment


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("pointer","keyboard","control","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    for label in ("stock","candidate","gpui"):
        parser.add_argument("--"+label,type=Path)
    parser.add_argument("--scales",nargs="+",type=float,choices=(1.,1.25),default=[1.])
    args=parser.parse_args()
    hosted_only()
    if bool(args.stock)!=bool(args.candidate) or args.gpui and not args.stock:
        parser.error("launcher A/B requires both installed aliases; GPUI optional")
    args.out.mkdir(exist_ok=False,parents=True)
    failed=False
    for scale in args.scales:
        output=args.out/str(scale)
        output.mkdir()
        stage="bootstrap"
        def mark(current):
            nonlocal stage
            stage=current
            (output/"result.json").write_text(json.dumps({
                "scale":scale,"stage":stage,"blur_control_proved":False})+"\n")
        try:
            result=run(args,scale,output,mark)
        except Exception as exc:
            code=("timeout" if isinstance(exc, (TimeoutError, subprocess.TimeoutExpired))
                  or (isinstance(exc,RuntimeError) and str(exc).startswith("timed out waiting for "))
                  else "stage-failed")
            result={"scale":scale,"stage":stage,"blur_control_proved":False,"error_code":code}
            nested_log=output/"hyprland.log"
            if nested_log.is_file():
                log=nested_log.read_text(errors="replace").lower()
                result["diagnostic_markers"]=[part for part in (
                    "egl_not_initialized","egl_bad_alloc","failed to create egl","no drm node",
                    "no gpu","no backend","no render node","linux-dmabuf","no outputs",
                    "failed to initialize","failed to create compositor backend")
                    if part in log]
        (output/"result.json").write_text(json.dumps(result,indent=2)+"\n")
        failed |= not result["blur_control_proved"]
        if args.stock:
            lanes=result.get("launcher",{})
            failed |= (not result.get("launcher_complete",False)
                       or lanes.get("candidate",{}).get("on_off_ratio",1)>.65
                       or lanes.get("stock",{}).get("on_off_ratio",0)<.85
                       or bool(args.gpui) and result.get("common_background",{}).get("different_rgb_pixels",-1)!=0)
    return int(failed)

if __name__=="__main__":
    raise SystemExit(main())
