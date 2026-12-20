"""Private hosted pilot; initial-owner attribution only, never a release gate."""
import argparse
import hashlib
import json
import subprocess
from pathlib import Path
import tempfile

import bench_github as bench
from run_sni_cpu_noise_hosted import verify
from ui_classic_sni_pressure import run

LANES = (("baseline", "off"), ("baseline", "wall"), ("baseline", "cpu"), ("candidate", "cpu"))


def public_record(raw, mode):
    verify(raw)
    probe = raw["registration_probe"]
    if probe["mode"] != mode or "incomplete" in probe:
        raise ValueError("incomplete or mismatched registration receipts")
    if mode != "off":
        if probe["item_registered_signal_count"] != 0 or 4 not in probe["watcher_list_counts"]:
            raise ValueError("not a stock watcher-bootstrap cohort")
        for value in probe["synchronous_phases"].values():
            if (value["cpu_ms"] is None) != (mode == "wall"):
                raise ValueError("wrong clock mode for registration receipt")
    clocks = raw["diagnostic_cpu_phases"]["owner_registration"]
    return dict(process_cpu_ms=clocks["cpu_ns"]/1e6,
                tray_cpu_ms=clocks["thread_names"].get("tray",{}).get("runtime_ns",0)/1e6,
                unattributed_cpu_ms=clocks["unmatched_cpu_ns"]/1e6,
                stable_threads=clocks["same_stable_threads"],
                bracket_spread_ms=[x/1e6 for x in clocks["snapshot_spread_ns"]],
                stock_refresh_tree_cpu_ms=raw["same_data_refresh_cpu"]["usage_delta_usec"]/1000,
                registration=probe)


def paired(blocks):
    pairs={}
    for block in blocks:
        lanes={(r['role'],r['mode']):r for r in block['rows']}
        if len(lanes)!=len(LANES) or any(row.get('complete') is False for row in lanes.values()):
            return {}
        for label, src, dest in (
            ('overhead_wall_vs_off',LANES[0],LANES[1]), ('overhead_cpu_vs_off',LANES[0],LANES[2]),
            ('attribution_candidate_vs_base_cpu_mode',LANES[2],LANES[3])):
            pairs.setdefault(label,[]).append({
                k: lanes[dest][k]-lanes[src][k] for k in ('process_cpu_ms','tray_cpu_ms')})
    return pairs


def main():
    p=argparse.ArgumentParser(description=__doc__)
    for name in ("baseline","candidate","pointer","keyboard","tray","out"):
        p.add_argument("--"+name,type=Path,required=True)
    args=p.parse_args()
    bench.hosted_only()
    if args.baseline.samefile(args.candidate):
        p.error("the candidate must differ from the baseline")
    with args.baseline.open("rb") as a,args.candidate.open("rb") as b:
        elf=[hashlib.file_digest(f,"sha256").hexdigest() for f in (a,b)]
    if elf[0] == elf[1] or any(getattr(args,r).name != "start-menu" for r in ("baseline","candidate")):
        p.error("require distinct exact installed start-menu ELFs")
    args.out.mkdir(parents=True,exist_ok=False)
    results, failed = [], False
    with tempfile.TemporaryDirectory(prefix="rshell-registration-pilot-") as private:
        for index,lanes in enumerate((LANES,LANES[::-1]),1):
            fingerprints=[]
            block=[]
            for role,mode in lanes:
                path=Path(private)/f"block-{index}-{role}-{mode}"
                try:
                    run(str(getattr(args,role).absolute()),args.pointer,args.keyboard,args.tray,
                        path,1.0,"color",(2,10),phase_observer=True,registration_probe=mode)
                    data=json.loads((path/"result.json").read_text())
                    row=public_record(data,mode)
                    fingerprints.append(data["pixels"])
                except (KeyError, RuntimeError, TypeError, ValueError, OSError, subprocess.SubprocessError):
                    row={"complete":False}
                    failed=True
                block.append(dict(role=role,mode=mode,**row))
            equal_rgb = len(fingerprints)==4 and all(fp==fingerprints[0] for fp in fingerprints)
            failed |= not equal_rgb
            results.append(dict(block=index,rows=block,exact_stock_rgb=equal_rgb))
    bench.write_json(args.out/"registration-pilot.json",
                     dict(diagnostic_only=True,release_verdict=None,n=2,elf=dict(zip(("baseline","candidate"),elf)),
                          rows=results,paired_deltas=paired(results),complete=not failed))
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
