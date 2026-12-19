# Private Wayland A/B gate for the live sleeper

Run the forthcoming isolated-compositor smoke first. This gate intentionally
refuses execution outside GitHub-hosted Actions; run all roles sequentially in
the same job/runner with one version of Sway, shaders and input helpers. A single
call alternates AB/BA; repeat with separate configs to compare control/direct,
direct/early or direct/hot on the same VM. Do not mix 1× and 125% samples or
primary and secondary. Lab release binaries and configuration are hashed.

```json
{
  "A": {
    "launch": ["/abs/rshell-live-sleeper", "/abs/start-menu"],
    "hotkey": ["/abs/start-menu", "toggle"],
    "live_guard": true,
    "expect_off": true,
    "env": {
      "RSHELL_LIVE_SLEEP_DWELL_MS": "80",
      "RSHELL_LIVE_SLEEP_POLICY": "control",
      "RSHELL_LIVE_SLEEP_TRACE": "1"
    }
  },
  "B": {
    "launch": ["/abs/rshell-live-sleeper", "/abs/start-menu"],
    "hotkey": ["/abs/start-menu", "toggle"],
    "live_guard": true,
    "expect_off": true,
    "env": {
      "RSHELL_LIVE_SLEEP_DWELL_MS": "40",
      "RSHELL_LIVE_SLEEP_POLICY": "early",
      "RSHELL_LIVE_SLEEP_TRACE": "1"
    }
  }
}
```

For direct ordinary RSHELL use `"launch":["/abs/start-menu","daemon"]`,
omit `live_guard` and `expect_off`. For an always-warm policy don't require
`off`; its memory is still counted, but not described as an absent worker.
The guard remains unmodified. The `--compositor-wrapper` must run the same-peer
private fixture, not a local user's compositor; see actual adapter contract
before launching.

```sh
python3 -B scripts/bench_live_edge_gate.py --config arms.json \
  --compositor-wrapper /abs/private-compositor-helper \
  --pointer /abs/vpointer --keyboard /abs/vkeyboard --tray /abs/gridlines_tray \
  --pairs 6 --repeats 4 --outputs 1 --target-output 0 \
  --brush-ms 15 --brush-ms 30 --brush-ms 50 --out gate-baseline-vs-early
```

Re-run separate named destinations for no-wait first key
(`--first-key-delay-ms 0` or 8/16/33/50/67; single actual t, never retry), or
two outputs (`--outputs 2 --target-output 0|1`) at the same scale. In the
paced lane the menu appearance gates the first key explicitly. Compare only
matching lanes and report throughput, p50/p95, n and miss rates together.
Stop before drawing performance conclusions if pixel or fixture preconditions
fail; exact glyph calibration is 1× only.

- `trials.jsonl`, partial JSON and PNGs distinguish START content, real START
  click followed by accepted input, real F10 via Sway's public launcher
  command, exact first rendered glyph and exact full query, and real SNI
  fixture pixels. Primary mock task dispatch verifies a safe real click;
  enabling tray checks NewIcon rather than testing a tray-menu grab.
- Pointer request and genuine listener enter both include dwell, but are
  different clocks/observation points. The former covers FIFO and input
  delivery; the latter exists only for a unique `edge_enter` trace in the
  interval. Both end at a post-readback compositor screenshot, not physical
  scanout. Bare stock RSHELL has no listener trace; never substitute request
  time for its true enter. F10 is real Wayland virtual input, not a direct
  menu-open debug call. Software renderer doesn't measure physical GPU/VRAM.
- Cgroup contains only the app process tree and measures completeness-checked
  PSS/RSS and CPU; peaks are sampled, not upper bounds. Scheduler proxy uses
  stable TID identity and explicitly is not the true kernel wakeup rate.
  Short brushes distinguish visible flashes, sampled child processes and
  recorded worker spawn. Lack of a trace or short sampling can miss a
  transient event, so do not equate no evidence with no false wake.
