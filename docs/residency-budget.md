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
| [Directed SNI NewIcon](https://github.com/krimax409/RSHELL/actions/runs/50424865855/artifacts/17284401724), paired on top of compaction | Nine signals for one of eight items now do 9 reads instead of 72. Warm changed-pixel p95 56.74 → 24.11 ms (32px), 1,337.69 → 215.44 (512 solid), 1,514.84 → 216.36 (512 alpha). 512px settled-after-change paired PSS −6.95/−7.00 MiB; before change little difference. All icons RGB-identical. | Keep. 8 pairs per profile; the original retry with equal ELF hashes is excluded. Do not add PSS from separate runners. |
| [Backend initialization](https://github.com/krimax409/RSHELL/actions/runs/50417452836/artifacts/17280639244), visible, menu warmed and closed | PSS/RSS 160.64/166.70 MiB in ordinary mixed, 138.53/144.16 Vulkan-only, 160.88/166.56 GLES-only. Paired Vulkan PSS delta −22.24 MiB. Software LLVM stayed at ~57.67 MiB. Warm p95 97.3/96.7/90.4 ms respectively. | Both failure fallbacks rendered. Vulkan matched stable pixels; GLES differs by up to 1/255 at a small part of the menu. Keep the ordinary fallback/default. Pure backend figures are software only. |
| [Lazy WGPU shadows/paths/underlines](https://github.com/krimax409/RSHELL/actions/runs/50420919408/artifacts/17282572009) | Paired visible ready PSS −5.67 MiB warm-executable and −6.62 MiB with only the executable evicted. Warm toggle p95 73.62 → 73.81 ms; 24 stable screenshot comparisons, ~4.76M compared stable RGB pixels, zero differences. GL fallback rendered on both arms when Vulkan was unavailable. | Separate research branch. The [forced drawing follow-up](https://github.com/krimax409/RSHELL/actions/runs/50424393420/artifacts/17283033943) kept all 96 PNG pairs exact, but increased paired first-use p95 by 17.3 ms for Shadow and 28.6 ms for Path at 60 Hz. Reject pure lazy for the release; no claim about physical GPU first use. |
| [Size-oriented dependency build](https://github.com/krimax409/RSHELL/actions/runs/50419584133/artifacts/17281853885), same code and ordinary policy | Paired idle PSS −2.02/−2.71 MiB for warm/evicted executable conditioning. Retained executable maps 23.99 → 20.89 MiB and 21.37 → 19.12. Stable RGB crops agree. | Keep as a research build. Warm-executable paired toggle tail worsened up to 22.88 ms (n=4); sustained typing p50 42.32 → 54.12 ms (n=2). Not worth enabling by default. |
| [Same-ELF glibc policies](https://github.com/krimax409/RSHELL/actions/runs/50424411107/artifacts/17284021102) | Static 64 KiB mmap threshold: paired ready PSS −3.82 MiB, warm IPC p95 58.72 → 58.49 ms; fresh-process exec-to-bar median 577 → 613 ms. Two arenas: −1.11 MiB. No tcache: +0.61 MiB. Exact 3.57M stable RGB coordinates. | Keep as diagnostics. On one Linux/glibc 2.39 machine only; no global allocator override in release. |
| [Wakeable live capture deadline](https://github.com/krimax409/RSHELL/actions/runs/50425424573/artifacts/17284227941) | Voluntary context switches of the streaming worker 507 → 90 per second (not a direct wakeup counter); active full-tree CPU 13.40 → 13.23% of a core. Live update p95 104.66 → 104.71 ms (120 each), first hover p95 496.80 → 497.50 (6 each), card closes and worker stops. | Separate [app experiment](https://github.com/krimax409/RSHELL/commit/6d7f65aa93cab152f981a1ba8cfc3d04228c9187); not part of the measured PR executable. Runtime test and focused cancellation unit test passed. |
| [Delayed secondary menu-cache expiry](https://github.com/krimax409/RSHELL/actions/runs/50417920166/artifacts/17279938730), retained readiness after grouped searches | Paired median −0.70 MiB PSS. First home reopen p95 94.4 → 89.7 ms, but the first search icon p95 48.9 → 97.8 ms (n=4; observed tail). | Reject this expiry policy, even though it doesn't evict bar, tray, home page, fonts or the renderer. Kept in a research-only branch. |

### Ordinary release vs exact main

[GitHub Actions raw evidence and condition metadata](https://github.com/krimax409/RSHELL/actions/runs/50422868179/artifacts/17283271967),
`main` `24e1d038dc1a4550cb562c7b134675c6fc17ada7` → `a2171af667d4df24920c6ef3185ae9408da16b3b`.
One AMD EPYC 9V45 hosted VM, Mesa 25.2.8 Lavapipe, eight alternating pairs
per executable-cache policy, distinct ELF hashes. The change includes the
earlier residency work absent from main; isolate incremental effects with the
separate reviewed-baseline A/B below.

| Whole daemon tree, ordinary software fixture | main | candidate |
| --- | ---: | ---: |
| Warm sampled idle PSS/RSS, MiB | 167.54 / 173.73 | 157.20 / 163.32 |
| Whole-run peak PSS/RSS median, MiB | 209.30 / 221.38 | 169.86 / 182.65 |
| Sustained load sampled median PSS, MiB (2 pairs) | 207.38 | 165.26 |
| Short post-close idle CPU, % of one logical core | 0.183% | 0.071% |
| Fresh process, only executable cache evicted, exec→menu p50/p95, ms | 673 / 703 | 577 / 593 |
| Individually observed warm IPC→visible menu p50/p95, ms (32 pulses per arm) | 119.5 / 144.5 | 55.2 / 61.9 |

The timing above is the first captured frame, not scanout or physical
keyboard-to-present. All ~2.38M stable ordinary-profile RGB coordinates
agreed. This ordinary lab has synthetic task/tray inputs and no background
capture of real windows; active and prewarm preview checks are separate.
In one warm retained-closed map snapshot, shared memory was
14.85 → 7.37 MiB PSS. Almost all of that drop is in same-named
`memfd:allocation fd` mappings (14.50 → 7.02 MiB), without claiming which
resource owns every extent. File-backed LLVM was ~57.5 MiB both before and
after; the candidate's brk heap was 42.0 MiB, executable 23.6, graphics
driver files 17.9, unnamed maps 9.5. Map snapshots and time medians differ
in sampling point. Do not ascribe all unnamed or brk memory to one crate.

### Incremental release vs the earlier reviewed stack

[GitHub Actions raw evidence, smaps and rendered frames](https://github.com/krimax409/RSHELL/actions/runs/50422868179/artifacts/17285677185),
`8439b24db879cda7c422192b96815b939005518d` → `a2171af667d4df24920c6ef3185ae9408da16b3b`.
One Intel Xeon 6975P-C hosted VM, Mesa 25.2.8 Lavapipe, eight alternating pairs
per executable-cache policy, distinct binaries. This is a different VM from
the comparison against main; do not subtract the two rows to derive an effect.

| Ordinary profile, warm executable | reviewed base | candidate |
| --- | ---: | ---: |
| Warm idle PSS/RSS, MiB | 159.45 / 165.61 | 157.83 / 163.98 |
| Whole-run sampled peak PSS/RSS median, MiB | 177.67 / 189.19 | 170.64 / 183.46 |
| Sustained sampled median PSS/RSS, MiB (2 pairs) | 171.90 / 181.29 | 167.42 / 176.85 |
| Short post-close idle CPU, % logical core | 0.085 | 0.069 |
| Fresh process, only executable cache evicted, exec→menu p50/p95, ms | 613.30 / 634.75 | 613.80 / 627.43 |

Stable ordinary RGB: 2,379,512 compared coordinates, zero differences.
In the warm post-load map snapshot, brk was 43.56 → 42.00 MiB, named shared
buffers remained ~7.38 MiB, and LLVM stayed ~57.5–57.8 MiB. The optional
Vulkan preference was 137.65 → 135.45 MiB warm ready PSS (4 pairs), not a
default-backend change; the documented fallback was also tested.

Actual 1× Wayland input (Sway virtual seat, 104 pulses per arm per path
across eight paired sessions; p99 is observational, not 104 independent
restarts):

| Reopen observation, ms | reviewed p50 / p95 / p99 | candidate p50 / p95 / p99 |
| --- | ---: | ---: |
| F10 → first visible menu frame | 57.06 / 57.66 / 57.82 | 57.58 / 59.34 / 59.88 |
| Click → first visible menu frame | 55.16 / 55.61 / 55.81 | 55.64 / 57.18 / 57.54 |
| F10 → confirmed search input (upper bound) | 128.18 / 146.35 / 147.38 | 128.01 / 145.93 / 147.17 |
| Click → confirmed search input (upper bound) | 140.21 / 145.34 / 145.52 | 140.48 / 144.52 / 145.10 |

Visible-frame p95 added 1.68 ms (key) and 1.57 ms (click), below one
60 Hz frame. The confirmed-input time includes an intentional follow-up
keystroke and a captured search result, not a pure present timestamp.
Both outputs mapped normally in the separate 2×125% fixture; real F10,
START click, text and Escape tests passed on its primary output.
For that topology visible-frame p95 was 79.33 → 76.48 ms (F10) and
93.73 → 76.10 ms (click), 8 repeated pulses/arm. Do not claim a population
p99 at that size or a physical Hyprland focus test.

The delayed IPC→visible observations below model a warmed visible bar
after its menu closes, not the actual click/F10 test above. Values are
median tree memory/CPU and p50/p95 elapsed to visible caught frame:

| Pause (pairs) | PSS, MiB | RSS, MiB | CPU, % logical core | Reopen p50/p95, ms |
| --- | ---: | ---: | ---: | ---: |
| 1 s (8) | 160.90 → 158.89 | 166.99 → 165.03 | 0.461 → 0.453 | 54.60/55.10 → 47.31/56.06 |
| 10 s (8) | 161.28 → 158.97 | 167.44 → 165.09 | 0.059 → 0.058 | 54.40/54.95 → 40.64/55.23 |
| 60 s (4) | 160.85 → 158.31 | 167.00 → 164.43 | 0.029 → 0.030 | 55.01/55.30 → 55.31/57.70 |
| 300 s (2) | 159.91 → 158.88 | 166.04 → 165.02 | 0.022 → 0.021 | 46.41/55.21 → 56.81/57.00 |

For 300 s the two-arm “p95” is a maximum of two observations. It is
not evidence of a stable tail or of exact median equivalence.
The separate 1 s states are intentionally not title figures:
ordinary hidden autohide PSS/RSS 160.66/166.77 → 158.72/164.85 MiB, with
edge-to-visible median ~103 ms unchanged; never-opened `--no-bar`
16.02/18.38 → 16.00/18.37 MiB and first menu ~504 ms on the candidate;
`--no-bar` after open and close 151.81/157.60 → 149.43/155.22 MiB with
reopen p50 166.86 → 140.61 ms. These are two pairs each. In particular,
a 16 MiB never-opened daemon or ~1 MiB research sleeping edge does not meet
the visible ready-bar target.

[Machine-readable comparison rollup](residency-budget-evidence.json);
full per-trial timing, screenshot and mapping attribution evidence is
in the linked run artifacts.

### Comparative preview and renderer modes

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
The [fine timing evidence](https://github.com/krimax409/RSHELL/actions/runs/50424715702/artifacts/17284355968)
found first hover p95 527.95 → 529.22 ms, repeated hover p95 426.19 →
426.30 ms and live content update p95 95.87 → 95.82 ms. The latter's
observed p99 was 95.93 → 111.78 ms with variable inter-pair phase differences;
no broad promise of identical tails.

When enabled, the bar captures up to 12 thumbnail frames per output every
5 s, and caches the last good image per window. Capture bounds are 358×202
logical pixels. The raw payload bound is 3.31 MiB/output at 1× and 13.24
MiB at 2×, before bookkeeping, transfer buffers, or a live card; actual aspect
ratios may lower this. The [same-ELF multi-window diagnostic](https://github.com/krimax409/RSHELL/actions/runs/50426996836/artifacts/17283889651)
isolates the existing prewarm config in Sway 1.12 with eight actually captured
Wayland windows, four alternating pairs per scale, and an identical program.
With prewarm on, PSS was +2.40/+6.65 MiB paired at 1×/2× and RSS
+2.32/+6.61 MiB; expected retained raw thumbnail payload was 1.46/5.88 MiB.
Anonymous mappings rose by 2.20/6.47 MiB in the settled snapshots; LLVM and
graphics-library file maps did not change. At the two scales, the whole daemon
used 0.015 → 0.432% and 0.010 → 0.751% of one core over the 22-second
visible-bar, no-hover interval. Both test arms use diagnostic logging; this is
an attribution measurement with animated fixture windows and software
rendering, not a native desktop idle-CPU claim. Turning previews off is not a
normal-profile optimization.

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

### Competitor in a matched software scenario

[Noctalia native v5.8.0](https://github.com/noctalia-dev/noctalia/tree/102ad37c506cfa11607b041bb1f32e9c1cac1b36),
[repeat with 51 identical desktop entries and four tray icons](https://github.com/krimax409/RSHELL/actions/runs/50424421566/artifacts/17283501661).
The system desktop-entry directories were excluded for both applications;
otherwise this Noctalia version reads extra runner-installed apps.

| Arm | Warm visible PSS / RSS, MiB | Idle CPU (% one logical core) | First / repeat observed menu, ms |
| --- | ---: | ---: | ---: |
| RSHELL reviewed base | 157.72 / 163.81 | ~0.01% | 106 / 105 |
| RSHELL a2171af | 158.39 / 164.49 | ~0.01% | 103 / 104 |
| Noctalia bar+launcher | 193.75 / 194.47 | ~0.06% | 617 / 658 |
| Noctalia private defaults | 235.92 / 240.01 | ~0.10% | 761 / 793 |

Medians of three fresh trials per profile. No meaningful RSHELL incremental
idle win here; the candidate used 35.36 MiB less PSS than Noctalia lean, while
Noctalia showed its bare initial bar sooner (360 vs 475 ms). Different software
Mesa builds, appearance, animations and optional services: this is not a
claim about real GPU performance, equal readiness latency, multi-output or
fully configured desktop service parity.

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
- For the prewarm hot spot, first test lossless storage of cold last-seen images
  with decode budgeted inside the hover dwell; leave active live frames raw.
  The measured 2× fixture contained 5.88 MiB of raw still images, so packing them
  alone cannot bridge the ready-visible gap. Verify ordinary and off-screen
  first pixels and one-frame p95 before adopting. A separately measurable CPU
  lever is to avoid recaptures proven unchanged by the compositor, without
  giving up last-seen frames or opening slower if the image changed.
- Next verify the exact release on real hardware with permission: capture
  adapter plus first presentation, PSS/maps for default and Vulkan preference
  on the same GPU, per-PID GPU/VRAM data if the driver exposes it, and real
  key/click tails at the display refresh rate. Before proposing a new renderer,
  quantify how much of the remaining process is driver and executable state.
  The older no-tray native result cannot be solved by SNI caches alone.
- If the driver footprint remains dominant, the larger architecture option is
  a smaller, always interactive Wayland bar/surface owner, with heavy rendering
  created on genuine demand and prepared before the first actionable menu
  frame. Retain the same surface owner/serial semantics for real clicks and
  popups. Try a native lightweight renderer or small SHM first-frame path only
  if it preserves visuals, tray, focus, previews, multiple outputs, and native
  device recovery. Include every worker and distinguish shared compositor
  buffers rather than moving memory out of the reported process tree. This
  is a design option, not a proof of 50 MiB.
