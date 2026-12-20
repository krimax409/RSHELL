"""Untimed, strict process-tree attribution by VMA backing, not allocation owner."""
from collections import Counter
import gzip
import os
from pathlib import Path
import re
import shutil

import bench_proc

HEADER = re.compile(r"^[0-9a-f]+-[0-9a-f]+\s+\S+\s+\S+\s+\S+\s+(\d+)(?:\s+(.*))?$")
FIELDS = {"Pss:": "pss_kib", "Rss:": "rss_kib"}


def kind(path, inode, exe):
    path = path.removesuffix(" (deleted)")
    name = Path(path).name.lower()
    if path == "[heap]":
        return "heap"
    if path.startswith(("/memfd:", "/dev/shm/", "/dev/zero", "/SYSV", "[anon_shmem:")):
        return "shmem_named"
    if not path or path.startswith(("[anon:", "[stack")):
        return "anonymous"
    if not inode or not path.startswith("/") or path.startswith("/dev/"):
        return "other_special"
    if path == exe:
        return "executable_file"
    if name.startswith("libllvm") and ".so" in name:
        return "llvm_file"
    if name.startswith(("libegl", "libgles", "libgl.", "libglx", "libgldispatch", "libglapi",
                        "libgallium", "libvulkan", "libgbm", "libdrm")) or "_dri.so" in name:
        return "mesa_gles_graphics_file"
    return "other_file"


def classify(lines, exe):
    files, buckets = {}, {}
    mapping = None
    values = {}
    def add():
        if mapping is None:
            return
        if set(values) != set(FIELDS.values()):
            raise ValueError(f"incomplete smaps mapping {mapping}")
        inode, path = mapping
        category = kind(path, inode, exe)
        buckets.setdefault(category, Counter()).update(values)
        files.setdefault((category, path or "[unnamed]"), Counter()).update(values)
    for line in lines:
        if header := HEADER.fullmatch(line.rstrip("\n")):
            add()
            mapping = (int(header[1]), header[2] or "")
            values = {}
            continue
        parts = line.split()
        if parts and parts[0] in FIELDS:
            field = FIELDS[parts[0]]
            if mapping is None or field in values or len(parts) != 3 or parts[2] != "kB":
                raise ValueError("unexpected smaps value")
            values[field] = bench_proc._uint(parts[1])
    add()
    if not files:
        raise ValueError("no smaps mappings")
    return buckets, [{"category": c, "path": p, **v} for (c,p),v in sorted(files.items())]


def sample(group, pid, out):
    out.mkdir()
    start = bench_proc.sample(group, pid)
    def complete(row):
        return row["pss_kib"] is not None and row["rss_kib"] is not None and pid in row["pids"]
    if not complete(start):
        raise RuntimeError("no strict starting rollup coverage")
    records, total = {}, {}
    for member in start["pids"]:
        root = Path("/proc") / str(member)
        executable = os.readlink(root/"exe").removesuffix(" (deleted)")
        # Parse the exact same bytes previously captured, never a second read.
        raw = out/f"{member}.smaps.gz"
        with (root/"smaps").open("rb") as src, gzip.open(raw,"wb", compresslevel=1) as dst:
            shutil.copyfileobj(src,dst)
        (out/f"{member}.smaps_rollup").write_bytes((root/"smaps_rollup").read_bytes())
        with gzip.open(raw,"rt",errors="strict") as source:
            by_kind, by_path = classify(source, executable)
        for key, counts in by_kind.items():
            total.setdefault(key, Counter()).update(counts)
        records[str(member)] = {"executable": executable, "categories": by_kind, "paths": by_path}
    end = bench_proc.sample(group,pid)
    if not complete(end) or start["pid_start_ticks"] != end["pid_start_ticks"]:
        raise RuntimeError("process identity/membership changed during smaps snapshot")
    return {"by_kind": total, "processes": records, "rollup_before": start, "rollup_after": end,
            "note": "non-atomic VMAs; file-backed labels describe mapping paths, not allocator or COW ownership"}
