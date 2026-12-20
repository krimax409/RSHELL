"""Publish only the known synthetic pane pixels and finite smoke observations."""
import argparse
import hashlib
import json
import math
from pathlib import Path
import re
import struct
import zlib

SCALES = ("1.0", "1.25")
PNGS = ("01-system.png", "02-tasks.png", "03-audio.png", "04-media.png", "05-power.png",
        "06-power-confirm.png")
CHUNKS = {b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"pHYs",
          b"bKGD", b"sBIT"}
PRODUCT = "91520a14060f38b7f9a3e3ae2a85d3d912ef9e0f"
WHOLE = "5ff95927596319577106de7c829ac1d56ea344e2"
APP = "101864d8d6990d184f472171c30308c2afac482d"


def need(ok, what):
    if not ok:
        raise ValueError(what)


def png(path, scale):
    need(path.is_file() and not path.is_symlink() and path.stat().st_size <= 2_500_000,
         "unexpected PNG source")
    data = path.read_bytes()
    need(data[:8] == b"\x89PNG\r\n\x1a\n", "expected PNG signature")
    i = 8
    seen = []
    dims = None
    while i + 12 <= len(data):
        size, kind = struct.unpack_from(">I4s", data, i)
        end = i + 8 + size
        need(kind in CHUNKS and end + 4 <= len(data), "unexpected PNG chunk or metadata")
        need(zlib.crc32(data[i+4:end]) == struct.unpack_from(">I", data, end)[0],
             "unexpected PNG checksum")
        seen.append(kind)
        if kind == b"IHDR":
            need(len(seen) == 1 and size == 13, "unexpected PNG header")
            dims = struct.unpack_from(">II", data, i+8)
        i = end + 4
        if kind == b"IEND":
            break
    need(i == len(data) and dims and seen[-1] == b"IEND" and b"IDAT" in seen,
         "incomplete PNG data")
    want = ((560, 560), (470, 470)) if scale == "1.0" else ((699, 701), (586, 589))
    need(all(a <= v <= b for v, (a, b) in zip(dims, want, strict=True)),
         "PNG is not the expected cropped synthetic pane")
    return data, {"size": list(dims), "sha256": hashlib.sha256(data).hexdigest()}


def load(p):
    need(p.is_file() and not p.is_symlink() and p.stat().st_size <= 64_000,
         "unexpected JSON source")
    return json.loads(p.read_bytes())


def identity(raw, qa):
    need(re.fullmatch(r"[a-f0-9]{40}", qa) is not None, "invalid QA identity")
    expected = {"original_product": PRODUCT, "whole_tree": WHOLE, "crates_tree": APP,
                "qa_transport": qa}
    need(dict(x.split("=", 1) for x in (raw/"tree.txt").read_text().splitlines()) == expected,
         "native trees changed")
    elf = (raw/"elf.txt").read_text().strip()
    need(re.fullmatch(r"[a-f0-9]{64}", elf) is not None, "invalid ELF identity")
    return {**expected, "installed_native_elf_sha256": elf, "smoke_only": True}


def gallery(raw, out, meta):
    details = {}
    pictures = {}
    for scale in SCALES:
        p = raw/f"gallery-{scale}"
        caps = load(p/"capture.json")
        need(caps["scale"] == float(scale) and caps["popup_logical"] == [560,470]
             and caps["power_dispatched"] is False
             and caps["renderer"] == "native wl_shm / Sway", "wrong visual fixture")
        details[scale] = {}
        for name in PNGS:
            data, facts = png(p/name, scale)
            details[scale][name] = facts
            pictures[(scale,name)] = data
    out.mkdir(parents=True, exist_ok=False)
    for (scale,name), data in pictures.items():
        dest = out/scale
        dest.mkdir(exist_ok=True)
        (dest/name).write_bytes(data)
    (out/"gallery.json").write_text(json.dumps({**meta, "power_action_executed": False,
                                               "synthetic_cropped_panes": details},indent=2)+"\n")


def phase(x):
    keys = ("elapsed_ms", "cpu_tree_cores", "cpu_tree_ms", "pss_kib_median_sampled",
            "rss_kib_median_sampled", "pss_kib_peak_sampled", "rss_kib_peak_sampled")
    d = {k: x[k] for k in keys}
    need(all(type(v) in (float,int) and math.isfinite(v) and v >= 0 for v in d.values()),
         "invalid closed Center measurement")
    need(d["elapsed_ms"] >= 2100 and d["pss_kib_peak_sampled"] <= 20*1024,
         "incomplete closed Center window or PSS regression")
    need(x["memory_samples"]["eligible"] == 2 and x["memory_samples"]["pss_kib"] == 2
         and x["memory_samples"]["rss_kib"] == 2, "incomplete tree memory receipts")
    return {**d, "samples": 2}


def controls(raw, out, meta):
    results = {}
    expected = {"first_symbol_after_present_and_focus":{"START":True,"F10":True,"CLI":True},
                "wrong_private_bus_pid_rejected":{"app":True,"mpris_fixture":True},
                "no_closed_center_workers":True, "no_hidden_sampling_or_center_frames":True,
                "power_mock":["Sleep"], "cancel_default":True, "stale_double_confirm_rejected":True,
                "private_mpris_next":1, "disabled_previous":True,
                "audio_mock_playback":29, "audio_mock_microphone_muted":True}
    for scale in SCALES:
        v = load(raw/"controls"/scale/"result.json")
        need(v["scale"] == float(scale) and all(v[k] == x for k,x in expected.items()),
             "missing authenticated controls, first symbol, mock or idle evidence")
        timings = v["cpu_pss_rss_by_phase"]
        results[scale] = {**expected, "power_action_executed":False,
                          "hidden_before_center":phase(timings["hidden before opening center"]),
                          "hidden_after_center":phase(timings["closed center"])}
    out.mkdir(parents=True, exist_ok=False)
    (out/"controls.json").write_text(json.dumps({**meta,"matched_scales":results},indent=2,
                                              allow_nan=False)+"\n")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("stage",choices=("gallery","controls"))
    p.add_argument("raw",type=Path)
    p.add_argument("dest",type=Path)
    p.add_argument("qa")
    a = p.parse_args()
    {"gallery":gallery,"controls":controls}[a.stage](a.raw,a.dest,identity(a.raw,a.qa))
