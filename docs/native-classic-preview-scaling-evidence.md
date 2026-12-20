# Native live previews: scaler selection evidence

These are private software Sway/Pixman sessions on GitHub Actions. Each result compares two exact installed Nix packages on the same VM, alternating arms. CPU and PSS/RSS cover the RSHELL process tree, not the test window, compositor or screenshot observer. They are not measurements of Victor's Hyprland, GPU or VRAM.

## Ordinary 960×360 source

* [Row refactor vs previous scaler, exact CPU and RGB](https://github.com/krimax409/RSHELL/actions/runs/50577760556/artifacts/17346184379): passed. Paired whole-tree CPU differences were +0.05/+0.02 percentage points at 100/125%; there was no measured end-to-end CPU saving in this ordinary workload despite the positive scaler microtest.
* [First AVX2 A/B vs the row refactor](https://github.com/krimax409/RSHELL/actions/runs/50577948750/artifacts/17346198376): exact thumbnail RGB and lower active CPU, but the 100% latency gate failed. The worst candidate update (n=16) submitted the popup at 50.12 ms and reached real compositor presentation at 66.30 ms from the source request. The screenshot only added 0.53 ms; this is not explained by screenshot decoding. There was no source-commit timestamp for that sample.
* [Larger causal A/B of the exact same binaries](https://github.com/krimax409/RSHELL/actions/runs/50579405873/artifacts/17347467242): passed at both scales, with 120/120 source commit → popup seq → monotonic presentation → positive RGB links per arm and scale. The fixture trace, not the measured application binary, was modified to timestamp source requests. Active CPU paired deltas were −1.00/−0.98 pp with exact stable RGB. Request → presentation p95 47.34→47.42 ms at 100% and 47.49→47.63 ms at 125%; p99 47.44→47.58 and 47.59→47.76 ms. The candidate's worst measured 100% result was 52.57 ms, including 43.10 ms before the fixture had flushed the new buffer. This does not assign a cause to the earlier 66.30 ms sample.

## Real 3840×2160 source

[Official 4K A/B](https://github.com/krimax409/RSHELL/actions/runs/50579899679/artifacts/17347591473), AMD EPYC 9V45, 4 logical CPUs, Sway 1.12 / Pixman. A real, unscaled 3840×2160 xdg window ran on a 3936×2576 logical test output. Both arms received exactly that capture size in independent, unmeasured one-shot Wayland attestations at both scales. The measured sessions did not turn on the protocol trace. The earlier red 4K setup failed closed on the Rust Wayland-log format and did not publish timing; it was not a 4K performance run.

| Real 4K source | Active CPU, % of one core (median) | Paired CPU delta | Update readback upper-bound p95, ms (n/arm) | Active PSS, MiB (median sampled peak) | Hidden PSS, MiB (median sampled peak) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100% | 26.40 → 19.13 | −7.58 pp | 150.14 → 78.34 (16) | 24.40 → 24.38 | 7.83 → 7.81 |
| 125% | 16.88 → 12.56 | −4.45 pp | 163.25 → 127.20 (16) | 24.93 → 24.86 | 7.84 → 7.78 |

Both stable thumbnail colors were pixel-exact in all eight paired blocks. The actual source changed pixels, and cached static preview, short-hover cancellation, focus, card actions and disappearing-source checks passed. There were zero new hidden render receipts after settled cancellation. The readback figure includes the test source and screenshot observation; it is not presentation or physical screen latency. First-thumbnail p95 still includes an intentional 400 ms task hover; this is unrelated to RSHELL's immediate edge reveal.

The capture protocol requires space for the real source frame. Its 3840×2160 32-bit buffer has a logical payload of 31.64 MiB in a shared capture mapping; this is neither the number of resident bytes measured here nor an amount of VRAM. The full tree's sampled active RSS was about 42 MiB; after hiding, PSS returned to about 7.8 MiB. The tested AVX2 path reduces the CPU work, not the number of capture buffers or stored pixels. CPU feature detection retains the existing scalar/SSE2 fallback.

