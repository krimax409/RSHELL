#!/usr/bin/env python3
"""Private stock/stock dense-colour SNI A/A and A/B, original gates with local CPU counters."""
import argparse
import hashlib
import json
from pathlib import Path
from statistics import median

import bench_github as bench
import hosted_exact_clocks as exact
from ui_classic_sni_pressure import run

ROLES=('baseline','candidate')
SCALE=1.0
PROFILE='color'


def verify(row):
    p=row['diagnostic_cpu_phases']
    if not (row['normal_owner_exit'] and row['visible_marker_exit_confirmed'] and row['replacement_activate']
            and row['genuine_color_change'] and row['initial_routes']==row['replacement_initial_routes']=={'typed':0,'legacy':0}
            and row['typed_bodies']==row['replacement_update_typed']==0
            and row['same_data_refresh_cpu']['available'] and min(p['refetch_counts'])>=1):
        raise RuntimeError('missing stock/owner/refresh/pixel proof')


def summarize(blocks):
    valid=[r for r in blocks if not r['errors']]
    if len(blocks)!=len(valid):
        return {'diagnostic_only':True,'complete':False,'errors':[(r['block'],r['errors']) for r in blocks if r['errors']]}
    offsets=('owner_registration','quiet_hidden_2s','sending_to_observed_reads','post_read_settle_2s','refresh_total')
    diffs=[]; by_phase={p:[] for p in offsets}; names={p:{} for p in offsets}; memory=[]; pixel=[]
    for r in blocks:
        a,b=(r[role] for role in ROLES)
        pa,pb=[x['diagnostic_cpu_phases'] for x in (a,b)]
        diffs.append((b['same_data_refresh_cpu']['usage_delta_usec']-a['same_data_refresh_cpu']['usage_delta_usec'])/1000)
        pixel.append(a['pixels']==b['pixels'])
        memory.extend((r['block'],phase,(b['samples'][phase]['pss_kib']-entry['pss_kib'])/1024)
                      for phase,entry in a['samples'].items())
        for p in offsets:
            x,y=pa[p],pb[p]
            by_phase[p].append(dict(block=r['block'],base_cpu_ms=x['cpu_ns']/1e6,candidate_cpu_ms=y['cpu_ns']/1e6,
                delta_ms=(y['cpu_ns']-x['cpu_ns'])/1e6,tick_delta_ms=(y['ticks']-x['ticks'])*1000/exact.HZ,
                residual_base_ms=x['unmatched_cpu_ns']/1e6,residual_candidate_ms=y['unmatched_cpu_ns']/1e6,
                stable_thread_sets=[x['same_stable_threads'],y['same_stable_threads']],
                boundary_spreads_ms=[[n/1e6 for n in k['snapshot_spread_ns']] for k in (x,y)]))
            for k in x['thread_names'].keys() | y['thread_names'].keys():
                u=x['thread_names'].get(k,{}).get('runtime_ns',0); v=y['thread_names'].get(k,{}).get('runtime_ns',0)
                names[p].setdefault(k,[]).append((v-u)/1e6)
    gates={'stock_owner_rgb_exact':all(pixel), 'no_hidden_pss_regression_mib':max(m[2] for m in memory)<=.5,
           'no_refresh_cpu_regression_ms':median(diffs)<=5}
    return {'diagnostic_only':True,'complete':True,'clock_ticks_per_second':exact.HZ,'n':len(blocks),
        'original_ceiling_scope_hosted_observer':gates,'refresh_original_window_delta_ms':diffs,
        'refresh_original_window_delta_median_ms':median(diffs),'max_pss_delta_mib':max(m[2] for m in memory),
        'max_pss_delta_post_owner_mib':max(m[2] for m in memory if 'owner-exit' in m[1]),
        'phases':by_phase,'threads_matched_name_delta_ms':names,
        'original_window_boundary_diff_usec':{r:[v[r]['diagnostic_cpu_phases']['whole_window_boundary_diff_usec'] for v in blocks] for r in ROLES}}


def main():
    cli=argparse.ArgumentParser(description=__doc__)
    for n in ('baseline','candidate','pointer','keyboard','tray','out'):
        cli.add_argument('--'+n,type=Path,required=True)
    cli.add_argument('--blocks',type=int,choices=(2,12,16),required=True)
    args=cli.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    with args.baseline.open('rb') as a, args.candidate.open('rb') as b:
        base,candidate=(hashlib.file_digest(f,'sha256').hexdigest() for f in (a,b))
    if base==candidate or args.baseline.samefile(args.candidate):
        raise RuntimeError('A/B requires distinct source-pinned diagnostic packages')
    bench.write_json(args.out/'metadata.json',{'scale':SCALE,'paired_blocks_per_comparison':args.blocks,
        'A/A_same_literal_ELF':base,'A/B_base':base,'A/B_candidate':candidate,
        'scope':'private dense colour stock SNI with authenticated separate bus and actual pixels; original cgroup plus process CPU and schedstat; unchanged ceilings', 'clock_ticks':exact.HZ})
    e={m:[] for m in ('AA','AB')}
    for block in range(1,args.blocks+1):
        order=ROLES if block%2 else ROLES[::-1]
        for mode in ('AA','AB') if (block-1)//2%2==0 else ('AB','AA'):
            row=dict(block=block,errors=[])
            for role in order:
                alias=args.baseline if mode=='AA' or role=='baseline' else args.candidate
                dest=args.out/mode/f'block-{block:02d}'/role
                hold_long=block==(1 if mode=='AA' else min(4,args.blocks))
                print(f'tray comparison={mode} block={block} role={role} long={hold_long}',flush=True)
                try:
                    run(alias,args.pointer,args.keyboard,args.tray,dest,SCALE,PROFILE,(2,10,60) if hold_long else (2,10),phase_observer=True)
                    result=json.loads((dest/'result.json').read_text()); verify(result)
                    row[role]=result
                except Exception as x:
                    failure=f'{type(x).__name__}: {x}'
                    row['errors'].append((role,failure)); print('scenario error',mode,block,role,failure,flush=True)
            e[mode].append(row)
            bench.write_json(args.out/mode/'observations.json',e[mode])
    summaries={m:summarize(rows) for m,rows in e.items()}
    bench.write_json(args.out/'comparison.json',summaries)
    print('Tray diagnostic evidence written; not an official release decision.',flush=True)
    return int(any(not row['complete'] for row in summaries.values())
               or not all(summaries['AB'].get('original_ceiling_scope_hosted_observer', {}).values()))

if __name__=='__main__':
    raise SystemExit(main())
