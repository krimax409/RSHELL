# Native Classic: final draft comparison

[Paired Actions 50505833818](https://github.com/krimax409/RSHELL/actions/runs/50505833818) · [Original captures and raw measurements](https://github.com/krimax409/RSHELL/actions/runs/50505833818/artifacts/17317243377) · [Earlier complete independent measurement](https://github.com/krimax409/RSHELL/actions/runs/50504651343/artifacts/17317730070).
Exact source and runner checkout: `e164dcd7bc55980bc658f93c60076da9804af95f`. Stock GPUI: `feeafd019bc9b507330a2e090539d1963498ab3d`.
Artifact SHA-256 `edc47c5b558990e7c4e7787c444a6a53a444fd621982d884ee208c2cefab40bc`. Stock and native ELF SHA-256 are in the [compact receipt](native-classic-final.json).

Each comparison alternates GPUI and native on **one** GitHub-hosted Ubuntu VM: AMD EPYC 7763 64-Core Processor, 4 logical CPUs, Sway/Pixman; stock app rendering through Mesa/Lavapipe, native through `wl_shm`. Both take real Wayland virtual input and private real StatusNotifier/DBusMenu connections, with the same controlled catalog and Hyprland snapshot. No GPU/VRAM, physical scanout or live Hyprland results are inferred.

| Lane | Warm hidden PSS p50, MiB | Warm hidden RSS p50, MiB | Warm hidden CPU p50, % of one core | Native actual enter→frame p50 / p95, ms | Readback-only samples |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100%, four alternating pairs | 158.94 → 8.85 | 165.09 → 11.18 | 0.0112 → 0.0017 | 84.60 / 86.64 (n=20) | 0 |
| 125%, four alternating pairs | 157.17 → 9.79 | 163.45 → 12.12 | 0.0157 → 0.0018 | 82.66 / 83.48 (n=20) | 0 |
| 125%, second output and right click | 164.53 → 9.86 | 171.38 → 12.19 | 0.0184 → 0.0020 | 82.67 / 82.71 (n=2) | 0 |
| 100%, key sent after 33 ms | 159.26 → 8.82 | 165.35 → 11.15 | 0.0159 → 0.0020 | 84.16 / 85.28 (n=8) | 0 |
| 125%, second output, key sent after 33 ms | 168.91 → 9.82 | 175.78 → 12.15 | 0.0183 → 0.0018 | 83.46 / 83.61 (n=4) | 0 |
| 125%, 243 desktop entries | 157.23 → 9.93 | 163.57 → 12.19 | 0.0167 → 0.0019 | 82.68 / 82.74 (n=2) | 0 |

Memory is the whole RSHELL process tree, sampled from its dedicated cgroup after exercising and hiding it again. The compositor, input injector, observer and external tray fixture are excluded in both arms. CPU comes from the same settled four-second samples. This is not a measurement of compositor/system memory: the Wayland compositor also maps the submitted buffers. With viewporter present, the native hidden edge shares a single transparent 1×1 buffer and does not keep submitting visible imagery. The native latency starts at the Wayland enter, includes the actual 80 ms dwell and uses a unique compositor `wp_presentation` callback corroborated by the matching captured state. The independent budget conservatively checks observer request→presentation; missing callbacks fall back to later readback and cannot make the measured latency better. Small secondary/large-catalog cohorts are smoke evidence, not precise tail estimates.

| Lane | F10 n GPUI/native | F10→menu p50/p95, ms (readback) | First key→glyph p50/p95, ms (readback) | START PSS peak p95, MiB | START RSS peak p95, MiB | START CPU median, % of one core | First edge readback p50, ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100% | 20/20 | 40.72 / 41.31 → 42.80 / 43.51 | 32.32 / 32.78 → 33.26 / 33.65 | 179.24 → 8.84 | 192.20 → 11.19 | 49.21 → 20.08 | 924.09 → 129.14 |
| 125% | 20/20 | 43.18 / 59.51 → 43.94 / 48.09 | 48.57 / 50.18 → 51.30 / 52.56 | 185.45 → 9.80 | 202.72 → 12.16 | 70.20 → 24.21 | 960.76 → 112.60 |

The first edge readback is the first reveal **after the daemon and IPC have started** and includes screenshot/observer delay. The timed F10 and first-key numbers above are matching image-readback upper bounds, not presentation timestamps or process startup. The early-key control additionally sends the first letter without waiting for readback, then checks the matching `telegram` result.

### Interaction and visual results

| Role | Timed attempts without miss | Short edge visits without reveal | Actual catalog actions | SNI NewIcon + Activate | Actual SNI menu first leaf |
| --- | ---: | ---: | ---: | ---: | ---: |
| gpui | 171/171 | 48/48 | 15/16 | 16/16 | 2/3 |
| native | 171/171 | 48/48 | 16/16 | 16/16 | 3/3 |

The real pointer test activates START, keyboard hotkey/ordinary CLI toggles the menu, and the query must appear with the expected catalog result. Selecting the fixture command closes the menu and records the selected application; native follows the actual launch path for the fixture’s only allowed `/bin/true` executable. SNI covers a real changed pixmap, activation, restoration and a pointer right-click with DBusMenu first leaf selection and closure. The stock GPUI primary context-menu trial timed out waiting for the first DBusMenu leaf Event after the click; the two stock second-output trials and all three native trials did fire. The stock failure happened after its timed input lanes and before its final launcher action, so it remains visible in both columns. This is a lab observation, not a diagnosis of a stock production bug.

| Scale (one output) | Bar RGB | Home RGB | Search RGB |
| --- | ---: | ---: | ---: |
| 1.0× | 95.56% | 97.47% | 99.05% |
| 1.25× | 92.36% | 92.81% | 97.70% |

These are medians of exact stable RGB-pixel matches on fixed crops (large unchanged areas count). They are not equivalence scores. The strict gate still requires exact stable RGB and does not pass. All raw control/candidate images remain available. On the second output the native window uses the fixture’s actual Wayland output/workspace and task count; the stock capture shows a different workspace. The secondary bar’s RGB number is therefore not a pure style comparison and is not mixed into this visual table.

[Stock Rust/Wayland smoke](https://github.com/krimax409/RSHELL/actions/runs/50505833845) and [native Rust, tray and catalog CI](https://github.com/krimax409/RSHELL/actions/runs/50505833811) passed on this application source. Native unit tests: 112 passed, two optional ignored; tray-core: 31 passed.

No parity assertion for the remaining typographic nuances, general system font fallback, IME/compose, live task previews, persistent pin/state, live notification unread/DND state, or full pointer/keyboard context submenu behaviour. Native may show the stock generic app symbol or a task monogram on its first interactive frame rather than blocking on artwork. In the 100% first-block capture both pinned colors were absent in the first native image and present in the next two, taken at least 300 ms apart; the report does not imply a bound on icon readiness. The opt-in is still a draft, not a production replacement. The default GPUI entry point, NixOS and any live desktop were not switched.

Release-build receipts on this exact runner (not runtime timings): gpui+helpers 151.53 s (dependency cache hit: true); native 24.34 s (dependency cache hit: true). Both app executables were rebuilt.

[Earlier checkpoints and exact same-VM screenshots](native-classic-first-cross.md).
