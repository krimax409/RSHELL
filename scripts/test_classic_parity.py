"""Pure parity observer fixtures; no compositor or socket binds."""
import ctypes
import importlib.util
import inspect
from pathlib import Path
import socket
import unittest

import bench_github
import ui_lab

from bench_classic_parity import LAUNCH_KEY, anchored, block_order, correlate_presentation, first_menu_leaf, masks, native_budget, native_output_view, summary, visual_score

from bench_classic_motion import evidence, motion_trace
from bench_classic_parity import (F10_FIXTURE_KEYS, check_click_pacing, hotkey_script,
                                  native_ab_metrics, start_deliveries)


class Parity(unittest.TestCase):
    def test_checked_in_lab_and_gate_entry_contract(self):
        inspect.signature(ui_lab.open_lab).bind(
            "/abs/start-menu", pointer="/abs/vpointer", keyboard="/abs/vkeyboard",
            tray="/abs/tray", second_output=True, prepare_fixture=lambda *_: None,
            defer_daemon=True, output_scale=1.25, artifacts="/out")
        inspect.signature(bench_github.gated_launch).bind(
            None, None, None, command=["/abs/native", "--classic-lab"])

    def test_f10_wrapper_forwards_only_existing_private_session_proofs(self):
        env = {key: f"fixture-{key.lower()}" for key in F10_FIXTURE_KEYS}
        env.update(GITHUB_ACTIONS="unforwarded", RUNNER_ENVIRONMENT="unforwarded", HOME="unforwarded")
        env["XDG_CONFIG_HOME"] = "/tmp/private path"
        cli = ["/nix/store/pkg/bin/start-menu", "toggle", "--classic-lab"]
        script = hotkey_script(cli, env, "/tmp/private path/hotkey.log")
        self.assertIn("export XDG_CONFIG_HOME='/tmp/private path'", script)
        self.assertIn("exec /nix/store/pkg/bin/start-menu toggle --classic-lab", script)
        self.assertIn(">>'/tmp/private path/hotkey.log' 2>&1", script)
        self.assertEqual(len([s for s in script.splitlines() if s.startswith("export ")]),
                         len(F10_FIXTURE_KEYS))
        self.assertNotIn("unforwarded", script)
        self.assertNotIn("export", hotkey_script(cli[:-1], env, "/tmp/log"))
        del env["RSHELL_CLASSIC_LAB_HYPR_PID"]
        with self.assertRaisesRegex(RuntimeError, "unverified private F10 fixture"):
            hotkey_script(cli, env, "/tmp/log")

    def test_fake_ipc_survives_peer_probe_and_disconnected_request(self):
        path = Path(__file__).with_name("fake-hyprland.py")
        spec = importlib.util.spec_from_file_location("fake_hyprland", path)
        peer = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(peer)
        peer.state = {"monitors": [{"id": 0}]}
        for command in (b"", b"j/monitors", b"\xff"):
            listener, client = socket.socketpair()
            with listener, client:
                if command:
                    client.sendall(command)
                client.close()
                peer.answer_request(listener)
        listener, client = socket.socketpair()
        with listener, client:
            client.settimeout(1)
            client.sendall(b"j/monitors")
            peer.answer_request(listener)
            self.assertEqual(client.recv(1024), b'[{"id": 0}]')

    def test_launcher_uses_the_xkb_return_keysym(self):
        try:
            xkb = ctypes.CDLL("libxkbcommon.so.0")
        except OSError:
            self.skipTest("XKB runtime not installed")
        lookup = xkb.xkb_keysym_from_name
        lookup.argtypes = [ctypes.c_char_p, ctypes.c_uint]
        lookup.restype = ctypes.c_uint
        self.assertEqual(lookup(LAUNCH_KEY.encode("ascii"), 0), 0xff0d)

    def test_native_ab_does_not_substitute_readback_for_real_present(self):
        def row(role):
            return dict(role=role, motion={"quiescence": None if role.endswith("control") else True},
                        warm_hidden=dict(pss_kib_median_sampled=4000,rss_kib_median_sampled=5000,cpu_tree_cores=0.),
                        events=[dict(lane="START", edge_request_ns=10, bar=dict(
                            wayland_enter_ns=20, present_ns=2_000_020, capture_end_ns=90_000_010)),
                        dict(lane="F10"), dict(lane="toggle")])
        a,b = row("native_control"), row("native_candidate")
        a["events"][0]["bar"]["present_ns"] = 82_000_020
        good = native_ab_metrics([a,b], 1, 1)
        self.assertTrue(good["pass"])
        self.assertEqual(good["arms"]["native_candidate"]["interactive_lane_passes"],
                         {"START": 1, "F10": 1, "toggle": 1})
        b["events"][1]["miss"] = "missing first glyph"
        self.assertFalse(native_ab_metrics([a,b], 1, 1)["pass"])
        del b["events"][1]["miss"]
        b["warm_hidden"]["pss_kib_median_sampled"] = 20 * 1024 + 1
        self.assertFalse(native_ab_metrics([a,b], 1, 1)["pass"])
        b["warm_hidden"]["pss_kib_median_sampled"] = 20 * 1024
        self.assertTrue(native_ab_metrics([a,b], 1, 1)["pass"])
        b["events"][0]["bar"]["present_ns"] = 82_000_020
        self.assertFalse(native_ab_metrics([a,b], 1, 1)["pass"])
        b["events"][0]["bar"].pop("present_ns")
        self.assertFalse(native_ab_metrics([a,b], 1, 1)["pass"])

    def test_start_stress_is_paced_from_delivery_and_never_queues_t_ahead_of_click(self):
        trace = b"pointer-start t_ns=1000000000\nnoise t_ns=2200000000\npointer-start t_ns=2250000000\n"
        self.assertEqual(start_deliveries(trace, 2200000000), [2250000000])
        self.assertFalse(check_click_pacing(2250000000, 2249999999, 33))
        self.assertFalse(check_click_pacing(2250000000, 2282999999, 33))
        self.assertTrue(check_click_pacing(2250000000, 2283000000, 33))
        self.assertTrue(check_click_pacing(2250000000, 2291000000, 33))
        self.assertFalse(check_click_pacing(2250000000, 2291000001, 33))

    def test_motion_commit_evidence_counts_hidden_menu_and_unmatched_present_distinctly(self):
        text = "\n".join([
            "classic-motion-frame t_ns=100 surface=bar output=HD-1 seq=1 phase=reveal reason=input damage_px=45",
            "classic-motion-frame t_ns=150 surface=bar output=HD-1 seq=2 phase=hover reason=animation damage_px=5",
            "classic-motion-frame t_ns=250 surface=menu output=HD-1 seq=3 phase=focus reason=input damage_px=5",
            "classic-motion-frame t_ns=350 surface=bar output=HD-1 seq=4 phase=active reason=state damage_px=5",
            "classic-motion-frame t_ns=500 surface=popup output=- seq=5 phase=hidden reason=state damage_px=5",
            "classic-motion-present seq=1 t_ns=105",
            "classic-motion-present seq=90 t_ns=180",
            "classic-motion-discard seq=3",
        ])
        events = motion_trace(text, 50, 900, "HD-1")
        info = evidence(events, dict(wake=(90,120),hover=(130,200),focus=(200,300),
                                     active=(300,400),idle=(450,800)))
        self.assertTrue(info["trace_coverage"])
        self.assertEqual(info["frame_counts"]["idle"], 1)
        self.assertEqual(info["idle_commits"][0]["surface"], "popup")
        self.assertEqual(info["matched_presented_frames"], 1)
        self.assertEqual(info["matched_discarded_frames"], 1)

    def test_schedule(self):
        order = [a for n in (1, 2, 3, 4) for a in block_order(n)]
        self.assertEqual(order, "gpui native native gpui gpui native native gpui".split())

    def test_anchored_visual_rejects_moved_feature(self):
        bg, ink = (0, 0, 0, 255), (236, 235, 230, 255)
        a = [[ink, bg, bg], [bg, bg, bg]]
        b = [[bg, ink, bg], [bg, bg, bg]]
        metric = visual_score([a, a], [b, b], (0, 0, 1152, 800))
        self.assertEqual(metric["stable_pixels"], 6)
        self.assertEqual(metric["different_pixels"], 2)

    def test_masks_not_caret_and_reject_wrong_input(self):
        def forms(c):
            return [[[c]*16+[(0, 0, 0)]], [[c]*16+[(5, 5, 5)]]]
        samples = {"t": forms((3, 4, 5)), "r": forms((9, 8, 7)), "": forms((0, 0, 0))}
        match = masks(samples, "t", ("r", ""))
        self.assertTrue(match(samples["t"][1]))
        self.assertFalse(match(samples["r"][0]))

    def test_first_menu_leaf_requires_new_visible_header(self):
        black, ink = (0, 0, 0), (236, 235, 230)
        before = [[black] * 200 for _ in range(90)]
        after = [row[:] for row in before]
        for y in range(10, 25):
            after[y][40:169] = [ink] * 129
        self.assertIsNone(first_menu_leaf(before, before, 1))
        self.assertEqual(first_menu_leaf(before, after, 1), (104, 55))

    def test_fractional_edges_map_to_same_pixels(self):
        f = [[(i, j, 0, 255) for i in range(10)] for j in range(10)]
        self.assertEqual(anchored(f, (576, 400, 576, 400))[0][0], (5, 5, 0))

    def test_native_budgets_are_strict_and_do_not_hide_missing_samples(self):
        def row(pss, ms):
            return {"role": "native", "hidden": {"pss_kib_median_sampled": pss},
                    "warm_hidden": {"pss_kib_median_sampled": pss},
                    "events": [{"lane": "START", "edge_request_ns": 10_000_000,
                                "bar": {"capture_end_ns": 10_000_000 + ms * 1_000_000}}]}
        passing = native_budget([row(20 * 1024, 99)], 1, 1)
        self.assertTrue(passing["hidden_pss_kib"]["pass"])
        self.assertTrue(passing["edge_p95_ms"]["pass"])
        failing = native_budget([row(20 * 1024 + 1, 100)], 1, 1)
        self.assertFalse(failing["hidden_pss_kib"]["pass"])
        self.assertFalse(failing["edge_p95_ms"]["pass"])
        after = row(12 * 1024, 80)
        after["warm_hidden"] = {"pss_kib_median_sampled": 21 * 1024}
        self.assertFalse(native_budget([after], 1, 1)["hidden_pss_kib"]["pass"])
        del after["warm_hidden"]
        self.assertFalse(native_budget([after], 1, 1)["hidden_pss_kib"]["pass"])
        missing = native_budget([row(None, 80)], 1, 2)
        self.assertFalse(missing["hidden_pss_kib"]["pass"])
        self.assertFalse(missing["edge_p95_ms"]["pass"])

    def test_only_unique_monotonic_presentation_inside_confirmed_readback(self):
        row = {"events": [{"lane": "START", "edge_request_ns": 10,
                           "bar": {"capture_end_ns": 110}},
                          {"lane": "START", "edge_request_ns": 200,
                           "bar": {"capture_end_ns": 270}}]}
        correlate_presentation(row, "\n".join([
            "classic-edge-presentation clock=monotonic enter_ns=18 present_ns=95 flags=Vsync",
            "classic-edge-presentation clock=realtime enter_ns=20 present_ns=95 flags=Vsync",
            "classic-edge-presentation clock=monotonic enter_ns=18 present_ns=130 flags=Vsync",
            "classic-edge-presentation clock=monotonic enter_ns=205 present_ns=258 flags=Vsync",
            "classic-edge-presentation clock=monotonic enter_ns=208 present_ns=264 flags=Vsync"]))
        self.assertEqual(row["events"][0]["bar"]["present_ns"], 95)
        self.assertNotIn("present_ns", row["events"][1]["bar"])

    def test_secondary_scene_proof_ignores_first_output_and_stale_frames(self):
        trace = "\n".join([
            "classic-bar output=HEADLESS-1 visible=true t_ns=72 workspace=100 tasks=0",
            "classic-bar output=HEADLESS-2 visible=false t_ns=74 workspace=99 tasks=28",
            "classic-bar output=HEADLESS-2 visible=true t_ns=70 workspace=100 tasks=0",
            "classic-bar output=HEADLESS-2 visible=true t_ns=82 workspace=99 tasks=28"])
        self.assertIsNone(native_output_view(trace, "HEADLESS-2", 71, 81))
        self.assertEqual(native_output_view(trace, "HEADLESS-2", 71, 84),
                         {"workspace": 99, "tasks": 28, "submitted_ns": 82})

    def test_summary_distinguishes_miss_and_upper_bound(self):
        res = summary([{"role": "gpui", "events": [
            {"lane": "START", "edge_request_ns": 10_000_000, "bar": {"capture_end_ns": 90_000_000}},
            {"lane": "START", "miss": "no first key"},
        ]}])["gpui"]["START"]
        self.assertEqual(res["edge_content_ms"]["p50"], 80)
        self.assertEqual(res["misses"], 1)
        self.assertEqual(res["edge_glyph_ms"]["n"], 0)


if __name__ == "__main__":
    unittest.main()
