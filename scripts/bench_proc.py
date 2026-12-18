"""Linux daemon-cgroup accounting and best-effort, completeness-checked RAM samples."""

import os
from pathlib import Path
import time

_HZ = os.sysconf("SC_CLK_TCK")
_DEAD = {"Z", "X", "x"}


def _uint(value: str | bytes) -> int:
    result = int(value)
    if result < 0:
        raise ValueError(f"negative counter: {value}")
    return result


def _members(cgroup: Path) -> set[int]:
    # An empty parent cgroup can still have populated child cgroups.
    members = set()
    dirs = [cgroup]
    while dirs:
        directory = dirs.pop()
        members.update(_uint(line) for line in (directory / "cgroup.procs").read_text().splitlines())
        dirs.extend(path for path in directory.iterdir() if not path.is_symlink() and path.is_dir())
    return members


def _stat(proc: Path, pid: int) -> tuple[int, str, int]:
    # comm is arbitrary bytes; spaces, newlines and parentheses can occur.
    raw = (proc / str(pid) / "stat").read_bytes()
    prefix, end, tail = raw.rpartition(b")")
    fields = tail.split()
    if not end or prefix.split(b" ", 1)[0] != str(pid).encode() or len(fields) < 20:
        raise ValueError("invalid proc stat")
    return _uint(fields[19]), fields[0].decode("ascii"), _uint(fields[11]) + _uint(fields[12])


def _ram(proc: Path, pid: int) -> dict[str, int]:
    values = {}
    keys = {"Rss:": "rss_kib", "Pss:": "pss_kib"}
    for line in (proc / str(pid) / "smaps_rollup").read_text().splitlines():
        fields = line.split()
        if fields and fields[0] in keys and len(fields) == 3 and fields[2] == "kB":
            values[keys[fields[0]]] = _uint(fields[1])
    return values


def _issue(errors: dict, key: str, err: Exception) -> None:
    reason = err.strerror if isinstance(err, OSError) else str(err)
    errors[key] = reason or type(err).__name__


def sample(cgroup: Path, root_pid: int, *, proc: Path = Path("/proc")) -> dict:
    """Cumulative CPU in usec; RAM sums live members, not cgroup page charges.

    Serialize daemon_start_ticks across samples and reject a changed identity in
    the caller. A numeric RAM sum requires complete coverage of a stable member
    set; this is a sampled observation, not an atomic kernel snapshot.
    """
    t_ns = time.monotonic_ns()
    report = dict(t_ns=t_ns, cpu_usage_usec=None, daemon_cpu_usec=None,
                  daemon_start_ticks=None, rss_kib=None, pss_kib=None,
                  cgroup_memory_peak_bytes=None, pids=[], pid_start_ticks={},
                  coverage=dict(members=None, stable_live=0, rss=0, pss=0, complete=False),
                  reasons={})
    errors = report["reasons"]
    coverage = report["coverage"]
    try:
        stats = dict(line.split() for line in (cgroup / "cpu.stat").read_text().splitlines())
        report["cpu_usage_usec"] = _uint(stats["usage_usec"])
    except (OSError, KeyError, ValueError) as err:
        _issue(errors, "cpu_usage_usec", err)
    try:
        report["cgroup_memory_peak_bytes"] = _uint((cgroup / "memory.peak").read_text())
    except (OSError, ValueError) as err:
        _issue(errors, "cgroup_memory_peak_bytes", err)
    try:
        first = _members(cgroup)
    except (OSError, ValueError) as err:
        _issue(errors, "membership", err)
        return report
    coverage["members"] = len(first)

    before = {}
    ram = {}
    for pid in sorted(first):
        try:
            before[pid] = _stat(proc, pid)
        except (OSError, ValueError) as err:
            _issue(errors, f"pid:{pid}:stat", err)
            continue
        if before[pid][1] in _DEAD:
            continue
        try:
            ram[pid] = _ram(proc, pid)
        except (OSError, ValueError) as err:
            _issue(errors, f"pid:{pid}:smaps_rollup", err)
    try:
        last = _members(cgroup)
    except (OSError, ValueError) as err:
        _issue(errors, "membership", err)
        return report
    stable = {}
    complete = first == last and len(before) == len(first)
    if first != last:
        errors["membership"] = "cgroup membership changed during sample"

    for pid in sorted(before.keys() & last):
        try:
            after = _stat(proc, pid)
        except (OSError, ValueError) as err:
            _issue(errors, f"pid:{pid}:stat", err)
            complete = False
            continue
        start, state, ticks = before[pid]
        if start != after[0] or ticks > after[2] or (state in _DEAD) != (after[1] in _DEAD):
            errors[f"pid:{pid}:stat"] = "identity or liveness changed during sample"
            complete = False
            continue
        if state not in _DEAD:
            stable[pid] = start
            if pid == root_pid:
                report["daemon_start_ticks"] = start
                report["daemon_cpu_usec"] = ticks * 1_000_000 // _HZ

    report["pids"] = list(stable)
    report["pid_start_ticks"] = stable
    coverage["stable_live"] = len(stable)
    coverage["complete"] = complete
    if root_pid not in stable:
        errors["daemon_cpu_usec"] = "daemon is not a stable live member"
    for metric, short in (("rss_kib", "rss"), ("pss_kib", "pss")):
        values = [(ram.get(pid) or {}).get(metric) for pid in stable]
        coverage[short] = sum(value is not None for value in values)
        # No daemon means this is not a usable benchmark observation.
        if complete and root_pid in stable and coverage[short] == len(stable):
            report[metric] = sum(values)
        else:
            errors[metric] = "incomplete live-process memory coverage"
    return report
