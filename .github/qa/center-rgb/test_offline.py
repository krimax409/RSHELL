"""No execution of hosted guards or live compositor in these tests."""
import ast
import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest

from rasterpages_ab import Receipts, STAGE, compare_rows, failure_code, typed_present


class Tests(unittest.TestCase):
    def test_literal_stage_labels(self):
        for path in (Path(__file__).with_name("rasterpages_ab.py"),
                     Path(__file__).with_name("ui_classic_center_gallery.py")):
            for node in ast.walk(ast.parse(path.read_bytes())):
                if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "step":
                    label = node.args[0]
                    if isinstance(label, ast.Constant):
                        self.assertRegex(label.value, STAGE)

    def test_rgb(self):
        a,b = [bytes.fromhex("012345aabbcc")], [bytes.fromhex("012344aabbce")]
        self.assertEqual(compare_rows(a,a,(2,1))["different_rgb_pixels"], 0)
        self.assertEqual(compare_rows(a,b,(2,1))["different_rgb_pixels"], 2)
        with self.assertRaises(RuntimeError):
            compare_rows(a,b,(3,1))

    def test_receipt_is_persistent_safe_and_no_overwrite(self):
        with tempfile.TemporaryDirectory() as d, contextlib.redirect_stdout(io.StringIO()):
            target = Path(d)/"public.jsonl"
            r = Receipts(target)
            r.write("1.0", "stock", "system-sample-1")
            with self.assertRaises(ValueError):
                r.write("1.0", "stock", "/home/secret")
            r.write(*r.last, error=RuntimeError("timed out waiting for /home/secret\n UID=123"))
            r.write("1.25", "candidate", "03-audio-snapshot-verified")
            with self.assertRaises(FileExistsError):
                Receipts(target)
            data = target.read_text()
            self.assertNotIn("secret", data)
            self.assertNotIn("UID", data)
            rows = list(map(json.loads, data.splitlines()))
            self.assertEqual([r["state"] for r in rows], ["reached","failed","reached"])
            self.assertEqual(rows[1]["failure_code"], "timeout")
            self.assertEqual(failure_code(RuntimeError("Power: capture raced a new frame/sample")),
                             "capture-raced-new-frame")

    def test_typed_frame(self):
        class UI:
            out_name="HEADLESS-1"
            def read(self, mark):
                return ("classic-motion-frame t_ns=100 surface=menu output=HEADLESS-1 seq=7 state=test\n"
                        "classic-search-frame query_empty=false caret=true\n"
                        "classic-menu generation=2 frame-submitted t_ns=105\n"
                        "classic-motion-present seq=7 t_ns=112\n"
                        "classic-presentation surface=Menu(2) clock=monotonic ns=112 proof\n")
        self.assertEqual(typed_present(UI(),0,2,102),112)
        self.assertIsNone(typed_present(UI(),0,3,102))
        with self.assertRaises(RuntimeError):
            typed_present(UI(),0,2,106)


if __name__ == "__main__":
    unittest.main()
