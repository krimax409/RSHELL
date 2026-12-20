#!/usr/bin/env python3
"""Summarize an instrumented hosted probe without conflating observation and presentation."""
import json
from pathlib import Path
import re
import statistics
import sys

out = Path(sys.argv[1])
report = {"scope": "instrumented native CPU preview; private Sway/Pixman; four samples, no p95",
          "scales": {}, "pass": True}
for scale in ("1.0", "1.25"):
    rows = []
    errors = []
    for n in range(1,5):
        d = out/f"block-{n}"/scale/"preview"
        try:
            frame = json.loads((d/"result.json").read_text())
            receipt = json.loads((d/"preview-first-stage-receipts.log").read_text())
            if not (receipt["verified_monotonic_stages"] and frame["short_hover_no_capture"]
                    and frame["card_focus_and_close_request"]):
                raise ValueError("unverified renderer stages or missing real pixels/actions")
            trace = receipt["trace"]
            pointer = int(re.search(r"pointer_ns=(\d+)",trace["intent"]["details"])[1])
            if not receipt["pointer_fifo_request_ns"] <= pointer <= trace["intent"]["t_ns"]:
                raise ValueError("could not correlate the real hovered task to this frame")

            def stamp(name):
                return trace[name]["t_ns"]

            def step(before, after):
                return (stamp(after)-stamp(before))/1e6

            rendered = receipt["presentation_ns"]
            observed = receipt["observer_attempts"]
            rows.append({
              "actual_hover_to_present_ms": (rendered-pointer)/1e6,
              "requested_hover_to_present_ms": (rendered-receipt["pointer_fifo_request_ns"])/1e6,
              "hover_to_intent_ms": (stamp("intent")-pointer)/1e6,
              "intent_dwell_ms": step("intent","deadline-reached"),
              "deadline_to_connection_attempt_ms": step("deadline-reached","connect-start"),
              "connection_and_peer_checks_ms": step("connect-start","verified-capture-start"),
              "first_source_capture_and_resize_ms": step("verified-capture-start","first-worker-thumbnail"),
              "worker_to_app_ms": step("first-worker-thumbnail","first-ui-thumbnail"),
              "popup_prepare_and_commit_ms": step("first-ui-thumbnail","popup-commit"),
              "popup_commit_to_present_ms": (rendered-stamp("popup-commit"))/1e6,
              "present_to_confirming_screenshot_capture_end_ms": (observed[-1]["capture_end_ns"]-rendered)/1e6,
              "negative_capture_count":len(observed)-1,
              "observer_negative_png_decode_ms":sum(r["decode_end_ns"]-r["capture_end_ns"]
                                                     for r in observed if not r["matched"])/1e6,
            })
        except (OSError,ValueError,TypeError,KeyError,IndexError) as err:
            errors.append({"block":n,"error":str(err)})
    metrics = {k: {"median":statistics.median(v[k] for v in rows),
                   "max":max(v[k] for v in rows)} for k in rows[0]} if rows else {}
    report["scales"][scale] = {"samples":rows,"summary":metrics,"errors":errors}
    report["pass"] &= len(rows) == 4 and not errors
(out/"stage-summary.json").write_text(json.dumps(report,indent=2,allow_nan=False)+"\n")
print(json.dumps(report,indent=2))
raise SystemExit(not report["pass"])
