from collections import Counter
import os
from pathlib import Path
import re

ARENA=64*1024*1024

FIELDS=("Pss","Rss","Pss_Anon","Pss_File","Pss_Shmem","Private_Dirty")

HEADER=re.compile(r"^([0-9a-f]+)-([0-9a-f]+) (\S{4}) [0-9a-f]+ \S+ (\d+)\s*(.*)$")

ROLL=re.compile(r"^(\w+):\s+(\d+) kB$",re.M)

def need(ok,msg):
    if not ok:
        raise RuntimeError(msg)

def rollup(raw):
    a={k:int(v) for k,v in ROLL.findall(raw) if k in FIELDS}
    need(set(a)==set(FIELDS),"incomplete rollup split")
    return a

def shape(raw):
    spans=[]
    for line in raw.splitlines():
        if m:=HEADER.fullmatch(line):
            lo,hi,mode,inode,label=m.groups()
            spans.append((int(lo,16),int(hi,16),mode,int(inode),label,{}))
        elif spans and (m:=ROLL.fullmatch(line)) and m[1] in ("Pss","Private_Dirty"):
            spans[-1][-1][m[1]]=int(m[2])
    need(spans and all(set(x[-1])=={"Pss","Private_Dirty"} for x in spans),
         "incomplete mapping shapes")
    pairs=[]
    for a,b in zip(spans,spans[1:]):
        if not (a[2]=="rw-p" and b[2]=="---p" and not a[3] and not b[3]
                and (not a[4] or a[4].startswith("[anon:")) and not b[4]
                and a[0]%ARENA==0 and a[1]==b[0] and b[1]-a[0]==ARENA):
            continue
        pairs.append(dict(rw_kib=(a[1]-a[0])//1024,pss_kib=a[-1]["Pss"],
                          dirty_kib=a[-1]["Private_Dirty"],guard_pss_kib=b[-1]["Pss"]))
    return pairs

def snapshot(group,daemon):
    # Read full mapping text once. bench_maps.parse's per-file keys are never emitted.
    start=bench_proc.sample(group,daemon.pid)
    need(start["coverage"]["complete"] and start["pss_kib"] is not None and start["rss_kib"] is not None and
         start["cpu_usage_usec"] is not None,"incomplete starting tree")
    before=Counter(); after=Counter(); kinds={}; shapes=[]
    for pid in start["pids"]:
        p=Path("/proc")/str(pid)
        exe=os.readlink(p/"exe").removesuffix(" (deleted)")
        before.update(rollup((p/"smaps_rollup").read_text()))
        raw=(p/"smaps").read_text(errors="replace")
        for kind,numbers in bench_maps.parse(raw.splitlines(),exe)["by_kind"].items():
            kinds.setdefault(kind,Counter()).update(numbers)
        shapes.extend(shape(raw))
        after.update(rollup((p/"smaps_rollup").read_text()))
    end=bench_proc.sample(group,daemon.pid)
    need(end["coverage"]["complete"] and start["pid_start_ticks"]==end["pid_start_ticks"]
         and end["pss_kib"] is not None and end["rss_kib"] is not None
         and end["cpu_usage_usec"] is not None,"tree identity changed inside snapshot")
    # Keep both rollups (no route may silently choose the lower one). Primary is
    # the before-maps rollup, and a 64 KiB drift is flagged as non-green evidence.
    return dict(tree=dict(before),tree_after=dict(after),by_kind=kinds,
                shapes=sorted(shapes,key=lambda x:(-x["pss_kib"],-x["rw_kib"])),
                shape_count=len(shapes),shape_total_kib={
                    key:sum(row[key] for row in shapes)
                    for key in ("rw_kib","pss_kib","dirty_kib","guard_pss_kib")
                },members=len(start["pids"]),
                bracket_ms=(end["t_ns"]-start["t_ns"])/1e6,
                drift_kib=after["Pss"]-before["Pss"],
                complete_bracket=max(abs(after[k]-before[k]) for k in FIELDS)<=64,
                cpu_usec=end["cpu_usage_usec"], sampled_pss_kib=start["pss_kib"],
                sampled_rss_kib=start["rss_kib"])
