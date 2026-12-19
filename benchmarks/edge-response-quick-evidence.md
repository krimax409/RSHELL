# Hidden wake: verified quick crossover

A quick CI check, not the acceptance test. Results are from
[GitHub Actions 50476848304](https://github.com/krimax409/RSHELL/actions/runs/50476848304),
commit `e7991bdb5548ec2802f9c71ac2202de4a74dbe22`, and
[raw frames, traces and cgroups](https://github.com/krimax409/RSHELL/actions/runs/50476848304/artifacts/17304914286).
One Intel Xeon Platinum 8370C runner with four logical CPUs, Lavapipe for
RSHELL, Pixman Sway compositor, 1152×800, one output at 1×. No physical
GPU/VRAM measurement. All four policies ran on the same VM, with reversed
order in consecutive blocks. Per policy, n=4 timed edge attempts and n=4
timed shortcut attempts. Here nearest-rank p95 is simply the maximum.

| Policy | Whole-tree settled idle PSS/RSS p50, MiB | Edge to observed START p50/p95, ms | F10 request to menu p50/p95, ms | F10 to exact first glyph p50/p95, ms |
| --- | ---: | ---: | ---: | ---: |
| 80 ms, old ready then peek | 0.83 / 2.58 | 340 / 340 | 294 / 299 | 362 / 373 |
| 80 ms, direct initial intent | 0.84 / 2.60 | 291 / 291 | 290 / 324 | 356 / 390 |
| 80 ms, start speculatively at 30 ms | 0.85 / 2.60 | 299 / 308 | 281 / 284 | 351 / 367 |
| Keep worker resident | 165.18 / 173.19 | 99 / 99 (pointer-request origin only) | 74 / 75 | 140 / 141 |

The cold rows use actual traced Wayland enter. The hot worker owns the
edge directly and has no listener enter event after warmup. Its request
is an upper bound, not an observed Wayland enter. All end times are
post-screencopy readback bounds, not physical scanout. START click to
visible menu had p95 87, 87, 74, 87 ms respectively, after first
observing START. Timed input had no misses *when the first search key
was sent after the menu was seen*. The quick run checked exact search
glyph/query, private SNI icon refresh, and one real click dispatch to the
mock task for each completed trial. It did not establish zero loss for
keys sent while the UI was still starting. Sampled wake PSS peaks at the
edge were 163.0, 162.7, 163.1 and 173.1 MiB respectively. During two 2 s
hidden observation windows per arm, no CPU ticks/voluntary context
switches were observed for the three sleeping profiles; hot used
0.193% of one core and ~28.6 voluntary context switches/s at p50.

Two 15 ms and two 55 ms pointer contacts per arm never showed the bar
in sampled frames. Early preparation did start and cancel a GPU worker
on both 55 ms contacts; the other profiles produced no such worker
spawn. Quantifying that transient overhead requires the full run.

### Why startup is still much greater than 100 ms

Independent medians for the segments (they need not add to the overall
median exactly):

| Policy | Edge to spawn | Spawn to supervisor-ready marker | Marker to visible readback |
| --- | ---: | ---: | ---: |
| Old 80 ms | 81.1 ms | 180.8 ms | 77.7 ms |
| Direct 80 ms | 81.2 ms | 203.6 ms | 6.4 ms |
| Early 80 ms | 31.1 ms | 195.7 ms | 72.9 ms |

The marker means the outgoing IPC/worker handshake, not a graphics API
timestamp. It is not possible to assign all 204 ms to WGPU. Direct
startup removes most of the second visibility transition, but neither a
shorter edge dwell on its own nor the speculative mode even approaches
100 ms for a fully unloaded worker on this tested setup. Unprimed first
wake had n=2 and substantial variability: p95 2,352 ms old, 888 ms
direct, 772 ms early. These were before visual calibration, not a
machine reboot, and shouldn't be compared with the resampled repeated
wakes as if they were the same phase.

The native client in this first run accepted a real START click on the
same layer. However, the fixture did not verify background pixels after
the hide commit, so its native latency and memory are not accepted as
a complete result. That check was independent of the GPUI success.

The [full GPUI pass](https://github.com/krimax409/RSHELL/actions/runs/50477953004)
and [separate native proof](https://github.com/krimax409/RSHELL/actions/runs/50478246749)
were not part of this quick dataset. Do not mix samples between runners.
