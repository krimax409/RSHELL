"""Optional actual RSHELL layer blur after verified nested-compositor control."""
from pathlib import Path
import hashlib
import json
import os
import socket
import struct
import subprocess

from gridlines import decode_png
from ui_lab import is_socket

RULE='hl.layer_rule({ match = { namespace = "^rshell-start-menu$" }, blur = true, ignore_alpha = 0.5 })'


def namespace(data,name):
    if isinstance(data,dict):
        return data.get("namespace")==name or any(namespace(v,name) for v in data.values())
    if isinstance(data,list):
        return any(namespace(v,name) for v in data)
    return False


def lab_client_env(lab,fixture_signature,compositor_pid):
    env=dict(lab.env)
    runtime=Path(env["XDG_RUNTIME_DIR"])
    env["HYPRLAND_INSTANCE_SIGNATURE"]=fixture_signature
    env["RSHELL_CLASSIC_LAB_TRACE"]="1"
    env["RSHELL_CLASSIC_LAB_CENTER"]="1" # enable the START hitbox trace only
    for role,service,paths in (
        ("COMPOSITOR","hyprland",[runtime/env["WAYLAND_DISPLAY"]]),
        ("DBUS","dbus",[runtime/"bus"]),
        ("HYPR","hypr",[runtime/"hypr"/fixture_signature/leaf for leaf in (".socket.sock",".socket2.sock")]),
    ):
        intended=compositor_pid if role=="COMPOSITOR" else lab.services[service].pid
        for path in paths:
            with socket.socket(socket.AF_UNIX) as s:
                s.settimeout(2)
                s.connect(os.fspath(path))
                pid,uid,_=struct.unpack("3i",s.getsockopt(socket.SOL_SOCKET,socket.SO_PEERCRED,12))
            if (pid,uid)!=(intended,os.getuid()):
                raise RuntimeError("private app fixture peer mismatch")
        env[f"RSHELL_CLASSIC_LAB_{role}_PID"]=str(intended)
    return env


def pixels(path):
    return decode_png(path.read_bytes())


def luma(pixel):
    return sum(pixel[:3])/3


def bands(rows,x,y,w,h):
    return [(luma(a)-luma(b)) for row in rows[y:y+h] for a,b in
            zip(row[x:x+w-1],row[x+1:x+w])]


def select_patch(base,off,other=None):
    """Choose one stripe-bearing translucent surface patch from BLUR-OFF only.
    All candidates use the same fixed grid and assigned ROI is never selected on ON.
    """
    h,w=len(base),len(base[0])
    if len(off)!=h or len(off[0])!=w:
        raise RuntimeError("menu screenshot dimension changed")
    for frac_y in (.73,.68,.63,.58,.53,.48,.43,.38):
        y=round(h*frac_y)
        for frac_x in (.33,.41,.49,.57,.65,.25,.73):
            x=round(w*frac_x)
            a,b=bands(base,x,y,40,12),bands(off,x,y,40,12)
            energy=sum(v*v for v in a)
            if energy==0:
                continue
            ratio=sum(u*v for u,v in zip(a,b))/energy
            residual=(sum((v-ratio*u)**2 for u,v in zip(a,b))/energy)**.5
            if not (.19<=ratio<=.42 and residual<=.08):
                continue
            if other is not None:
                c=bands(other,x,y,40,12)
                other_ratio=sum(u*v for u,v in zip(a,c))/energy
                other_res=(sum((v-other_ratio*u)**2 for u,v in zip(a,c))/energy)**.5
                if not (.19<=other_ratio<=.42 and other_res<=.08):
                    continue
            return x,y,40,12
    raise RuntimeError("no stripe-bearing translucent panel patch")


def outside_same(base,shot):
    h,w=len(base),len(base[0])
    if len(shot)!=h or len(shot[0])!=w:
        return False
    return all(base[y][x][:3]==shot[y][x][:3] for y in range(h//20,h//8)
               for x in (*range(w//40,w//11),*range(w-w//11,w-w//40)))


def analyze(base,off,on):
    patch=select_patch(base,off)
    if not outside_same(base,off) or not outside_same(base,on):
        raise RuntimeError("pixels outside launcher changed")
    a,b,c=(bands(rows,*patch) for rows in (base,off,on))
    mean=lambda seq: sum(map(abs,seq))/len(seq)
    return {"roi_physical":list(patch),"base_adjacent_luma":round(mean(a),4),
            "off_adjacent_luma":round(mean(b),4),"on_adjacent_luma":round(mean(c),4),
            "on_off_ratio":round(mean(c)/mean(b),4),"outside_exact_rgb":True}


def run(lab, args, request, config, output, mark):
    env=lab_client_env(lab,args.fixture_signature,args.compositor_pid)
    cfg=Path(env["XDG_CONFIG_HOME"])/"rshell"/"start-menu.json"
    cfg.parent.mkdir(parents=True,exist_ok=True)
    cfg.write_text(json.dumps({"opacity":.70,"scale":1.0,"user_name":"Fixture"}))
    original=config.read_text()
    if original.count(RULE)!=1:
        raise RuntimeError("missing exact blur toggling rule")
    private=lab.directory
    ctl=args.hyprctl
    results={}
    for role,path in (("stock",args.stock),("candidate",args.candidate),("gpui",args.gpui)):
        if path is None:
            continue
        path=path.absolute()
        if path.name!="start-menu" or not path.is_file():
            raise RuntimeError("must pass installed start-menu alias")
        flag=() if role=="gpui" else ("--classic-lab",)
        def app(command,**kwargs):
            return subprocess.run([path,command,*flag],env=env,timeout=5,check=True,
                                  cwd=private,**kwargs)
        def shown():
            return namespace(json.loads(request("layers")),"rshell-start-menu")
        def shot(mode,reference=None):
            target=private/f"launcher-{role}-{mode}.png"
            lab.capture(target)
            rows=pixels(target)
            if reference is not None and not outside_same(reference,rows):
                return None
            return rows,target
        with path.open("rb") as binary:
            result={"elf_sha256":hashlib.file_digest(binary,"sha256").hexdigest()}
        results[role]=result
        process=None
        log=(private/f"launcher-{role}.log").open("wb")
        try:
            mark(f"launcher-{role}-daemon")
            process=subprocess.Popen([path,"daemon",*flag],env=env,cwd=private,
                                     stdout=log,stderr=subprocess.STDOUT)
            runtime=Path(env["XDG_RUNTIME_DIR"])
            endpoint=runtime/f"rshell-start-menu-{env['WAYLAND_DISPLAY']}.sock"
            def ready():
                if process.poll() is not None:
                    raise RuntimeError("installed launcher daemon quit")
                return is_socket(endpoint)
            lab.wait("native nested launcher IPC",ready,timeout=8)
            evidence={}
            for mode in ("off","on"):
                mark(f"launcher-{role}-{mode}-config")
                temporary=config.with_suffix(".tmp")
                temporary.write_text(original if mode=="on" else original.replace(RULE,""))
                temporary.replace(config)
                lab.run(ctl,"reload",capture_output=True,timeout=5)
                if request("configerrors").strip() not in ("","[]","{}"):
                    raise RuntimeError("reload rejected launcher blur config")
                lab.wait("launcher absent before opening",lambda:not shown())
                begin,_=shot(f"{mode}-base")
                mark(f"launcher-{role}-{mode}-show")
                app("show",capture_output=True)
                lab.wait("launcher namespace mapped",shown,timeout=6)
                mark(f"launcher-{role}-{mode}-screencopy")
                def visible():
                    captured=shot(mode,begin)
                    if captured is None:
                        return None
                    rows,target=captured
                    if mode=="off":
                        try: select_patch(begin,rows)
                        except RuntimeError: return None
                    else:
                        x,y,w,h=select_patch(evidence["off"][0],evidence["off"][1])
                        energy=lambda samples:sum(map(abs,samples))
                        a,b=bands(begin,x,y,w,h),bands(rows,x,y,w,h)
                        if energy(a)==0 or energy(b)>=.75*energy(a):
                            return None
                    return rows,target
                rows,target=lab.wait("content pixels on nested screencopy",visible,timeout=8)
                evidence[mode]=(begin,rows)
                (output/target.name).write_bytes(target.read_bytes())
                mark(f"launcher-{role}-{mode}-hide")
                app("hide",capture_output=True)
                lab.wait("launcher removed after real hide CLI",lambda:not shown(),timeout=6)
            off_base= evidence["off"][0]
            on_base= evidence["on"][0]
            x,y,w,h=select_patch(off_base,evidence["off"][1])
            if not outside_same(off_base,on_base) or any(
                a[x:x+w]!=b[x:x+w] for a,b in zip(off_base[y:y+h],on_base[y:y+h])):
                raise RuntimeError("scene changed between rule toggles")
            result.update(analyze(evidence["off"][0],evidence["off"][1],evidence["on"][1]))
            result["show_hide"]=True
            if role!="gpui":
                from launcher_input_probe import run as input_run
                try:
                    result["input"]=input_run(lab,args=args,request=request,config=config,
                        app_env=env,cli=path,process=process,log_path=private/f"launcher-{role}.log",
                        mark=mark)
                except (RuntimeError, ValueError, OSError, subprocess.SubprocessError) as exc:
                    result["input"]={"proven":False,"error_code":"timeout" if
                        str(exc).startswith("timed out") else "input-probe-failed"}
        except (RuntimeError, ValueError, OSError, subprocess.SubprocessError) as exc:
            result["show_hide"]=False
            result["error_code"]="timeout" if str(exc).startswith("timed out") else "app-probe-failed"
        finally:
            if process is not None and process.poll() is None:
                try:
                    app("quit",capture_output=True)
                    process.wait(timeout=4)
                except (OSError,subprocess.SubprocessError):
                    process.terminate()
                    process.wait(timeout=4)
            log.close()
    return results

def compare_background(output):
    """Match the same blank panel ROI, selected without looking at either blur-on image."""
    base=pixels(output/"base.png")
    c0=pixels(output/"launcher-candidate-off.png")
    g0=pixels(output/"launcher-gpui-off.png")
    x,y,w,h=select_patch(base,c0,g0)
    candidate=pixels(output/"launcher-candidate-on.png")
    gpui=pixels(output/"launcher-gpui-on.png")
    pair=[(a,b) for c,g in zip(candidate[y:y+h],gpui[y:y+h])
          for a,b in zip(c[x:x+w],g[x:x+w])]
    deltas=[abs(a-b) for c,g in pair for a,b in zip(c[:3],g[:3])]
    return {"roi_physical":[x,y,w,h],"pixels":len(pair),
            "different_rgb_pixels":sum(c[:3]!=g[:3] for c,g in pair),
            "max_channel_delta":max(deltas),"mean_channel_delta":round(sum(deltas)/len(deltas),5)}
