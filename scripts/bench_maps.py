"""Diagnostic PSS by Linux mapping type; never called inside the timed phases."""

from collections import Counter
import os
from pathlib import Path
import re

import bench_proc

_MAP = re.compile(r"^[0-9a-f]+-[0-9a-f]+\s+\S+\s+\S+\s+\S+\s+\d+\s*(.*)$")
_FIELDS = {"Rss:": "rss_kib", "Pss:": "pss_kib"}


def mapping_kind(path: str, executable: str) -> str:
    path = path.removesuffix(" (deleted)")
    name = Path(path).name.lower()
    if path == executable:
        return "executable"
    if path == "[heap]":
        return "brk_heap"
    if path.startswith("[stack"):
        return "main_stack"
    if not path or path.startswith("[anon:"):
        # Includes malloc arenas, driver allocations, and anonymous worker stacks.
        return "anonymous"
    if path.startswith(("/memfd:", "/dev/shm/", "/dev/zero", "/SYSV")):
        return "shared_buffer_mappings"
    if name.startswith("libllvm"):
        return "llvm_library"
    if (path.startswith("/dev/dri/") or
            name.startswith(("libegl.", "libegl_", "libgl.", "libgles", "libglx",
                             "libgldispatch.", "libglapi.", "libvulkan", "libdrm",
                             "libgallium", "libnvidia-")) or
            name.endswith("_dri.so")):
        return "graphics_driver"
    if name.endswith((".ttf", ".ttc", ".otf", ".cache-8")):
        return "font_files"
    if ".so" in name:
        return "other_libraries"
    return "other"


def parse(lines, executable: str) -> dict:
    by_kind, by_file = {}, {}
    total = Counter()
    path = None
    values = {}

    def add_mapping():
        if path is None:
            return
        if set(values) != set(_FIELDS.values()):
            raise ValueError("incomplete smaps mapping")
        group = mapping_kind(path, executable)
        by_kind.setdefault(group, Counter()).update(values)
        by_file.setdefault(path or "[unnamed]", Counter()).update(values)
        total.update(values)

    for line in lines:
        if header := _MAP.match(line.rstrip("\n")):
            add_mapping()
            path, values = header[1], {}
            continue
        fields = line.split()
        if fields and fields[0] in _FIELDS:
            if len(fields) != 3 or fields[2] != "kB":
                raise ValueError("unexpected smaps value")
            values[_FIELDS[fields[0]]] = bench_proc._uint(fields[1])
    add_mapping()
    if not by_kind:
        raise ValueError("no smaps mappings")
    highest = sorted(by_file.items(), key=lambda item: (-item[1]["pss_kib"], item[0]))
    return {"by_kind": by_kind, "top_mappings": dict(highest[:20]), "mapping_total": total}


def thread_names(process: Path) -> Counter:
    names = Counter()
    for task in (process / "task").iterdir():
        try:
            name = (task / "comm").read_text(errors="replace").strip()
        except FileNotFoundError:
            continue  # Short-lived workers may exit while enumerating.
        names[name] += 1
    return names


def thread_activity(cgroup: Path, *, proc: Path = Path("/proc")) -> dict:
    """Observed scheduler/CPU counters of stable cgroup threads, not wakeups."""
    records, unreadable = {}, 0
    try:
        members = bench_proc._members(cgroup)
    except (OSError, ValueError):
        return {"threads": {}, "unreadable": 1}
    for member in sorted(members):
        task = proc / str(member) / "task"
        try:
            entries = tuple(task.iterdir())
        except OSError:
            unreadable += 1
            continue
        for entry in entries:
            try:
                tid = int(entry.name)
                start, state, ticks = bench_proc._stat(task, tid)
                if state in bench_proc._DEAD:
                    continue
                info = dict(line.split(":", 1) for line in (entry / "status").read_text().splitlines() if ":" in line)
                voluntary = bench_proc._uint(info["voluntary_ctxt_switches"].strip())
                forced = bench_proc._uint(info["nonvoluntary_ctxt_switches"].strip())
                name = (entry / "comm").read_text(errors="replace").strip()
                if bench_proc._stat(task, tid)[0] != start:
                    unreadable += 1
                    continue
            except (OSError, KeyError, ValueError):
                unreadable += 1
                continue
            records[(member, tid, start)] = (name, ticks, voluntary, forced)
    return {"threads": records, "unreadable": unreadable}


def thread_activity_delta(before: dict, after: dict) -> dict:
    names = {}
    prior, latter = before["threads"], after["threads"]
    rejected = 0
    for identity in prior.keys() & latter.keys():
        a, b = prior[identity], latter[identity]
        if a[0] != b[0] or any(end < begin for begin, end in zip(a[1:], b[1:])):
            rejected += 1
            continue
        group = names.setdefault(a[0], Counter())
        group.update(threads=1, cpu_ticks=b[1] - a[1], voluntary_switches=b[2] - a[2], forced_switches=b[3] - a[3])
    return {"scope": "stable matching cgroup threads; context switches are a proxy, not kernel wakeups",
            "by_thread_name": names, "starts": len(latter.keys() - prior.keys()),
            "exits": len(prior.keys() - latter.keys()), "identity_rejected": rejected,
            "unreadable_at_start": before["unreadable"], "unreadable_at_end": after["unreadable"]}


def sample(cgroup: Path, pid: int, *, proc: Path = Path("/proc"),
           raw: Path | None = None) -> dict:
    """Compare full mappings with a rollup; do not silently count a partial tree."""
    start = bench_proc.sample(cgroup, pid, proc=proc)
    if start["pss_kib"] is None:
        return {"available": False, "reason": "incomplete starting process tree"}
    processes = {}
    total = {}
    try:
        for member in start["pids"]:
            process = proc / str(member)
            executable = os.readlink(process / "exe").removesuffix(" (deleted)")
            if raw is None:
                with (process / "smaps").open(errors="replace") as source:
                    record = parse(source, executable)
            else:
                raw.mkdir(parents=True, exist_ok=True)
                maps = (process / "smaps").read_bytes()
                rollup = (process / "smaps_rollup").read_bytes()
                (raw / f"{member}.smaps").write_bytes(maps)
                (raw / f"{member}.smaps_rollup").write_bytes(rollup)
                record = parse(maps.decode(errors="replace").splitlines(), executable)
            record["threads_by_name"] = thread_names(process)
            processes[member] = record
            for kind, values in record["by_kind"].items():
                total.setdefault(kind, Counter()).update(values)
    except (OSError, ValueError) as err:
        return {"available": False, "reason": f"{type(err).__name__}: {err}"}
    end = bench_proc.sample(cgroup, pid, proc=proc)
    if end["pss_kib"] is None or start["pid_start_ticks"] != end["pid_start_ticks"]:
        return {"available": False, "reason": "daemon tree changed during attribution"}
    return {
        "available": True,
        "rollup_start_kib": {"pss": start["pss_kib"], "rss": start["rss_kib"]},
        "rollup_end_kib": {"pss": end["pss_kib"], "rss": end["rss_kib"]},
        "by_kind": total,
        "processes": processes,
    }
