#!/usr/bin/env python3
"""Unrun hosted-only exact packaged RasterPages Center PSS crossover."""
import argparse
from contextlib import contextmanager
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import shlex
import subprocess
import sys
from types import SimpleNamespace
import unittest

BASE=("91520a14060f38b7f9a3e3ae2a85d3d912ef9e0f",
      "5ff95927596319577106de7c829ac1d56ea344e2",
      "101864d8d6990d184f472171c30308c2afac482d",
      "60f855d1eefb12722e1617cf9309ec20b4da01375177e34170b9c3a11394c540")
HEX40=re.compile(r"[0-9a-f]{40}")
HEX64=re.compile(r"[0-9a-f]{64}")
PHASES=("visible_before","hidden_before","visible_closed_center","2","10","60")
IDLE=("2","10","60")
FIELDS=("Pss","Rss","Pss_Anon","Pss_File","Pss_Shmem","Private_Dirty")
STAGES={"launch","steady-sni","warm-search","visible-before","hidden-before",
        "center-or-sham","visible-after","hidden-after","idle-cleanup","complete",
        "idle-2","idle-10","idle-60"}
ORDERS=(("base_sham","candidate_open","base_open","candidate_sham"),
        ("candidate_sham","base_open","candidate_open","base_sham"))
CAP,ABS=512,20480

def need(ok,msg):
    if not ok:
        raise RuntimeError(msg)

def git(repo,*args):
    return subprocess.check_output(["git","-C",repo,*args])

def readpins(repo,cli,expected):
    need(cli.name=="start-menu" and cli.is_file() and (cli.stat().st_mode & 0o111),
         "use installed executable bin/start-menu")
    actual=tuple(git(repo,"rev-parse","HEAD","HEAD^{tree}","HEAD:crates").decode().splitlines())
    with cli.open("rb") as f:
        actual+=(hashlib.file_digest(f,"sha256").hexdigest(),)
    need(actual==expected and not git(repo,"status","--porcelain","--untracked-files=all"),
         "wrong product SHA/tree/ELF or dirty checkout")
    return dict(zip(("commit","tree","app_tree","elf_sha256"),actual,strict=True))

def paths(repo):
    rows=git(repo,"ls-tree","-rz","--full-tree","HEAD").split(b"\0")
    return dict((key.decode("utf-8"), value) for r in rows if r for value,key in [r.split(b"\t",1)])

def audit_delta(base,candidate,allowed):
    need(len(allowed)==len(set(allowed)) and all(re.fullmatch(
         r"crates/rshell-native-shm-spike/[a-zA-Z0-9_/]+\.rs", p) for p in allowed),
         "candidate exact allowlist requires Native Rust paths")
    a,b=paths(base),paths(candidate)
    need({p for p in a.keys()|b.keys() if a.get(p)!=b.get(p)}==set(allowed),
         "candidate changes differ from explicit reviewed allowlist")

def load(path,name):
    spec=importlib.util.spec_from_file_location(name,path)
    need(spec is not None and spec.loader is not None,"missing required helper module")
    mod=importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

def safe_arm(raw,treated,snapshot):
    samples=raw["samples"]
    need(type(samples) is dict and tuple(samples)==PHASES[:len(samples)],"non-prefix phase receipt")
    need(type(raw["phase"]) is str and raw["phase"] in STAGES,"unknown phase")
    need(raw["treatment"] is treated,"mislabelled treatment")
    need(type(raw["complete"]) is bool,"bad completeness type")
    out=dict(phase=raw["phase"],treatment=treated,complete=raw["complete"],
             samples={p:snapshot(x) for p,x in samples.items()})
    for phase in set(samples)&set(IDLE):
        need(int(phase)<=out["samples"][phase]["since_hidden_s"]<=int(phase)+.5,"bad idle age")
    if raw["phase"]=="complete":
        need(tuple(samples)==PHASES and raw["closed_center_no_markers"] is True,
             "missing closed quiet proof")
        absolute=all(samples[p]["tree"]["Pss"]<=ABS for p in IDLE)
        need(raw["absolute_hidden_pass"] is absolute,"incorrect hidden absolute verdict")
        need(type(raw["idle_cpu_usec"]) is int and raw["idle_cpu_usec"]>=0 and
             type(raw["wall_idle_s"]) in (int,float) and 60<=raw["wall_idle_s"]<70,
             "missing idle CPU/window")
        need(raw["complete"] is all(x["complete_bracket"] for x in out["samples"].values()),
             "incorrect bracket verdict")
        out.update(closed_center_no_markers=True,absolute_hidden_pass=absolute,
                   wall_idle_s=raw["wall_idle_s"],idle_cpu_usec=raw["idle_cpu_usec"])
    else:
        need(not raw["complete"],"partial arm cannot be complete")
    return out

def compare(a,b):  # signed b minus a, no baseline normalization
    need(tuple(a["samples"])==PHASES and tuple(b["samples"])==PHASES,"comparison needs all phases")
    delta={}
    for p in PHASES:
        left,right=(x["samples"][p] for x in (a,b))
        delta[p]={k:right["tree"][k]-left["tree"][k] for k in FIELDS}
        delta[p]["cpu_usec_cumulative"]=right["cpu_usec"]-left["cpu_usec"]
    worst=max(delta[p]["Pss"] for p in IDLE)
    return dict(raw_delta=delta,max_hidden_signed_pss_kib=worst,
                total_idle_cpu_delta_usec=b["idle_cpu_usec"]-a["idle_cpu_usec"],
                pass_512=worst<=CAP)

def summarize(rows):
    complete=len(rows)==2 and all(tuple(r["arms"])==order and all(
             a["complete"] for a in r["arms"].values()) for r,order in zip(rows,ORDERS))
    base_red=[]; candidate_green=[]; absolute=[]
    for row in rows:
        a=row["arms"]
        if not (len(a)==4 and all(x["phase"]=="complete" for x in a.values())):
            continue
        row["comparisons"]={
          "base_open_minus_sham":compare(a["base_sham"],a["base_open"]),
          "candidate_open_minus_sham":compare(a["candidate_sham"],a["candidate_open"]),
          "candidate_minus_base_open":compare(a["base_open"],a["candidate_open"]),
          "candidate_minus_base_sham":compare(a["base_sham"],a["candidate_sham"]),
        }
        base_red.append(not row["comparisons"]["base_open_minus_sham"]["pass_512"])
        candidate_green.append(row["comparisons"]["candidate_open_minus_sham"]["pass_512"])
        absolute.extend(x["absolute_hidden_pass"] for x in a.values())
    return dict(complete=complete,baseline_red_reproduced=complete and all(base_red),
                candidate_absolute_and_open_delta_pass=complete and all(absolute) and all(candidate_green),
                fix_confirmed=complete and all(base_red) and all(candidate_green) and all(absolute))

def roster(receipt):
    tokens=shlex.split(receipt)
    return tokens[:2]==["as","8"] and len(tokens)==10 and set(tokens[2:])=={
        f"org.kde.StatusNotifierWatcher/Item{i}" for i in range(8)}

def main():
    p=argparse.ArgumentParser(description=__doc__)
    for name in ("base-repo","base-cli","candidate-repo","candidate-cli",
                 "qa","harness-dir","pointer","keyboard","tray","out"):
        p.add_argument("--"+name,required=True,type=Path)
    for name in ("sha","tree","app","elf"):
        p.add_argument("--candidate-"+name,required=True)
    p.add_argument("--candidate-change",action="append",required=True)
    args=p.parse_args()
    need(not sys.flags.optimize,"validation must not run with optimized Python")
    qa=args.qa.resolve(strict=True)
    sys.path.insert(0,str(qa/"scripts"))
    import bench_github as bench
    import bench_input, bench_maps, bench_proc
    from ui_lab import open_lab as raw_open_lab,is_socket
    @contextmanager
    def open_lab(*a,**kw):
        need(kw.get("tray_count")==8,"wrong private SNI fixture count")
        with raw_open_lab(*a,**kw) as lab:
            def ready():
                try:
                    r=lab.run("busctl","--address="+lab.env["DBUS_SESSION_BUS_ADDRESS"],
                        "--timeout=2s","get-property","org.kde.StatusNotifierWatcher",
                        "/StatusNotifierWatcher","org.kde.StatusNotifierWatcher",
                        "RegisteredStatusNotifierItems",capture_output=True,text=True,timeout=3)
                except (subprocess.CalledProcessError,subprocess.TimeoutExpired):
                    return False
                return roster(r.stdout)
            lab.wait("8 private SNI registrations",ready)
            yield lab
    from ui_classic_center_smoke import fixtures,installed_cli
    from ui_classic_center_secondary import Interactions
    from bench_classic_parity import rectangle,observed,green,rgb_count,W,H,BASE_REGIONS,native_lab_env
    bench.hosted_only()
    h=args.harness_dir.resolve(strict=True)
    case=load(h/"exact-center-pss-smoke.py","approved_center_case")
    publisher=load(h/"publish-exact-pss.py","approved_center_schema")
    need(case.CAP==CAP and tuple(publisher.PHASES)==PHASES and publisher.ELF==BASE[-1],
         "wrong prior QA interface")
    helpers=("bench","bench_input","bench_maps","bench_proc","open_lab","is_socket",
             "fixtures","installed_cli","Interactions","rectangle","observed","green",
             "rgb_count","W","H","BASE_REGIONS","native_lab_env")
    local=locals()
    for name in helpers:
        setattr(case,name,local[name])
    expected=(args.candidate_sha,args.candidate_tree,args.candidate_app,args.candidate_elf)
    need(all(HEX40.fullmatch(s) for s in expected[:3]) and HEX64.fullmatch(expected[3])
         and all(a!=b for a,b in zip(BASE,expected,strict=True)),"bad or non-distinct candidate pins")
    cli={k:getattr(args,k+"_cli").absolute() for k in ("base","candidate")}
    repos={k:getattr(args,k+"_repo").resolve(strict=True) for k in cli}
    pins={k:readpins(repos[k],cli[k],BASE if k=="base" else expected) for k in cli}
    audit_delta(repos["base"],repos["candidate"],args.candidate_change)
    fixtures_bin={k:getattr(args,k).resolve(strict=True) for k in ("pointer","keyboard","tray")}
    need(all(p.is_file() and p.stat().st_mode & 0o111 for p in fixtures_bin.values()),
         "fixture executable missing")
    qa_sha=git(qa,"rev-parse","HEAD").decode().strip()
    need(HEX40.fullmatch(qa_sha) and not git(qa,"status","--porcelain","--untracked-files=all"),
         "QA checkout not pinned and clean")
    args.out.mkdir(parents=True,exist_ok=False)
    output=args.out/"result.json"
    report=dict(pins=pins,qa_commit=qa_sha,scale=1.0,renderer="Sway/Pixman",
                steady_items=8,warm_launcher="Telegram",post_limit_kib=CAP,
                absolute_hidden_limit_kib=ABS,blocks=[])
    def save():
        report["verdict"]=summarize(report["blocks"])
        tmp=output.with_suffix(".tmp")
        bench.write_json(tmp,report)
        tmp.replace(output)
    try:
        for index,order in enumerate(ORDERS,1):
            row=dict(block=index,planned_order=list(order),arms={})
            report["blocks"].append(row)
            for role in order:
                version,variant=role.split("_")
                treated=variant=="open"
                arm_args=SimpleNamespace(cli=cli[version],**fixtures_bin)
                def progress(samples,stage):
                    row["arms"][role]=safe_arm(dict(samples=samples,treatment=treated,
                        phase=stage,complete=False),treated,publisher.snapshot)
                    save()
                with bench.daemon_group() as (group,membership):
                    raw=case.case(arm_args,group,membership,treated,progress)
                    row["arms"][role]=safe_arm(raw,treated,publisher.snapshot)
                save()
    finally:
        save()
    need(report["verdict"]["fix_confirmed"],"PSS fix not confirmed by both blocks")

class Fixtures(unittest.TestCase):
    def make(self,pss,complete=True,absolute=True):
        return dict(phase="complete",complete=complete,absolute_hidden_pass=absolute,idle_cpu_usec=20,
                    samples={p:dict(tree={k:pss for k in FIELDS},cpu_usec=20) for p in PHASES})
    def matrix(self,base=1200,candidate=512):
        return [dict(arms={role:self.make(9000+(base if role=="base_open" else
                                   candidate if role=="candidate_open" else 0)) for role in order})
                for order in ORDERS]
    def test_roster(self):
        names=[f'"org.kde.StatusNotifierWatcher/Item{i}"' for i in range(8)]
        self.assertTrue(roster("as 8 "+" ".join(names)))
        self.assertFalse(roster("as 8 "+" ".join(names[:-1]+names[:1])))
        self.assertFalse(roster("as 7 "+" ".join(names[:-1])))
    def test_limit_no_rounding(self):
        self.assertTrue(summarize(self.matrix())["fix_confirmed"])
        self.assertFalse(summarize(self.matrix(candidate=513))["fix_confirmed"])
    def test_baseline_must_repeat(self):
        rows=self.matrix()
        rows[1]["arms"]["base_open"]=self.make(9300)
        self.assertFalse(summarize(rows)["fix_confirmed"])
        self.assertTrue(summarize(rows)["candidate_absolute_and_open_delta_pass"])
    def test_broken_or_partial(self):
        rows=self.matrix()
        rows[1]["arms"].pop("base_sham")
        self.assertFalse(summarize(rows)["complete"])
        rows=self.matrix()
        rows[0]["arms"]["base_open"]["complete"]=False
        self.assertFalse(summarize(rows)["fix_confirmed"])
    def test_absolute(self):
        rows=self.matrix()
        rows[0]["arms"]["candidate_sham"]["absolute_hidden_pass"]=False
        self.assertFalse(summarize(rows)["fix_confirmed"])
    def test_whitelist_and_bad_phase(self):
        raw={"phase":"launch","treatment":False,"complete":False,"samples":{},
             "unsafe":"a private path or address must not be copied"}
        self.assertNotIn("unsafe",safe_arm(raw,False,lambda x:x))
        for bad in ({"phase":"a private path"},{"complete":True},{"samples":{"10":{}}}):
            with self.assertRaises(RuntimeError): safe_arm({**raw,**bad},False,lambda x:x)

if __name__=="__main__":
    if sys.argv[1:]==["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    else:
        main()
