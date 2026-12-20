#!/usr/bin/env python3
"""Verify the stock-tray comparison does not hide a missing owner or turn old typed tests green."""
from copy import deepcopy
import unittest

from run_classic_sni_qoi_pair import EARLY, attested_owner, compare_verdict


def owner(*, typed=False):
    return {
        "normal_owner_exit": True, "visible_marker_exit_confirmed": True,
        "initial_routes": {"typed": 0, "legacy": 4 if typed else 0},
        "typed_bodies": 4 if typed else 0,
        "replacement_initial_routes": {"typed": 0, "legacy": 4 if typed else 0},
        "replacement_update_typed": 1 if typed else 0,
        "genuine_color_change": True, "replacement_activate": True,
        "samples": {key: {} for key in (*EARLY, "hidden-after-owner-exit-60s")},
    }


class Routes(unittest.TestCase):
    def test_strictly_stock_or_typed_and_both_lifecycle_results_remain_required(self):
        for typed_route in (False, True):
            with self.subTest(typed_route=typed_route):
                proven = owner(typed=typed_route)
                self.assertTrue(attested_owner(proven, "color", (2, 10, 60), typed_route))
                self.assertFalse(attested_owner(proven, "color", (2, 10, 60), not typed_route))
                for key in ("normal_owner_exit", "visible_marker_exit_confirmed", "genuine_color_change",
                            "replacement_activate", "replacement_update_typed"):
                    broken = deepcopy(proven)
                    del broken[key]
                    self.assertFalse(attested_owner(broken, "color", (2, 10, 60), typed_route), key)
                broken = deepcopy(proven)
                del broken["samples"]["hidden-after-owner-exit-60s"]
                self.assertFalse(attested_owner(broken, "color", (2, 10, 60), typed_route))
                self.assertTrue(attested_owner(broken, "color", (2, 10), typed_route))

    def test_stock_mode_never_waives_memory_or_cpu_ceiling(self):
        def row(delta_mib=0.5, cpu_delta=5):
            return {"errors": [], "rgb_equal": True,
                    "pss_delta_candidate_mib": {phase: delta_mib for phase in EARLY},
                    "cpu_refresh_delta_ms": cpu_delta}
        verdict = compare_verdict([row(), row()])
        self.assertTrue(verdict["complete"] and verdict["rgb_equal"])
        self.assertTrue(verdict["no_hidden_pss_regression_mib"] and verdict["no_refresh_cpu_regression_ms"])
        self.assertFalse(compare_verdict([row(), row(delta_mib=.501)])["no_hidden_pss_regression_mib"])
        self.assertFalse(compare_verdict([row(), row(cpu_delta=5.1)])["no_refresh_cpu_regression_ms"])
        self.assertFalse(compare_verdict([row(), row(cpu_delta=None)])["no_refresh_cpu_regression_ms"])
        self.assertFalse(compare_verdict([row(), {"errors": ["owner missing"]}])["complete"])


if __name__ == "__main__":
    unittest.main()
