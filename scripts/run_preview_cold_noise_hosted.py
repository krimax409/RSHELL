#!/usr/bin/env python3
"""Cold preview AB/BA methodology test. Original visual and timing checks are retained."""
import argparse
import hashlib
import json
from pathlib import Path
from statistics import median

import bench_github as bench
import bench_classic_preview_ab as gate
from bench_classic_first_preview_actual import (probe_after_receipt, join)
from bench_classic_parity import W, H, native_lab_env
from ui_lab import is_socket, open_lab, pointer_command
from ui_live_preview import prepare_source
from ui_classic_feature_parity import preview

ROLES=('baseline','candidate')
SCALE=1.0


def run_trial(args, path, alias, role, block, *, one_shot=False):
    source={}
    def prepare(lab, mock):
        source['window']=prepare_source(lab,mock,args.preview_target,'--damage-on-change')
        source['rect']=json.loads(mock.read_text())['clients'][0]['size']
    name='preview-static' if one_shot else 'preview'
    with bench.daemon_group() as (group, membership), open_lab(alias,size=(W,H),fixture='bar-worst',pointer=args.pointer,keyboard=args.keyboard,
                  tray=None,tray_count=8,defer_daemon=True,artifacts=path,prepare_fixture=prepare,
                  output_scale=SCALE,bar={'autohide':True,'live_preview':'never' if one_shot else 'always'}) as lab:
        lab.env.update(native_lab_env(lab)); lab.env.update(RSHELL_CLASSIC_LAB_TRACE='1',RSHELL_CLASSIC_PREVIEW_STAGE_TRACE='1')
        lab.shutdown_argv=(str(alias),'quit','--classic-lab')
        daemon, _, _ = bench.gated_launch(lab, group, membership,
                                         command=(str(alias),'daemon','--classic-lab'))
        lab.wait('private installed start-menu IPC',lambda:is_socket(lab.ipc))
        pointer=lab.directory/'pointer.pipe'
        def move(x,y):
            pointer_command(pointer,('abs',str(x),str(y)))
        def measure_first(started, shot, log):
            def packet():
                return probe_after_receipt(log.read_text(errors='replace'),started)
            result=lab.wait('verified first image-bearing frame presented',packet)
            result=join(log.read_text(errors='replace'),result['probe'],started,shot['capture_end_ns'])
            result['grim_capture_ms']=(shot['capture_end_ns']-shot['capture_begin_ns'])/1e6
            result['grim_misses']=shot['missed_frames']
            if not 398 <= result['phase_ms']['dwell_armed→dwell_elapsed'] < 1000:
                raise RuntimeError('preview dwell missing or wedged')
            return result
        move(W-4,H-1)
        result=preview(lab,group,daemon,source,move,scale=SCALE,one_shot=one_shot,
                       local_first_probe=None if one_shot else measure_first)
    bench.write_json(path/'result.json',{'case':name,'scale':SCALE,**result})
    if one_shot:
        if not (result['snapshot'] and result['no_recapture'] and result['short_hover_no_capture']):
            raise RuntimeError('cached presentation invariants failed')
        return {'role': role,'stable_preview_pixels':gate.stable_preview_pixels(path,one_shot=True)}
    row=gate.compact({'case':name,'scale':SCALE,**result})
    row['stable_preview_pixels']=gate.stable_preview_pixels(path)
    assert row['source_rect']==[960,360] and row['target_loss'] and row['card_focus_and_close_request']
    assert abs(result['first_color_ms']-result['diagnostic_first_presented']['screenshot_upper_ms_from_request']) < 1e-8
    row['parsed_proof']=result['diagnostic_first_presented']
    return dict(role=role,block=block,**row)


def report(rows,static,blocks):
    result=gate.compare(rows,blocks)
    result['static_rules_pass']=len(static)==2 and all('error' not in x for x in static)
    if result['static_rules_pass']:
        result['static_rules_pass']=static[0]['stable_preview_pixels']==static[1]['stable_preview_pixels']
    numbers={}
    for role in ROLES:
        a=[r['parsed_proof'] for r in rows if r['role']==role and 'parsed_proof' in r]
        if a:
            keys=('true_first_hover_to_present_ms','pointer_request_to_present_upper_ms',
                  'screenshot_upper_ms_from_request','readback_end_relative_to_presentation_ms','grim_capture_ms')
            numbers[role]={k:bench.numeric_summary(q[k] for q in a) for k in keys}
            numbers[role]['phase_ms']={p:bench.numeric_summary(q['phase_ms'][p] for q in a) for p in a[0]['phase_ms']}
    result['actual_presented_separately']=numbers
    if len(numbers)==2 and all(x['true_first_hover_to_present_ms']['n']==blocks for x in numbers.values()):
        result['actual_p95_within_original_one_frame_budget']=numbers['candidate']['true_first_hover_to_present_ms']['p95']<=numbers['baseline']['true_first_hover_to_present_ms']['p95']+16.7
        d=[next(r['parsed_proof']['true_first_hover_to_present_ms'] for r in rows if r['block']==i and r['role']=='candidate')-next(r['parsed_proof']['true_first_hover_to_present_ms'] for r in rows if r['block']==i and r['role']=='baseline') for i in range(1,blocks+1)]
        result['actual_matched_deltas_ms']=dict(min=min(d),max=max(d),median=median(d),samples=d)
        # Public diagnostic pairs contain relative durations only. This makes
        # A/A tails auditable without raw pointer/Wayland logs or screenshots.
        result['matched_first_ms']=[
            dict(block=i, roles={
                role: {
                    k: proof[k] for k in (
                        'true_first_hover_to_present_ms',
                        'pointer_request_to_present_upper_ms',
                        'screenshot_upper_ms_from_request',
                        'readback_end_relative_to_presentation_ms',
                        'grim_capture_ms',
                    )
                } for role, proof in (
                    (r['role'],r['parsed_proof']) for r in rows if r['block']==i
                )
            })
            for i in range(1,blocks+1)
        ]

    result['diagnostic_only']=True
    return result


def main():
    cli=argparse.ArgumentParser(description=__doc__)
    for n in ('baseline','candidate','pointer','keyboard','preview-target','out'):
        cli.add_argument('--'+n,type=Path,required=True)
    cli.add_argument('--blocks',type=int,choices=(2,20,24),required=True)
    args=cli.parse_args()
    bench.hosted_only()
    args.out.mkdir(parents=True,exist_ok=False)
    with args.baseline.open('rb') as a, args.candidate.open('rb') as b:
        base,candidate=(hashlib.file_digest(f,'sha256').hexdigest() for f in (a,b))
    if base==candidate or args.baseline.samefile(args.candidate):
        raise RuntimeError('A/B requires distinct source-pinned diagnostic packages')
    bench.write_json(args.out/'metadata.json',{'scale':SCALE,'paired_blocks_per_comparison':args.blocks,
        'A/A_same_literal_ELF':base,'A/B_base':base,'A/B_candidate':candidate,
        'sway':bench.command_text('sway','--version'),'gpu':'local Sway/Pixman, no physical GPU evidence',
        'scope':'cold first real preview; private Sway app presentation and original screenshot measured separately; official unchanged'})
    evidence={key:[] for key in ('AA','AB')}
    fixed={key:[] for key in evidence}
    def alias(key, role):
        return args.baseline if key=='AA' or role=='baseline' else args.candidate
    def record(target,key,role,block,one_shot=False):
        kind='static' if one_shot else f'block-{block:02d}'
        try:
            row=run_trial(args,args.out/key/kind/role,alias(key,role),role,block,one_shot=one_shot,
                          )
        except Exception as e:
            row={'role':role,'block':block,'error':f'{type(e).__name__}: {e}'}
            print('scenario error',key,block,role,row['error'],flush=True)
        target[key].append(row)
        bench.write_json(args.out/key/'observations.json',evidence[key])
    for block in range(1,args.blocks+1):
        order=ROLES if block%2 else ROLES[::-1]
        for key in ('AA','AB') if (block-1)//2%2==0 else ('AB','AA'):
            for role in order:
                print(f'cold preview comparison={key} block={block} role={role}',flush=True)
                record(evidence,key,role,block)
    for key in evidence:
        for role in ROLES:
            print(f'cached preview comparison={key} role={role}',flush=True)
            record(fixed,key,role,0,one_shot=True)
        bench.write_json(args.out/key/'static.json',fixed[key])
    complete={key:report(rows,fixed[key],args.blocks) for key,rows in evidence.items()}
    bench.write_json(args.out/'comparison.json',complete)
    print('Preview evidence written; not an official release decision.',flush=True)
    complete_phases = all(r.get('actual_p95_within_original_one_frame_budget') is not None
                          and r['static_rules_pass'] for r in complete.values())
    ab = complete['AB']
    return int(not complete_phases or not ab.get('pass') or not ab.get('actual_p95_within_original_one_frame_budget'))

if __name__=='__main__':
    raise SystemExit(main())
