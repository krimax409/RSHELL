"""Whitelist public exact-ELF results: never include raw Wayland I/O or surface IDs."""
import argparse
import json
import math
from pathlib import Path
import re

PRODUCT="53ba1b5e78afc0a00401abe5947c3a2427e18c0b"
WHOLE="d559a8e0a548edfe921375a21ca6f3ad66985a4a"
APP="7dfff61af3d46e0ac0aa87d4892dd8c97f654d03"
ELF="31260ebc779911b1e441ade25b16d065256c1930289fcd72d9cf29726dc70872"
ROUTES=frozenset(("menu-before-present","menu-after-present","old-focus",
                  "no-delivery-observed","ambiguous-delivery","other-or-unproven-focus"))
BOOLS=("wire_accept_upper_bound_before_present","first_frame_had_text","first_symbol_exact","accepted_before_present_proved",
       "glyph_observation_failed","correct_result","query_observation_failed")
TIMES=("wire_accept_set_from_f10_ms","wire_accept_commit_from_f10_ms","actual_request_from_f10_ms","focus_from_f10_ms","first_present_from_f10_ms",
       "delivery_from_f10_ms","nonempty_submit_from_f10_ms")
PHASES=frozenset(("center","bar-hitbox","center-focus-present","pair","menu-focus","menu-present",
                  "route","glyph","timeline","query","menu-close","complete"))
CASES=("old-cross-check","late-cross-check")
NEEDED=6
EARLY=3


def bool_value(v):
    assert type(v) is bool
    return v


def ms_value(v):
    assert type(v) in (float,int) and math.isfinite(v) and abs(v)<30000
    return v


def item(x, max_attempts=NEEDED):
    out={}
    if "attempt" in x:
        n=x["attempt"]
        assert type(n) is int and 1<=n<=max_attempts and "control" not in x
        out["attempt"]=n
    else:
        assert x["control"] in CASES
        out["control"]=x["control"]
    offset=x["offset_us"]
    assert type(offset) is int and 0<=offset<=80000
    out["offset_us"]=offset
    assert x["phase"] in PHASES
    out["phase"]=x["phase"]
    for k in BOOLS:
        if k in x: out[k]=bool_value(x[k])
    for k in TIMES:
        if k in x: out[k]=ms_value(x[k])
    if "route" in x:
        route=x["route"]
        assert route in ROUTES
        out["route"]=route
        if "delivery_from_f10_ms" in out:
            assert out["delivery_from_f10_ms"]>=out["actual_request_from_f10_ms"]>=0
        if route=="menu-before-present":
            assert out["delivery_from_f10_ms"]<out["first_present_from_f10_ms"]
        elif route=="menu-after-present":
            assert out["delivery_from_f10_ms"]>=out["first_present_from_f10_ms"]
    if "wire_accept_set_from_f10_ms" in out:
        assert out["route"] in ("menu-before-present","menu-after-present")
        assert out["delivery_from_f10_ms"] <= out["wire_accept_set_from_f10_ms"] <= out["wire_accept_commit_from_f10_ms"]
        assert out["wire_accept_upper_bound_before_present"] == (out["wire_accept_set_from_f10_ms"] < out["first_present_from_f10_ms"])
    if "nonempty_submit_from_f10_ms" in out:
        assert out["route"] in ("menu-before-present","menu-after-present")
        assert out["nonempty_submit_from_f10_ms"]>=out["delivery_from_f10_ms"]
    if out.get("accepted_before_present_proved") is True:
        assert out["first_symbol_exact"] is True and out["route"]=="menu-before-present"
        assert out["delivery_from_f10_ms"]<=out["nonempty_submit_from_f10_ms"]<out["first_present_from_f10_ms"]
    return out


def summarize(x):
    controls=[item(v) for v in x["controls"]]
    trials=[item(v) for v in x["trials"]]
    assert [v["control"] for v in controls]==list(CASES[:len(controls)])
    assert [v["attempt"] for v in trials]==list(range(1,1+len(trials)))
    assert x["phase"] in ("lab","calibration","controls","scheduled","evaluation","complete")
    passed=bool_value(x["pass"])
    tally={route:sum(v.get("route")==route for v in trials) for route in sorted(ROUTES)}
    early=sum(v.get("accepted_before_present_proved") is True for v in trials)
    if passed:
        assert len(trials)==NEEDED and early>=EARLY
        assert all(v.get("first_symbol_exact") is True and v.get("correct_result") is True for v in trials)
    return {"passed":passed,"phase":x["phase"],"controls":controls,"trials":trials,
            "required_trials":NEEDED,"required_accepted_before_first_display":EARLY,
            "actual_routes":tally,"accepted_before_first_present_proved":early,
            "output":"HEADLESS-2","scale":1.25,
            "method":"server wl_keyboard recipient and clock, exact ELF render-submit upper bound, non-discarded Wayland presented",
            "direct_app_accept_timestamp_available":False,"compositor_observer_present":True}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("raw",type=Path)
    parser.add_argument("target",type=Path)
    parser.add_argument("qa")
    a=parser.parse_args()
    base={"original_product":PRODUCT,"whole_tree":WHOLE,"crates_tree":APP,"qa_transport":a.qa}
    assert re.fullmatch(r"[a-f0-9]{40}",a.qa)
    assert dict(x.split("=",1) for x in (a.raw/"tree.txt").read_text().splitlines())==base
    elf=(a.raw/"elf.txt").read_text().strip()
    assert re.fullmatch(r"[a-f0-9]{64}",elf)
    path=a.raw/"scheduled"/"result.json"
    if path.is_file():
        assert elf==ELF
        assert path.stat().st_size<=65536
        result=summarize(json.loads(path.read_text()))
        result["complete_receipt"]=True
    else:
        result={"passed":False,"complete_receipt":False,
                "phase":"native-elf" if elf!=ELF else "runner-before-receipt"}
    a.target.write_text(json.dumps({**base,"native_elf":elf,"expected_previous_elf":ELF,
        "scope":"private Sway/Pixman; real Wayland route; native ELF unchanged; no user input or device", "result":result},
        indent=2,allow_nan=False)+"\n")

if __name__=="__main__":
    main()
