"""Pure parity observer fixtures; no compositor or socket binds."""
import inspect
import unittest

import bench_github
import ui_lab

from bench_classic_parity import anchored, block_order, masks, summary, visual_score


class Parity(unittest.TestCase):
    def test_checked_in_lab_and_gate_entry_contract(self):
        inspect.signature(ui_lab.open_lab).bind(
            "/abs/start-menu", pointer="/abs/vpointer", keyboard="/abs/vkeyboard",
            tray="/abs/tray", second_output=True, prepare_fixture=lambda *_: None,
            defer_daemon=True, output_scale=1.25, artifacts="/out")
        inspect.signature(bench_github.gated_launch).bind(
            None, None, None, command=["/abs/native", "--classic-lab"])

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

    def test_fractional_edges_map_to_same_pixels(self):
        f = [[(i, j, 0, 255) for i in range(10)] for j in range(10)]
        self.assertEqual(anchored(f, (576, 400, 576, 400))[0][0], (5, 5, 0))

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
