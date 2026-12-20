# RSHELL Native Classic and Noctalia: matched software-rendered test

[Workflow run 50560685964 and raw results](https://github.com/krimax409/RSHELL/actions/runs/50560685964/artifacts/17339083673)
compared the exact RSHELL package from a3adc77 with **native Noctalia v5.8.0**,
upstream [102ad37](https://github.com/noctalia-dev/noctalia/commit/102ad37c506cfa11607b041bb1f32e9c1cac1b36),
from its pinned Nix package. This is not a Qt/Quickshell version. The three
profiles alternated through all six orders on one x86_64 GitHub Actions VM.
Each trial used an isolated 1152×800 Sway 1.9/Pixman display at 100%, one empty
workspace, the same 51 desktop files by content hash, and four fixture items
rendered through real StatusNotifier. RSHELL used native Wayland shared
memory; the Noctalia daemon identified GLES llvmpipe with Mesa 26.3.2 and
LLVM 21.1.8. The original run did not record the CPU model or vCPU count.

| Metric | RSHELL Native Classic | Noctalia bar + launcher | Noctalia private defaults |
|---|---:|---:|---:|
| Fresh visible, PSS median (MiB) | 9.55 | 188.95 | 293.70 |
| Menu shown, PSS median (MiB) | 11.49 | 199.62 | 242.67 |
| Menu closed; bar visible, PSS median (MiB) | 9.73 | 194.47 | 237.81 |
| Same closed state, RSS median (MiB) | 9.74 | 195.21 | 241.95 |
| Visible idle, 3-second CPU median (% of one CPU) | below sampling resolution | 0.0941% | 0.1090% |
| F10 to capture, first opening (p50/p95 ms) | 55.23 / 59.31 | 886.56 / 920.29 | 1077.05 / 1103.12 |
| F10 to capture, repeat opening (p50/p95 ms) | 62.68 / 75.45 | 922.68 / 926.65 | 1087.10 / 1108.57 |

Each trial's phase memory is the median of three process-tree snapshots
200 ms apart, not the peak. With six trials, the nearest-rank p95 is the
maximum observed value. F10 invokes the installed launcher route through
an actual Wayland key event; the reported latency ends at a matching
screenshot, not the first accepted character or physical presentation.
CPU was measured outside capture over a separate 3-second window; it does
not represent a sustained task or prove zero idle activity.

The bar + launcher profile disables optional Noctalia widgets; shared
services may still start. Private defaults keep shipped feature defaults
but disable plugins, external downloads/telemetry and polkit in an isolated
session. Wallpaper can precede the bar in that profile, so it has no
reported cold bar number. The test does not rank graphics adapters,
physical Hyprland systems, VRAM, or feature completeness.

The original ZIP contains source and executable hashes, compositor and
renderer data, screenshots, and per-trial records in
.noctalia-preflight/raw.jsonl. File mappings identify libraries loaded into
the tested process, not the allocator for anonymous memory. The follow-up
workflow saves CPU identity and a separate untimed full smaps breakdown;
those later diagnostics do not replace the original timed measurements.
