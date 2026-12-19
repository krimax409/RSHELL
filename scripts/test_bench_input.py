#!/usr/bin/env python3
"""Fast non-compositor checks for input fixture interpretation."""
import unittest

from bench_input import BAR_Y, paper_plate, summarize


class InputGateTests(unittest.TestCase):
    def test_start_plate(self):
        rows = [[(12, 12, 12)] * 400 for _ in range(46)]
        for row in rows[10:38]:
            row[155:195] = [(236, 235, 230)] * 40
        self.assertEqual(paper_plate(rows), (175, BAR_Y + 24))

    def test_missing_start_fails(self):
        with self.assertRaises(RuntimeError):
            paper_plate([[(12, 12, 12)] * 400 for _ in range(46)])

    def test_first_menu_does_not_contaminate_the_reopen_distribution(self):
        def event(ms, state):
            return {"path": "key", "menu_state": state, "first_visible": {"latency_ms": ms},
                    "first_actionable_upper_bound": {"latency_ms": ms + 9}}
        report = summarize([{"role": "base", "events": [
            event(900, "first-with-visible-bar"), event(45, "reopen"), event(55, "reopen"),
        ]}])
        self.assertEqual(report["base:key:first_visible"]["p50"], 50)
        self.assertEqual(report["first-with-visible-bar:base:key:first_visible"]["p95"], 900)

    def test_does_not_claim_supported_p99_from_two_samples(self):
        trial = {"role": "base", "events": [
            {"path": "click", "first_visible": {"latency_ms": i},
             "first_actionable_upper_bound": {"latency_ms": i + 5}}
            for i in (15, 21)]}
        seen = summarize([trial])
        self.assertEqual(seen["base:click:first_visible"],
                         {"n": 2, "p50": 18, "p95": 21, "p99": 21, "p99_tail_supported": False})
        self.assertEqual(seen["base:click:first_actionable_upper_bound"]["p50"], 23)


if __name__ == "__main__":
    unittest.main()
