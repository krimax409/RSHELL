"""Predicate tests; exercise negative joins without synthesizing runtime permissions."""
from pathlib import Path
import runpy
from types import SimpleNamespace
import unittest
from ui_classic_center_secondary import (H, W, joined_menu, presented_bar_button,
                                         progress, run_lane)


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

    def test_submission_from_another_output_is_not_our_early_acceptance(self):
        data=(frame(5,135,2,"true")+frame(9,148,2,"false","HEADLESS-1")+
              present(5,150,2))
        _,stamp,typed=joined_menu(data,2,"HEADLESS-2")
        self.assertEqual(stamp,150)
        self.assertIsNone(typed)

    def test_wrong_output_and_wrong_generation_fail(self):
        for bad in (frame(5,135,2,"false","HEADLESS-1")+present(5,150,2),
                    frame(5,135,2,"false")+present(5,150,3)):
            with self.assertRaises(RuntimeError):
                joined_menu(bad,2,"HEADLESS-2")


class IndependentFixture(unittest.TestCase):
    def test_quiet_bar_uses_previous_presented_hitbox(self):
        def target(seq,output,x,w=20):
            return (f"classic-motion-frame t_ns=100 surface=bar output={output} seq={seq} phase=settled reason=state\n"
                    f"classic-center-button panel x={x} y=5 w={w} h=20\n")
        data=(target(1,"HEADLESS-2",40)+"classic-motion-present seq=1 t_ns=110\n"+
              target(2,"HEADLESS-1",140)+"classic-motion-present seq=2 t_ns=120\n"+
              target(3,"HEADLESS-2",240)+"classic-motion-discard seq=3\n"+
              target(4,"HEADLESS-2",340))
        self.assertEqual(presented_bar_button(data,"HEADLESS-2","panel",W),(W+50,H-25))
        self.assertIsNone(presented_bar_button(data,"HEADLESS-3","panel",2*W))
        self.assertEqual(presented_bar_button(data+"classic-motion-present seq=4 t_ns=155\n",
                                              "HEADLESS-2","panel",W),(W+350,H-25))

    def test_failed_early_lane_is_not_ime_evidence(self):
        args=SimpleNamespace(out=Path("does-not-exist"))
        early={"early":[]}
        ime={}
        def no_bar(_,out,record):
            progress(record,"early","bar-hitbox")
            raise RuntimeError("private setup not ready")
        def ime_peer(_,out,record):
            progress(record,"ime","complete")
        with self.assertRaises(RuntimeError):
            run_lane("early",args,early,no_bar)
        run_lane("ime",args,ime,ime_peer)
        self.assertEqual(early["actual_early_count"],0)
        self.assertEqual(early["progress"],{"early":"bar-hitbox"})
        self.assertEqual(ime["progress"],{"ime":"complete"})

    def test_publisher_reports_fixed_phase_codes_but_not_raw_diagnostics(self):
        publish=runpy.run_path(str(Path(__file__).resolve().parents[1]/
                                  ".github/qa/center-secondary/publish.py"))
        x={"early":[{"attempt":1,"menu_focus_enter":True,"key_request_after_focus_ms":0.2}],
           "actual_early_count":0,"pass":False,"progress":{"early":"key-dispatch"},
           "private-failure":"never publish diagnostics"}
        got=publish["summarize_early"](x)
        self.assertEqual(got["progress"],{"early":"key-dispatch"})
        self.assertEqual(got["trials"][0]["menu_focus_enter"],True)
        self.assertNotIn("private-failure",got)
        x["progress"]["early"]="a path or arbitrary failure"
        with self.assertRaises(AssertionError):
            publish["summarize_early"](x)


    def test_keyboard_ack_without_causal_frames_is_not_early(self):
        publish=runpy.run_path(str(Path(__file__).resolve().parents[1]/
                                  ".github/qa/center-secondary/publish.py"))
        row={"attempt":1,"menu_focus_enter":True,"keyboard_ack":True,
             "key_request_after_focus_ms":0.2,"first_present_after_focus_ms":0.3}
        x={"early":[row],"actual_early_count":0,"pass":False}
        got=publish["summarize_early"](x)
        self.assertEqual((got["early_proved"],got["acceptance_bound_samples"]),(0,0))
        row.update(output="HEADLESS-2",first_symbol_exact=True,center_closed_by_hotkey=True,
                   submitted_nonempty_after_focus_ms=0.4,
                   nonempty_submit_before_first_present=False)
        got=publish["summarize_early"](x)
        self.assertEqual((got["early_proved"],got["acceptance_bound_samples"]),(0,1))
        row["nonempty_submit_before_first_present"]=True
        x["actual_early_count"]=1
        with self.assertRaises(AssertionError):
            publish["summarize_early"](x)

    def test_partial_ime_and_tray_receipts_are_distinct(self):
        publish=runpy.run_path(str(Path(__file__).resolve().parents[1]/
                                  ".github/qa/center-secondary/publish.py"))
        ime={"pass":False,"ime":{"output":"HEADLESS-2","preedit":True},"progress":{"ime":"unicode"}}
        tray={"pass":False,"tray_to_center":{"output":"HEADLESS-1","had_real_popup":True},
              "progress":{"tray":"menu-layout"}}
        self.assertEqual(publish["summarize_ime"](ime)["checks"],{"preedit":True})
        self.assertEqual(publish["summarize_tray"](tray)["tray_to_center"],{"had_real_popup":True})
        for bucket,report in (("ime",ime),("tray",tray)):
            report["pass"]=True
            with self.assertRaises(AssertionError):
                publish["summarize_"+bucket](report)


    def test_partial_rollback_does_not_claim_completed_roundtrip(self):
        publish=runpy.run_path(str(Path(__file__).resolve().parents[1]/
                                  ".github/qa/center-secondary/publish.py"))
        class ReadDigest:
            def __truediv__(self,key):
                if key!="gpui-elf.txt":
                    raise KeyError(key)
                return self
            def read_text(self):
                return "a"*64+"\n"
        x={"modes":[{"stage":"native-before","first_input":True,"clean_exit":True,
                     "ipc":"fixture-socket","pid":123}],"pass":False,
           "active_stage":"gpui-rollback","phase":"gpui-first-glyph"}
        got=publish["summarize_rollback"](ReadDigest(),x)
        self.assertFalse(got["passed"])
        self.assertFalse(got["same_private_socket"])
        self.assertEqual(got["phase"],"gpui-first-glyph")
        self.assertNotIn("pid",got["roundtrip"][0])
        x["pass"]=True
        with self.assertRaises(AssertionError):
            publish["summarize_rollback"](ReadDigest(),x)


if __name__=="__main__":
    unittest.main()
