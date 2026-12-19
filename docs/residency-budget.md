# Ready memory and graphics budget

The target is **whole RSHELL tree PSS with the normal visible bar and a
prewarmed, closed, fast-to-open launcher**. Target: at most 50 MiB, with
70–80 MiB as a possible intermediate goal. Neither number is verified for that
profile. Open-menu peaks, a cold `--no-bar` daemon and a deliberately sleeping
hidden bar are different states. GPU allocations/VRAM are not summed into PSS
and are not inferred from a Lavapipe test.

Two immutable revisions define the application baseline: previous verified
residency work `dafbc3c27513a9fb25369c038fd1c8df444c4eb5`, and current Classic
search/UI from `main` `24e1d038dc1a4550cb562c7b134675c6fc17ada7`. The combined
baseline is `8439b24db879cda7c422192b96815b939005518d`. That lets the optimization
comparison hold design fixed and still report a separate comparison against
main. The bench/ref jobs do not change main or the earlier draft PR.

## Evidence and limits

Do not add savings from different fixtures; their baseline workloads, CPUs
and frame scopes differ. These were paired within their own dedicated hosted
VMs, with alternating order.

| Experiment | Measured PSS/RSS or latency | Disposition |
| --- | --- | --- |
| [All row virtualization](https://github.com/krimax409/RSHELL/actions/runs/50418066005/artifacts/17281152120), visible bar + open Home | PSS 174.41 → 168.72 MiB at 240 apps, 196.12 → 170.73 at 1,003. RSS 187.18 → 181.54 and 208.97 → 183.49. All 54 RGB crop comparisons and the drag-to-Pinned outcome agree. | Keep after regression gates. These are open-menu figures, not idle and not key-to-first-frame latency. |
| [Large SNI source storage](https://github.com/krimax409/RSHELL/actions/runs/50417798573/artifacts/17281170879), eight 512px icons | Paired PSS −8.89/−8.49 MiB after settling (solid/patterned alpha), −14.99/−14.63 after NewIcon. All measured crops agree. | This first experiment used a coarse D-Bus + capture delay; it did not establish equivalent update latency. A separate narrow gate monitors first changed pixels, including 32px sources. |
| [Focused SNI first-paint gate](https://github.com/krimax409/RSHELL/actions/runs/50419834448/artifacts/17281644914), final exact pixels across first and repeated changes | 32px p50/p95 55.67/56.28 → 55.56/56.63 ms, −0.46 MiB PSS. 512px PSS −8.51/−8.16 MiB solid/alpha, −15.85/−15.42 after update. But oversized solid p95 +31.5 ms; the alpha tail improved. | The ordinary gate passes. The large solid tail is open; profile owner-wide D-Bus refresh before calling it a no-regression win. |
| [Backend initialization](https://github.com/krimax409/RSHELL/actions/runs/50417452836/artifacts/17280639244), visible, menu warmed and closed | PSS/RSS 160.64/166.70 MiB in ordinary mixed, 138.53/144.16 Vulkan-only, 160.88/166.56 GLES-only. Paired Vulkan PSS delta −22.24 MiB. Software LLVM stayed at ~57.67 MiB. Warm p95 97.3/96.7/90.4 ms respectively. | Both failure fallbacks rendered. Vulkan matched stable pixels; GLES differs by up to 1/255 at a small part of the menu. Keep the ordinary fallback/default. Pure backend figures are software only. |
| [Lazy WGPU shadows/paths/underlines](https://github.com/krimax409/RSHELL/actions/runs/50420919408/artifacts/17282572009) | Paired visible ready PSS −5.67 MiB warm-executable and −6.62 MiB with only the executable evicted. Warm toggle p95 73.62 → 73.81 ms; 24 stable screenshot comparisons, ~4.76M compared stable RGB pixels, zero differences. GL fallback rendered on both arms when Vulkan was unavailable. | Separate research branch. The ordinary scenes cannot prove a rare primitive's first-use tail; a [forced real primitive test](https://github.com/krimax409/RSHELL/actions/runs/50424393420) is independent. |
| [Size-oriented dependency build](https://github.com/krimax409/RSHELL/actions/runs/50419584133/artifacts/17281853885), same code and ordinary policy | Paired idle PSS −2.02/−2.71 MiB for warm/evicted executable conditioning. Retained executable maps 23.99 → 20.89 MiB and 21.37 → 19.12. Stable RGB crops agree. | Keep as a research build. Warm-executable paired toggle tail worsened up to 22.88 ms (n=4); sustained typing p50 42.32 → 54.12 ms (n=2). Not worth enabling by default. |
| [Delayed secondary menu-cache expiry](https://github.com/krimax409/RSHELL/actions/runs/50417920166/artifacts/17279938730), retained readiness after grouped searches | Paired median −0.70 MiB PSS. First home reopen p95 94.4 → 89.7 ms, but the first search icon p95 48.9 → 97.8 ms (n=4; observed tail). | Reject this expiry policy, even though it doesn't evict bar, tray, home page, fonts or the renderer. Kept in a research-only branch. |

A [two-pair quick aggregate](https://github.com/krimax409/RSHELL/actions/runs/50419689584/artifacts/17280424585)
with the candidate ordinary profile moved sampled idle PSS 159.93 → 157.53 MiB,
whole-run peak PSS 177.92 → 170.95 MiB, and median warm toggle-observed frame
71.75 → 63.29 ms. It is not the final release outcome: no input-tail or stable
pixel gate, no cold executable condition. The separate first debug smoke
attempt timed out before the first visible bar frame.

The [eager hidden worker prototype](https://github.com/krimax409/RSHELL/actions/runs/50419524656/artifacts/17281406090)
recorded three complete single-output pairs before an early-click miss. Taking
the median of the per-trial samples exactly after four seconds hidden, PSS was
160.78 → 0.95 MiB and RSS 166.93 → 2.84 MiB. Including the just-closed endpoint
gives 166.53 → 0.95 MiB PSS. In the successful pairs edge-to-first-bar was
98.88 → 231.17 ms; edge-to-click-and-menu
200.79 → 347.98 ms. The candidate had one missed first click in four attempts:
the empty-model first bar frame placed START at x≈578, then loaded task
positions moved it to x≈490, and the click focused a task. This is not a
production-ready mode or a visible-bar target result. The guarded variant
holds the transparent edge until the real task and tray model is ready; the
plain variant's early failures remain counted separately.

In the [same-VM guarded follow-up](https://github.com/krimax409/RSHELL/actions/runs/50421036924/artifacts/17281353353),
the eager prototype missed 2/3 first clicks on two outputs. The guarded version
missed 0/9 across one and two outputs; that is an observed small sample. Settled
PSS/RSS after four seconds was 160.28/166.32 → 0.96/2.84 MiB (one output) and
163.28/169.65 → 0.98/2.87 (two). Median edge-to-first-bar was 98.64 → 298.95 ms
and 98.74 → 328.97 ms respectively; edge-to-click-and-menu was 221.28 → 421.21
and 203.63 → 451.49. Quiet CPU for the listener was below the cgroup sample's
resolution. No cross-client serial replay, no full SNI service persistence or
hotplug coverage; don't promote it to a default, even with no observed miss.
The sampled **wake** peak (whole worker tree, not the idle edge) was
175.61 → 166.91 MiB PSS, 188.68 → 181.98 MiB RSS on one output and
178.49 → 169.88 MiB PSS, 191.89 → 185.28 MiB RSS on two. The median
edge-to-first-accepted search input was 290.94 → 522.28 ms and
291.68 → 557.51 ms respectively. Both arms canceled the short hover in 9/9
sessions. The first click was on the primary output; the second-output run
also verified the second hot edge, not its first click. The active renderer
is not a 1 MiB process.

The [separate real Wayland SHM preview proof](https://github.com/krimax409/RSHELL/actions/runs/50422868312/artifacts/17282424807)
exercised the two distinct release ELFs in a private Sway 1.12 lab. Both
preview colors arrived without reopening, keyboard focus stayed with
the source, and moving away closed the card. Per-trial active live-hold
medians: 165.03 → 160.62 MiB PSS and 171.80 → 167.39 MiB RSS (two pairs).
Observed first colored hover was 738 → 756 ms (median); the 60 ms observation
polling and two pairs are insufficient to establish a one-frame latency
budget. The [finer independent replay](https://github.com/krimax409/RSHELL/actions/runs/50424715702)
uses 104 warm hovers per arm and an actual preview crop, not GPU scan-out.

The earlier isolated physical RTX/Vulkan experiment (headless Sway; not a
running Hyprland session) showed a fresh visible tree around 106 MiB PSS, with
~37.4 MiB in NVIDIA file mappings, ~23.6 in executable mappings, ~18.0 unnamed,
~17.9 brk heap and ~9.2 other. The driver plus executable accounted for ~61 MiB
under those sharing conditions. If those two shares stay fixed, 80/70 MiB
leaves only ~19/~9 MiB for all other mappings combined; 50 MiB needs a major
driver/executable reduction first. That is a budget constraint, **not an
irreducible floor**. File-backed pages are reclaimable/shared, and neither
anonymous nor heap mappings identify the allocator by themselves. Old physical
results have not been repeated for this candidate.

## Gates and next work

- Benchmarks of application code changes require an identical runner within a
  pair, but **different measured app ELF hashes**. Never reuse an app build
  artifact across worktrees just because dependency inputs are shared. The
  first focused NewIcon routing run failed this evidence check (it produced
  identical bytes) and is excluded. This does not invalidate the earlier
  distinct-ELF tray memory comparison. A [same-binary allocator probe](https://github.com/krimax409/RSHELL/actions/runs/50424411107)
  deliberately holds app bytes fixed because the test is of glibc behavior.
- `bench/residency/budget` triggers quick development A/B and ordinary Rust and
  UI checks. On `bench/residency/budget-release`, an explicit `[full-residency]`
  commit triggers the full comparisons (same VM for base and candidate in each job), stable visual
  crops, true input paths, and separate 1/10/60/300 s warm intervals. A small
  sample's p95 or p99 is only an observed tail, not a population estimate.
- The release preview job uses the pinned protocol-capable Sway and an actual
  Wayland capture source. It tests color changes without reopening the preview
  or stealing keyboard focus. It does not simulate native Hyprland offscreen
  patches or claim physical-GPU readiness.
- For classic runtime, don't take a memory result that costs more than a frame
  at p95, changes stable pixels, breaks tray updates, preview, focus, clicks,
  dragging or fractional/multi-output. Check physical GPU/VRAM separately with
  the user's permission; source/ABI ranking tests alone cannot establish
  hybrid-driver operation or device recovery.
- A SHM edge + restartable GPU worker is a separate **hidden-bar** path. A
  transparent edge does not stand in for the visible, interactive bar. Count
  the listener and every live child. Don't replay Wayland serials between
  clients to make a lost initial click look like a pass. No default sleep.
- If hardware measurements show the large remaining share is the current
  graphics/runtime stack, try a narrower backend and measure executable pages
  before proposing a new renderer. The no-tray native result cannot be fixed by
  SNI caches alone. Native live previews/focus and device loss remain hard gates
  for any more invasive architecture.
