"""Test diagnostic trace and Linux thread accounting helpers."""
import unittest

from profile_github import read_trace, thread_delta


class ProfileTests(unittest.TestCase):
    def test_trace_distinguishes_app_request_and_scope_duration(self):
        rows = [
            "RSHELL-PHASE: 5000000 main.enter",
            "RSHELL-PHASE: 6000000 ipc.bind.begin",
            "RSHELL-PHASE: 8000000 ipc.bind.end",
            "RSHELL-PHASE: 11000000 gpui.app.ready",
            "RSHELL-PHASE: 12000000 bar.fonts.end",
            "RSHELL-PHASE: 15000000 bar.open.begin",
            "RSHELL-PHASE: 18000000 wgpu.first_present.requested",
            "RSHELL-SPAN: 17000000 3000000 wgpu.encode_submit",
        ]
        report = read_trace(rows)
        self.assertEqual(report["startup_ms"]["main_to_present_request"], 13.0)
        self.assertEqual(report["startup_ms"]["ipc_bind"], 2.0)
        self.assertNotIn("fonts", report["startup_ms"])
        self.assertEqual(report["spans"][0]["elapsed_ns"], 3000000)
        with self.assertRaises(RuntimeError):
            read_trace(rows[:2])

    def test_threads_reject_recycled_tid_and_group_lavapipe(self):
        def row(name, runtime_ns, start_ticks=0):
            return {"name": name, "runtime_ns": runtime_ns, "start_ticks": start_ticks}
        a = {1: row("main", 100), 2: row("llvmpipe-0", 0), 3: row("llvmpipe-1", 0),
             4: row("unrelated", 0, 9)}
        b = {1: row("main", 100100), 2: row("llvmpipe-0", 1000000), 3: row("llvmpipe-1", 2000000),
             4: row("recycled", 99999999, 10), 5: row("new", 99)}
        result = thread_delta(a, b)
        self.assertEqual(result["cpu_ms_by_thread_name"], {"main": 0.1, "llvmpipe workers": 3.0})
        self.assertEqual(result["stable_threads"], 3)
        self.assertIsNone(thread_delta(a, None))


if __name__ == "__main__":
    unittest.main()
