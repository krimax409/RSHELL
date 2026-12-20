"""Private log parser: initial 4-icon CPU stages and first Wayland presentation."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import re
import sys
import unittest

MARK = re.compile(r'^sni-reg marker=(\S+) value=(\d+) monotonic_ns=(\d+)$', re.M)
PHASE = re.compile(r'^sni-reg phase=(\S+) start_ns=(\d+) end_ns=(\d+) thread_cpu_ns=(-?\d+)$', re.M)
PRESENT = re.compile(r'^classic-motion-present seq=(\d+) t_ns=(\d+)$', re.M)
DISCARD = re.compile(r'^classic-motion-discard seq=(\d+)$', re.M)


def inspect(log, start, rgb_confirmation):
    # The fixture measures request before creating its watcher; both use
    # CLOCK_MONOTONIC. Only report data between that request and proven pixels.
    if not 0 < start < rgb_confirmation:
        raise ValueError('missing monotonic fixture and positive RGB boundaries')
    marks = [(phase, int(value), int(time)) for phase, value, time in MARK.findall(log)
             if start <= int(time) <= rgb_confirmation]
    commit_rows = [(seq, ns) for phase, seq, ns in marks if phase == 'four-slot-bar-commit']
    commits = dict(commit_rows)
    if len(commits) != len(commit_rows):
        raise ValueError('duplicate four-slot commit sequence')
    abandoned = set(map(int, DISCARD.findall(log)))
    delivered = [int(s) for s,t in PRESENT.findall(log) if int(s) in commits]
    if abandoned.intersection(delivered) or len(delivered) != len(set(delivered)):
        raise ValueError('contradictory four-slot feedback')
    presents = [(int(t), int(s)) for s,t in PRESENT.findall(log)
                if int(s) in commits and int(s) not in abandoned
                and commits[int(s)] <= int(t)]
    if not presents:
        raise ValueError('no matching actual four-slot presentation')
    show, seq = min(presents)
    # Sway screencopy can report composed pixels before presented. Keep the
    # signed residual; do not treat screenshot as proof of presentation.
    phases = defaultdict(list)
    for name, a, b, cpu in PHASE.findall(log):
        a,b,cpu=map(int,(a,b,cpu))
        if start <= a <= b <= commits[seq]:
            if cpu < -1 or cpu > b-a:
                raise ValueError('invalid phase CPU duration')
            phases[name].append(cpu)
    needed = ('item-getall-decode', 'properties-and-icon-ingest',
              'pixmap-extract-select', 'pixmap-compact')
    if not all(len(phases[key]) >= 4 for key in needed):
        raise ValueError('incomplete four-icon phase coverage')
    def summarize(values):
        if any(c < 0 for c in values) and any(c >= 0 for c in values):
            raise ValueError('mixed wall-only and CPU clocks in one run')
        valid = [c for c in values if c >= 0]
        return dict(n=len(values), cpu_ms=sum(valid)/1e6 if valid else None)
    return dict(fixture_to_present_ms=(show-start)/1e6,
                commit_to_present_ms=(show-commits[seq])/1e6,
                rgb_readback_relative_to_present_ms=(rgb_confirmation-show)/1e6,
                watcher_list_counts=[v for p,v,t in marks if p=='watcher-list-count' and t<=commits[seq]],
                item_registered_signal_count=sum(p=='item-registered-signal' and t<=commits[seq] for p,v,t in marks),
                synchronous_phases={k:summarize(v) for k,v in phases.items()})


class Test(unittest.TestCase):
    def trace(self, cpu=8):
        s='sni-reg marker=four-slot-bar-commit value=9 monotonic_ns=1300\n'
        s+='sni-reg marker=four-slot-bar-commit value=10 monotonic_ns=1350\n'
        s+='classic-motion-discard seq=9\nclassic-motion-present seq=10 t_ns=1600\n'
        for name in ('item-getall-decode','properties-and-icon-ingest','pixmap-extract-select','pixmap-compact'):
            for j in range(4):
                t=1100+j*20
                s+=f'sni-reg phase={name} start_ns={t} end_ns={t+15} thread_cpu_ns={cpu}\n'
        return s

    def test_matched_actual_and_capture_residual(self):
        r=inspect(self.trace(),1000,1450)
        self.assertAlmostEqual(r['fixture_to_present_ms'],.0006)
        self.assertAlmostEqual(r['rgb_readback_relative_to_present_ms'],-.00015)
        self.assertAlmostEqual(r['synchronous_phases']['pixmap-compact']['cpu_ms'],.000032)

    def test_readback_not_presentation(self):
        s=self.trace().split('classic-motion-present')[0]
        with self.assertRaisesRegex(ValueError,'no matching'):
            inspect(s,1000,1450)

    def test_incomplete_or_wall_only(self):
        s=self.trace(-1)
        self.assertIsNone(inspect(s,1000,1450)['synchronous_phases']['pixmap-compact']['cpu_ms'])
        with self.assertRaisesRegex(ValueError,'coverage'):
            inspect(s.replace('pixmap-compact','other'),1000,1450)


if __name__ == '__main__':
    cli=argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--self-test',action='store_true')
    cli.add_argument('--log',type=Path)
    cli.add_argument('--fixture-start-ns',type=int)
    cli.add_argument('--rgb-readback-ns',type=int)
    a=cli.parse_args()
    if a.self_test:
        raise SystemExit(int(not unittest.main(argv=[sys.argv[0]],exit=False).result.wasSuccessful()))
    if a.log is None or a.fixture_start_ns is None or a.rgb_readback_ns is None:
        cli.error('actual fixture start and positive RGB readback boundaries are required')
    print(json.dumps(inspect(a.log.read_text(),a.fixture_start_ns,a.rgb_readback_ns),indent=2))
