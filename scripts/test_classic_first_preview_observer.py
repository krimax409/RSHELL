#!/usr/bin/env python3
"""Exercise the fail-closed paired observer gate without opening any Wayland socket."""
import unittest

from bench_classic_first_preview_actual import MODES, ROLES, tolerance


def samples(blocks, repeats, *, screenshot_delta=0.0, different_rgb=False):
    for role in ROLES:
        for block in range(1, blocks + 1):
            for i in range(repeats):
                parity = (i + block) % 2
                for j, mode in enumerate(MODES if parity else MODES[::-1]):
                    candidate = role == "candidate"
                    yield {
                        "role": role,
                        "block": block,
                        "index": i * len(MODES) + j,
                        "mode": mode,
                        "color": "A" if parity else "B",
                        "true_first_hover_to_present_ms": 480.0,
                        "pointer_request_to_present_upper_ms": 483.0,
                        "screenshot_upper_ms_from_request": 490.0 + (screenshot_delta if candidate else 0.0),
                        "phase_ms": {"pointer→dwell": 0.25},
                        "stable_content_rgb_sha256": "wrong" if candidate and different_rgb else "same",
                    }


class PairedObserver(unittest.TestCase):
    def test_exact_paired_40_gives_a_verdict(self):
        verdict = tolerance(list(samples(4, 10)), 4, 10)
        self.assertTrue(all(entry["pass"] for entry in verdict.values()))
        self.assertIsNone(verdict["actual-only"]["retained_original_readback_gate"])

    def test_a_smaller_preflight_never_produces_a_verdict(self):
        verdict = tolerance(list(samples(2, 2)), 2, 2)
        for entry in verdict.values():
            self.assertFalse(entry["gate_eligible"])
            self.assertIsNone(entry["pass"])

    def test_duplicate_cannot_stand_in_for_missing_trial(self):
        rows = list(samples(4, 10))
        rows[-1] = rows[0]
        with self.assertRaisesRegex(RuntimeError, "duplicate, missing or unexpected"):
            tolerance(rows, 4, 10)

    def test_screenshot_regression_still_fails_with_identical_presentation(self):
        verdict = tolerance(list(samples(4, 10, screenshot_delta=17.0)), 4, 10)
        self.assertTrue(verdict["actual-only"]["pass"])
        self.assertTrue(verdict["original-poll"]["same_true_present_gate"])
        self.assertFalse(verdict["original-poll"]["retained_original_readback_gate"])
        self.assertFalse(verdict["original-poll"]["pass"])

    def test_rgb_regression_still_fails_with_identical_timing(self):
        verdict = tolerance(list(samples(4, 10, different_rgb=True)), 4, 10)
        self.assertFalse(any(entry["pass"] for entry in verdict.values()))


if __name__ == "__main__":
    unittest.main()
