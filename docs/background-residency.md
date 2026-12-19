# Background residency experiment

Baseline for this stacked A/B: `f81c93082b6b4a707af7c4dfcac6ca838013cccb`.
Changes do not alter the default GPU policy or introduce renderer sleep.

- A fully hidden autohide bar keeps the transparent layer, edge input and
  handlers, but does not build the clipped panel's children.
- Capture preview downsampling keeps the Triangle (live) and Lanczos3
  (still) filter, premultiplication and rounding. The intermediate storage
  is one float row plus filter taps instead of a float image. Each vertical
  pixel accumulates all taps before writing its four channels. At a 3840×2160
  source and 358×202 target, the old intermediate alone was about 11.84 MiB
  and the new float row is about 60 KiB. This is a buffer-size calculation,
  not a measurement of total process memory or capture buffers.
- When the foreground menu or live preview takes over, let the already
  submitted warm shot finish, but do not queue the rest of the batch.

Push a dedicated `bench/residency/official/*` measurement branch to run the
full paired suite, synthetic 4K BGRA probe, and residency cells for normal bar,
verified hidden bar, untouched `--no-bar`, and `--no-bar` after closing a
first menu. This does not restart the long matrix on every draft PR update.
The residency report measures the same runner within each cell, interleaves
A/B, and records requested and observed pause (1/10/60/300 s). The 300 s
cell has two pairs; its nearest-rank p95 is the observed maximum. A separate
hidden event replay in the 1 s cell checks work on a burst and edge reveal.
The standard full comparison covers the original default/opt-in policies,
stable-pixel comparison, sustained load, and the GL fallback.

The preset Ubuntu Sway/pixman fixture does not exercise live Hyprland window
capture. Sway 1.11 added output capture; the separate proof uses
[Sway 1.12 and its per-window source](https://github.com/swaywm/sway/blob/1.12/sway/server.c).
The synthetic resize probe checks hashes and reports wall time and RAM,
not preview transport or VRAM. Keep native GPU measurements separate from
both software tests.
