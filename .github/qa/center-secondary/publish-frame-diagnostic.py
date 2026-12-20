"""Public diagnostic timeline only; never credit it to the exact release ELF gate."""
import argparse
import json
from pathlib import Path
import re
import runpy

ROUTE=runpy.run_path(str(Path(__file__).with_name("publish-scheduled.py")))
PLAN=runpy.run_path(str(Path(__file__).with_name("frame-probe-plan.py")))
SWEEP=PLAN["sweep"]()
CLOCK_SPLIT=("client_pair_spacing_ms","server_f10_queue_ms","server_t_queue_ms")
PRODUCT=ROUTE["PRODUCT"]
WHOLE=ROUTE["WHOLE"]
APP=ROUTE["APP"]
EXACT=ROUTE["ELF"]

TIMES=("null_parent_commit_from_f10_ms","first_submitted_panel_commit_from_f10_ms",
       "first_submitted_parent_commit_from_f10_ms","first_shown_paint_from_f10_ms",
       "first_shown_client_submit_from_f10_ms","first_shown_panel_commit_from_f10_ms",
       "first_shown_parent_commit_from_f10_ms","first_shown_from_f10_ms",
       "delivery_from_f10_ms","handler_from_f10_ms","accept_from_f10_ms",
       "text_paint_from_f10_ms","text_client_submit_from_f10_ms","text_panel_commit_from_f10_ms",
       "text_parent_commit_from_f10_ms","text_shown_from_f10_ms")
BOOLS=("first_frame_precommitted_before_delivery","first_frame_painted_before_acceptance",
       "application_accepted_before_first_shown","first_shown_contains_text")
COUNTS=("frames_shown_after_delivery_before_text","fresh_empty_frames_shown_before_text",
        "fresh_empty_frames_painted_before_text")


def describe(x):
    out=ROUTE["item"](x,max_attempts=len(SWEEP))
    out.pop("accepted_before_present_proved",None)
    if "attempt" in out:
        band,offset,dither=SWEEP[out["attempt"]-1]
        assert type(x["band"]) is int and x["band"]==band
        assert type(x["pre_f10_dither_us"]) is int and x["pre_f10_dither_us"]==dither
        assert out["offset_us"]==offset
        out.update(band=band,pre_f10_dither_us=dither)
    if "route" in x:
        out.update({k:ROUTE["ms_value"](x[k]) for k in CLOCK_SPLIT})
        client,f10_queue,t_queue=(out[k] for k in CLOCK_SPLIT)
        assert f10_queue>=0 and t_queue>=0 and client>=out["offset_us"]/1000
        assert abs(out["actual_request_from_f10_ms"]-(client+t_queue-f10_queue))<0.00001
    if "timeline_state" in x:
        assert x["timeline_state"] in ("matched","unjoined","exact-glyph-not-proved")
        out["timeline_state"]=x["timeline_state"]
    if "pending_state" in x:
        assert x["pending_state"] in ("unjoined-accept","unjoined-paint","fresh-empty-paint-after-accept",
            "ready-at-first-decision","no-pending-block-proved","pending-blocked-release-unjoined",
            "release-unblocked-observed-draw")
        out["pending_state"]=x["pending_state"]
    if out.get("timeline_state")=="matched":
        assert out["route"] in ("menu-before-present","menu-after-present")
        assert out["first_symbol_exact"] is True
        t=x["timeline"]
        clean={k:ROUTE["ms_value"](t[k]) for k in TIMES}
        clean.update({k:ROUTE["bool_value"](t[k]) for k in BOOLS})
        for k in COUNTS:
            assert type(t[k]) is int and 0<=t[k]<=512
            clean[k]=t[k]
        get=clean.__getitem__
        assert get("null_parent_commit_from_f10_ms")<=get("first_submitted_panel_commit_from_f10_ms")<=get("first_submitted_parent_commit_from_f10_ms")
        assert get("first_shown_paint_from_f10_ms")<=get("first_shown_client_submit_from_f10_ms")
        assert get("first_shown_paint_from_f10_ms")<=get("first_shown_panel_commit_from_f10_ms")<=get("first_shown_parent_commit_from_f10_ms")<=get("first_shown_from_f10_ms")
        assert get("delivery_from_f10_ms")<=get("handler_from_f10_ms")<=get("accept_from_f10_ms")<=get("text_paint_from_f10_ms")<=get("text_client_submit_from_f10_ms")
        assert get("text_paint_from_f10_ms")<=get("text_panel_commit_from_f10_ms")<=get("text_parent_commit_from_f10_ms")<=get("text_shown_from_f10_ms")
        assert get("first_shown_from_f10_ms")<=get("text_shown_from_f10_ms")
        assert get("first_frame_precommitted_before_delivery")==(
            get("first_shown_parent_commit_from_f10_ms")<get("delivery_from_f10_ms"))
        assert get("first_frame_painted_before_acceptance")==(
            get("first_shown_paint_from_f10_ms")<get("accept_from_f10_ms"))
        assert get("application_accepted_before_first_shown")==(
            get("accept_from_f10_ms")<get("first_shown_from_f10_ms"))
        out["timeline"]=clean
    return out


def summarize(x):
    controls=[describe(row) for row in x["controls"]]
    trials=[describe(row) for row in x["trials"]]
    assert [r["control"] for r in controls]==list(ROUTE["CASES"][:len(controls)])
    assert [r["attempt"] for r in trials]==list(range(1,1+len(trials)))
    assert x["phase"] in ("lab","calibration","controls","scheduled","evaluation","complete")
    early=[r for r in trials if r.get("route")=="menu-before-present"]
    matched=[r["timeline"] for r in early if r.get("timeline_state")=="matched"]
    precommitted=sum(r["first_frame_precommitted_before_delivery"] for r in matched)
    painted=sum(r["first_frame_painted_before_acceptance"] for r in matched)
    stale_after_acceptance=sum(r["fresh_empty_frames_shown_before_text"]>0 for r in matched)
    diagnosed=ROUTE["bool_value"](x["pass"])
    if diagnosed:
        assert len(trials)==len(SWEEP) and len(matched)>=PLAN["MIN_EARLY"] and len(matched)==len(early)
    return {"diagnostic_complete":diagnosed,"phase":x["phase"],"controls":controls,"trials":trials,
            "early_menu_routes":len(early),"early_menu_timing_matched":len(matched),
            "first_shown_precommitted_before_delivery":precommitted,
            "first_shown_painted_before_acceptance":painted,
            "fresh_empty_shown_samples":stale_after_acceptance,
            "exact_release_gate_evaluated":False,"output":"HEADLESS-2","scale":1.25,
            "pre_f10_schedule":"two preregistered F10-to-key timing bands, phase dither only before F10",
            "required_diagnostic_early_joins":PLAN["MIN_EARLY"],"planned_attempts":len(SWEEP),
            "method":"instrumented accepted-state boundary, server synchronized parent commit, compositor presentation"}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("raw",type=Path)
    parser.add_argument("target",type=Path)
    parser.add_argument("qa")
    a=parser.parse_args()
    base={"original_product":PRODUCT,"whole_tree":WHOLE,"crates_tree":APP,"qa_transport":a.qa}
    assert re.fullmatch(r"[a-f0-9]{40}",a.qa)
    assert dict(x.split("=",1) for x in (a.raw/"tree.txt").read_text().splitlines())==base
    elf=(a.raw/"diagnostic-elf.txt").read_text().strip()
    overlay=(a.raw/"diagnostic-overlay.txt").read_text().strip()
    assert re.fullmatch(r"[a-f0-9]{64}",elf) and elf!=EXACT
    assert re.fullmatch(r"[a-f0-9]{64}",overlay)
    path=a.raw/"diagnostic"/"result.json"
    if path.is_file():
        assert path.stat().st_size<=262144
        result=summarize(json.loads(path.read_text()))
        result["complete_receipt"]=True
    else:
        result={"diagnostic_complete":False,"complete_receipt":False,"phase":"runner-before-receipt",
                "exact_release_gate_evaluated":False}
    a.target.write_text(json.dumps({**base,"diagnostic_elf":elf,"overlay_sha256":overlay,
        "previous_exact_elf":EXACT,
        "scope":"instrumented Native Classic only, private Sway/Pixman; no intentional delay after F10",
        "result":result},indent=2,allow_nan=False)+"\n")

if __name__=="__main__":
    main()
