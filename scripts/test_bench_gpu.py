"""DRM fixtures exercise benchmark telemetry without needing a GPU."""
import tempfile
import unittest
from pathlib import Path

from bench_gpu import delta, sample


class TestBenchGPU(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.proc = Path(tmp.name)

    def fd(self, pid, fd, *, driver="amdgpu", device="0000:03:00.0", client=7, counters=""):
        path = self.proc / str(pid) / "fdinfo" / str(fd)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            f"drm-driver:\t{driver}\ndrm-pdev:\t{device}\ndrm-client-id:\t{client}\n" + counters
        )
        return path

    def snap(self, *pids, renderer="hardware"):
        return sample(list(pids), renderer, proc=self.proc)

    def test_cpu_software_never_reads_or_reports_vram(self):
        self.fd(42, 3, counters="drm-resident-vram: 42 MiB\n")
        software = self.snap(42, renderer="software-lavapipe")
        self.assertIsNone(software["resident_vram_bytes"])
        self.assertFalse(software["available"])
        self.assertEqual(delta(software, software, 1000)["reason"], "software_renderer_uses_cpu")

    def test_shared_clients_dedup_and_do_not_mix_devices_or_other_processes(self):
        for pid, fd in [(12, 3), (12, 5), (21, 4)]:
            self.fd(pid, fd, counters="drm-resident-vram: 2 MiB\n")
        self.fd(21, 5, device="0000:07:00.0", counters="drm-memory-vram: 32 KiB\n")
        self.fd(88, 6, counters="drm-resident-vram: 500 MiB\n")
        snapshot = self.snap(21, 12, 21)
        self.assertEqual(len(snapshot["clients"]), 2)
        self.assertEqual(snapshot["resident_vram_bytes"], 2 * 1024**2 + 32 * 1024)

    def test_intel_vram_is_device_local_and_not_double_counted(self):
        fixtures = {
            "i915": "drm-resident-local0: 12 KiB\ndrm-resident-local1: 20 KiB\n",
            "xe": "drm-resident-vram0: 12 KiB\ndrm-resident-vram1: 20 KiB\n",
            "amdgpu": "drm-resident-vram: 32 KiB\ndrm-memory-vram: 32 KiB\n",
        }
        for driver, counters in fixtures.items():
            with self.subTest(driver=driver):
                self.fd(42, 1, driver=driver, counters=counters + "drm-resident-system: 9 GiB\n")
                self.assertEqual(self.snap(42)["resident_vram_bytes"], 32 * 1024)

    def test_total_or_system_and_cycles_are_not_resident_or_engine_ns(self):
        self.fd(42, 1, driver="xe", counters=(
            "drm-resident-system: 4 GiB\ndrm-total-vram0: 1 MiB\ndrm-cycles-render: 840\n"
        ))
        before = self.snap(42)
        self.assertIsNone(before["resident_vram_bytes"])
        self.assertEqual(before["vram_reason"], "resident_device_local_memory_not_exported")
        self.assertEqual(delta(before, before, 1000)["reason"], "engine_counters_not_exported")

    def test_utilization_counts_ns_and_capacity_per_device_and_engine(self):
        def counters(gfx, dma):
            return f"drm-engine-gfx: {gfx} ns\ndrm-engine-capacity-gfx: 2\ndrm-engine-dma: {dma} ns\n"
        for fd, client in [(1, 7), (2, 8)]:
            self.fd(42, fd, client=client, counters=counters(100, 25))
        before = self.snap(42)
        for fd, client in [(1, 7), (2, 8)]:
            self.fd(42, fd, client=client, counters=counters(170, 25))
        report = delta(before, self.snap(42), 100)
        self.assertTrue(report["available"])
        engines = {row["engine"]: row for row in report["engines"]}
        self.assertEqual(engines["gfx"]["busy_ns"], 140)
        self.assertEqual(engines["gfx"]["utilization_percent"], 70)
        self.assertEqual(engines["dma"]["utilization_percent"], 0)

    def test_missing_and_reset_counters_report_unavailable(self):
        self.fd(42, 1, counters="drm-engine-gfx: 120 ns\ndrm-engine-dma: 0 ns\n")
        before = self.snap(42)
        self.fd(42, 1, counters="drm-engine-gfx: 20 ns\n")
        report = delta(before, self.snap(42), 100)
        self.assertFalse(report["available"])
        self.assertEqual(
            {row["reason"] for row in report["engines"]},
            {"engine_counter_missing", "engine_counter_decreased"},
        )
        self.assertTrue(all(row["utilization_percent"] is None for row in report["engines"]))

    def test_unavailable_driver_missing_device_and_process_visibility(self):
        self.fd(42, 1, driver="nvidia-drm", counters="drm-resident-vram: 128 MiB\n")
        self.assertEqual(self.snap(42)["reason"], "driver_not_supported:nvidia-drm")
        self.fd(42, 1, device="")
        self.assertEqual(self.snap(42)["reason"], "missing_device_or_client_id")
        self.assertEqual(self.snap(43)["reason"], "target_fdinfo_unreadable")

    def test_counter_above_capacity_and_client_churn(self):
        self.fd(42, 1, counters="drm-engine-gfx: 0 ns\n")
        before = self.snap(42)
        self.fd(42, 1, counters="drm-engine-gfx: 110 ns\n")
        report = delta(before, self.snap(42), 100)
        self.assertEqual(report["engines"][0]["reason"], "outside_engine_capacity")
        self.fd(42, 2, client=8, counters="drm-engine-gfx: 10 ns\n")
        self.assertEqual(delta(before, self.snap(42), 100)["reason"], "target_drm_clients_changed")


if __name__ == "__main__":
    unittest.main()
