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


INPUT_PROGRESS={
    "early": frozenset(("lab","calibration","bar-hitbox","center-focus-present","f10-request",
                        "menu-focus","key-dispatch","hotkey-close","menu-present","glyph","query",
                        "menu-close","sample-evaluation","complete")),
    "ime": frozenset(("lab","peer","bar-hitbox","center-focus-present","activate","preedit",
                      "unicode","replace","external-edit","deactivate","fallback","complete")),
}
TRAY_PROGRESS={"tray":frozenset(("lab","locate-item","icon-update","dbus-ready","popup-pixels",
                                "menu-layout","menu-focus","bar-hitbox","outside-click","dismissed-retry",
                                "retired-menu","no-stale-input","complete"))}


def summarize_progress(x,allowlist):
    value=x.get("progress",{})
    assert type(value) is dict
    assert all(lane in allowlist and phase in allowlist[lane]
               for lane,phase in value.items())
    return value


def summarize_early(x):
    rows=[]
    for i,r in enumerate(x["early"],1):
        assert r["attempt"]==i and i<=6
        row={"attempt":i}
        for k in ("center_focused_presented","f10_ack","menu_focus_enter","keyboard_ack",
                  "center_closed_by_hotkey","first_symbol_exact","correct_result",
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
    joined=[r for r in rows if "submitted_nonempty_after_focus_ms" in r]
    for r in joined:
        assert r["submitted_nonempty_after_focus_ms"]>=r["key_request_after_focus_ms"]
        assert r["nonempty_submit_before_first_present"]==(r["submitted_nonempty_after_focus_ms"]<
                                                           r["first_present_after_focus_ms"])
    if x["pass"]:
        assert len(rows)==len(joined)==6 and count>=3
        assert all(r.get("first_symbol_exact") is True and r.get("correct_result") is True for r in rows)
    return {"passed":boolean(x["pass"]), "required_trials":6,"required_early":3,
            "acceptance_bound_samples":len(joined),"early_proved":count,"output":"HEADLESS-2",
            "scale":1.25,"trials":rows,"progress":summarize_progress(x,{"early":INPUT_PROGRESS["early"]}),
            "method":"exact ELF nonempty render-submit bounds acceptance before non-discarded monotonic present; exact t in capture",
            "direct_key_event_timestamp_available":False}


def summarize_ime(x):
    keys=("real_peer_ready","initially_inactive_in_center","menu_focus_and_activation","preedit",
          "unicode","utf8_delete","external_change_cause","inactive_in_center","ordinary_fallback")
    data=x.get("ime",{})
    if data:
        assert data.get("output")=="HEADLESS-2"
    evidence={k:boolean(data[k]) for k in keys if k in data}
    if x["pass"]:
        assert len(evidence)==len(keys) and all(evidence.values())
    return {"passed":boolean(x["pass"]),"output":"HEADLESS-2","scale":1.25,
            "checks":evidence,"progress":summarize_progress(x,{"ime":INPUT_PROGRESS["ime"]})}


def summarize_tray(x):
    keys=("unique_real_sni_icon","had_real_popup","private_dbus_layout","tray_keyboard_focus",
          "first_click_opened_center","center_presented","tray_closed","no_stale_activation")
    data=x.get("tray_to_center",{})
    if data:
        assert data.get("output")=="HEADLESS-1"
    values={k:boolean(data[k]) for k in keys if k in data}
    if x["pass"]:
        assert len(values)==len(keys) and all(v for k,v in values.items() if k!="first_click_opened_center")
    return {"passed":boolean(x["pass"]),"scale":1.25,"output":"HEADLESS-1",
            "progress":summarize_progress(x,TRAY_PROGRESS),"tray_to_center":values}


def summarize_rollback(raw,x):
    stages=["native-before","gpui-rollback","native-restored"]
    modes=x["modes"]
    assert isinstance(modes,list) and len(modes)<=len(stages)
    assert [r["stage"] for r in modes]==stages[:len(modes)]
    assert all(r["first_input"] is True and r["clean_exit"] is True for r in modes)
    assert len({r["ipc"] for r in modes})<=1
    phase=x.get("phase")
    active=x.get("active_stage")
    assert phase in ("lab","lease","listen","menu-visible","native-first-input","gpui-calibration",
                     "hide-for-fresh-menu","gpui-first-glyph","gpui-full-query","quit","completed")
    assert active in ("fixture",*stages)
    passed=boolean(x["pass"])
    config={k:boolean(v) for k,v in x.get("software_lab_config",{}).items()
            if k in ("lavapipe_icd_present","fontconfig_present")}
    if passed:
        assert len(modes)==3 and active=="fixture" and phase=="completed"
        assert len(config)==2 and all(config.values())
    elf=(raw/"gpui-elf.txt").read_text().strip()
    assert re.fullmatch(r"[a-f0-9]{64}",elf)
    return {"passed":passed,"gpui_wrapper_sha256":elf,"same_private_socket":len(modes)>=2,
            "active_stage":active,"phase":phase,"software_lab_config":config,
            "roundtrip":[select(r,("stage","first_input","clean_exit")) for r in modes]}


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("stage",choices=("early","ime","tray","rollback"))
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
        if a.stage=="early":
            public=summarize_early(x)
        elif a.stage=="ime":
            public=summarize_ime(x)
        elif a.stage=="tray":
            public=summarize_tray(x)
        else:
            public=summarize_rollback(a.raw,x)
        if not public["passed"]:
            public["failure_stage"]=a.stage
        public["complete_receipt"]=True
    a.target.write_text(json.dumps({**base,"result":public},indent=2,allow_nan=False)+"\n")
