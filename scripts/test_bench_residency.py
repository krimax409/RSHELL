"""Portable checks for the residency diagnostic protocol."""
import unittest
from bench_residency import paired_summary, plan, replay_events


class ResidencyTests(unittest.TestCase):
    def test_orders_alternate_on_same_vm(self):
        self.assertEqual(list(plan(2)), [(1, "base"), (1, "candidate"),
                                        (2, "candidate"), (2, "base")])

    def test_only_hidden_one_second_fixture_has_replay_events(self):
        self.assertEqual(len(replay_events("hidden-autohide", 1)), 180)
        for scenario, pause in (("visible-bar", 1), ("closed-no-bar", 1), ("hidden-autohide", 10)):
            self.assertIsNone(replay_events(scenario, pause))

    def test_summary_does_not_pool_unpaired_runs(self):
        def trial(pair, role, ms):
            return {"role": role, "pair": pair, "reopen": {"latency_ms": ms}, "idle": {}}

        data = [trial(1, "base", 10), trial(1, "candidate", 15),
                trial(2, "candidate", 100), trial(2, "base", 30)]
        row = paired_summary(data)["open_to_visible_ms"]
        self.assertEqual(row["paired_delta"], {"p50": 37.5, "p95": 70, "n": 2})
        with self.assertRaisesRegex(ValueError, "incomplete"):
            paired_summary(data[:-1])
        with self.assertRaisesRegex(ValueError, "duplicate"):
            paired_summary(data + data[:1])


if __name__ == "__main__":
    unittest.main()
