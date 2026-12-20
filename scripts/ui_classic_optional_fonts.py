#!/usr/bin/env python3
"""Private Wayland lab: optional glyph fallback, exact Latin controls, and font PSS."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import time

import bench_github as bench
import bench_input
import bench_maps
from bench_classic_parity import (
    BASE_REGIONS, H, NATIVE_COMMITS, W, native_lab_env, observed, paper,
    rectangle, wait_actual_start,
)
from gridlines import read_png
from ui_lab import is_socket, open_lab, pointer_command

FACE = re.compile(r"^classic-optional-fonts faces=(\d+)", re.M)
VISIBLE = re.compile(r"^classic-bar output=HEADLESS-1 visible=(true|false) ", re.M)
LABELS = {"multilingual": ("سلام", "混合 中文"), "ordinary": ("Notes", "Приложения")}


def font_pss(phase, paths):
    # bench_maps has already validated coverage and stable process identities.
    # Inspect the exact saved VMA files, not a second /proc walk or top-20 paths.
    totals = {str(path): {"mappings":0,"pss_kib":0} for path in paths}
    for path in phase.glob("*.smaps"):
        current = None
        for line in path.read_text().splitlines():
            if header := re.match(r"^[0-9a-f]+-[0-9a-f]+\s+\S+\s+\S+\s+\S+\s+(\d+)(?:\s+(.*))?$",line):
                name = (header[2] or "").removesuffix(" (deleted)")
                current = totals.get(name) if int(header[1]) else None
                if current is not None:
                    current["mappings"] += 1
            elif current is not None and line.startswith("Pss:"):
                current["pss_kib"] += int(line.split()[1])
    return totals


def run(args, scale, scene, role):
    out=args.out/str(scale)/scene/role
    out.mkdir(parents=True)
    alias=getattr(args,role)
    paths=(args.arabic,args.cjk)
    def prepare(lab,_mock):
        for id,name in zip(("notes","terminal"),LABELS[scene]):
            path=lab.directory/"data/applications"/f"sample-{id}.desktop"
            old=path.read_text()
            path.write_text(re.sub(r"^Name=.*$", "Name="+name, old, flags=re.M))
    with bench.daemon_group() as (group, membership), open_lab(
        alias,size=(W,H),fixture="bar-worst",pointer=args.pointer,keyboard=args.keyboard,
        defer_daemon=True,artifacts=out,prepare_fixture=prepare,output_scale=scale,
        bar={"autohide":True,"seconds":False},menu={"scale":1.0},extra_apps=0,
    ) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env["RSHELL_CLASSIC_LAB_TRACE"]="1"
        lab.env["RSHELL_CLASSIC_FONT_FALLBACKS"]=os.pathsep.join(map(str,paths))
        cli=str(alias.absolute())
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        daemon,_,_=bench.gated_launch(lab,group,membership,command=[cli,"daemon","--classic-lab"])
        lab.wait("authenticated native IPC",lambda:is_socket(lab.ipc))
        pointer=lab.directory/"pointer.pipe"
        log=lab.directory/"daemon.log"
        def move(x,y):
            pointer_command(pointer,("abs",str(round(x)),str(round(y))))
        def read():
            return log.read_text(errors="replace")
        def no_font_maps(receipt):
            return all(v["mappings"]==0 for v in receipt["font_path_mappings"].values())
        def memory(name):
            raw=out/"smaps"/name
            result=bench_maps.sample(group,daemon.pid,raw=raw)
            if not result["available"] or not set(raw.glob("*.smaps")):
                raise RuntimeError(f"incomplete whole-tree maps for {name}: {result}")
            result["font_path_mappings"]=font_pss(raw,paths)
            return result
        data={"before":memory("before"),"labels":LABELS[scene]}
        bench.write_json(out/"measurements-partial.json",data)
        if not no_font_maps(data["before"]):
            raise RuntimeError("loaded fallback at hidden boot")
        move(W//2,H-1)
        def plate(rows):
            try:
                return bench_input.paper_plate(rows,scale=scale)
            except RuntimeError:
                return None
        bar=rectangle(BASE_REGIONS["bar"])
        badge=rectangle(BASE_REGIONS["menu-badge"])
        from gridlines import decode_png
        _,png=observed(lab,bar,plate)
        move(*plate(decode_png(png)))
        requested=bench.monotonic()
        pointer_command(pointer,("click","left"))
        wait_actual_start(log,requested)
        observed(lab,badge,paper)
        if scene=="multilingual" and role=="candidate":
            lab.wait("nonzero optional font faces",lambda:any(int(n)>0 for n in FACE.findall(read())))
        # Keep hover outside the panel; include neither clock nor launcher icons.
        time.sleep(.65)
        ox,oy=(W-640)//2,H-40-12-720
        label_boxes=[rectangle((37+96*i,181,88,28),ox,oy) for i in range(2)]
        for i,box in enumerate(label_boxes):
            for j in range(2):
                lab.capture(lab.directory/f"label-{i}-{j}.png",box)
        lab.capture(lab.directory/"launcher.png",rectangle(BASE_REGIONS["menu"]))
        data["visible"]=memory("visible")
        bench.write_json(out/"measurements-partial.json",data)
        positive=scene=="multilingual" and role=="candidate"
        if positive:
            if not all(v["mappings"]>0 and v["pss_kib"]>0 for v in data["visible"]["font_path_mappings"].values()):
                raise RuntimeError("candidate did not demonstrably touch both expected font files")
        elif not no_font_maps(data["visible"]) or any(int(n)>0 for n in FACE.findall(read())):
            raise RuntimeError("negative/control path loaded a fallback font")
        lab.run(cli,"hide","--classic-lab")
        move(25,20)
        def hidden():
            states=VISIBLE.findall(read())
            return bool(states) and states[-1]=="false"
        lab.wait("native bar hidden",hidden)
        observed(lab,bar,lambda rows:not plate(rows))
        observed(lab,badge,lambda rows:not paper(rows))
        start=time.monotonic_ns()
        # The ordinary no-font negative control does not need a third minute.
        for pause in ((1,10,60) if scene=="multilingual" else (1,)):
            time.sleep(max(0,(start+pause*10**9-time.monotonic_ns())/1e9))
            snap=memory(f"hidden-{pause}")
            if positive and (FACE.findall(read()) or [None])[-1] != "0":
                raise RuntimeError(f"optional face release not confirmed by hidden {pause}s")
            if not no_font_maps(snap) or not hidden():
                raise RuntimeError(f"fallback file held or UI reopened at hidden {pause}s")
            commits=sum(start<=int(t)<=time.monotonic_ns() for t in NATIVE_COMMITS.findall(read()))
            if commits:
                raise RuntimeError(f"hidden compositor commits at {pause}s: {commits}")
            data[f"hidden_{pause}s"]=snap
            bench.write_json(out/"measurements-partial.json",data)
            if role=="candidate" and snap["rollup_end_kib"]["pss"]>20*1024:
                raise RuntimeError(f"whole-tree PSS above the hidden budget at {pause}s")
        if "classic-launch " in read():
            raise RuntimeError("label proof launched an application")
    bench.write_json(out/"measurements.json",data)


def compare(out,scale,scene):
    path=out/str(scale)/scene
    counts=[]
    for i in range(2):
        per_role=[[read_png(path/role/f"label-{i}-{j}.png") for j in range(2)]
                  for role in ("baseline","candidate")]
        if any(a!=b for a,b in per_role):
            raise RuntimeError(f"unstable settled label crop {i}")
        a,b=[frames[0] for frames in per_role]
        if len(a)!=len(b) or any(len(u)!=len(v) for u,v in zip(a,b)):
            raise RuntimeError(f"rendered label geometry changed: {i}")
        counts.append(sum(a[:3]!=b[:3] for u,v in zip(per_role[0][0],per_role[1][0])
                          for a,b in zip(u,v)))
    ok=all(n>0 for n in counts) if scene=="multilingual" else counts==[0,0]
    bench.write_json(path/"rgb-proof.json",{"different_label_pixels":counts,"pass":ok,
        "scope":"real stable label pixels and mapped fonts; no OCR, CJK IME or color emoji claims"})
    if not ok:
        raise RuntimeError(f"{scene} RGB acceptance failed: {counts}")


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("baseline","candidate","pointer","keyboard","arabic","cjk","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    parser.add_argument("--scale",type=float,choices=(1.,1.25))
    args=parser.parse_args()
    bench.hosted_only()
    args.arabic=args.arabic.resolve(strict=True)
    args.cjk=args.cjk.resolve(strict=True)
    if args.arabic==args.cjk or any(os.pathsep in str(p) for p in (args.arabic,args.cjk)):
        parser.error("need two distinct absolute font paths without colon")
    args.out.mkdir(parents=True,exist_ok=True)
    sources={}
    for name in ("arabic","cjk","baseline","candidate"):
        path=getattr(args,name)
        with path.open("rb") as f:
            sources[name]={"path":str(path),"sha256":hashlib.file_digest(f,"sha256").hexdigest()}
    bench.write_json(args.out/"sources.json",sources)
    failures=[]
    for scale_index,scale in enumerate((args.scale,) if args.scale is not None else (1.,1.25)):
        for scene_index,scene in enumerate(LABELS):
            order=("baseline","candidate") if (scale_index+scene_index)%2==0 else ("candidate","baseline")
            bad=False
            for role in order:
                try:
                    run(args,scale,scene,role)
                except Exception as exc:
                    info={"scale":scale,"scene":scene,"role":role,"error":f"{type(exc).__name__}: {exc}"}
                    failures.append(info)
                    bench.write_json(args.out/str(scale)/scene/role/"failure.json",info)
                    bad=True
                    print(info,flush=True)
            if not bad:
                try:
                    compare(args.out,scale,scene)
                except Exception as exc:
                    failures.append({"scale":scale,"scene":scene,"error":f"{type(exc).__name__}: {exc}"})
    bench.write_json(args.out/"verdict.json",{"pass":not failures,"failures":failures})
    return int(bool(failures))


if __name__=="__main__":
    raise SystemExit(main())
