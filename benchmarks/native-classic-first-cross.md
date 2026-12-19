# Classic native: first same-VM evidence (not a parity verdict)

[Actions 50499788038](https://github.com/krimax409/RSHELL/actions/runs/50499788038) · [original PNGs, trial JSON and traces](https://github.com/krimax409/RSHELL/actions/runs/50499788038/artifacts/17315355823). ZIP SHA-256 `0e196c30adbb19217b916e0a012233f8337a47866008f77a89cc289b6460c8a0`.

Compact machine-readable summaries (without logs or local paths): [native-classic-first-cross.json](native-classic-first-cross.json).
- GPUI control: `feeafd019bc9b507330a2e090539d1963498ab3d`.
- Native Classic: `b994b2fd29d27a2df5d36f12a77ed0441e946d07`; this predates the new pointer context menus and the visual corrections based on these pictures.
- One hosted Ubuntu 24.04.5 VM, four Intel Xeon 6975P-C virtual CPUs, Sway/Pixman, GPUI Mesa/Lavapipe, native wl_shm. No physical GPU, VRAM or hardware scanout measurement. Both arms have the same guarded lab records, icons, UI dimensions, autohide and Wayland input. Four pairs, alternating within the job, with five repetitions per lane per arm and scale; smaller secondary/early-key lanes are called out below.

| Observation | 100% GPUI → native | 125% GPUI → native |
| --- | ---: | ---: |
| Initial settled hidden tree PSS p50 (MiB) | 140.27 → **5.63** | 140.51 → **5.61** |
| Initial settled hidden tree RSS p50 (MiB) | 146.06 → 7.85 | 146.44 → 7.83 |
| Visible bar tree PSS p50 (MiB) | 159.75 → 6.58 | 161.00 → 6.54 |
| Peak sampled PSS p95 while opening through START (MiB) | 175.67 → 8.84 | 181.54 → 9.72 |
| First deliberate edge to confirmed bar, p50 (ms, n=4 each) | 417.07 → 114.30 | 432.26 → 118.86 |
| Repeated edge to matched readback p95 (ms, n=20 each) | 112.90 → **113.50** | 118.84 → **117.63** |
| F10 to matched launcher readback p95 (ms, n=20 each) | 22.24 → 22.67 | 41.59 → 42.04 |
| First `t` after F10 lane's key request to matching glyph readback p95 (ms, n=20 each) | 33.18 → 34.22 | 33.68 → 38.00 |

Initial hidden PSS passes the 20 MiB limit in every native trial (worst
5.80 MiB), with ~0.004–0.006% of one CPU during the sampled hidden window.
This run did not measure a second settled interval after exercising the
menu; later paired evidence must still prove warmed hidden residency. One
GPUI control's first hidden interval included GPU startup (72.86 MiB and
4.23% of a core); the per-trial raw data retains that sample. The app
cgroup is used in each arm, not the compositor, observer or private fixture.

Native recorded no functional misses in START/F10/ordinary CLI across
120 regular attempts. With `t` deliberately sent 33 ms after the action
without waiting for a ready image, native passed another 24 attempts at
100%; the second 125% output added six successful attempts. After the
first glyph, the actual `telegram` query and matching result were also
required. One GPUI control attempt had a broken input pipe. One real
private SNI pixmap update and Activate succeeded per trial; no right-click,
submenu, preview or live Hyprland parity is asserted by this artifact.

The 80 ms dwell is unchanged. The observer timestamp is conservative:
request to accepted screenshot includes capture/scheduling, not just frame
presentation. It does **not** prove sub-100 ms. Retrospective correlation
of the bar submission logs finds ~82 ms to submission. The first matching
`wp_presentation` events in those readback intervals suggest ~95 ms (1×)
and ~83 ms (1.25×), from the same clock, without hardware presentation flags.
Use the new explicit Wayland-enter / first-presentation correlation to test
that threshold; do not describe the retrospective trace as scanout.

| Stable RGB match on the fixed crops (block-range) | 100% | 125% |
| --- | ---: | ---: |
| Hidden bar | 100% | 100% |
| Visible bar | 88.69–88.70% | 87.49–87.53% |
| Home launcher | 95.44% | 92.82–92.85% |
| Search launcher | 98.60% | 97.82% |

The right-side tray/layout cluster, masthead badge, footer, tile ordinal
positions and preview spacing visibly differ. The draft keeps the strict
RGB gate red instead of calling recognisable styling complete parity. The
artifact contains raw `block-001/{gpui,native}/pair-{bar,home,search}-0.png`
for each scale. These are private fixture inputs and actual compositor
captures, not images of a user's desktop or reconstructed pixels.

## Follow-up: confirmed compositor frames and an actual tray action

`3edcef2b884adb17e20cc92259fe8ebd2d5e16bf` on the same VM as its own
`feeafd0` control, [Actions 50500609878](https://github.com/krimax409/RSHELL/actions/runs/50500609878)
and [raw artifact 17314924801](https://github.com/krimax409/RSHELL/actions/runs/50500609878/artifacts/17314924801):

| Native edge lane | Actual Wayland enter → matching presentation p50 / p95 | Observer motion request → matching presentation p50 / p95 |
| --- | ---: | ---: |
| 100%, 20 | 94.90 / **96.41 ms** | 95.11 / **96.83 ms** |
| 125%, 20 | 81.63 / **82.07 ms** | 81.95 / **82.48 ms** |
| 125% second output, 2 | 81.96 / **82.28 ms** | 82.22 / **82.52 ms** |

Every row above had the real compositor frame timestamp, cross-checked
against a screenshot and the same interaction; no fallback samples are
hidden in the percentiles. All native first-input attempts passed in the
paired run, including the 100% forced 33 ms lane. For actual private SNI
right-clicks, the candidate and the control each passed 3/3 tests: create
one DBusMenu, paint it, select valid leaf id 1 and close, with one each of
GetLayout, opened, clicked and closed. Disabled and submenu items appear
in the original popup PNG; interacting with a disabled item or opening
its submenu was not measured by this first-leaf test.

The secondary-picture bar percentages are not pure style comparisons:
the fixture assigns workspace 99 and its windows to HEADLESS-2. The
native layer bound to HEADLESS-2 renders that workspace, but the stock
bar captured on the same output shows workspace 100 and no windows.
Keep both raw pictures and the red strict result. The subsequent workflow
records the raw `wl_output` geometry and verifies the native bar's
rendered scene against the output-specific fixture ownership.

`6e70a823a76fcb10f8bba3aa79dfaf9e7eddff85` introduced post-interaction
hidden sampling. The [verified early 100% artifact](https://github.com/krimax409/RSHELL/actions/runs/50501455582/artifacts/17315880312)
confirms after opening, entering queries, using the tray and hiding again:
warmed whole-tree PSS **159.40 → 8.86 MiB** and RSS **165.51 → 11.29 MiB**
(4 alternating pairs; worst native warmed PSS 8.87 MiB). Edge-enter to
verified compositor presentation p95 was **96.97 ms**; observer request to
presentation was **97.19 ms** in 20/20 native cases. All ordinary input
attempts passed on both arms here. These are software-CI results, not
physical RTX timings, and the published early job artifact still has a
red visual parity result. The next visual alignment candidate changes
the painted geometry and must earn its own equivalent evidence.

## Warm and aligned checkpoint update

The [complete 6e70a82 artifact](https://github.com/krimax409/RSHELL/actions/runs/50501455582/artifacts/17316180454)
adds 125% single-output warmed PSS **161.91 → 9.77 MiB** and p95 real
enter-to-verified-frame **82.89 ms** (n=20), and the secondary 125% output
warmed PSS **164.70 → 9.86 MiB** and **84.65 ms** (n=2). All 39 measured
short native edge visits (~20–35 ms) remained hidden. Context leaf and
ordinary first input also passed. All timings here are from the same
EPYC 9V45 / Sway job as the corresponding control and are not monitor
scanout measurements.

The [first paired image artifact for aligned 63b7e9e](https://github.com/krimax409/RSHELL/actions/runs/50502276950/artifacts/17315612086)
shows 93.65% stable RGB agreement on the first 100% bar pair, 96.26% on
home and 98.92% on search (same fixed crops); the older first pair was
88.69%, 95.44%, and 98.60%. This checkpoint fixed the center's unequal
stock padding, header and footer positions, and date tracking. It is not
a pixel-perfect match: rounding, text rasterization and smaller elements
still differ. With those visual corrections, the same-run 100% warmed
native PSS p50 is **8.84 MiB** and the p95 actual enter-to-presentation is
**82.02 ms** (n=20). This is a different EPYC 9V74 runner from the previous
checkpoint; only the GPUI/native pairs within each run are official
performance comparisons.

The [complete aligned artifact](https://github.com/krimax409/RSHELL/actions/runs/50502276950/artifacts/17316356480)
confirmed warmed PSS **159.22 → 8.84 MiB** at 100%, **157.30 → 9.78 MiB**
at 125%, and **164.70 → 9.83 MiB** on the second 125% output. Its paired
native actual frame p95s were **82.02, 82.77 and 82.65 ms** (n=20,20,2;
0/42 samples used a readback fallback). The first 125% visible-bar pair
improved to 91.68% stable RGB agreement. Native input, brief edge visits and
all native SNI leaf clicks passed; the control missed one SNI first-leaf
click in its primary popup lane. Neither that miss nor the still-red strict
pixel gate has been removed from the report.

The remaining text-density error has a renderer explanation: the pinned
GPUI monochrome sprite shader adjusts grayscale coverages before blending.
Applying its default curve **offline** to corresponding real PNG pixels at
100% reduced absolute red-channel error by 97.3% in the placeholder crop,
98.3% in the `telegram` crop, and 98.2% in the Notes label crop. These are
not screenshots of the new renderer. The native palette implementation
must earn its own captured RGB and latency results. Other residuals, e.g.
small positions in the bar clock, cannot be fixed by a coverage curve.
