#!/usr/bin/env python3
"""Compare build scheduling, not application performance or full fresh CI wall time."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import time

# Exact outputs from 50563489416, not the worktree containing this script.
PINNED = {
    "baseline": ("a3adc77cc0cc66a6ffb15cb73ee8c6c89a0bcbfb",
                 "97a52d3fafc684559fa53b065f832f6788214f49",
                 "856bf63db83bbc72edc562f8a2382c4c3076f9ec4e2c332d564807e5ab66a0e7"),
    "candidate": ("1a3df92f4e0f2164b8225fed3470d2585611c940",
                  "95b0bf4ed07ef54398871796d154f75c35795397",
                  "b87afc0515c2352989ca8adaf930ab22f59d418a2e9adde05d689bbe85776be8"),
}
COMPILE_MARKER = "Compiling rshell-native-shm-spike v"


def read(*argv):
    return subprocess.check_output(argv, text=True).strip()


def document(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def timed(out, tag, argv):
    start = time.monotonic()
    count = 0
    with (out / (tag + ".json")).open("w") as data, (out / (tag + ".log")).open("w") as log:
        proc = subprocess.Popen(argv, stdout=data, stderr=subprocess.PIPE, text=True)
        for line in proc.stderr:
            count += line.count(COMPILE_MARKER)
            log.write(f"{time.monotonic()-start:10.3f} {line}")
            log.flush()
        result = proc.wait()
    seconds = time.monotonic() - start
    print(f"{tag}: {seconds:.3f}s; rshell compile markers={count}; exit={result}", flush=True)
    if result:
        print((out / (tag + ".log")).read_text()[-6400:], flush=True)
        raise subprocess.CalledProcessError(result, argv)
    data = json.loads((out / (tag + ".json")).read_text())
    return seconds, count, {x["drvPath"]: x["outputs"]["out"] for x in data}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in (*PINNED, "out"):
        parser.add_argument("--"+name, type=Path, required=True)
    args = parser.parse_args()
    if os.geteuid() == 0 or (os.getenv("GITHUB_ACTIONS"), os.getenv("RUNNER_ENVIRONMENT"), os.getenv("RUNNER_ARCH")) != (
            "true", "github-hosted", "X64"):
        raise RuntimeError("expected an isolated GitHub-hosted amd64 runner")
    if len(os.sched_getaffinity(0)) != 4:
        raise RuntimeError("this experiment is calibrated for four available vCPUs")
    out = args.out
    out.mkdir(parents=True, exist_ok=True)
    (out/"lscpu.txt").write_text(read("lscpu")+"\n")
    (out/"nix-version.txt").write_text(read("nix","--version")+"\n")
    (out/"kernel.txt").write_text(read("uname","-a")+"\n")
    refs, derivations = {}, {}
    for role, (sha, tree, _) in PINNED.items():
        path = getattr(args, role).resolve(strict=True)
        if (read("git","-C",path,"rev-parse","HEAD"),
            read("git","-C",path,"rev-parse","HEAD:crates")) != (sha,tree):
            raise RuntimeError(f"unverified {role} source")
        if read("git","-C",path,"status","--porcelain"):
            raise RuntimeError(f"uncommitted source in {role}")
        refs[role] = f"path:{path}#default"
        attr = f"path:{path}#packages.x86_64-linux.default.drvPath"
        derivations[role] = read("nix","eval","--no-write-lock-file","--raw",attr)
    assert len(set(derivations.values())) == 2

    config = ["nix","build","--no-write-lock-file","--max-jobs","2","--cores","2",
              "--option","builders","","--no-link","--json","--print-build-logs"]
    names = tuple(PINNED)
    # This first realization has cold dependencies and downloads. It is not
    # directly compared to the warm timings on this same machine.
    cold_secs, cold_count, roots = timed(out, "bootstrap-dag", config+[refs[n] for n in names])
    if set(roots) != set(derivations.values()):
        raise RuntimeError("Nix returned other derivations")
    deployed = {}
    for role, (sha, tree, expected) in PINNED.items():
        root = Path(roots[derivations[role]])
        executable = root/"bin/start-menu"
        if not executable.is_symlink() or not os.access(executable, os.X_OK):
            raise RuntimeError(f"{role} missing the installed entrypoint")
        digest = hashlib.sha256(executable.read_bytes()).hexdigest()
        if digest != expected:
            raise RuntimeError(f"{role} changed ELF: {digest} != {expected}")
        closure = sorted(read("nix","path-info","-rS",root).splitlines())
        (out/(role+"-closure.txt")).write_text("\n".join(closure)+"\n")
        deployed[role] = {"sha":sha,"source_tree":tree,"drv":derivations[role],"root":str(root),
                          "elf_sha256":digest,"closure_paths":len(closure)}
    records = {"packages":deployed,"bootstrap_dag_seconds":cold_secs,
               "bootstrap_compile_markers":cold_count,"same_vm":[]}
    document(out/"summary.json", records)

    def verify(chosen, got):
        if got != {derivations[n]:roots[derivations[n]] for n in chosen}:
            raise RuntimeError("replay realized a different package")

    # Check every matched replay really recompiles and passes Nix's output
    # reproducibility check. No dependency fetch or Cargo cache during A/B.
    rebuild = config+["--rebuild","--offline"]
    orders = (("serial",names),("dag",names),
              ("dag",names[::-1]),("serial",names[::-1]))
    for i, (policy, order) in enumerate(orders,1):
        chosen = [order] if policy == "dag" else [(name,) for name in order]
        total = 0.0
        for batch, group in enumerate(chosen,1):
            sec, count, built = timed(out, f"{i}-{policy}-rebuild-{batch}",
                                      rebuild+[refs[n] for n in group])
            verify(group,built)
            # Nix may compile the same root again for its checkPhase.
            # --rebuild checks every exact drv; this is a minimum sanity bound.
            if count < len(group):
                raise RuntimeError("missing real compile markers for forced Nix rebuild")
            total += sec
        records["same_vm"].append({"policy":policy,"order":order,"wall_seconds":total})
        document(out/"summary.json",records)

    for policy in ("serial","dag"):
        if policy == "dag":
            sec,count,got = timed(out,"dag-fully-warm",config+["--offline"]+[refs[n] for n in names])
        else:
            sec,count,got = _warm_serial(out,config,refs,names,verify)
        verify(names,got)
        if count:
            raise RuntimeError("fully warm replay unexpectedly recompiled")
        records[f"{policy}_fully_warm_seconds"] = sec
    s, d, d2, s2 = (item["wall_seconds"] for item in records["same_vm"])
    pairs = [s-d,s2-d2]
    records["dependency_warm_savings_seconds"] = pairs
    records["dependency_warm_median_savings_seconds"] = statistics.median(pairs)
    records["recommend_sched_change"] = min(pairs)>0 and statistics.median(pairs) >15
    document(out/"summary.json",records)
    print(json.dumps(records,indent=2))


def _warm_serial(out,config,refs,names,verify):
    seconds,count,combined = 0.0,0,{}
    for n in names:
        sec,built,paths = timed(out,f"serial-fully-warm-{n}",config+["--offline",refs[n]])
        verify((n,),paths)
        seconds += sec
        count += built
        combined.update(paths)
    return seconds,count,combined


if __name__ == "__main__":
    main()
