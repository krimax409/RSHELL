"""Regression checks for the screenshot probe; run python3 -B scripts/test_gridlines.py."""

import contextlib
import io
import random
import struct
import zlib
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from gridlines import Ink, bar_report, decode_png, optical, read_png, soft_lines, stable_region, write_png

BLACK = (0, 0, 0)
WHITE = (255, 255, 255)


def sample(centres=(16, 44, 72)):
    rows = [[BLACK] * 100 for _ in range(40)]
    for x in centres:
        for y in range(14, 26):
            rows[y][x - 6:x + 6] = [WHITE] * 12
    return rows


class PngDecoderTest(unittest.TestCase):
    def test_all_scanline_filters_rgb_and_rgba_including_single_pixel_rows(self):
        def chunk(name, body):
            return struct.pack(">I", len(body)) + name + body + struct.pack(">I", zlib.crc32(name + body))

        def paeth(left, above, diagonal):
            estimate = left + above - diagonal
            return min((left, above, diagonal), key=lambda x: abs(estimate - x))

        rng = random.Random(42)
        for width in (1, 2, 17):
            for bpp in (3, 4):
                for filters in ((0, 1, 2, 3, 4), (4, 3, 2, 1, 0), (2, 4, 4, 0, 3)):
                    with self.subTest(width=width, bpp=bpp, filters=filters):
                        stride = width * bpp
                        previous = bytes(stride)
                        raw, expected = bytearray(), []
                        for f in filters:
                            line = rng.randbytes(stride)
                            raw.append(f)
                            for x, value in enumerate(line):
                                left = line[x - bpp] if x >= bpp else 0
                                diagonal = previous[x - bpp] if x >= bpp else 0
                                above = previous[x]
                                predictor = (0, left, above, (left + above) // 2,
                                             paeth(left, above, diagonal))[f]
                                raw.append((value - predictor) % 256)
                            expected.append([tuple(line[x:x+3]) for x in range(0, stride, bpp)])
                            previous = line
                        header = struct.pack(">IIBBBBB", width, len(filters), 8,
                                             2 if bpp == 3 else 6, 0, 0, 0)
                        packed = zlib.compress(raw)
                        split = len(packed)//2
                        png = (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
                               + chunk(b"IDAT", packed[:split]) + chunk(b"IDAT", packed[split:])
                               + chunk(b"IEND", b""))
                        self.assertEqual(decode_png(png), expected)


class GridlinesTest(unittest.TestCase):
    def setUp(self):
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))

    def test_reference_guides_do_not_follow_the_shifted_icon(self):
        pitch = [(0, 3, 28, 16)]
        _, guides, misses, _, _ = bar_report(Ink(sample(), 40), 6, None, pitch)
        self.assertFalse(misses)
        _, shifted_guides, misses, _, _ = bar_report(Ink(sample((16, 44, 70)), 40), 6, None, pitch)
        self.assertEqual(shifted_guides, guides)
        self.assertEqual(len(misses), 1)
        self.assertIn("pitch:", misses[0][1])

    def test_stability_requires_a_real_change_only_inside_the_widget(self):
        base = Ink(sample(), 40)
        changed = Ink(sample((16, 44, 70)), 40)
        moved_neighbour = Ink(sample((14, 44, 70)), 40)
        for other, expected in ((changed, 0), (moved_neighbour, 1), (base, 1)):
            self.assertEqual(stable_region(["a", "b"], [base, other], (60, 90), None, 1), expected)

    def test_soft_line_and_contrast_centroid(self):
        rows = [[BLACK] * 100 for _ in range(40)]
        rows[19] = [(40, 40, 40)] * 100
        self.assertFalse(soft_lines(Ink(rows, 40)))
        rows[20] = rows[19][:]
        self.assertIn(("row", 19, 2, 40), soft_lines(Ink(rows, 40)))
        rows[10][4:6] = [(30, 30, 30), (90, 90, 90)]
        x, y = optical(Ink(rows, 20), dict(x0=4, x1=5, y0=10, y1=10))
        self.assertAlmostEqual(x, 4.75)
        self.assertEqual(y, 10)

    def test_png_round_trip(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / "test.png"
            rows = sample()
            write_png(path, rows)
            self.assertEqual(read_png(path), rows)


if __name__ == "__main__":
    unittest.main()
