"""Pure checks for trace attribution and observer metric separation."""
from pathlib import Path
import tempfile
import unittest

from bench_live_edge_gate import read_trace, summaries, switch_metrics, unique_enter


class Gate(unittest.TestCase):
    def test_enter_requires_one_matching_trace_in_same_monotonic_window(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "trace"
            p.write_text('other log\nrshell-wake {"t_ns":101,"event":"edge_enter"}\n'
                         'rshell-wake {"t_ns":108,"event":"spawn"}\n'
                         'rshell-wake {"t_ns":120,"event":"edge_enter"}\n')
            trace = read_trace(p)
        self.assertEqual(unique_enter(trace, 100, 110), 101)
        self.assertIsNone(unique_enter(trace, 100, 130))
        self.assertIsNone(unique_enter(trace, 102, 110))

    def test_summary_does_not_substitute_request_for_wayland_enter(self):
        events = [{"lane": "edge-click", "content": {"capture_end_ns": 10_000_000},
                   "pointer_request_ns": 1_000_000}, {"lane": "edge-click", "miss": "no search"}]
        row = summaries([{"arm": "B", "events": events}])["B"]["edge-click"]
        self.assertEqual(row["edge_enter_ms"]["n"], 0)
        self.assertEqual(row["edge_request_ms"]["p50"], 9.)
        self.assertEqual(row["attempts"], 2)
        self.assertEqual(row["misses"], 1)

    def test_context_switch_result_is_not_wakeup_claim(self):
        data = switch_metrics({(1, 1, 1): [4, 10]}, {(1, 1, 1): [8, 12]}, 2.)
        self.assertEqual(data["voluntary_switches_per_s"], 2.)
        self.assertIsNone(data["exact_wakeups"])


if __name__ == "__main__":
    unittest.main()
