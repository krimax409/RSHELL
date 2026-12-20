#!/usr/bin/env python3
"""Exact installed-ELF Center memory diagnostic. Run only on a real hosted VM."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import time
import unittest

COMMIT="91520a14060f38b7f9a3e3ae2a85d3d912ef9e0f"
TREE="5ff95927596319577106de7c829ac1d56ea344e2"
ELF="60f855d1eefb12722e1617cf9309ec20b4da01375177e34170b9c3a11394c540"
CAP=512
ARENA=64*1024*1024
WINDOWS=(2,10,60)
CHECKPOINTS=("launch","steady-sni","warm-search","visible-before","hidden-before",
             "center-or-sham","visible-after","hidden-after","idle-cleanup","complete")
FIELDS=("Pss","Rss","Pss_Anon","Pss_File","Pss_Shmem","Private_Dirty")
HEADER=re.compile(r"^([0-9a-f]+)-([0-9a-f]+) (\S{4}) [0-9a-f]+ \S+ (\d+)\s*(.*)$")
ROLL=re.compile(r"^(\w+):\s+(\d+) kB$",re.M)
WORK=re.compile(r"^classic-center-(?:frame|request|sample|gpu) ",re.M)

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

def check_pair(left,right):
    need(set(left)==set(right),"mismatched phases")
    deltas={}
    for phase in left:
        a,b=left[phase],right[phase]
        deltas[phase]={k:b["tree"][k]-a["tree"][k] for k in FIELDS}
    signed=max(deltas[str(s)]["Pss"] for s in WINDOWS)
    return dict(deltas_kib=deltas,max_post_signed_kib=signed,pass_512=signed<=CAP)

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

def worker_count(group):
    # Names remain local; export count only.
    return sum(n for pid in bench_proc._members(group)
               for name,n in bench_maps.thread_names(Path("/proc")/str(pid)).items()
               if name.startswith(("rshell-center","classic-center")))

def case(args,group,membership,treated,progress):
    samples={}
    progress(samples,"launch")
    cli=installed_cli(args.cli)
    with open_lab(cli,pointer=args.pointer,keyboard=args.keyboard,tray=args.tray,tray_count=8,
                  fixture="bar-worst",defer_daemon=True,
                  bar={"autohide":True,"seconds":False,"live_preview":"never"}) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_CENTER="1",RSHELL_CLASSIC_LAB_TRACE="1")
        lab.env.pop("RSHELL_NATIVE_CENTER",None)
        lab.env.pop("PULSE_SERVER",None)
        fixtures(lab.directory)
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        daemon,_,_=bench.gated_launch(lab,group,membership,command=(cli,"daemon","--classic-lab"))
        lab.wait("native IPC",lambda:is_socket(lab.ipc))
        ui=Interactions(lab,cli,"HEADLESS-1",0)
        bar=rectangle(BASE_REGIONS["bar"])
        visible=re.compile(r"^classic-bar output=HEADLESS-1 visible=(true|false) ",re.M)
        def vis(want):
            return visible.findall(ui.read())[-1:]==["true" if want else "false"]
        def pixel(rows):
            try:
                bench_input.paper_plate(rows,scale=1.0)
                return True
            except RuntimeError:
                return False
        def hidden():
            ui.move(20,20)
            ui.wait("bar hidden",lambda:vis(False))
            observed(lab,bar,lambda rows:not pixel(rows))
        def shown():
            ui.move(W//2,H-1)
            ui.wait("bar visible",lambda:vis(True))
            ui.button("panel")  # presented bar hitbox, not mere pointer dispatch
            observed(lab,bar,pixel)
        progress(samples,"steady-sni")
        shown()
        # Warm the same ordinary catalog path in every arm. SNI fixtures run
        # on the private bus, but no tray actions or churn are part of this test.
        observed(lab,bar,lambda rows:rgb_count(rows,(117,194,181))>=24)
        progress(samples,"warm-search")
        warm=ui.mark()
        lab.run(cli,"show","--classic-lab")
        g,_=ui.focus(warm)
        ui.wait_present(warm,g)
        bench_input.key(lab,text="telegram")
        observed(lab,ui.result,green)
        ui.exit_menu()
        progress(samples,"visible-before")
        shown()
        samples["visible_before"]=snapshot(group,daemon)
        progress(samples,"hidden-before")
        hidden()
        samples["hidden_before"]=snapshot(group,daemon)
        progress(samples,"center-or-sham")
        shown()
        mark=ui.mark()
        if treated:
            cid=ui.show_center(lambda _:None)
            ui.wait("System fixture actually sampled",lambda:re.search(
                r"^classic-center-sample tab=System .*temp=42500(?: |$)",ui.read(mark),re.M))
            time.sleep(.6)
            exit_mark=ui.mark()
            ui.key("Escape")
            ui.require_center_exit(cid,exit_mark)
        else:
            need(not WORK.search(ui.read(mark)),"control unexpectedly opened Center")
            # Match the fixture's small warm window without constructing a Center.
            time.sleep(.6)
        closed_mark=ui.mark()
        need(worker_count(group)==0,"Center workers survived close")
        progress(samples,"visible-after")
        shown()
        samples["visible_closed_center"]=snapshot(group,daemon)
        progress(samples,"hidden-after")
        hidden()
        t0=bench.monotonic()
        idle_start=bench_proc.sample(group,daemon.pid)["cpu_usage_usec"]
        for age in WINDOWS:
            progress(samples,f"idle-{age}")
            target=t0+age*10**9
            time.sleep(max(0,(target-bench.monotonic())/1e9))
            sampled=bench.monotonic()
            need(0<=sampled-target<=500_000_000,"missed declared idle sampling window")
            need(vis(False) and not WORK.search(ui.read(closed_mark)),
                 "Center/bar no longer quiet and hidden")
            need(worker_count(group)==0,"found a Center worker during closed idle")
            state=snapshot(group,daemon)
            state["since_hidden_s"]=(sampled-t0)/1e9
            samples[str(age)]=state
        progress(samples,"idle-cleanup")
        need(not WORK.search(ui.read(closed_mark)),"closed Center emitted work during last snapshot")
        idle_end=bench_proc.sample(group,daemon.pid)["cpu_usage_usec"]
        need(idle_start is not None and idle_end is not None and idle_end>=idle_start,
             "missing idle CPU accounting")
        return dict(samples=samples,treatment=treated,phase="complete",wall_idle_s=(bench.monotonic()-t0)/1e9,
                    idle_cpu_usec=idle_end-idle_start,closed_center_no_markers=True,
                    absolute_hidden_pass=all(samples[str(a)]["tree"]["Pss"]<=20*1024 for a in WINDOWS),
                    complete=all(s["complete_bracket"] for s in samples.values()))

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("repo","qa","cli","pointer","keyboard","tray","out"):
        parser.add_argument("--"+name,required=True,type=Path)
    parser.add_argument("--pairs",type=int,choices=(2,4),default=2)
    parser.add_argument("--expected-elf",default=ELF)
    args=parser.parse_args()
    args.cli=args.cli.absolute()
    args.pointer=args.pointer.resolve(strict=True)
    args.keyboard=args.keyboard.resolve(strict=True)
    args.tray=args.tray.resolve(strict=True)
    path=args.repo.resolve(strict=True)
    qa=args.qa.resolve(strict=True)
    sys.path.insert(0,str(qa/"scripts"))
    global bench,bench_input,bench_maps,bench_proc,open_lab,is_socket,rectangle,observed,green,rgb_count,native_lab_env
    global installed_cli,fixtures,Interactions,W,H,BASE_REGIONS
    import bench_github as bench
    import bench_input,bench_maps,bench_proc
    from ui_lab import open_lab,is_socket
    from bench_classic_parity import rectangle,observed,green,rgb_count,W,H,BASE_REGIONS,native_lab_env
    from ui_classic_center_smoke import installed_cli,fixtures
    from ui_classic_center_secondary import Interactions
    bench.hosted_only()
    import subprocess
    def git(*args):
        return subprocess.check_output(["git","-C",path,*args],text=True).strip()
    need(git("rev-parse","HEAD")==COMMIT and git("rev-parse","HEAD^{tree}")==TREE,
         "wrong exact product checkout")
    need(re.fullmatch(r"[a-f0-9]{64}",args.expected_elf) is not None,"invalid expected ELF hash")
    actual=hashlib.sha256(Path(installed_cli(args.cli)).read_bytes()).hexdigest()
    need(actual==args.expected_elf,"wrong declared installed ELF")

    from platform import release
    cpus=Path("/proc/cpuinfo").read_text(errors="replace")
    cpu=re.search(r"^model name\s*:\s*([A-Za-z0-9 ()+_.@/-]{1,120})$",cpus,re.M)
    sway=subprocess.check_output(["sway","--version"],text=True).strip()
    need(re.fullmatch(r"sway version [A-Za-z0-9 ()+_.-]{1,80}",sway) is not None,
         "unexpected compositor version format")
    env=dict(renderer="pixman",compositor=sway,cpu=cpu[1] if cpu else "unknown",kernel=release())
    args.out.mkdir(parents=True,exist_ok=False)
    report=dict(environment=env,commit=COMMIT,tree=TREE,elf_sha256=actual,scale=1.0,
                suite="warmed Center treatment with steady SNI, not owner churn",post_limit_kib=CAP,
                warmed_launcher=True,private_tray_items=8,
                qa_commit=subprocess.check_output(
                    ["git","-C",qa,"rev-parse","HEAD"],text=True).strip(),
                pairs=[],complete=False,pass_gate=False)
    output=args.out/"result.json"
    def save():
        temporary=output.with_suffix(".tmp")
        bench.write_json(temporary,report)
        temporary.replace(output)
    try:
        # AA uses Center-close on both arms so same-ELF noise includes that path.
        # AB compares the warmed, never-opened control to Center-close treatment.
        for pair in range(args.pairs):
            for lane in (("AA","AB") if pair%2==0 else ("AB","AA")):
                aligned={}
                row=dict(lane=lane,pair=pair+1,arms=aligned)
                report["pairs"].append(row)
                for role in ("AB" if (pair+(lane=="AB"))%2==0 else "BA"):
                    treated=lane=="AA" or role=="B"
                    def progress(samples,stage):
                        need(stage in CHECKPOINTS or stage in [f"idle-{t}" for t in WINDOWS],"invalid stage")
                        aligned[role]={"samples":samples,"treatment":treated,"phase":stage,"complete":False}
                        save()
                    with bench.daemon_group() as (group,membership):
                        aligned[role]=case(args,group,membership,treated,progress)
                    save()
                row["order"]="".join(aligned)
                out=check_pair(aligned["A"]["samples"],aligned["B"]["samples"])
                if lane=="AA":
                    # With no meaningful direction, ensure a large fluctuation
                    # cannot hide behind an arbitrary sign in a noise control.
                    out["pass_512_both_directions"]=check_pair(
                        aligned["B"]["samples"],aligned["A"]["samples"])["pass_512"] and out["pass_512"]
                row["comparison"]=out
        report["complete"]=all(a["complete"] for r in report["pairs"] for a in r["arms"].values())
        report["pass_gate"]=report["complete"] and all(
            r["comparison"].get("pass_512_both_directions",r["comparison"]["pass_512"])
            and all(a["absolute_hidden_pass"] for a in r["arms"].values()) for r in report["pairs"])
    finally:
        save()
    need(report["pass_gate"],"Center PSS gate failed or evidence incomplete")

class NegativeTests(unittest.TestCase):
    def spec(self,n):
        return {str(a):{"tree":{k:n for k in FIELDS}} for a in WINDOWS}
    def test_limit(self):
        self.assertTrue(check_pair(self.spec(1),self.spec(513))["pass_512"])
        self.assertFalse(check_pair(self.spec(1),self.spec(514))["pass_512"])
    def test_phase_missing(self):
        a,b=self.spec(5),self.spec(5)
        del b["10"]
        with self.assertRaises(RuntimeError): check_pair(a,b)
    def test_split_missing(self):
        with self.assertRaises(RuntimeError): rollup("Pss: 50 kB")
    def test_shape_protect_and_contiguity(self):
        fake=("04000000-04021000 rw-p 00000000 00:00 0\nPss: 12 kB\nPrivate_Dirty: 12 kB\n"
              "04021000-08000000 ---p 00000000 00:00 0\nPss: 0 kB\nPrivate_Dirty: 0 kB")
        self.assertEqual(shape(fake)[0]["rw_kib"],132)
        self.assertEqual(shape(fake.replace("04021000-080","04022000-080")),[])
        self.assertEqual(shape(fake.replace("---p","r--p")),[])
        self.assertNotIn("04000000",repr(shape(fake)))
        with self.assertRaises(RuntimeError): shape(fake.rsplit("\n",1)[0])

if __name__=="__main__":
    if sys.argv[1:]==["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    else:
        main()
