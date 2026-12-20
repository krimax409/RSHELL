#!/usr/bin/env python3
"""Unrun hosted-only SNI phase probe. No product overlays or allocator controls."""
import argparse
import hashlib
import importlib.util
from pathlib import Path
import re
import subprocess as sp
import sys
import time
import unittest

SHA="53ba1b5e78afc0a00401abe5947c3a2427e18c0b"
TREE="d559a8e0a548edfe921375a21ca6f3ad66985a4a"
APP="7dfff61af3d46e0ac0aa87d4892dd8c97f654d03"
AGES=(2,10,60)
NAMES=("before_owner","registered","refreshed","owner_loss","2","10","60")
LIMIT=512
BUS="org.kde.StatusNotifierWatcher"
FIELDS=("Pss","Rss","Pss_Anon","Pss_File","Pss_Shmem","Private_Dirty")

def check(ok,label):
    if not ok:
        raise RuntimeError(label)

def module(path,name):
    spec=importlib.util.spec_from_file_location(name,path)
    check(spec is not None and spec.loader is not None,"missing reviewed fixture module")
    item=importlib.util.module_from_spec(spec)
    spec.loader.exec_module(item)
    return item

def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f,"sha256").hexdigest()

def assess(rows,required):
    complete=len(rows)==required
    for row in rows:
        a,b=(row["arms"].get(r,{}) for r in ("A","B"))
        stages=[arm.get("samples",{}) for arm in (a,b)]
        coherent=(tuple(row["arms"])==tuple(row["order"]) and
                  all(x.get("lifecycle") is True for x in (a,b)) and
                  all(tuple(s)==NAMES and all(v["complete_bracket"] for v in s.values()) for s in stages))
        complete &= coherent
        if coherent:
            aa,bb=stages
            d={phase:{k:bb[phase]["tree"][k]-aa[phase]["tree"][k] for k in FIELDS}
               for phase in NAMES}
            maximum=max(abs(d[str(t)]["Pss"]) for t in AGES)
            row["comparison"]={"b_minus_a_kib":d,"post_abs_max_kib":maximum,"pass_512":maximum<=LIMIT}
    return bool(complete),bool(complete and all(row["comparison"]["pass_512"] for row in rows))

def run(args,lab,group,daemon,arm,save,legacy,bench,bench_input,bench_proc,maps,schema,observed):
    log=lab.directory/"daemon.log"
    bar=legacy.BAR
    shots=arm["samples"]
    def readcpu():
        value=bench_proc.sample(group,daemon.pid)["cpu_usage_usec"]
        check(type(value) is int and value>=0,"missing exclusive cgroup CPU")
        return value
    def move(x,y):
        legacy.pointer_command(lab.directory/"pointer.pipe",("abs",str(x),str(y)))
    def bar_vis():
        values=re.findall(r"^classic-bar output=HEADLESS-1 visible=(true|false) ",log.read_text(),re.M)
        return values[-1:] or [None]
    def plate(rows):
        try:
            bench_input.paper_plate(rows,scale=1.)
            return True
        except RuntimeError:
            return False
    def hide():
        move(10,10)
        lab.wait("native bar hidden",lambda:bar_vis()==["false"])
        observed(lab,bar,lambda rows:not plate(rows))
    def paint(colors=legacy.COLORS):
        move(legacy.W-4,legacy.H-1)
        prior=None
        def stable(rows):
            nonlocal prior
            this=legacy.fingerprints(rows,1.,colors)
            yes=bool(this and this==prior and plate(rows))
            prior=this
            return yes
        observed(lab,bar,stable,timeout=8)
        return prior
    def record(label,age=None):
        value=maps.snapshot(group,daemon)
        if age is not None:
            value["since_hidden_s"]=age  # relative to verified owner loss in this report
        shots[label]=schema.snapshot(value)
        save()
    def bus(*argv):
        return lab.run("busctl","--address="+lab.env["DBUS_SESSION_BUS_ADDRESS"],
                       "--timeout=2s",*argv,timeout=3,capture_output=True,text=True).stdout.strip()
    def call(i,method,*argv):
        return bus("call",BUS,f"/Item{i}","org.kde.StatusNotifierItem",method,*argv)
    def live():
        answer=bus("call","org.freedesktop.DBus","/org/freedesktop/DBus",
                   "org.freedesktop.DBus","NameHasOwner","s",BUS)
        check(answer in ("b true","b false"),"malformed private owner receipt")
        return answer=="b true"
    def reads():
        return tuple((lab.directory/"tray-pressure.log").read_text().count(
                   f"sni-pressure-read item={i}\n") for i in range(4,8))
    def cpu_delta(before):
        delta=readcpu()-before
        check(delta>=0,"non-monotonic CPU phase counter")
        return delta
    hide()
    time.sleep(2)
    record("before_owner")
    lab.env.update(GRIDLINES_SNI_PRESSURE="color",
                   GRIDLINES_SNI_PRESSURE_BUS_PID=str(lab.services["dbus"].pid))
    cpu0=readcpu()
    owner=lab.spawn("tray-pressure",args.tray,"4","--serve")
    p=paint()
    check(live() and min(reads())>0,"not all private item GetAll payloads read")
    arm["registration_visible_cpu_usec"]=cpu_delta(cpu0)  # includes wake/paint
    hide()
    time.sleep(2)
    record("registered")
    arm["registration_including_settle_cpu_usec"]=shots["registered"]["cpu_usec"]-cpu0
    check(arm["registration_including_settle_cpu_usec"]>=0,"missing registration cgroup endpoint")
    prior=reads()
    cpu0=readcpu()
    for i in range(4,8):
        call(i,"BenchSetIcon","b","false")
    lab.wait("all private same-data NewIcon reads",lambda:all(x>y for x,y in zip(reads(),prior,strict=True)))
    arm["refresh_to_read_cpu_usec"]=cpu_delta(cpu0)
    time.sleep(2)
    record("refreshed")
    check(shots["refreshed"]["cpu_usec"]>=cpu0,"missing refresh cgroup endpoint")
    arm["refresh_including_settle_cpu_usec"]=shots["refreshed"]["cpu_usec"]-cpu0
    check(paint()==p,"same-data update changed stable tray RGB")
    hide()
    time.sleep(2)
    cpu0=readcpu()
    call(4,"BenchExitPressureOwner")
    check(owner.wait(timeout=6)==0,"private owner did not exit normally")
    lab.services.pop("tray-pressure")
    lab.wait("private bus no longer has owner", lambda:not live())
    left=bench.monotonic()
    arm["owner_exit_cpu_usec"]=cpu_delta(cpu0)
    arm["private_owner_gone"]=True
    record("owner_loss")
    for t in AGES:
        target=left+t*1_000_000_000
        time.sleep(max(0,(target-bench.monotonic())/1_000_000_000))
        check(bar_vis()==["false"],"bar was not hidden during passive sampling")
        age=(bench.monotonic()-left)/1_000_000_000
        check(t<=age<=t+.5,"late passive sample")
        record(str(t),age)
    # Real disappearance only after memory samples, to avoid waking the bar.
    move(legacy.W-4,legacy.H-1)
    observed(lab,bar,lambda rows:plate(rows) and all(
        sum(px[:3]==c for row in rows for px in row)<10 for c in legacy.COLORS))
    lab.spawn("tray-replacement",args.tray,"4","--serve")
    check(paint()==p,"replacement owner did not reproduce stock RGB")
    call(4,"BenchSetIcon","b","true")
    changed=paint(((238,40,250),*legacy.COLORS[1:]))
    check(changed[0]["full_rgba_sha256"]!=p[0]["full_rgba_sha256"] and changed[1:]==p[1:],
          "genuine update or untouched neighbor mismatch")

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for x in ("repo","cli","pointer","keyboard","tray","legacy-sni","maps-harness","snapshot-schema","out"):
        parser.add_argument("--"+x,type=Path,required=True)
    for x in ("elf","tray"):
        parser.add_argument("--"+x+"-sha256",required=True)
    parser.add_argument("--pairs",type=int,choices=(2,4,8),default=4)
    args=parser.parse_args()
    check(not sys.flags.optimize,"validation must not run with optimized Python")
    repo=args.repo.resolve(strict=True)
    sys.path.insert(0,str(repo/"scripts"))
    import bench_github as bench
    import bench_input,bench_proc,bench_maps
    from ui_lab import open_lab,is_socket
    from bench_classic_parity import native_lab_env,observed
    bench.hosted_only()
    actual=sp.check_output(["git","-C",repo,"rev-parse","HEAD","HEAD^{tree}","HEAD:crates"],text=True).splitlines()
    check(actual==[SHA,TREE,APP] and not sp.check_output(
        ["git","-C",repo,"status","--porcelain","--untracked-files=all"]),"wrong exact source or dirty tree")
    args.cli=args.cli.absolute()
    check(args.cli.name=="start-menu" and args.cli.is_file(),"use installed exact start-menu alias")
    for n in ("pointer","keyboard","tray","legacy_sni","maps_harness","snapshot_schema"):
        setattr(args,n,getattr(args,n).resolve(strict=True))
    for file,want in ((args.cli,args.elf_sha256),(args.tray,args.tray_sha256)):
        check(re.fullmatch(r"[a-f0-9]{64}",want) is not None and digest(file)==want,"wrong SHA256")
    legacy=module(args.legacy_sni,"reviewed_sni_colors_only")
    maps=module(args.maps_harness,"reviewed_address_free_maps")
    schema=module(args.snapshot_schema,"reviewed_snapshot_whitelist")
    maps.bench_proc=bench_proc
    maps.bench_maps=bench_maps
    args.out.mkdir(parents=True,exist_ok=False)
    report=dict(product=SHA,tree=TREE,app_tree=APP,elf=args.elf_sha256,tray=args.tray_sha256,
                helper_sha256={k:digest(getattr(args,k)) for k in ("pointer","keyboard",
                    "legacy_sni","maps_harness","snapshot_schema")},
                scope="A/A exact stock dense private SNI, 100% Sway/Pixman",
                limit_kib=LIMIT,rows=[])
    def save():
        report["complete"],report["pass_512"]=assess(report["rows"],args.pairs)
        tmp=args.out/"result.tmp"
        bench.write_json(tmp,report)
        tmp.replace(args.out/"result.json")
    try:
        for i in range(args.pairs):
            order="AB" if i%2==0 else "BA"
            row=dict(pair=i+1,order=order,arms={})
            report["rows"].append(row)
            for role in order:
                arm={"samples":{},"lifecycle":False}
                row["arms"][role]=arm
                save()
                with bench.daemon_group() as (group,membership),open_lab(args.cli,
                    pointer=args.pointer,keyboard=args.keyboard,fixture="bar-worst",defer_daemon=True,
                    extra_apps=0,bar={"autohide":True,"seconds":False,"live_preview":"never"}) as lab:
                    lab.env.update(native_lab_env(lab))
                    for key in ("RSHELL_NATIVE_CENTER","RSHELL_CLASSIC_LAB_CENTER","PULSE_SERVER"):
                        lab.env.pop(key,None)
                    lab.env["RSHELL_CLASSIC_LAB_TRACE"]="1"
                    lab.shutdown_argv=(args.cli,"quit","--classic-lab")
                    daemon,_,_=bench.gated_launch(lab,group,membership,
                                                  command=(args.cli,"daemon","--classic-lab"))
                    lab.wait("native IPC",lambda:is_socket(lab.ipc))
                    run(args,lab,group,daemon,arm,save,legacy,bench,bench_input,bench_proc,maps,schema,observed)
                arm["lifecycle"]=True  # also requires a clean quit and lab/cgroup teardown
                save()
    finally:
        save()
    check(report["pass_512"],"SNI A/A tail over +512 KiB or incomplete evidence")

class Offline(unittest.TestCase):
    def row(self,b):
        def a(n):
            return {"lifecycle":True,"samples":{p:{"complete_bracket":True,"tree":{k:n for k in FIELDS}} for p in NAMES}}
        return dict(order="AB",arms={"A":a(10240),"B":a(10240+b)})
    def test_limit_both_sides(self):
        for d in (-513,-512,512,513):
            self.assertEqual(assess([self.row(d)],1),(True,abs(d)<=512))
    def test_wrong_order_incomplete(self):
        r=self.row(0)
        r["order"]="BA"
        self.assertEqual(assess([r],1),(False,False))
    def test_torn_and_missing(self):
        r=self.row(0)
        r["arms"]["A"]["samples"]["60"]["complete_bracket"]=False
        self.assertEqual(assess([r],1),(False,False))
        r["arms"]["A"]["samples"].pop("60")
        self.assertEqual(assess([r],1),(False,False))

if __name__=="__main__":
    if sys.argv[1:]==["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    else:
        main()
