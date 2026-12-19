"""Pure fixture tests for the first-key lane; no display or shell startup."""
import unittest

from bench_edge_v2 import text_samples_match


def frame(color, caret):
    return [([color] * 16) + [caret]]


class TextGlyphProbe(unittest.TestCase):
    def test_rejects_empty_and_nearby_wrong_query_with_blinking_caret(self):
        black, white = (0, 0, 0, 255), (255, 255, 255, 255)
        good, empty, typo = (230, 230, 230, 255), (30, 30, 30, 255), (120, 120, 120, 255)
        samples = {name: [frame(c, black), frame(c, white)]
                   for name, c in (("t", good), ("", empty), ("r", typo))}
        probe = text_samples_match(samples, "t", ("", "r"))
        self.assertTrue(probe(frame(good, black)))
        self.assertTrue(probe(frame(good, white)))
        self.assertFalse(probe(frame(empty, white)))
        self.assertFalse(probe(frame(typo, black)))

    def test_refuses_unseparated_calibration(self):
        rgb = (90, 90, 90, 255)
        with self.assertRaisesRegex(RuntimeError, "cannot distinguish"):
            text_samples_match({"t": [frame(rgb, rgb)], "r": [frame(rgb, rgb)]}, "t", ("r",))


if __name__ == "__main__":
    unittest.main()
