# Classic native: first same-VM evidence (not a parity verdict)

[Actions 50499788038](https://github.com/krimax409/RSHELL/actions/runs/50499788038) · [original PNGs, trial JSON and traces](https://github.com/krimax409/RSHELL/actions/runs/50499788038/artifacts/17315355823). ZIP SHA-256 `0e196c30adbb19217b916e0a012233f8337a47866008f77a89cc289b6460c8a0`.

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
