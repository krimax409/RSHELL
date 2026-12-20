#!/usr/bin/env python3
"""Replay archived actual Wayland images without changing any pixel oracle."""
import hashlib
import importlib.util
import json
from pathlib import Path
import statistics
import sys
import time
import zipfile

from gridlines import decode_png


def older(path):
    spec = importlib.util.spec_from_file_location("gridlines_baseline",path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.decode_png


def sample(decoder,images):
    t = time.perf_counter_ns()
    for data in images:
        decoder(data)
    return (time.perf_counter_ns() - t)/1e6


if __name__ == "__main__":
    baseline,archive,out = map(Path,sys.argv[1:])
    arms = {"base":older(baseline),"candidate":decode_png}
    groups = {}
    report = {"scope":"hosted exact PNG observer replay, not RSHELL performance",
              "source_archive_sha256":hashlib.sha256(archive.read_bytes()).hexdigest(),
              "groups":groups}
    with zipfile.ZipFile(archive) as z:
        names = set(z.namelist())
        for scale in ("1.0","1.25"):
            members = []
            for n in (1,2):
                prefix = f"scale-{scale}/block-{n:03}/native_candidate"
                members.extend(f"{prefix}/pair-{scene}-0.png" for scene in ("bar","home","search"))
            prefix = f"active-preview/scale-{scale}/block-001/candidate/{scale}/preview"
            members.extend(f"{prefix}/preview-color-{c}.png" for c in ("a","b"))
            if not set(members) <= names:
                raise RuntimeError(f"exact staged corpus missing: {sorted(set(members)-names)}")
            images = [z.read(n) for n in members]
            for name,data in zip(members,images):
                if arms["base"](data) != arms["candidate"](data):
                    raise RuntimeError(f"decoded RGB changed: {name}")
            timing = {role:[] for role in arms}
            for _ in range(3):
                for role in ("base","candidate","candidate","base"):
                    timing[role].append(sample(arms[role],images))
            p50 = {role:statistics.median(samples) for role,samples in timing.items()}
            groups[scale] = {"paths":members,"images":len(images),"identical_rgb":True,
                "same_vm_batch_ms":timing,"median_ms":p50,"speedup":p50["base"]/p50["candidate"]}
    report["pass"] = all(m["identical_rgb"] and m["speedup"] >= 1.25 for m in groups.values())
    out.write_text(json.dumps(report,indent=2,allow_nan=False)+"\n")
    print(json.dumps(report,indent=2))
    raise SystemExit(not report["pass"])
