"""Check the causal classifier, including real local protocol-pilot receipts."""
import argparse
from pathlib import Path
import re
import runpy
import sys
import unittest

from ui_classic_scheduled_early import control_offsets, focus_rows, route_observation


class Routes(unittest.TestCase):
    def setUp(self):
        self.prefix=("qa-route f10 stamp=1 ns=1020000\n"
                     "qa-route focus pid=80 id=19 role=menu ns=1100000\n"
                     "qa-route producer stamp=2 ns=2000010\n")
        self.pair=(1019999,1,1999999,2,1000)
        self.old=(80,4,"bar",999999)

    def test_scheduled_time_or_producer_does_not_prove_delivery(self):
        self.assertIsNone(route_observation(self.prefix[:70],self.pair,self.old,80,2000030))
        got=route_observation(self.prefix,self.pair,self.old,80,2000030)
        self.assertEqual(got["receiver"],"no-delivery-observed")

    def test_same_client_old_and_new_are_not_interchangeable(self):
        old=self.prefix+"qa-route delivery stamp=2 pid=80 id=4 role=bar ns=2000020\n"
        new=self.prefix+"qa-route delivery stamp=2 pid=80 id=19 role=menu ns=2000020\n"
        self.assertEqual(route_observation(old,self.pair,self.old,80,2000030)["receiver"],"old-focus")
        self.assertEqual(route_observation(new,self.pair,self.old,80,2000030)["receiver"],"menu-before-present")
        self.assertEqual(route_observation(new,self.pair,self.old,80,2000019)["receiver"],"menu-after-present")

    def test_missing_current_menu_focus_is_not_assumed(self):
        uncertain=self.prefix+"qa-route delivery stamp=2 pid=80 id=20 role=menu ns=2000020\n"
        self.assertEqual(route_observation(uncertain,self.pair,self.old,80,2000030)["receiver"],
                         "other-or-unproven-focus")

    def test_actual_reference_sets_six_offsets_without_credit(self):
        early={"focus_from_f10_ms":10.0,"first_present_from_f10_ms":11.9}
        late={"focus_from_f10_ms":11.0,"first_present_from_f10_ms":13.0}
        offsets=control_offsets(early,late)
        self.assertEqual(len(offsets),6)
        self.assertEqual(sorted(set(offsets)),offsets)
        self.assertTrue(all(10500<=v<=12450 for v in offsets))

    def test_publisher_does_not_credit_even_an_early_route_without_acceptance(self):
        pub=runpy.run_path(str(Path(__file__).resolve().parents[1]/
                               ".github/qa/center-secondary/publish-scheduled.py"))
        row={"attempt":1,"offset_us":5000,"phase":"complete","route":"menu-before-present",
             "actual_request_from_f10_ms":5.0,"delivery_from_f10_ms":5.1,
             "first_present_from_f10_ms":6,"nonempty_submit_from_f10_ms":7,
             "first_symbol_exact":True,"correct_result":True,"pid":123,"surface":456}
        got=pub["summarize"]({"controls":[],"trials":[row],"phase":"evaluation","pass":False})
        self.assertEqual(got["accepted_before_first_present_proved"],0)
        self.assertNotIn("pid",got["trials"][0])
        self.assertNotIn("surface",got["trials"][0])
        with self.assertRaises(AssertionError):
            pub["item"]({**row,"accepted_before_present_proved":True})


def check_real_pilot(path):
    data=path.read_text()
    expected=("old-focus","menu-before-present","menu-after-present")
    segments=re.split(r"^qa-wire sample=(\d+) surface=(\d+) exact_test_key=1$\n?",data,flags=re.M)
    assert len(segments)==10,segments
    classifications=[]
    for i,phase in enumerate(expected):
        src,num,surface=segments[3*i:3*i+3]
        assert int(num)==i+1 and int(surface)==(3 if i==0 else 4)
        old=focus_rows(src)[0]
        anchor=re.search(r"^qa-route f10 stamp=(\d+) ns=(\d+)$",src,re.M)
        producer=re.search(r"^qa-route producer stamp=(\d+) ns=(\d+)$",src,re.M)
        present=re.search(r"^qa-pilot synthetic_present sample=\d+ ns=(\d+)$",src,re.M)
        assert anchor and producer and present
        # The real native producer's own timestamp is not part of this test.
        # These lower-bound placeholders don't classify anything; use only
        # actual protocol events emitted by the local libwayland server.
        pair=(int(anchor[2]),int(anchor[1]),int(producer[2]),int(producer[1]),0)
        x=route_observation(src,pair,old,old[0],int(present[1]))
        assert x["receiver"]==phase
        classifications.append(x["receiver"])
    print("Private libwayland pilot and actual wire recipient proof:",", ".join(classifications))


if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("--pilot-log",type=Path)
    args=p.parse_args()
    passed=unittest.main(argv=[sys.argv[0]],exit=False).result.wasSuccessful()
    if args.pilot_log:
        check_real_pilot(args.pilot_log)
    raise SystemExit(int(not passed))
