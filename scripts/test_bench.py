"""Protect baseline selection against dirty, incompatible and undersampled runs."""

from pathlib import Path
import runpy
from tempfile import TemporaryDirectory

bench = runpy.run_path(str(Path(__file__).with_name("bench-run")))
compare = bench["comparison"]
git_info = bench["git_info"]
run = bench["run"]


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
# Source added before git add must never become part of a supposedly clean baseline.
with TemporaryDirectory() as directory:
    path = Path(directory)
    run("git", "init", "-q", cwd=path)
    run("git", "-c", "user.name=RSHELL test", "-c", "user.email=rshell-test@example.invalid",
        "commit", "--allow-empty", "-m", "baseline", cwd=path)
    clean = git_info(path)
    assert not clean["dirty"], clean
    (path / "benchmarks/artifacts").mkdir(parents=True)
    (path / "benchmarks/artifacts/output.png").touch()
    assert not git_info(path)["dirty"]
    fresh = path / "new file.rs"
    fresh.write_text("before")
    added = git_info(path)
    assert added["dirty"] and "?? new file.rs" in added["changed_files"], added
    fresh.write_text("after")
    assert added["diff_sha256"] != git_info(path)["diff_sha256"]

print("benchmark baseline and provenance checks passed")
