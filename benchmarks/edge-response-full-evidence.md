# Guarded GPUI crossover and remaining UX limits

[Actions 50477953004](https://github.com/krimax409/RSHELL/actions/runs/50477953004)
· [raw artifacts](https://github.com/krimax409/RSHELL/actions/runs/50477953004/artifacts/17306758018).
Exact baseline `ab01678548e328849db9110ec582e042ff2cca4e`, guarded
`786e5d9a6b49502faa0f5dd19992e521278953d9`. One AMD EPYC 9V45 runner,
software Lavapipe application / Pixman compositor, one output at 1×.
The same guarded ELF switches runtime policies; stock has a separate ELF.
The release workflow reported a red UX gate; this report preserves and
labels the independently recorded measurements rather than discarding
misses or declaring the whole gate green.

| Policy | Whole-tree idle PSS/RSS p50, MiB | Edge to observed START p50/p95, ms | F10 request to menu p50/p95, ms |
| --- | ---: | ---: | ---: |
| Stock resident | 163.44/169.52 | 98.45/99.73 (pointer request) | 40.47/55.50 |
| Old sleeper then peek, 80 ms | 0.84/2.59 | 274.61/322.67 | 192.70/238.93 |
| Direct initial frame, 80 ms | 0.86/2.61 | 226.58/258.74 | 192.56/205.90 |
| Speculate at 30 ms, reveal at 80 ms | 0.84/2.60 | 226.70/274.68 | 197.67/223.11 |
| Direct, 60 ms | 0.84/2.58 | 210.55/226.65 | 191.41/210.85 |
| Direct, 40 ms | 0.86/2.61 | 178.72/196.79 | 191.41/204.87 |
| Keep worker hot, 80 ms | 165.26/173.20 | 98.45/99.62 (pointer request) | 54.56/54.93 |

n=20 timed attempts per arm and lane, four matched blocks. "Actual enter"
for the sleeping arms was recovered from the same raw listener logs: one
unique monotonic enter between pointer submission and positive capture
end, matching all 20 samples of each sleeping arm. The row with the
worker already hot and stock do not expose that listener event and are
separately labelled as request-origin measurements. The end is a
screencopy upper bound, not physical scanout or VRAM. The direct/80
p95 last-absent capture start was **226.77 ms** after actual enter, so
capture readback cannot explain the missed 100-ms goal. In n=4 fresh
boots of the test process (not hardware reboots), direct/80 was
529.46/535.53 ms; old sleeper 541.85/557.53 ms.

Direct/80 sampled active PSS/RSS p95 was **163.02/177.84 MiB**. It had
zero recorded CPU usage and voluntary switches in the settled hidden
windows. Stock and hot respectively spent median **0.035% / 0.062%**
of one CPU and **5.99 / 24.95** voluntary context switches/s while
hidden. Those are scheduler proxies, not direct hardware wakeup counts.

- In the paired captures direct/80 and the old guarded sleeper had zero
  differences over **1,661,072** stable sampled bar/menu pixels. No claim
  that every animation frame, all outputs or physical rendering matched.
- No paced START/shortcut glyph misses. In the separate 33-ms no-wait
  keyboard lane after F10, cold control/direct/early each lost **6/6**
  first glyphs; hot lost **0/6**. The first key after a visible START
  click in the same early lane reached the search on all compared arms.
- No sampled reveals or worker spawns in the 15/35/55/75-ms direct/80
  brushes. Direct 60 rendered on **4/4** 75-ms brushes; direct 40 on
  **4/4** at both 55 and 75 ms. Early 80 did not visibly reveal, but
  started a worker on all tested 35/55/75-ms brushes. Median CPU consumed
  by those contacts was roughly **6/37/57 ms of one core**.
- The tray icon was visibly updated, and the real click reached the
  subsequent restore comparison. That exact-color comparison with the
  former hover state timed out on every arm, including unchanged stock.
  Don't mark this full gate green or assume fault attribution. The
  separate [matched-hover targeted check](https://github.com/krimax409/RSHELL/actions/runs/50481092762)
  records activation before the restoration step and holds the hover
  geometry constant.

The best current GPUI edge trade is **direct 80**, not speculative
preparation, a shorter dwell, or permanent warm GPU. It preserves the
low sleeping footprint but misses 100 ms. The separately tested
[native SHM proof](edge-response-native-evidence.md) crosses both budgets
at the original dwell for its basic fixture. It is an architecture
lead, not a feature-complete replacement. No active user bar, real RTX,
fractional scale, two-monitor setup or production VRAM was measured
or changed in these runs.
