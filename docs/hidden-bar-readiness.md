# Hidden bar: readiness versus retained memory

**Experiment only.** `RSHELL_HIDDEN_BAR_MODE=hybrid` is an explicit opt-in on
Wayland with bar autohide enabled. The ordinary configuration, GL fallback,
and physical GPU policy are unchanged. This is separate from the visible-bar
50 MiB target and is not a result on real Hyprland/NVIDIA hardware. This draft
is stacked on the exact PR #5 review branch (`d60fc00`), without changing it.

## Why keep the real bar surface

The regular 2-logical-pixel edge, 80 ms reveal dwell, popup parent, Wayland
connection and real input serials remain in the existing bar. After 30 ms of
continuous hover, the opt-in begins configuring one launcher for that output.
The launcher remains **unmapped**: no transparent buffer pre-commit, keyboard
focus, or input interception. A real START activation can take that launcher;
the same first content presentation includes the input changes. There is no
cross-client handoff of the visible bar. Cancel on leave, expiry (360 ms), or
an obsolete output; if not ready, the same click follows the ordinary open path.
No whole-session worker or menu stays open behind this mode. The bar still
retains GPUI/WGPU and the driver's renderer; an unmapped launcher is not a
claim that the underlying driver or bar CPU/GPU state was unloaded.

Live hover preview remains live. The hybrid optionally packs the background
last-seen payload off the UI thread, with a bounded lossless format and raw
fallback. It does not compress the active feed. The compact snapshot is
sampled *after* the ordinary PSS/RSS/CPU measurement. The last-seen QA moves a
captured A source logically offscreen in the private Hyprland mock, changes the
still-mapped Sway source to B, and requires the first real hover card to show
the retained A, not a fresh B or a placeholder. It compares all RGB bytes of
that first colored crop. The ordinary decoder and physical compositor scale
remain separate from the cache accounting.

## Cold worker: measured control experiment, not the selected architecture

[One hosted EPYC 9V45 runner, Sway 1.9/Pixman and Mesa Vulkan CPU ICD, raw
artifact 17297133009](https://github.com/krimax409/RSHELL/actions/runs/50456137585/artifacts/17297133009).
App ELFs were distinct. Stock `a2171af`; exact historical guarded sleep
`43666fd`; earlier-start speculative worker `2d7a206`. The real START target
on the secondary was at x=1730; not a replay on the primary. One cold
observation per arm/profile; **not a p95**.

| Topology | Edge → START pixels: stock / sleep / early worker, ms | Edge → visible Telegram result: stock / sleep / early worker, ms |
| --- | ---: | ---: |
| 1×, single output at 100% | 98.8 / 275.6 / 243.3 | 218.7 / 442.1 / 376.6 |
| 2×, primary at 125% | 99.8 / 308.5 / 261.2 | 271.8 / 494.2 / 429.7 |
| 2×, secondary at 125% | 99.9 / 340.7 / 244.2 | 285.8 / 524.4 / 413.3 |

Hidden sleep PSS was 0.93–0.95 MiB, early-worker sleep 0.95–1.00 MiB,
and resident stock 162.0–168.9 MiB. A separate repeated, still-warm wake
showed START pixels in about 99–100 ms across arms. The early worker removes
32–96 ms from the cold bar path, but leaves 243–261 ms at matched roughly
1 MiB PSS. It still cannot meet the 100 ms goal and is deliberately not in
this draft's application path.

## Reading the crossover

- Same GitHub-hosted VM and release inputs inside each job; separate Cargo
  targets, distinct ELF checks, all six order permutations. Roles are
  resident stock autohide, the exact old worker, and the hybrid.
- Clock begins on a real private Wayland virtual-pointer request. The bar
  predicate is the calibrated START pixels followed by one actual click.
  First visible menu and full search result are read from the compositor;
  screenshot gates and IPC add time. An independent one-shot keyboard probe
  sends one literal `t` after a fixed offset without waiting for the menu
  screenshot, records lost keys, and confirms the full query and result
  separately. A key-helper ACK is not delivered-key or presented-frame proof.
- Report p50/p95 and n for cold/repeat and every output separately. The p95 is
  nearest-rank; small samples are not a population guarantee. A miss or
  failed calibration stays visible instead of becoming a fast sample.
- RSS and PSS use all processes in the RSHELL cgroup; CPU excludes the lab
  compositor and controls. Peaks are sampled. Real frame checks and
  screenshot equivalence cannot prove no sub-sample physical scanout issue.
- Actual XDG F8 keyboard delivery, SNI NewIcon, task context popup/Escape,
  real click dispatch and live thumbnails are separate functional probes.
  A task popup is not a tray DBusMenu test. No physical scanout, GPU utilization
  or VRAM claims follow from the software-rendering harness.

## Mapped-hybrid smoke (superseded)

[One block and two wakes per profile; raw samples and process maps](https://github.com/krimax409/RSHELL/actions/runs/50456908702/artifacts/17297511883).
This first hybrid (`599d832`) still presented an empty buffer while preparing.
It took the prepared path 6/6 and all 18 searches across the three arms
succeeded. Against stock, it lost a frame on edge→bar; the data do not support
the 100 ms goal or consistently faster search. The latest candidate avoids
mapping a speculative buffer and did not use this dataset to claim a win.
Numbers below are cold samples, **not percentiles**.

| Topology | Edge → bar: stock / sleep / mapped hybrid, ms | Edge → confirmed search, ms | Hidden whole-tree PSS, MiB |
| --- | ---: | ---: | ---: |
| 1 screen, 100% | 98.1 / 290.4 / 115.3 | 183.3 / 442.8 / 185.0 | 162.26 / 0.92 / 162.36 |
| 2 screens, primary 125% | 99.4 / 355.5 / 118.2 | 272.5 / 534.8 / 290.3 | 167.00 / 0.95 / 170.74 |
| 2 screens, secondary 125% | 99.4 / 339.8 / 117.5 | 273.4 / 531.6 / 289.0 | 168.33 / 0.93 / 169.92 |

Raw smaps attribute the 125% dual-screen mapped-hybrid increase primarily to
shared buffers: 13.05 → 17.12 MiB on the primary and 12.27 → 16.67 MiB on the
secondary. LLVM was about 57.76 MiB on both resident arms. Heap/anonymous
pages are not attributed to a single subsystem. These are one measurement
per profile, not estimates of RTX costs or proof that the unmapped variant
has already removed those pages. The [durable evidence
summary](hidden-bar-readiness-evidence.json) keeps these data even after the
raw GitHub artifact expires.

The additional Wayland test failed identically on all three arms because it
targeted a tray icon collapsed into the overflow drawer. The corrected probe
tracks the original pixels of a visible item through NewIcon and restoration.
Focus, tray, popup and frame/intent tests run independently so one broken
fixture cannot hide the others' results. The [full
crossover](https://github.com/krimax409/RSHELL/actions/runs/50458587502) pins
the current application to `6ff03c1`. Its early observational checkpoint and
long comparisons share the same VM; keep different observers distinct.

## Real preview retention (same diagnostic ELF)

[Successful Sway capture job](https://github.com/krimax409/RSHELL/actions/runs/50457314874/artifacts/17297921312),
four pairs per scale, eight actual captured windows per arm with playback
policy held constant. The following deltas are medians of **within-pair**
differences, not subtraction of independent medians.

| Scale | Retained image payload, raw → QOI | Hidden PSS Δ, MiB | Hidden RSS Δ, MiB | CPU Δ, percentage points of one core |
| --- | ---: | ---: | ---: | ---: |
| 100% | 1,535,104 → 7,180 bytes | −0.53 | −0.49 | +0.013 |
| 125% | 2,408,448 → 10,853 bytes | −0.69 | −0.73 | +0.012 |
| 200% | 6,163,328 → 25,964 bytes | −5.54 | −5.56 | +0.027 |

The actual captures in this lab compress unusually well; large, noisy or
video-like frames can stay raw. This saving is not the fixed GPUI/graphics
floor. On a separate live-card replay at 100% and 125%, every tested card
advanced from A to B without losing focus. First-card sampled p95 was
691.3 → 686.4 ms at 100% and 681.6 → 683.8 ms at 125%, only two pairs per
scale and still including the configured hover delay and capture observer.
The [cached-only pixel replay](https://github.com/krimax409/RSHELL/actions/runs/50458673916)
is a separate test, not implied by those live-card results.

### Cached-only fixture correction

The [first cached-only replay](https://github.com/krimax409/RSHELL/actions/runs/50458673916/artifacts/17297892841)
displayed A in all 16 trials after the real source turned B; none started a
fresh or live capture. Six of eight pairs were RGB-identical, including all
125% pairs. Two 100% pairs differed by only 72 pixels at the fixture's
deliberately pulsing corner, with the two versions exchanged across arms.
The follow-up holds those test pixels static while retaining Wayland damage,
archives exactly the accepted first colored frame, and still compares every
RGB pixel. No pixel was masked to make this comparison pass.

[Static-source replay, first accepted PNGs](https://github.com/krimax409/RSHELL/actions/runs/50459832299/artifacts/17297814767):
seven of eight pairs were exact and all 16 displayed the cached A. The one
125% mismatch was a distinct **RAW control** first popup raster, including
the header and frame (8,328 pixels in x=61..509, y=44..339). All four QOI
frames at that scale exactly matched the other three RAW frames. The source
and retained image dimensions did agree. A first-frame fractional-scale
ordering difference is consistent with this observation, but no surface
event log proves it. The exact full-crop acceptance remains failed, not
masked or silently replaced by a settled image.

## Current unmapped hybrid, early checkpoint

[Same-VM raw first block](https://github.com/krimax409/RSHELL/actions/runs/50458587502/artifacts/17297594314).
All 18 searches across the three arms succeeded, including 6/6 real hybrid
clicks that activated the prepared launcher. Cold edge→bar was 98.4–99.4 ms
for the hybrid, 98.4–99.5 ms for stock, and 274.8–291.9 ms for the sleeper.
The 100% repeat included a 114.3 ms hybrid observation, so this is not a
claim that p95 is under 100 ms. At 125% on two outputs, early hidden shared
buffer maps were 12.39/12.20 MiB in the hybrid versus 12.85/12.27 MiB in stock;
the earlier extra mapped buffer is not present in this comparison. The
first confirmed full search metric includes the observer and is distinct
from the pending one-letter measurement. Do not mix the cold-worker,
mapped-hybrid and current hybrid runs when computing deltas.

The 18 timed first START/menu/search crops compare exactly against stock:
837,968 RGB pixels, zero differences. The settled visible bar comparison
on the secondary has one expected dynamic clock digit (07:24 versus 07:25);
other sampled settled comparisons are exact. These are capture samples, not
a physical no-flicker guarantee. [Separate, same-ELF resident functional
replay](https://github.com/krimax409/RSHELL/actions/runs/50460290857) diagnoses
the additional controls without rebuilding or rerunning the whole crossover.

### Real focus, tray, popup and short intent

- [Independent same-ELF focus and tray cases](https://github.com/krimax409/RSHELL/actions/runs/50460290857/artifacts/17299085601):
  the ordinary xdg client received real F8 before the bar event, after the
  edge dwell, and after closing the launcher with Escape. It lost focus
  only after the actual START click. All 164 visible SNI test texels
  changed and restored at the same coordinates on both resident policies.
- [Targeted pointer/intent replay](https://github.com/krimax409/RSHELL/actions/runs/50461245841/artifacts/17299535962):
  genuine task context popup opened on both policies, outside click closed
  it, and one real task click produced precisely one expected mock focus
  dispatch. Escape **did not** dismiss this child of the pointer-only layer
  in either policy on Sway; that is distinct from launcher Escape. A ~22 ms
  brush did not reveal the bar. There were zero post-reveal blanks among
  30 sampled frames per policy. These checks do not claim tray DBusMenu
  coverage or physical scanout guarantees.
- A separate 100% persistent-screencopy observation on that same diagnostic
  ELF saw the START plate at 97.17 ms stock vs 96.78 ms hybrid and the full
  search at 164.75 vs 181.61 ms. One wake per arm; do not call this p95 or
  subtract it from a grim-based observation.
