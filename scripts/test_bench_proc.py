"""Isolated kernel-counter fixtures: no live cgroup setup needed."""

from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import bench_proc


def stat(pid, start=100, state="R", user=7, system=5):
    tail = ["0"] * 20
    tail[0], tail[11], tail[12], tail[19] = state, str(user), str(system), str(start)
    return f"{pid} (name ) with ( spaces\nand newline) {' '.join(tail)}\n"


class SamplerTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name)
        self.group = base / "group"
        self.proc = base / "proc"
        self.group.mkdir()
        (self.group / "cgroup.procs").write_text("12\n")
        (self.group / "cpu.stat").write_text("usage_usec 921\nuser_usec 600\n")
        (self.group / "memory.peak").write_text("45678\n")
        self.add_proc(12)

    def add_proc(self, pid, *, resident=10, proportional=7, state="R"):
        directory = self.proc / str(pid)
        directory.mkdir(parents=True)
        (directory / "stat").write_text(stat(pid, state=state))
        (directory / "smaps_rollup").write_text(
            f"Rss: {resident} kB\nPss: {proportional} kB\nPss_Anon: 99 kB\n"
        )

    def read(self):
        return bench_proc.sample(self.group, 12, proc=self.proc)

    def test_child_groups_and_live_processes(self):
        child = self.group / "nested"
        child.mkdir()
        (child / "cgroup.procs").write_text("13\n14\n")
        self.add_proc(13, resident=3, proportional=2)
        self.add_proc(14, state="Z")
        result = self.read()
        self.assertEqual(result["cpu_usage_usec"], 921)
        self.assertEqual(result["daemon_cpu_usec"], 12_000_000 // bench_proc._HZ)
        self.assertEqual(result["pids"], [12, 13])
        self.assertEqual(result["pid_start_ticks"], {12: 100, 13: 100})
        self.assertEqual(result["rss_kib"], 13)
        self.assertEqual(result["pss_kib"], 9)
        self.assertEqual(result["cgroup_memory_peak_bytes"], 45678)
        self.assertEqual(result["reasons"], {})

    def test_unavailable_memory_is_not_zero(self):
        (self.proc / "12" / "smaps_rollup").unlink()
        (self.group / "memory.peak").unlink()
        result = self.read()
        self.assertEqual(result["pids"], [12])
        self.assertEqual(result["cpu_usage_usec"], 921)
        for key in ("rss_kib", "pss_kib", "cgroup_memory_peak_bytes"):
            self.assertIsNone(result[key])
            self.assertIn(key, result["reasons"])

    def test_pid_reuse_after_memory_read(self):
        with patch.object(bench_proc, "_stat", side_effect=[(100, "R", 12), (200, "R", 12)]):
            result = self.read()
        self.assertEqual(result["pids"], [])
        self.assertIsNone(result["daemon_cpu_usec"])
        self.assertIsNone(result["pss_kib"])
        self.assertIn("identity", result["reasons"]["pid:12:stat"])

    def test_membership_race_discards_partial_memory(self):
        with patch.object(bench_proc, "_members", side_effect=[{12}, {12, 33}]):
            result = self.read()
        self.assertEqual(result["pids"], [12])
        self.assertIsNone(result["rss_kib"])
        self.assertIn("changed", result["reasons"]["membership"])

    def test_actual_zero_is_distinguishable(self):
        (self.group / "cpu.stat").write_text("usage_usec 0\n")
        (self.proc / "12" / "smaps_rollup").write_text("Rss: 0 kB\nPss: 0 kB\n")
        result = self.read()
        for key in ("cpu_usage_usec", "rss_kib", "pss_kib"):
            self.assertEqual(result[key], 0)


if __name__ == "__main__":
    unittest.main()
