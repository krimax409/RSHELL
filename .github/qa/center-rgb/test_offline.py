"""No execution of hosted guards or live compositor in these tests."""
import ast
import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest

from raster_visual_lifecycle import current_button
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

    def test_current_hitbox_rejects_stale_visible(self):
        def frame(seq, visible=True, output="HEADLESS-1"):
            return (f"classic-motion-frame t_ns=10 surface=bar output={output} seq={seq} state=fixture\n"
                    +("classic-center-button panel x=100 y=5 w=8 h=10\n" if visible else "")
                    +f"classic-bar output={output} visible={str(visible).lower()} t_ns=11 fixture=1\n")
        receipt=lambda seq:f"classic-motion-present seq={seq} t_ns=15\n"
        first=frame(1)+receipt(1)
        self.assertIsNotNone(current_button(first,"HEADLESS-1","panel"))
        self.assertIsNone(current_button(first+frame(2,visible=False)+receipt(2),"HEADLESS-1","panel"))
        self.assertIsNone(current_button(first+frame(2),"HEADLESS-1","panel"))
        self.assertIsNone(current_button(first+frame(2)+receipt(2)+"classic-motion-discard seq=2\n",
                                         "HEADLESS-1","panel"))
        pending=frame(2).splitlines(keepends=True)[0]
        self.assertIsNone(current_button(first+pending,"HEADLESS-1","panel"))
        self.assertIsNotNone(current_button(first+frame(2,visible=False,output="HEADLESS-2")+receipt(2),
                                            "HEADLESS-1","panel"))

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
