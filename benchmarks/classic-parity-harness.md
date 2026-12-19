# Private Classic GPUI / native paired lab

The workflow is .github/workflows/classic-parity.yml. Nothing runs on a
desktop or a direct push. Path-filtered pull requests build the exact event
base and check out the exact event head, not GitHub's synthetic merge commit.
Before the head contains classic_wayland.rs, the job is strictly GPUI
reference-only. Once present it runs full, strict ABBA with enforced visual
parity and input checks on one Ubuntu/Lavapipe/Pixman VM. Explicit dispatch
retains independent SHA pins and allows a blank native SHA to capture a fresh
GPUI reference at both 100% and 125%. Historical visual continuity
reference: Actions 50477953004, GPUI ab01678548e328849db9110ec582e042ff2cca4e,
crossover/block-001/stock/visual-{bar,menu}-{0..2}.png. Do not mix that run's
pixels or timings with the new paired measurements.

Native starts only with --classic-lab and Linux kernel-verified peer PID for
the private Sway/Hyprland-mock/D-Bus sockets. The fixture is shared: standard
scripts/ui-lab, 1152×800 logical, normal Sway output, 8 real private SNI
objects, 27 desktop records (Telegram/Notes/Terminal plus 24 extras), fixed
pin/state + no-op launch, wall clock displays no seconds, and normal runner
fonts reported by fc-list. Every launcher record has precisely Exec=/bin/true
with no arguments, Terminal, D-Bus activation or Path. Catalog ingestion is
only the generated private XDG .desktop fixture, never stdin, real files from
a user session, or externally supplied executable names. The model child can
require that exact Exec form before executing any fixture action. Both arms use the **same GPUI CLI binary** for
toggle/quit over their own standard private RSHELL socket; Sway binds real
virtual-seat F10 to the same entry. No desktop services, headless arm-specific
UI markup, real user screenshots, or network/search results counted.

Evidence:
- Raw PNG triples: hidden, bar, Classic home and search after real input.
  Compare fixed rectangles in logical output coordinates with 100% or 125%
  RGB geometry, no candidate positioning/alignment correction. Report exact
  stable-match ratio, total/unstable pixels, coverage and max channel delta.
  Visual reports are diagnostic by default; --enforce-visual applies explicit
  coverage/match gates (default 98% stable coverage, exact for stable pixels).
- Actual edge submission through pointer FIFO includes *all* dwell and input
  delivery; serial capture readback is a conservative upper bound, not an
  instrumented compositor enter time or hardware present. START presentation,
  START click, F10 and direct public CLI have separate records; a visible
  toolbar alone does not establish working input. Readiness is independently
  tested by exactly one t, screenshot signature rejecting empty/r/full query,
  followed by exact visible telegram and its result badge. Report missed input
  as failure, not a successful retry. The optional fixed-delay no-wait lane
  may report actual lost keystrokes and must not be mixed with paced metrics.
- Hidden CPU/PSS/RSS, visible sampled PSS/RSS and active sampled peaks for the
  whole isolated process cgroup. Never call sampled peaks absolute or infer
  physical GPU/VRAM. Short trials give diagnostic p95, not a stable tail claim.
- Untimed SNI gate checks actual /Item0 NewIcon/paint, a single real click
  that increments Activate, and restoration at the same real pixel locations.
  This is not a DBusMenu/keyboard grab proof. On topology or anchor mismatch,
  retain errors and frames instead of recentering hidden differences.
- Full workflow adds an independently reported two-output secondary test and
  an early-key timing lane; a miss stays visible in the overall CI result.

Cloud restrictions prohibit local AF_UNIX lab execution; only CLI and pure
observer tests were run when authoring. Native screenshots, timings and
rollback are not measured by this cloud tool checkout.
