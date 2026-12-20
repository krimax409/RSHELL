"""Publish only address-free, validated PSS diagnostics and exact provenance."""
import argparse
import json
import math
from pathlib import Path
import re

PRODUCT="91520a14060f38b7f9a3e3ae2a85d3d912ef9e0f"
WHOLE="5ff95927596319577106de7c829ac1d56ea344e2"
APP="101864d8d6990d184f472171c30308c2afac482d"
ELF="60f855d1eefb12722e1617cf9309ec20b4da01375177e34170b9c3a11394c540"
FIELDS=frozenset(("Pss","Rss","Pss_Anon","Pss_File","Pss_Shmem","Private_Dirty"))
KINDS=frozenset(("executable","brk_heap","main_stack","anonymous","shared_buffer_mappings",
                 "llvm_library","graphics_driver","font_files","other_libraries","other"))
SHAPE=frozenset(("rw_kib","pss_kib","dirty_kib","guard_pss_kib"))
PHASES=("visible_before","hidden_before","visible_closed_center","2","10","60")
IDLE=("2","10","60")
STAGES=frozenset(("launch","steady-sni","warm-search","visible-before","hidden-before",
                  "center-or-sham","visible-after","hidden-after","idle-cleanup","complete",
                  "idle-2","idle-10","idle-60"))


def numbers(x,keys,signed=False):
    assert isinstance(x,dict) and set(x)==set(keys)
    assert all(type(v) is int and (signed or v>=0) for v in x.values())
    return x


def boolean(x):
    assert type(x) is bool
    return x


def finite(x):
    assert type(x) in (float,int) and math.isfinite(x) and x>=0
    return x


def snapshot(x):
    snap={k:numbers(x[k],FIELDS) for k in ("tree","tree_after")}
    groups=x["by_kind"]
    assert isinstance(groups,dict) and set(groups)<=KINDS
    snap["by_kind"]={k:numbers(v,("rss_kib","pss_kib")) for k,v in groups.items()}
    snap["shapes"]=[numbers(a,SHAPE) for a in x["shapes"]]
    snap["shape_total_kib"]=numbers(x["shape_total_kib"],SHAPE)
    assert all(snap["shape_total_kib"][k]==sum(r[k] for r in snap["shapes"]) for k in SHAPE)
    for k in ("shape_count","members","cpu_usec","sampled_pss_kib","sampled_rss_kib"):
        assert type(x[k]) is int and x[k]>=0
        snap[k]=x[k]
    assert snap["shape_count"]==len(snap["shapes"])
    assert type(x["drift_kib"]) is int and x["drift_kib"]==x["tree_after"]["Pss"]-x["tree"]["Pss"]
    snap["drift_kib"]=x["drift_kib"]
    snap["complete_bracket"]=boolean(x["complete_bracket"])
    assert snap["complete_bracket"]==(max(abs(x["tree_after"][k]-x["tree"][k]) for k in FIELDS)<=64)
    snap["bracket_ms"]=finite(x["bracket_ms"])
    if "since_hidden_s" in x:
        snap["since_hidden_s"]=finite(x["since_hidden_s"])
    return snap


def arm(x,role,lane):
    observed=x["samples"]
    assert isinstance(observed,dict) and list(observed)==list(PHASES[:len(observed)])
    out={"samples":{k:snapshot(v) for k,v in observed.items()},
         "treatment":boolean(x["treatment"]),"complete":boolean(x["complete"]),"phase":x["phase"]}
    assert out["phase"] in STAGES
    assert out["treatment"]==(lane=="AA" or role=="B")
    for p in (k for k in out["samples"] if k in IDLE):
        when=out["samples"][p]["since_hidden_s"]
        assert int(p)<=when<=int(p)+.5
    if "absolute_hidden_pass" in x:
        assert all(k in out["samples"] for k in PHASES)
        out["closed_center_no_markers"]=boolean(x["closed_center_no_markers"])
        out["absolute_hidden_pass"]=boolean(x["absolute_hidden_pass"])
        out["wall_idle_s"]=finite(x["wall_idle_s"])
        assert type(x["idle_cpu_usec"]) is int and x["idle_cpu_usec"]>=0
        out["idle_cpu_usec"]=x["idle_cpu_usec"]
        assert out["absolute_hidden_pass"]==all(out["samples"][k]["tree"]["Pss"]<=20*1024 for k in IDLE)
        assert out["closed_center_no_markers"] and out["wall_idle_s"]>=60
    if out["complete"]:
        assert out["phase"]=="complete" and "absolute_hidden_pass" in out
        assert all(s["complete_bracket"] for s in out["samples"].values())
    return out


def pair(x):
    assert x["lane"] in ("AA","AB") and x["pair"] in (1,2)
    assert isinstance(x["arms"],dict) and set(x["arms"])<={"A","B"}
    out={"lane":x["lane"],"pair":x["pair"],
         "arms":{k:arm(v,k,x["lane"]) for k,v in x["arms"].items()}}
    if "comparison" in x:
        assert x["order"] in ("AB","BA") and list(x["arms"])==list(x["order"])
        c=x["comparison"]
        assert tuple(c["deltas_kib"])==PHASES
        delta={k:numbers(v,FIELDS,signed=True) for k,v in c["deltas_kib"].items()}
        for p,row in delta.items():
            assert row=={k:out["arms"]["B"]["samples"][p]["tree"][k]-
                           out["arms"]["A"]["samples"][p]["tree"][k] for k in FIELDS}
        max_hidden=max(delta[k]["Pss"] for k in IDLE)
        assert c["max_post_signed_kib"]==max_hidden and boolean(c["pass_512"])==(max_hidden<=512)
        out["order"]=x["order"]
        out["comparison"]={"deltas_kib":delta,"max_post_signed_kib":max_hidden,
                           "pass_512":c["pass_512"]}
        if x["lane"]=="AA":
            assert boolean(c["pass_512_both_directions"])==all(abs(delta[k]["Pss"])<=512 for k in IDLE)
            out["comparison"]["pass_512_both_directions"]=c["pass_512_both_directions"]
    return out


def result(raw,qa):
    assert raw["commit"]==PRODUCT and raw["tree"]==WHOLE and raw["elf_sha256"]==ELF
    assert raw["qa_commit"]==qa and raw["scale"]==1.0 and raw["post_limit_kib"]==512
    assert raw["warmed_launcher"] is True and raw["private_tray_items"]==8
    env=raw["environment"]
    assert isinstance(env,dict) and set(env)=={"renderer","compositor","cpu","kernel"}
    assert env["renderer"]=="pixman" and re.fullmatch(r"sway version [A-Za-z0-9 ()+_.-]{1,80}",env["compositor"])
    assert re.fullmatch(r"[A-Za-z0-9 ()+_.@/-]{1,120}",env["cpu"])
    assert re.fullmatch(r"[A-Za-z0-9.+_-]{1,80}",env["kernel"])
    rows=[pair(x) for x in raw["pairs"]]
    assert len(rows)<=4
    expected=[("AA",1),("AB",1),("AB",2),("AA",2)]
    assert [(r["lane"],r["pair"]) for r in rows]==expected[:len(rows)]
    complete=boolean(raw["complete"])
    passed=boolean(raw["pass_gate"])
    if complete:
        assert len(rows)==4 and all("comparison" in r and len(r["arms"])==2 and all(a["complete"] for a in r["arms"].values())
                                    for r in rows)
    assert passed==(complete and all(
            r["comparison"].get("pass_512_both_directions",r["comparison"]["pass_512"])
            and all(a["absolute_hidden_pass"] for a in r["arms"].values()) for r in rows))
    return {"environment":env,"complete":complete,"pass_gate":passed,"scale":1.0,"private_tray_items":8,
            "warmed_launcher":True,"pairs":rows,"post_limit_kib":512,"absolute_hidden_limit_kib":20480}


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("raw",type=Path)
    p.add_argument("target",type=Path)
    p.add_argument("qa")
    a=p.parse_args()
    base={"original_product":PRODUCT,"whole_tree":WHOLE,"crates_tree":APP,"qa_transport":a.qa}
    assert re.fullmatch(r"[a-f0-9]{40}",a.qa)
    assert dict(row.split("=",1) for row in (a.raw/"tree.txt").read_text().splitlines())==base
    elf=(a.raw/"elf.txt").read_text().strip()
    assert elf==ELF
    f=a.raw/"pss"/"result.json"
    if f.is_file():
        assert f.stat().st_size<=1048576
        data=result(json.loads(f.read_text()),a.qa)
    else:
        data={"complete":False,"pass_gate":False,"phase":"before-first-measurement"}
    a.target.write_text(json.dumps({**base,"native_elf":elf,
        "scope":"private Sway/Pixman native app tree; not physical GPU; Center memory only","result":data},
        indent=2,allow_nan=False)+"\n")
