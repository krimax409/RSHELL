"""Predicate tests; exercise negative joins without synthesizing runtime permissions."""
import unittest
from ui_classic_center_secondary import joined_menu


def frame(seq, stamp, focus, query, output="HEADLESS-2"):
    return (f"classic-motion-frame t_ns={stamp-1} surface=menu output={output} seq={seq} phase=settled reason=state\n"
            f"classic-ime-frame preedit=false\nclassic-search-frame query_empty={query} caret=true\n"
            f"classic-menu generation={focus} frame-submitted t_ns={stamp}\n")


def present(seq, stamp, g):
    return f"classic-motion-present seq={seq} t_ns={stamp}\nclassic-presentation surface=Menu({g}) clock=monotonic ns={stamp} flags=Vsync\n"


class EarlyReceipt(unittest.TestCase):
    def test_submit_precedes_real_display(self):
        empty,when,typed=joined_menu(frame(5,135,2,"true")+frame(9,148,2,"false")+
                                     present(5,150,2)+present(9,165,2),2,"HEADLESS-2")
        self.assertFalse(empty.nonempty)
        self.assertLess(typed.stamp,when)

    def test_late_commit_is_late(self):
        _,when,typed=joined_menu(frame(5,135,2,"true")+present(5,150,2)+
                                 frame(9,160,2,"false")+present(9,165,2),2,"HEADLESS-2")
        self.assertGreaterEqual(typed.stamp,when)

    def test_discard_without_presentation_is_not_a_timestamp(self):
        self.assertIsNone(joined_menu(frame(5,135,2,"true")+"classic-motion-discard seq=5\n",2,"HEADLESS-2"))

    def test_pending_tail_is_not_yet_a_presentation(self):
        data=frame(5,135,2,"true")
        motion,clock=present(5,150,2).splitlines(keepends=True)
        for pending in (motion, motion+clock[:24]):
            self.assertIsNone(joined_menu(data+pending,2,"HEADLESS-2"))
        self.assertEqual(joined_menu(data+motion+clock,2,"HEADLESS-2")[1],150)

    def test_wrong_output_and_wrong_generation_fail(self):
        for bad in (frame(5,135,2,"false","HEADLESS-1")+present(5,150,2),
                    frame(5,135,2,"false")+present(5,150,3)):
            with self.assertRaises(RuntimeError):
                joined_menu(bad,2,"HEADLESS-2")


if __name__=="__main__":
    unittest.main()
