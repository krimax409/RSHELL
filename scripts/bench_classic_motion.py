"""Private hosted native motion probe. No input outside a shared ui_lab trial."""
import json
import re
import time

import bench_github as bench
import bench_input
from ui_lab import pointer_command

TRACE = re.compile(r"^(classic-motion(?:-frame|-present|-discard)?)\s+(.+)$")
FIELDS = re.compile(r"([a-z][a-z0-9_]*)=([^\s]+)")


def motion_trace(text, begin, end, output):
    events = []
    for line in text.splitlines():
        m = TRACE.fullmatch(line)
        if not m:
            continue
        d = dict(FIELDS.findall(m.group(2)))
        kind = m.group(1)
        if kind in {"classic-motion-present", "classic-motion-discard"}:
            if "seq" in d:
                events.append({"kind": kind, **d})
            continue
        try:
            t = int(d["t_ns"])
        except (KeyError, ValueError):
            continue
        if begin <= t <= end and d.get("output") in {output, "-"}:
            events.append({"kind": kind, **d, "t_ns": t})
    return events


def evidence(events, intervals):
    def selected(name):
        a,b = intervals[name]
        return [e for e in events if e["kind"] == "classic-motion-frame" and a <= e["t_ns"] <= b]
    active = {k: selected(k) for k in ("wake", "hover", "focus", "active", "idle")}
    seqs = {str(f.get("seq")) for rows in active.values() for f in rows if "seq" in f}
    return {"frame_counts": {k: len(v) for k,v in active.items()},
            "matched_presented_frames": sum(e["kind"] == "classic-motion-present" and e.get("seq") in seqs for e in events),
            "matched_discarded_frames": sum(e["kind"] == "classic-motion-discard" and e.get("seq") in seqs for e in events),
            "active_phase_coverage": {k: any(e.get("phase") == k for e in active[k])
                                      for k in ("hover", "focus", "active")},
            "trace_coverage": bool(active["wake"] and all(any(e.get("phase") == k for e in active[k])
                                                            for k in ("hover", "focus", "active"))),
            "idle_commits": active["idle"]}


def exercise(lab, *, out_name, arm, move, edge, away, click_at, pointer, region,
             hidden, observed, start_in, paper, first_glyph, scale):
    """Prove real short focus/hover/activation, then a quiescent hidden interval.

    Pair against the old native arm with the same actions/PNG. Older controls
    without the new frame schema have unobservable trace, never a zero claim.
    """
    proof = {"intervals": {}, "role": arm}
    intervals = proof["intervals"]
    started = bench.monotonic()
    path = lab.directory / "motion-proof.log"  # open_lab retains .log and .png
    def mark(name, a):
        intervals[name] = (a, bench.monotonic())

    try:
        # START reveal and genuine hover over the first fixture task.
        proof["stage"] = "wake"
        a = bench.monotonic()
        move(*edge)
        observed(lab, region["bar"], start_in)
        lab.capture(lab.directory / "motion-wake.png", region["bar"])
        mark("wake", a)
        proof["stage"] = "hover"
        a = bench.monotonic()
        task = click_at[0] + 48, click_at[1]
        move(*task)
        time.sleep(.10)
        lab.capture(lab.directory / "motion-hover.png", region["bar"])
        mark("hover", a)

        # Real keyboard focus must accept one t, not merely show a palette.
        proof["stage"] = "focus"
        a = bench.monotonic()
        bench_input.key(lab, keys=["F10"])
        observed(lab, region["menu-badge"], paper)
        bench_input.key(lab, text="t")
        observed(lab, region["field"], first_glyph)
        lab.capture(lab.directory / "motion-focus.png", region["field"])
        mark("focus", a)
        bench_input.key(lab, keys=["Escape", "Escape"])
        hidden()

        # The first fixture task is known and initially not active. Its
        # only real action here is a private mock Hyprland focus dispatch.
        move(*edge)
        observed(lab, region["bar"], start_in)
        log = lab.directory / "hypr.log"
        action = 'dispatch hl.dsp.focus({window = "address:0xc00"})'
        prior = log.read_text().splitlines().count(action)
        proof["stage"] = "active"
        a = bench.monotonic()
        move(*task)
        pointer_command(pointer, ("click", "left"))
        lab.wait("exact mock task activation", lambda: log.read_text().splitlines().count(action) == prior + 1,
                 timeout=2)
        lab.capture(lab.directory / "motion-active.png", region["bar"])
        mark("active", a)
        hidden()
        # Untimed callback/return-to-idle grace, not part of edge latency.
        time.sleep(.15)
        lab.capture(lab.directory / "motion-hidden-before.png", region["bar"])
        a = bench.monotonic()
        time.sleep(2.)
        mark("idle", a)
        lab.capture(lab.directory / "motion-hidden-after.png", region["bar"])
        from gridlines import read_png
        a1 = read_png(lab.directory / "motion-hidden-before.png")
        b1 = read_png(lab.directory / "motion-hidden-after.png")
        proof["hidden_pixels"] = bench.pixel_difference([a1], [b1])
        proof["stage"] = "classify"
        all_events = motion_trace((lab.directory / "daemon.log").read_text(errors="replace"),
                                  started, bench.monotonic(), out_name)
        trace = evidence(all_events, intervals)
        proof["trace"] = trace
        in_probe = {e["seq"] for e in all_events if e["kind"] == "classic-motion-frame" and "seq" in e}
        proof["events"] = [e for e in all_events if e["kind"] not in {"classic-motion-present","classic-motion-discard"}
                           or e.get("seq") in in_probe]
        proof["quiescence"] = (
            not trace["idle_commits"] and proof["hidden_pixels"]["different_pixels"] == 0
            if trace["trace_coverage"] else None)
        proof["stage"] = "verified"
        return proof
    except (RuntimeError, OSError) as exc:
        proof["error"] = str(exc)
        try:
            lab.capture(lab.directory / "motion-failure.png", region["bar"])
        except Exception:
            pass
        raise
    finally:
        bench.write_json(path, proof)
