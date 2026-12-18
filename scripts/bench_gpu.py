"""Per-client Linux DRM accounting; never substitutes host counters or system RAM.

Source: https://docs.kernel.org/gpu/drm-usage-stats.html
Resident bytes are attributed to DRM clients, not unique physical allocations:
a buffer imported by multiple *different* clients may still count more than once.
"""

import re
from pathlib import Path

# Only device-local memory regions with a known driver convention. The legacy
# amdgpu drm-memory-vram field is a resident alias, not a second counter.
_VRAM = {
    "amdgpu": r"vram",
    "i915": r"local[0-9]*",
    "xe": r"vram[0-9]*",
}
_UNITS = {"bytes": 1, "KiB": 1024, "MiB": 1024**2, "GiB": 1024**3}
_SOFTWARE = "software_renderer_uses_cpu"


def _value(fields, key, units):
    pieces = fields.get(key, "").split()
    if not pieces or len(pieces) > 2 or not re.fullmatch(r"[0-9]{1,20}", pieces[0]):
        return None
    scale = units.get(pieces[1] if len(pieces) == 2 else "")
    return None if scale is None else int(pieces[0]) * scale


def _unavailable(renderer, reason):
    return {
        "renderer": renderer, "source": "proc_drm_fdinfo", "available": False,
        "reason": reason, "resident_vram_bytes": None, "vram_reason": reason, "clients": [],
        "limitations": [],
    }


def _parse(text):
    fields = {}
    for line in text.splitlines():
        key, sep, value = line.partition(":")
        if sep and key.startswith("drm-"):
            fields[key] = value.strip()
    driver = fields.get("drm-driver")
    if not driver:
        return None, None
    if driver not in _VRAM:
        return None, "driver_not_supported:" + driver
    device = fields.get("drm-pdev", "").lower()
    client = _value(fields, "drm-client-id", {"": 1})
    if not re.fullmatch(r"[0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-7]", device) or client is None:
        return None, "missing_device_or_client_id"

    engines = {}
    for key in fields:
        if key.startswith("drm-engine-") and not key.startswith("drm-engine-capacity-"):
            engine = key.removeprefix("drm-engine-")
            busy = _value(fields, key, {"ns": 1})
            capacity_key = "drm-engine-capacity-" + engine
            capacity = _value(fields, capacity_key, {"": 1}) if capacity_key in fields else 1
            if engine and busy is not None and capacity:
                engines[engine] = {"busy_ns": busy, "capacity": capacity}

    regions = [
        _value(fields, key, _UNITS)
        for key in fields
        if key.startswith("drm-resident-")
        and re.fullmatch(_VRAM[driver], key.removeprefix("drm-resident-"))
    ]
    if not regions and driver == "amdgpu" and "drm-memory-vram" in fields:
        regions = [_value(fields, "drm-memory-vram", _UNITS)]
    resident = sum(regions) if regions and all(value is not None for value in regions) else None
    return {
        "driver": driver, "device": device, "client_id": client,
        "engines": engines, "resident_vram_bytes": resident,
    }, None


def _identity(client):
    return client["device"], client["client_id"]


def sample(pids: list[int], renderer: str, *, proc: Path = Path("/proc")) -> dict:
    """Snapshot target processes only, JSON serializable. Duplicated DRM FDs
    (including inherited/shared FDs across supplied PIDs) count once.
    """
    if renderer.lower() in {"software-lavapipe", "lavapipe", "llvmpipe", "software"}:
        return _unavailable(renderer, _SOFTWARE)
    if not pids:
        return _unavailable(renderer, "no_target_processes")
    clients = {}
    limitations = set()
    for pid in sorted(set(pids)):
        # PIDs must be positive integers, not arbitrary proc path components.
        if type(pid) is not int or pid <= 0:
            limitations.add("invalid_pid")
            continue
        try:
            entries = sorted((proc / str(pid) / "fdinfo").iterdir())
        except OSError:
            limitations.add("target_fdinfo_unreadable")
            continue
        for fd in entries:
            if not fd.name.isascii() or not fd.name.isdecimal():
                continue
            try:
                entry, limitation = _parse(fd.read_text(encoding="ascii", errors="replace"))
            except FileNotFoundError:
                # Ordinary descriptor churn during enumeration.
                continue
            except OSError:
                limitations.add("target_fdinfo_unreadable")
                continue
            if limitation:
                limitations.add(limitation)
            if entry is not None:
                clients[_identity(entry)] = entry

    if not clients:
        reason = "no_drm_clients" if not limitations else (
            next(iter(limitations)) if len(limitations) == 1 else "target_drm_accounting_unavailable"
        )
        return _unavailable(renderer, reason) | {"limitations": sorted(limitations)}

    ranked = [clients[key] for key in sorted(clients)]
    vram = [client["resident_vram_bytes"] for client in ranked]
    if limitations:
        vram_reason = "incomplete_target_drm_accounting"
    elif any(value is None for value in vram):
        vram_reason = "resident_device_local_memory_not_exported"
    else:
        vram_reason = None
    return {
        "renderer": renderer, "source": "proc_drm_fdinfo",
        "available": any(client["engines"] for client in ranked) or vram_reason is None,
        "reason": None if any(client["engines"] for client in ranked) or vram_reason is None
        else "no_supported_target_counters",
        "resident_vram_bytes": None if vram_reason else sum(vram),
        "vram_reason": vram_reason,
        "clients": ranked,
        "limitations": sorted(limitations),
    }


def delta(before: dict, after: dict, wall_ns: int) -> dict:
    """Derive capacity-normalized engine utilization per device, not host-wide.
    A scope change, missing counter, or backwards counter is not zero usage.
    """

    def result(engines=None, reason=None):
        return {
            "available": bool(engines), "reason": reason,
            "wall_ns": wall_ns, "engines": engines or [],
        }

    if before["renderer"] != after["renderer"]:
        return result(reason="renderer_changed")
    if not before["clients"] or not after["clients"]:
        return result(reason=after["reason"] or before["reason"] or "no_drm_clients")
    if wall_ns <= 0:
        return result(reason="invalid_wall_interval")
    if before["limitations"] or after["limitations"]:
        return result(reason="incomplete_target_drm_accounting")
    old = {_identity(client): client for client in before["clients"]}
    new = {_identity(client): client for client in after["clients"]}
    if old.keys() != new.keys() or any(old[key]["driver"] != new[key]["driver"] for key in new):
        return result(reason="target_drm_clients_changed")

    names = sorted({(key[0], name) for snapshot in (old, new)
                    for key, client in snapshot.items() for name in client["engines"]})
    rows = []
    for device, engine in names:
        capacity = None
        busy = 0
        reason = None
        for key in (key for key in new if key[0] == device):
            first = old[key]["engines"].get(engine)
            last = new[key]["engines"].get(engine)
            if first is None or last is None:
                reason = "engine_counter_missing"
                break
            if first["capacity"] != last["capacity"] or (
                capacity is not None and capacity != last["capacity"]
            ):
                reason = "engine_capacity_mismatch"
                break
            capacity = last["capacity"]
            if last["busy_ns"] < first["busy_ns"]:
                reason = "engine_counter_decreased"
                break
            busy += last["busy_ns"] - first["busy_ns"]
        if reason is None and (capacity is None or busy > wall_ns * capacity):
            reason = "outside_engine_capacity"
        rows.append({
            "device": device, "engine": engine, "reason": reason,
            "busy_ns": None if reason else busy,
            "utilization_percent": None if reason else busy * 100 / (wall_ns * capacity),
        })
    output = result(rows)
    output["available"] = any(row["reason"] is None for row in rows)
    if not output["available"]:
        output["reason"] = "no_comparable_engine_counters" if rows else "engine_counters_not_exported"
    return output
