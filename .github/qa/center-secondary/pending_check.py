#!/usr/bin/env python3
"""Check generation-scoped timing data; does not decide the release gate."""
import argparse
from pathlib import Path
import re
import unittest

TRACE = re.compile(
    r"^qa-pending generation=(\d+) event=(accept|decision|paint|release|focus)"
    r" ns=(\d+) pending=(\d+) dirty=(true|false) due=(true|false)"
    r" configured=(true|false) test_t=(true|false)(?: reason=(state|animation|input))?$",
    re.M,
)


def classify(log, generation):
    rows = [(event, int(ns), int(pending), dirty == "true", due == "true",
             configured == "true", text == "true", reason)
            for g,event,ns,pending,dirty,due,configured,text,reason in TRACE.findall(log)
            if int(g) == generation]
    if any((row[0] == "paint") != bool(row[-1]) for row in rows):
        raise ValueError("paint reason missing or unexpected")
    if any(a[1] > b[1] for a,b in zip(rows, rows[1:])):
        raise ValueError("reversed trace timestamps")
    accept = [i for i,row in enumerate(rows) if row[0] == "accept"]
    if len(accept) != 1 or not rows[accept[0]][6]:
        return "unjoined-accept"
    start = accept[0]
    paint = next((i for i in range(start+1,len(rows)) if rows[i][0] == "paint"), None)
    if paint is None:
        return "unjoined-paint"
    if not rows[paint][6]:
        return "fresh-empty-paint-after-accept"
    if rows[paint][2] >= 2 or not rows[paint][5] or not any(rows[paint][3:5]):
        raise ValueError("paint contradicted menu_ready")
    decisions = [i for i in range(start+1,paint) if rows[i][0] == "decision"]
    blocked = [i for i in decisions
               if rows[i][2] >= 2 and rows[i][5] and any(rows[i][3:5])]
    if not blocked:
        return ("ready-at-first-decision" if decisions and rows[decisions[0]][5]
                and any(rows[decisions[0]][3:5]) else "no-pending-block-proved")
    first = blocked[0]
    release = next((i for i in range(first+1,paint)
                    if rows[i][0] == "release" and rows[i][2] < 2), None)
    if release is None:
        return "pending-blocked-release-unjoined"
    if any(rows[i][0] == "decision" and rows[i][2] < 2
           for i in range(first+1,release)):
        return "pending-blocked-release-unjoined"
    return "release-unblocked-observed-draw"


def row(event, ns, pending, g=1, dirty=True, due=False, configured=True, text=True):
    flag = lambda v: str(v).lower()
    return (f"qa-pending generation={g} event={event} ns={ns} pending={pending} "
            f"dirty={flag(dirty)} due={flag(due)} configured={flag(configured)} "
            f"test_t={flag(text)}" + (" reason=state" if event == "paint" else ""))


class Offline(unittest.TestCase):
    def expect(self, result, *rows):
        self.assertEqual(classify("\n".join(rows), 1), result)

    def test_release(self):
        self.expect("release-unblocked-observed-draw", row("accept", 1, 2),
                    row("decision", 2, 2), row("release", 3, 1),
                    row("decision", 4, 1), row("paint", 5, 1))

    def test_same_dispatch_batch_not_actually_blocked(self):
        self.expect("ready-at-first-decision", row("accept", 1, 2),
                    row("release", 2, 1), row("decision", 3, 1), row("paint", 4, 1))

    def test_no_release_from_other_generation(self):
        self.expect("pending-blocked-release-unjoined", row("accept", 1, 2),
                    row("decision", 2, 2), row("release", 3, 1, g=2), row("paint", 4, 1))

    def test_release_at_or_above_cap_not_enough(self):
        self.expect("pending-blocked-release-unjoined", row("accept", 1, 2),
                    row("decision", 2, 2), row("release", 3, 2), row("paint", 4, 1))

    def test_not_ready_for_other_reason(self):
        self.expect("no-pending-block-proved", row("accept", 1, 2),
                    row("decision", 2, 2, configured=False),
                    row("release", 3, 1), row("paint", 4, 1))

    def test_preaccepted_empty_frame_allowed(self):
        self.expect("ready-at-first-decision", row("paint", 1, 0, text=False),
                    row("accept", 2, 1), row("decision", 3, 1), row("paint", 4, 1))

    def test_empty_paint_after_accept_is_distinct(self):
        self.expect("fresh-empty-paint-after-accept", row("accept", 1, 1),
                    row("paint", 2, 1, text=False))

    def test_incomplete_is_not_a_pass(self):
        self.expect("unjoined-paint", row("accept", 1, 2), row("decision", 2, 2))

    def test_reversed_timestamps_rejected(self):
        with self.assertRaises(ValueError):
            classify("\n".join([row("accept", 2, 1), row("paint", 1, 1)]), 1)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--self-test", action="store_true")
    p.add_argument("--log", type=Path)
    p.add_argument("--generation", type=int)
    args = p.parse_args()
    if args.self_test:
        unittest.main(argv=[__file__], verbosity=2)
    elif args.log and args.generation:
        print(classify(args.log.read_text(), args.generation))
    else:
        p.error("provide --self-test or both --log and --generation")
