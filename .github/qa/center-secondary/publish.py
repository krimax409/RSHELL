"""Write only fixed semantic checks and bounded relative timing, including failures."""
import argparse
import json
import math
from pathlib import Path
import re

PRODUCT="91520a14060f38b7f9a3e3ae2a85d3d912ef9e0f"
WHOLE="5ff95927596319577106de7c829ac1d56ea344e2"
APP="101864d8d6990d184f472171c30308c2afac482d"


def identity(raw,qa):
    expected={"original_product":PRODUCT,"whole_tree":WHOLE,"crates_tree":APP,"qa_transport":qa}
    assert dict(x.split("=",1) for x in (raw/"tree.txt").read_text().splitlines())==expected
    elf=(raw/"elf.txt").read_text().strip()
    assert re.fullmatch(r"[a-f0-9]{64}",elf)
    return {**expected,"native_elf":elf,"scope":"authenticated isolated Sway, synthetic fixtures, no real audio/power"}


def select(obj,keys):
    return {k:obj[k] for k in keys if k in obj}


def boolean(v):
    assert type(v) is bool
    return v


def timing(v):
    assert type(v) in (float,int) and math.isfinite(v) and abs(v)<30000
    return v


def summarize_input(x):
    rows=[]
    for i,r in enumerate(x["early"],1):
        assert r["attempt"]==i and i<=6
        row={"attempt":i}
        for k in ("center_closed_by_hotkey","first_symbol_exact","correct_result",
                  "nonempty_submit_before_first_present","first_present_had_text"):
            if k in r:
                row[k]=boolean(r[k])
        for k in ("key_request_after_focus_ms","first_present_after_focus_ms","submitted_nonempty_after_focus_ms"):
            if k in r:
                row[k]=timing(r[k])
        if "output" in r:
            assert r["output"]=="HEADLESS-2"
            row["output"]=r["output"]
        if row.get("nonempty_submit_before_first_present") is True:
            assert row["first_present_after_focus_ms"]>row["submitted_nonempty_after_focus_ms"]>=row["key_request_after_focus_ms"]
            assert row.get("first_symbol_exact") is True and row.get("center_closed_by_hotkey") is True
        rows.append(row)
    count=sum(a.get("nonempty_submit_before_first_present") is True for a in rows)
    assert count==x["actual_early_count"]
    ime=x.get("ime",{})
    if ime:
        assert ime.pop("output")=="HEADLESS-2"
        ime={k:boolean(v) for k,v in ime.items()
             if k in ("preedit","unicode","utf8_delete","external_change_cause","inactive_in_center","ordinary_fallback")}
    if x["pass"]:
        assert len(rows)==6 and count>=3 and all(a.get("correct_result") is True for a in rows)
        assert len(ime)==6 and all(ime.values())
    return {"passed":boolean(x["pass"]), "required_trials":6,"required_early":3,
            "early_proved":count,"output":"HEADLESS-2","scale":1.25,"trials":rows,
            "ime_secondary":ime,"method":"nonempty render-submit before first non-discarded monotonic present, exact t pixels"}


def summarize_transitions(x):
    out={}
    for lane,keys in (("preview_to_center",("had_real_pixels","stopped","center_presented")),
                      ("tray_to_center",("had_real_popup","first_click_opened_center","center_presented","tray_closed","no_stale_activation"))):
        if lane not in x:
            continue
        data=x[lane]
        assert data["output"]=="HEADLESS-1"
        out[lane]={"output":"HEADLESS-1",**{k:boolean(data[k]) for k in keys}}
    if x["pass"]:
        assert len(out)==2
        assert all(v is True for stage in out.values() for k,v in stage.items()
                   if k not in ("output","first_click_opened_center"))
    return {"passed":boolean(x["pass"]),"scale":1.25,**out}


def summarize_package(raw,stage,x):
    if stage=="package":
        assert x["modes"]==["normal","cold","launcher-only"]
        assert x["first_input"]=={"normal":True,"cold":True,"launcher-only":True}
        return {"passed":boolean(x["pass"]),"first_input":x["first_input"],"wayland_keyboard":True}
    modes=x["modes"]
    assert [r["stage"] for r in modes]==["native-before","gpui-rollback","native-restored"]
    assert all(r["first_input"] is True and r["clean_exit"] is True for r in modes)
    elf=(raw/"gpui-elf.txt").read_text().strip()
    assert re.fullmatch(r"[a-f0-9]{64}",elf)
    return {"passed":boolean(x["pass"]),"gpui_wrapper_sha256":elf,"same_private_socket":True,
            "roundtrip":[select(r,("stage","first_input","clean_exit")) for r in modes]}


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("stage",choices=("input","transitions","package","rollback"))
    p.add_argument("raw",type=Path)
    p.add_argument("target",type=Path)
    p.add_argument("qa")
    a=p.parse_args()
    base=identity(a.raw,a.qa)
    result=a.raw/a.stage/"result.json"
    if not result.is_file():
        public={"passed":False,"failure_stage":a.stage,"complete_receipt":False}
    else:
        assert result.stat().st_size<=65536
        x=json.loads(result.read_text())
        if a.stage=="input":
            public=summarize_input(x)
        elif a.stage=="transitions":
            public=summarize_transitions(x)
        else:
            public=summarize_package(a.raw,a.stage,x)
        if not public["passed"] and x.get("stage") in ("early","ime","preview","tray"):
            public["failure_stage"]=x["stage"]
        public["complete_receipt"]=True
    a.target.write_text(json.dumps({**base,"result":public},indent=2,allow_nan=False)+"\n")
