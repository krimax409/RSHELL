#!/usr/bin/env python3
"""Join authenticated first-thumbnail stages to actual wp_presentation feedback.

Wayland presentation here is the compositor protocol's feedback on the private
fixture, not the physical scanout clock. Image readback is a distinct metric.
The parser fails closed if a trial only has a screenshot or discarded commits.
"""
import argparse
import json
from pathlib import Path
import re
import sys
import unittest

PROBE = re.compile(r"^classic-first-preview id=(\d+) phase=(\w+) t_ns=(\d+)(?: seq=(\d+))?$", re.M)
TARGET_RECEIPT = re.compile(
    r"^classic-first-preview-target id=(\d+) output=(\S+) address=(\S+) t_ns=(\d+)$", re.M)
PRESENT = re.compile(r"^classic-motion-present seq=(\d+) t_ns=(\d+)$", re.M)
DISCARD = re.compile(r"^classic-motion-discard seq=(\d+)$", re.M)
STAGES = (
    "pointer_received", "dwell_armed", "dwell_elapsed", "worker_dispatch",
    "worker_started", "worker_socket_ready", "registry_ready", "source_selected",
    "capture_buffer_ready", "capture_requested", "capture_ready",
    "thumbnail_scaled", "thumbnail_published", "ui_thumbnail_received",
)


def join(log, probe_id, request_ns, readback_end_ns=None, *,
         expected_output="HEADLESS-1", expected_address="0xcafe"):
    if probe_id <= 0 or request_ns <= 0:
        raise ValueError("the trial needs valid probe and pointer request markers")
    receipts = [(o, a, int(t)) for i, o, a, t in TARGET_RECEIPT.findall(log)
                if int(i) == probe_id]
    if not receipts:
        raise ValueError("missing independent app timings: actual target receipt")
    if len(receipts) != 1 or receipts[0][:2] != (expected_output, expected_address):
        raise ValueError("duplicate or wrong output/task input receipt")
    points, submits, left = {"pointer_received": receipts[0][2]}, {}, None
    for packet, kind, value, seq in PROBE.findall(log):
        if int(packet) != probe_id:
            continue
        stamp = int(value)
        if kind == "pointer_left":
            if left is not None or seq:
                raise ValueError("duplicate or invalid hover departure")
            left = stamp
        elif kind == "popup_commit":
            if not seq or int(seq) in submits:
                raise ValueError("missing or duplicate thumbnail commit sequence")
            submits[int(seq)] = stamp
        elif kind not in STAGES or kind in points or seq:
            raise ValueError(f"duplicate or unknown first-thumbnail phase {kind}")
        else:
            points[kind] = stamp
    if missing := set(STAGES) - points.keys():
        raise ValueError("missing independent app timings: " + ", ".join(sorted(missing)))
    centers = [request_ns, *(points[k] for k in STAGES)]
    if not all(a <= b for a,b in zip(centers,centers[1:])):
        raise ValueError("stale pointer marker or unordered first-thumbnail phases")
    if min(submits.values(),default=0) < points["ui_thumbnail_received"]:
        raise ValueError("no valid image-bearing commit after this thumbnail reached the UI")
    discarded = [int(seq) for seq in DISCARD.findall(log) if int(seq) in submits]
    discards = set(discarded)
    if len(discarded) != len(discards):
        raise ValueError("contradictory duplicate discard feedback")
    delivered = {}
    for seq, when in PRESENT.findall(log):
        seq, when = int(seq), int(when)
        if seq not in submits:
            continue
        if seq in delivered or seq in discards or when < submits[seq]:
            raise ValueError("contradictory compositor feedback for this thumbnail")
        delivered[seq] = when
    if not delivered:
        raise ValueError("no actually presented preview frame for this hover")
    seq, show_ns = min(delivered.items(),key=lambda item:item[1])
    if left is not None and left < show_ns:
        raise ValueError("pointer departed from the measured hover before presentation")
    points["first_presented_commit"] = submits[seq]
    points["presented"] = show_ns
    phases = ["pointer_request", *STAGES, "first_presented_commit", "presented"]
    points["pointer_request"] = request_ns
    result = {
        "probe": probe_id, "presented_seq": seq, "discarded_seqs": sorted(discards),
        "stamps_monotonic_ns": points,
        "true_first_hover_to_present_ms": (show_ns-points["pointer_received"])/1e6,
        "pointer_request_to_present_upper_ms": (show_ns-request_ns)/1e6,
        "phase_ms": {f"{a}→{b}":(points[b]-points[a])/1e6 for a,b in zip(phases,phases[1:])},
        "scope": "App receipt to actual private compositor wp_presentation, not physical scanout."
    }
    if readback_end_ns is not None:
        if readback_end_ns < request_ns:
            raise ValueError("readback precedes the observer's own request")
        result["screenshot_upper_ms_from_request"] = (readback_end_ns-request_ns)/1e6
        result["readback_end_relative_to_presentation_ms"] = (readback_end_ns-show_ns)/1e6
    return result


class TestFirstPreview(unittest.TestCase):
    def trace(self):
        return ("classic-first-preview-target id=1 output=HEADLESS-1 address=0xcafe t_ns=2000000\n"
                + "\n".join(f"classic-first-preview id=1 phase={kind} t_ns={n*1_000_000}"
                            for n,kind in enumerate(STAGES[1:],3)) + "\n")

    def test_rejects_other_output_or_task_and_duplicate_receipt(self):
        for log in (self.trace().replace("HEADLESS-1", "HEADLESS-2"),
                    self.trace().replace("0xcafe", "0xdead"),
                    self.trace() + self.trace().splitlines()[0] + "\n"):
            with self.assertRaisesRegex(ValueError, "duplicate or wrong"):
                join(log, 1, 1_000_000)

    def test_rejects_departed_epoch_and_ignores_different_epoch(self):
        log = (self.trace() + "classic-first-preview id=1 phase=popup_commit t_ns=18000000 seq=8\n"
               "classic-motion-present seq=8 t_ns=20000000\n")
        join(log + "classic-first-preview id=2 phase=pointer_left t_ns=5000000\n", 1, 1_000_000)
        with self.assertRaisesRegex(ValueError, "departed"):
            join(log + "classic-first-preview id=1 phase=pointer_left t_ns=5000000\n", 1, 1_000_000)

    def test_rejects_thumbnail_consumed_before_publication(self):
        with self.assertRaisesRegex(ValueError, "unordered"):
            join(self.trace().replace("ui_thumbnail_received t_ns=15000000",
                                      "ui_thumbnail_received t_ns=10000000"), 1, 1_000_000)

    def test_decouples_readback_and_actual_presentation(self):
        log = self.trace() + (
            "classic-first-preview id=1 phase=popup_commit t_ns=18000000 seq=8\n"
            "classic-motion-discard seq=8\n"
            "classic-motion-present seq=99 t_ns=19000000\n"
            "classic-first-preview id=1 phase=popup_commit t_ns=20000000 seq=9\n"
            "classic-motion-present seq=9 t_ns=22000000\n"
        )
        x=join(log,1,1_000_000,41_000_000)
        self.assertEqual(x["true_first_hover_to_present_ms"],20.0)
        self.assertEqual(x["phase_ms"]["first_presented_commit→presented"],2.0)
        self.assertEqual(x["screenshot_upper_ms_from_request"],40.0)
        self.assertEqual(x["discarded_seqs"],[8])

    def test_screenshot_alone_cannot_pass(self):
        with self.assertRaisesRegex(ValueError,"no actually presented"):
            join(self.trace()+"classic-first-preview id=1 phase=popup_commit t_ns=18000000 seq=8\n"
                 "classic-motion-discard seq=8\n",1,1_000_000,41_000_000)

    def test_stale_pointer_or_other_hover_cannot_pass(self):
        with self.assertRaisesRegex(ValueError,"stale pointer"):
            join(self.trace(),1,3_000_000)
        with self.assertRaisesRegex(ValueError,"missing independent"):
            join(self.trace(),2,1_000_000)

    def test_duplicate_feedback_is_not_valid_timing(self):
        with self.assertRaisesRegex(ValueError,"contradictory"):
            join(self.trace()+"classic-first-preview id=1 phase=popup_commit t_ns=18000000 seq=8\n"
                 "classic-motion-discard seq=8\nclassic-motion-present seq=8 t_ns=20000000\n",
                 1,1_000_000,41_000_000)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test",action="store_true")
    parser.add_argument("--log",type=Path)
    parser.add_argument("--id",type=int)
    parser.add_argument("--request-ns",type=int)
    parser.add_argument("--readback-end-ns",type=int)
    a=parser.parse_args()
    if a.self_test:
        return int(not unittest.main(argv=[sys.argv[0]],exit=False).result.wasSuccessful())
    if a.log is None or a.id is None or a.request_ns is None:
        parser.error("log, trial id and pointer request receipt are required")
    print(json.dumps(join(a.log.read_text(errors="replace"),a.id,a.request_ns,a.readback_end_ns),
                     indent=2,ensure_ascii=False,allow_nan=False))
    return 0


if __name__=="__main__":
    raise SystemExit(main())
