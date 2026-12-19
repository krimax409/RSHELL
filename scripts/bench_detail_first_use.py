"""Eager/lazy first visible detail draw, render + synchronous readback, not scanout."""
from pathlib import Path
import json
import math
import statistics
import subprocess

out = Path("result")
rows = []
for trial in range(32):
    for primitive in ("shadow", "path", "underline"):
        pngs = {}
        for variant in (("eager", "lazy") if trial % 2 == 0 else ("lazy", "eager")):
            png = out / f"{primitive}-{variant}-{trial:02}.png"
            pngs[variant] = png
            sample = json.loads(subprocess.check_output(
                [str(out / "bin" / variant), primitive, str(png)], text=True,
            ))
            rows.append({"variant": variant, "trial": trial, **sample})
        assert pngs["eager"].read_bytes() == pngs["lazy"].read_bytes(), (trial, primitive)

def distribution(xs):
    xs = sorted(xs)
    return {"n": len(xs), "p50": statistics.median(xs),
            "p95": xs[math.ceil(.95*len(xs))-1], "max": max(xs)}

def metrics(row):
    return {"init":row["init_ms"], "first":row["readback_ms"][0],
            "repeat_within_process_median":statistics.median(row["readback_ms"][1:])}

summary = {}
for primitive in ("shadow", "path", "underline"):
    group = {v: [metrics(r) for r in rows if r["primitive"] == primitive and r["variant"] == v]
             for v in ("eager", "lazy")}
    summary[primitive] = {v: {m: distribution([row[m] for row in group[v]]) for m in group[v][0]}
                          for v in group}
    summary[primitive]["paired_lazy_minus_eager"] = {
        m: distribution([b[m]-a[m] for a,b in zip(group["eager"],group["lazy"],strict=True)])
        for m in group["eager"][0]
    }
(out/"raw.json").write_text(json.dumps(rows, indent=2))
(out/"summary.json").write_text(json.dumps(summary, indent=2))
print(json.dumps(summary, indent=2))
