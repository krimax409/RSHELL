"""Protect baseline selection against dirty, incompatible and undersampled runs."""

from pathlib import Path
import runpy

compare = runpy.run_path(str(Path(__file__).with_name("bench-run")))["comparison"]


def sample(cpu):
    return {"profile": "normal", "inputs": {"version": 1}, "status": "PASS", "metrics": {
        "cpu_avg_cores": cpu, "rss_peak_kib": 65536, "pss_end_kib": 40960,
    }}


record = {"schema_version": 1, "host": {"hostname": "test"}, "workload": {"kind": "quick"}}


def series(commit, *samples, dirty=False, **overrides):
    return {**record, "git": {"commit": commit, "dirty": dirty}, "status": "PASS",
            "samples": samples, **overrides}


rows = [series("old", sample(0.10), sample(0.12), sample(0.11)),
        series("parent", sample(0.40), sample(0.40)),
        series("parent", sample(0.40), dirty=True),
        series("parent", sample(0.40), host={"hostname": "another"}),
        series("parent", sample(0.40), workload={"kind": "soak"})]

result = compare([sample(0.19)], record, rows, ["head", "parent", "old"])
assert result["baseline_commit"] == "old" and result["baseline_samples"] == 3, result
assert result["status"] == "WARN" and result["warnings"] == ["cpu_avg_cores"], result
assert compare([sample(0.19)], record, rows, ["parent"])["status"] == "PASS-UNBASED"

rows.append(series("parent", sample(0.40)))
result = compare([sample(0.19)], record, rows, ["head", "parent", "old"])
assert result["baseline_commit"] == "parent" and result["status"] == "PASS", result
assert compare([dict(sample(0.19), status="FAIL")], record, rows, ["old"])["status"] == "FAIL"
print("benchmark baseline checks passed")
