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

## Interpretation and manual repro

Re-run the branch workflow intentionally: a commit with `[edge-smoke]` runs
the short matrix; `[full-edge]` runs the full matrix. Results-only and other
unrelated pushes do not rebuild both release applications.


The workflow pins the unmodified stock control to `ab01678548e328849db9110ec582e042ff2cca4e`.
The same guarded ELF is used for control80, direct80, early80, short and hot
profiles, changing only the authenticated listener's policy. The stock
profile uses its separately hashed main ELF. Inside a block all profiles
share one runner, software Vulkan ICD and fixtures; paired blocks reverse
then rotate the order. The first activation starts before calibration;
the repeated lanes run after verified quiescence. This is not a reboot or
purged driver/disk cache, and the headless compositor is not a physical display.

- `control80`: old 80-ms edge hold, spawn, hidden GPUI readiness, then peek.
- `direct80/60/40`: an already committed intent is passed into worker
  bootstrap. The layout can produce its initial visible bar without the
  second IPC peek. The listener still owns its 2-px edge until the worker
  is ready; the real layer owns click serials. Shorter dwell intentionally
  trades off rejection of edge brushes. It is not a new default.
- `early80`: begin after 30 ms, no input region, desktop reservation or
  visible frame in the uncommitted worker. Leaving cancels that generation.
  Only a true committed edge hold or accepted public shortcut permits
  the worker to become interactive. This can spend both transient RAM
  and CPU on contacts that never reveal anything; report graze cost.
- `hot80`: the genuine GPUI worker, kept resident after its first wake.
  The listener cannot see its subsequent Wayland pointer enters; report
  pointer-request upper bounds separately. Never treat this arm as asleep.
- Native SHM: lab-only same-owner, same-surface implementation. An actual
  CPU frame, START click and keyboard path exercise fixtures. It does not
  implement RSHELL tray, launcher, settings, app tasks, previews or DPI
  parity. It cannot replace the installed bar. Its standalone PSS is not
  the memory figure for a full native RSHELL. Native timings now use
  the client-side monotonic enter and commit markers and separate readback.

The only A/B below is private. It starts and stops its own Sway, D-Bus,
fixtures and owned applications; it does not switch a running Hyprland
bar or edit any config outside the fixture runtime. Run inside a
GitHub-hosted job after preparing the two absolute release binary paths,
an arm config, Lavapipe and the virtual pointer/keyboard/tray helpers:

```sh
python3 -B scripts/bench_live_edge_gate.py --config arms.json \
  --compositor-wrapper "$PWD/scripts/rshell-live-lab-compositor.py" \
  --pointer "$HELPERS/vpointer" --keyboard "$HELPERS/vkeyboard" \
  --tray "$HELPERS/gridlines_tray" --pairs 4 --repeats 5 \
  --brush-ms 15 --brush-ms 35 --brush-ms 55 --brush-ms 75 --out measured-wake
```

A compositor capture provides a bounded observation interval, not physical
presentation feedback. The first stable START pixels and a successful
real click immediately afterwards aren't a timestamp for when every
control became clickable. The last absent capture's start is a conservative
lower bound when it is after the actual enter. A first search glyph has
its own sample count; detected input misses stay misses. Only the exact
matched software environment, not RTX or VRAM, is reported. The
authenticated GPUI worker currently supports only one output; do not
interpret a rejection on two outputs as a feature or timing result.
