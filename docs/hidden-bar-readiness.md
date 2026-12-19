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

The [initial hybrid smoke](https://github.com/krimax409/RSHELL/actions/runs/50456908702)
and [thumbnail job](https://github.com/krimax409/RSHELL/actions/runs/50457314874)
are separate runs. Use the full crossover for the final candidate and keep
latencies from different capture observers separate. Neither an unverified
p95 below target nor a light bar that silently loses interactions is accepted.
