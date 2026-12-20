"""Optional actual nested Hyprland input lane; call while a native daemon is live."""
import json
import os
from pathlib import Path
import re
import shlex
import time

from bench_github import require_ack
from ui_lab import is_socket, pointer_command


def pss_tree(pid):
    relations={}
    for task in Path("/proc").iterdir():
        if not task.name.isdecimal():
            continue
        try:
            # comm can contain spaces and parentheses; PPID follows state.
            _,tail=(task/"stat").read_text().rsplit(")",1)
            ppid=int(tail.split()[1])
        except (FileNotFoundError,ProcessLookupError,PermissionError,ValueError,IndexError):
            continue
        relations.setdefault(ppid,[]).append(int(task.name))
    todo=[pid]
    seen=set()
    total=0
    while todo:
        n=todo.pop()
        if n in seen:
            continue
        seen.add(n)
        s=(Path("/proc")/str(n)/"smaps_rollup").read_text()
        match=re.search(r"^Pss:\s+(\d+) kB$",s,re.M)
        if not match:
            raise RuntimeError("missing process-tree PSS")
        total+=int(match[1])
        todo.extend(relations.get(n,()))
    return {"pss_kib":total,"processes":len(seen)}


def current_hitbox(data,output,height):
    shown={int(x) for x in re.findall(r"^classic-motion-present seq=(\d+) ",data,re.M)}
    discarded={int(x) for x in re.findall(r"^classic-motion-discard seq=(\d+)$",data,re.M)}
    sequence=None
    coords=None
    visible=False
    pattern=r"^classic-motion-frame t_ns=\d+ surface=bar output="+re.escape(output)+r" seq=(\d+) "
    for line in data.rpartition("\n")[0].splitlines():
        if m:=re.match(pattern,line):
            sequence=int(m[1])
            visible=False
            coords=None
        elif m:=re.fullmatch(r"classic-center-button start x=([\d.]+) y=([\d.]+) w=([\d.]+) h=([\d.]+)",line):
            x,y,w,h=map(float,m.groups())
            coords=(x+w/2,height-40+y+h/2) if w>0 and h>0 else None
        elif line.startswith(f"classic-bar output={output} visible="):
            visible=line.startswith(f"classic-bar output={output} visible=true ")
    return coords if visible and sequence in shown and sequence not in discarded else None


def menu_receipt(trace, generation, typed=False):
    """Join local frame seq and same-generation monotonic wp_presentation."""
    frames={}
    frame=query=None
    for line in trace.splitlines():
        if m:=re.match(r"^classic-motion-frame t_ns=\d+ surface=(\S+) output=\S+ seq=(\d+) ",line):
            frame=int(m[2]) if m[1]=="menu" else None
            query=None
        elif m:=re.match(r"^classic-search-frame query_empty=(true|false) caret=(true|false)$",line):
            query=m[1]=="false" and m[2]=="true"
        elif m:=re.match(r"^classic-menu generation=(\d+) frame-submitted t_ns=(\d+)$",line):
            if frame is not None and int(m[1])==generation:
                frames[frame]=(int(m[2]),query)
    ns={int(n) for g,n in re.findall(
        r"^classic-presentation surface=Menu\((\d+)\) clock=monotonic ns=(\d+) ",trace,re.M)
        if int(g)==generation}
    gone=set(map(int,re.findall(r"^classic-motion-discard seq=(\d+)$",trace,re.M)))
    times=[int(t) for s,t in re.findall(r"^classic-motion-present seq=(\d+) t_ns=(\d+)$",trace,re.M)
           if (seq:=int(s)) in frames and seq not in gone and int(t) in ns and frames[seq][0]<=int(t)
           and (not typed or frames[seq][1] is True)]
    return min(times) if times else None


def run(lab, *, args, request, config, app_env, cli, process, log_path, mark):
    """Return 2 request→present samples (not percentiles) and post-close PSS.
    The latest bar commit must itself be visible and genuinely presented.
    """
    monitor,=json.loads(request("monitors"))
    name=monitor["name"]
    width,height=(round(monitor[k]/monitor["scale"]) for k in ("width","height"))
    pp=lab.directory/"nested-pointer.pipe"
    ks=lab.directory/"nested-keyboard.sock"
    if pp.exists(): pp.unlink()
    if ks.exists(): ks.unlink()
    os.mkfifo(pp,0o600)
    ptr=lab.spawn("nested-pointer",args.pointer,pp,str(width),str(height))
    kbd=lab.spawn("nested-keyboard",args.keyboard,ks)
    original=config.read_text()
    script=lab.directory/"input-f10-private"
    flag_names=("WAYLAND_DISPLAY","HYPRLAND_INSTANCE_SIGNATURE",
                "RSHELL_CLASSIC_LAB_COMPOSITOR_PID","RSHELL_CLASSIC_LAB_DBUS_PID",
                "RSHELL_CLASSIC_LAB_HYPR_PID","RSHELL_CLASSIC_LAB_TRACE","RSHELL_LAB_DIR")
    launch=["env",*(f"{key}={app_env[key]}" for key in flag_names),str(cli),"toggle","--classic-lab"]
    script.write_text("#!/bin/sh\nexec "+shlex.join(launch)+"\n")
    script.chmod(0o700)
    def reload(text):
        temporary=config.with_suffix(".input-tmp")
        temporary.write_text(text)
        temporary.replace(config)
        lab.run(args.hyprctl,"reload",capture_output=True,timeout=5)
        if request("configerrors").strip() not in ("","[]","{}"):
            raise RuntimeError("nested F10 binding configuration rejected")
    def key(*,name=None,text=None):
        require_ack(ks,json.dumps({"keys":[name]} if name else {"text":text}))
    def read():
        return log_path.read_text(errors="replace")
    def shown():
        from launcher_ab import namespace
        return namespace(json.loads(request("layers")),"rshell-start-menu")
    results=[]
    try:
        mark("input-wayland-helpers")
        lab.wait("native nested virtual pointer",lambda:"vpointer: ready" in
                 (lab.directory/"nested-pointer.log").read_text())
        lab.wait("native nested virtual keyboard",lambda:is_socket(ks))
        reload(original+f'\nhl.bind("F10", hl.dsp.exec_cmd({json.dumps(str(script))}))\n')
        for entry in ("START","F10"):
            mark("input-"+entry.lower()+"-open")
            lab.wait("no existing launcher",lambda:not shown())
            if entry=="START":
                pointer_command(pp,("abs",str(width//2),str(height-1)))
                x,y=lab.wait("current presented START hitbox",
                             lambda:current_hitbox(read(),name,height))
                pointer_command(pp,("abs",str(round(x)),str(round(y))))
            index=len(read())
            started=time.monotonic_ns()
            if entry=="START":
                pointer_command(pp,("click","left"))
            else:
                key(name="F10")
            def focused():
                found=re.search(r"^classic-keyboard-focus generation=(\d+) t_ns=(\d+)$",read()[index:],re.M)
                return int(found[1]) if found else None
            generation=lab.wait("new menu keyboard enter",focused)
            request_t=time.monotonic_ns()
            key(text="t")
            first=lab.wait("actual first menu presentation",lambda:menu_receipt(read()[index:],generation))
            typed=lab.wait("app accepted one t and displayed search state",
                           lambda:menu_receipt(read()[index:],generation,typed=True))
            if first<started or typed<request_t:
                raise RuntimeError("noncausal input/presentation join")
            if entry=="START":
                pointer_command(pp,("abs","10","12"))
                pointer_command(pp,("click","left"))
            else:
                key(name="Escape")
                # Escape clears the one test character; the next closes.
                key(name="Escape")
            lab.wait("outside click or Esc dismissed actual launcher layer",lambda:not shown())
            results.append({"path":entry,"first_symbol":True,"close":"external-click" if entry=="START" else "escape",
                            "request_to_present_ms":round((first-started)/1e6,3),
                            "t_request_to_present_ms":round((typed-request_t)/1e6,3)})
        return {"samples":results,"post_close":pss_tree(process.pid),
                "pss_context":"single immediate sample with ordinary bar; not stable-idle"}
    finally:
        try: reload(original)
        finally:
            for name,p in (("nested-pointer",ptr),("nested-keyboard",kbd)):
                lab.services.pop(name,None)
                if p.poll() is None:
                    p.terminate()
                    p.wait(timeout=4)
