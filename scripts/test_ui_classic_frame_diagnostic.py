"""Negative joins plus verification against the real Wayland socketpair pilot."""
import argparse
from pathlib import Path
import re
import runpy
import sys
import unittest

from ui_classic_frame_diagnostic import MIN_DIAGNOSTIC_EARLY, PROBE_SWEEP, collect, join_timeline
from ui_classic_center_secondary import menu_frames


def key(enter,ack):
    return f"qa-key stamp=72 generation=4 focused=true enter_ns={enter} accepted=true accepted_ns={ack}\n"


def draw(seq,fb,paint,submit,text):
    empty=str(not text).lower()
    return (f"qa-menu generation=4 seq={seq} feedback={fb} panel=11 parent=12 paint_ns={paint} submit_ns={submit}"
            f" focused=true test_t={str(text).lower()}\n"
            f"classic-motion-frame t_ns={submit} surface=menu output=HEADLESS-2 seq={seq} phase=settled\n"
            f"classic-search-frame query_empty={empty} caret=true\n"
            f"classic-menu generation=4 frame-submitted t_ns={submit}\n")


def presented(seq,ns):
    return (f"classic-motion-present seq={seq} t_ns={ns}\n"
            f"classic-presentation surface=Menu(4) clock=monotonic ns={ns} flags=Vsync\n")


def server_fb(fb,panel_ns,parent_ns,pid=8):
    return f"qa-timeline commit pid={pid} feedback={fb} panel=11 parent=12 panel_ns={panel_ns} parent_ns={parent_ns}\n"


class Timelines(unittest.TestCase):
    def setUp(self):
        self.setup="qa-timeline setup pid=8 parent=12 ns=900\n"
        self.client=(draw(1,8,2100,2800,False)+key(4150,4200)+presented(1,5000)+
                     draw(7,8,5200,5400,True)+presented(7,5600))
        self.server=self.setup+server_fb(8,3010,3020)+server_fb(8,5510,5520)

    def test_existing_commit_and_reused_feedback_id(self):
        t=join_timeline(self.client,self.server,8,4,72,4100)
        self.assertEqual(t["setup"],900)
        self.assertEqual(t["first"][4],3020)
        self.assertEqual(t["text"][4],5520)
        self.assertEqual(t["first"][1],1)
        self.assertEqual(t["text"][1],7)
        self.assertEqual(t["accepted"],4200)
        self.assertEqual(t["after_route_empty_shown"],1)
        self.assertEqual(t["fresh_empty_shown"],0)

    def test_empty_painted_after_acceptance_is_a_real_opportunity(self):
        client=(key(1100,1200)+draw(1,8,2100,2800,False)+presented(1,5000)+
                draw(7,8,5200,5400,True)+presented(7,5600))
        t=join_timeline(client,self.server,8,4,72,1050)
        self.assertEqual(t["fresh_empty_shown"],1)
        self.assertEqual(t["fresh_empty_painted"],1)

    def test_drawing_before_acceptance_and_later_latching_is_not_a_stale_paint(self):
        server=self.setup+server_fb(8,4300,4400)+server_fb(8,5510,5520)
        t=join_timeline(self.client,server,8,4,72,4100)
        self.assertGreater(t["first"][4],t["accepted"])
        self.assertLess(t["first"][2].paint,t["accepted"])
        self.assertEqual(t["fresh_empty_shown"],0)

    def test_wrong_receiver_or_clock_cannot_confirm_timeline(self):
        self.assertIsNone(join_timeline(self.client,self.server,9,4,72,4100))
        self.assertIsNone(join_timeline(self.client,self.server,8,5,72,4100))
        self.assertIsNone(join_timeline(self.client.replace("clock=monotonic","clock=unknown"),
                                        self.server,8,4,72,4100))

    def test_discarded_frame_does_not_count_as_presented(self):
        c=self.client.replace(presented(1,5000),"classic-motion-discard seq=1\n")
        t=join_timeline(c,self.server,8,4,72,4100)
        self.assertEqual(t["first"][1],7)
        self.assertEqual(t["first_commit"][0].sequence,1)
        self.assertEqual(t["after_route_empty_shown"],0)


    def test_dither_sweep_is_balanced_and_keeps_real_early_requirement(self):
        self.assertEqual(MIN_DIAGNOSTIC_EARLY,3)
        self.assertEqual(len(PROBE_SWEEP),18)
        self.assertEqual(set(PROBE_SWEEP),{
            (band,offset,dither)
            for band,offsets in enumerate(((26000,27000,28000),(31000,31500,32000)))
            for offset in offsets for dither in (0,5556,11111)
        })

    def test_artifact_counts_precommitted_but_never_credits_exact_gate(self):
        class UI:
            def __init__(self,data):
                self.data=data
            def read(self,mark):
                return self.data[mark:]
            def wait(self,_desc,find,timeout):
                return find()
        pub=runpy.run_path(str(Path(__file__).resolve().parents[1]/
                               ".github/qa/center-secondary/publish-frame-diagnostic.py"))
        band,offset,dither=PROBE_SWEEP[0]
        row={"attempt":1,"offset_us":offset,"band":band,"pre_f10_dither_us":dither,
             "phase":"complete","route":"menu-before-present",
             "client_pair_spacing_ms":offset/1000,"server_f10_queue_ms":offset/1000,
             "server_t_queue_ms":.0029,"actual_request_from_f10_ms":.0029,"delivery_from_f10_ms":.0031,
             "first_present_from_f10_ms":.004,"first_symbol_exact":True,
             "accepted_before_present_proved":False,"correct_result":True}
        route={"receiver":"menu-before-present","server_delivery_ns":4100,"server_f10_ns":1000}
        collect(UI(self.client),0,lambda:self.server,(0,0,0,72,2000),8,4,menu_frames(self.client)[1],5000,route,row)
        got=pub["summarize"]({"controls":[],"trials":[row],"phase":"evaluation","pass":False})
        self.assertFalse(got["exact_release_gate_evaluated"])
        self.assertEqual(got["first_shown_precommitted_before_delivery"],1)
        self.assertEqual(got["fresh_empty_shown_samples"],0)
        self.assertTrue(got["trials"][0]["timeline"]["application_accepted_before_first_shown"])
        self.assertNotIn("accepted_before_present_proved",got["trials"][0])
        with self.assertRaises(AssertionError):
            dispute=dict(row,client_pair_spacing_ms=offset/1000+5)
            pub["summarize"]({"controls":[],"trials":[dispute],"phase":"evaluation","pass":False})


def verify_pilot(path):
    data=path.read_text()
    actual=re.findall(r"^qa-timeline commit pid=(\d+) feedback=(\d+) panel=(\d+)"
                      r" parent=(\d+) panel_ns=(\d+) parent_ns=(\d+)$",data,re.M)
    synthetic=dict((int(fb),int(ns)) for fb,ns in re.findall(
        r"^qa-timeline synthetic_present feedback=(\d+) ns=(\d+)$",data,re.M))
    assert len(actual)==2 and sorted(synthetic)==[9,10]
    for _,fb,child,parent,commit,latched in actual:
        assert int(child)==4 and int(parent)==3 and int(commit)<=int(latched)<=synthetic[int(fb)]
    print("Local protocol pilot: two real child→parent commit chains, each matching its feedback id.")


if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("--pilot-log",type=Path)
    args=p.parse_args()
    result=unittest.main(argv=[sys.argv[0]],exit=False).result
    if args.pilot_log:
        verify_pilot(args.pilot_log)
    raise SystemExit(int(not result.wasSuccessful()))
