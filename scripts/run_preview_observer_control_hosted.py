#!/usr/bin/env python3
"""Private control: sample the same hover with and without concurrent screenshot polling."""
import argparse
import hashlib
from pathlib import Path
import bench_github as bench
import bench_classic_first_preview_actual as existing

ROLES=('baseline','candidate')


def main():
    p=argparse.ArgumentParser(description=__doc__)
    for key in (*ROLES,'pointer','keyboard','preview-target','out'):
        p.add_argument('--'+key,type=Path,required=True)
    p.add_argument('--blocks',type=int,choices=(2,),required=True)
    args=p.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    with args.baseline.open('rb') as a, args.candidate.open('rb') as b:
        aa,bb=(hashlib.file_digest(f,'sha256').hexdigest() for f in (a,b))
    if aa==bb or args.baseline.samefile(args.candidate):
        raise RuntimeError('distinct baseline and candidate required for A/B')
    bench.write_json(args.out/'metadata.json',{'scale':1.0,'A/A_same_literal_ELF':aa,'A/B_base':aa,'A/B_candidate':bb,
        'blocks':2,'per_mode':5,'scope':'supplemental repeated-hover observer control; no screenshot during actual-only timed interval, synthetic private compositor; not the fresh-process release gate'})
    out=args.out; batches={k:[] for k in ('AA','AB')}
    for block in (1,2):
        roles=ROLES if block==1 else ROLES[::-1]
        for scheme in ('AA','AB') if block==1 else ('AB','AA'):
            for role in roles:
                print(f'control {scheme} {block} {role}',flush=True)
                trial_args=argparse.Namespace(baseline=args.baseline,
                    candidate=args.baseline if scheme=='AA' else args.candidate,out=out/scheme,pointer=args.pointer,
                    keyboard=args.keyboard,fixture=args.preview_target,per_mode=5)
                batches[scheme].extend(existing.trial(trial_args,role,1.0,block))
    combined = {k: existing.tolerance(rows,2,5) for k,rows in batches.items()}
    assert all(not x['gate_eligible'] for m in combined.values() for x in m.values())
    fields = ('true_first_hover_to_present_ms', 'screenshot_upper_ms_from_request')
    cohorts={}
    for scheme, rows in batches.items():
        cohorts[scheme] = {mode: {
            cohort: {role: {key: bench.numeric_summary(q[key] for q in rows
                        if q['role']==role and q['mode']==mode and key in q
                        and q['first_recorded_hover_of_process']==first)
                            for key in fields if key in next(q for q in rows if q['mode']==mode)}
                    for role in ROLES}
                for cohort,first in (('process_first',True),('repeated_only',False))}
            for mode in existing.MODES}
    comparison = {'combined_diagnostic': combined, 'separate_first_and_repeated': cohorts}
    bench.write_json(out/'comparison.json',comparison)
    print('Observer controls complete; no formal verdict or overwritten screenshot threshold.',flush=True)
    return 0

if __name__=='__main__':
    raise SystemExit(main())
