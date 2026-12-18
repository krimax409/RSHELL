"""Portable benchmark arithmetic and protocol tests, without the desktop or cgroups."""

from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from bench_github import (ACTIONS, CACHE_MODES, compare, condition_executable, first_frame,
                          configure_gpu_policy, numeric_summary, parse_args, phase_metrics, pixel_difference,
                          probe_adapters, trial_order)


class BenchmarkTests(unittest.TestCase):
    def test_gpu_policy_is_explicit_and_never_inherits_overlay(self):
        env = {"RSHELL_GPU_POLICY": "something-else", "VK_INSTANCE_LAYERS": "overlay",
               "VK_LAYER_MESA_OVERLAY_CONFIG": "frame=1", "VK_DRIVER_FILES": "/icd"}
        configure_gpu_policy(env, "default")
        self.assertEqual(env, {"VK_DRIVER_FILES": "/icd"})
        configure_gpu_policy(env, "vulkan-preferred")
        self.assertEqual(env["RSHELL_GPU_POLICY"], "vulkan-preferred")

    def test_gpu_probe_requires_the_selected_driver(self):
        vk = 'RSHELL-BENCH-GPU: {"software":true,"driver":"llvmpipe","device":"llvmpipe (LLVM)"}'
        gl = 'RSHELL-BENCH-GPU: {"software":true,"driver":"","device":"llvmpipe (LLVM)"}'
        self.assertEqual(len(probe_adapters("catalog update\n" + vk, "llvmpipe")), 1)
        self.assertEqual(len(probe_adapters(gl, "")), 1)
        with self.assertRaises(RuntimeError):
            probe_adapters(gl, "llvmpipe")
        with self.assertRaises(RuntimeError):
            probe_adapters("library mapped; no selected driver", "llvmpipe")

    def test_paired_repeats_switch_role_and_policy_order(self):
        plan = list(trial_order(2))
        self.assertEqual(len(plan), 8)
        self.assertEqual(plan[:2], [(1, "warm_exec", 1, "base"), (1, "warm_exec", 2, "candidate")])
        self.assertEqual(plan[4:6], [(2, "evict_exec_only", 1, "candidate"),
                                    (2, "evict_exec_only", 2, "base")])

    def test_quick_mode_uses_two_warm_pairs_and_keeps_alternating_order(self):
        plan = list(trial_order(2, ("warm_exec",)))
        self.assertEqual(plan, [(1, "warm_exec", 1, "base"), (1, "warm_exec", 2, "candidate"),
                                (2, "warm_exec", 1, "candidate"), (2, "warm_exec", 2, "base")])
        with tempfile.TemporaryDirectory() as work:
            exe = Path(work) / "exe"
            exe.touch(mode=0o700)
            args = [item for name in ("base", "candidate", "pointer", "keyboard", "tray", "out")
                    for item in (f"--{name}", str(exe))]
            args += ["--base-sha", "1" * 40, "--candidate-sha", "2" * 40]
            full = parse_args(args)
            self.assertEqual((full.mode, full.pairs, full.gpu_policy), ("full", 8, "both"))
            quick = parse_args(args + ["--mode", "quick"])
            self.assertEqual((quick.mode, quick.pairs, quick.gpu_policy), ("quick", 2, "default"))
            self.assertEqual((quick.idle_s, quick.interactive_cycles, quick.stress_cycles), (1.0, 2, 2))


        self.assertEqual(numeric_summary(range(1, 21)), {"n": 20, "p50": 10.5, "p95": 19})
        self.assertEqual(numeric_summary([None]), {"n": 0, "p50": None, "p95": None})

    def test_phase_distinguishes_tree_daemon_sampled_memory_and_software_gpu(self):
        start = {"t_ns": 10, "cpu_usage_usec": 10, "daemon_cpu_usec": 8, "daemon_start_ticks": 1,
                 "rss_kib": 100000, "pss_kib": 50000, "launcher_only": True}
        end = {"t_ns": 1000010, "cpu_usage_usec": 510, "daemon_cpu_usec": 358, "daemon_start_ticks": 1,
               "rss_kib": 8000, "pss_kib": None}
        points = [start, {"t_ns": 100, "rss_kib": 9000, "pss_kib": 6400}, end]
        result = phase_metrics(start, end, points)
        self.assertEqual(result["cpu_tree_cores"], 0.5)
        self.assertEqual(result["cpu_daemon_cores"], 0.35)
        self.assertEqual(result["rss_kib_peak_sampled"], 9000)
        self.assertEqual(result["pss_kib_peak_sampled"], 6400)
        self.assertEqual(result["memory_samples"]["pss_kib"], 1)
        self.assertIsNone(result["busiest_gpu_engine_percent"])

    def test_visible_frame_timestamp_is_not_the_command_ack(self):
        class Daemon:
            def poll(self):
                return None

        class Lab:
            services = {"daemon": Daemon()}

        with patch("bench_github.frame_at", side_effect=[(20, 40, False), (50, 90, True)]):
            result = first_frame(Lab(), "menu", "0,0 1x1", bool, 10, 15)
        self.assertEqual(result["ack_ns"], 15)
        self.assertEqual(result["observed_frame_ns"], 90)
        self.assertEqual(result["last_negative_capture_ns"], 40)
        self.assertEqual(result["latency_ms"], 80 / 1e6)

    def test_report_uses_within_pair_differences_not_pooled_runners(self):
        def trial(pair, role, mode, boot_ms):
            boot = {"launcher_spawn_ns": 0, "launcher_spawn_return_ns": 0,
                    "release_ns": 0, "exec_observed_ns": 0, "ipc_observed_ns": 0,
                    "bar": {"latency_ms": boot_ms},
                    "first_menu": {"latency_ms": 20, "observed_frame_ns": 20000000}}
            return {"pair": pair, "role": role, "cache": {"mode": mode, "resident_pages": None},
                    "boot": boot, "phases": {},
                    "inputs": {"interactive": [{"label": a, "latency_ms": 30} for a in ACTIONS]}}

        trials = []
        for mode in CACHE_MODES:
            trials.extend((trial(1, "base", mode, 120), trial(1, "candidate", mode, 130),
                           trial(2, "base", mode, 300), trial(2, "candidate", mode, 330)))
        info = compare(trials)["warm_exec"]["boot.exec_to_bar_ms"]
        self.assertEqual(info["paired_delta"], {"n": 2, "p50": 20, "p95": 30})
        with self.assertRaises(ValueError):
            compare(trials[:-1])
        with self.assertRaisesRegex(ValueError, "duplicate"):
            compare([*trials, trials[0]])
        trials[-1]["runner_fingerprint"] = "different"
        with self.assertRaisesRegex(ValueError, "different runner"):
            compare(trials)

    def test_visual_comparison_does_not_count_blinking_pixels(self):
        black, white, gray = (0, 0, 0), (255, 255, 255), (90, 90, 90)
        base = [[[black, white, black]], [[black, black, black]]]
        candidate = [[[black, gray, white]], [[black, gray, white]]]
        self.assertEqual(pixel_difference(base, candidate), {
            "pixels": 3, "stable_pixels": 2, "different_pixels": 1, "max_channel_delta": 255,
        })
        with self.assertRaisesRegex(ValueError, "frame dimensions"):
            pixel_difference(base, [[[black]]])

    def test_executable_cache_probe_touches_only_owned_file(self):
        with tempfile.TemporaryDirectory() as work:
            exe = Path(work) / "owned"
            exe.write_bytes(b"a" * 32768)
            warm = condition_executable(exe, "warm_exec")
            advised = condition_executable(exe, "evict_exec_only")
            if warm["resident_pages"] is not None:
                self.assertEqual(warm["resident_pages"], warm["pages"])
            self.assertEqual(advised["scope"], "private_executable_inode_only")
            self.assertEqual(exe.stat().st_size, 32768)


if __name__ == "__main__":
    unittest.main()
