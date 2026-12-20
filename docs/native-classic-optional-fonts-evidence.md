# Native Classic: explicit fallback fonts that are released after closing

The packaged default has not changed. The isolated candidate supports `RSHELL_CLASSIC_FONT_FALLBACKS` as an opt-in list of up to four absolute existing TTF/TTC/OTF/OTC paths, each at most 64 MiB. It neither scans system font directories nor downloads fonts. It keeps the shipped Geist Mono rendering and opens a configured file only when a label needs coverage it cannot get from the shipped face. Optional mappings and their shaping cache are released when the UI is hidden, not held just because the daemon stays alive.

## Pinned proof

[Exact paired build and real input](https://github.com/krimax409/RSHELL/actions/runs/50581123151), [raw PNGs, memory maps and locked tests](https://github.com/krimax409/RSHELL/actions/runs/50581123151/artifacts/17347124308). Baseline `7dc74d76b138cf703ca1dfffd71fd1031e633bbd` vs opt-in candidate `78de47feb3afc11116308a0433c16384a79efc1b`, both independently installed on the same hosted VM. The two test fonts were distro Noto Naskh Arabic and Noto Sans CJK, recorded by SHA-256. The private Sway compositor, test data, scale and real START input match within each pair.

| Multilingual labels, process-tree PSS in MiB | Baseline | Opt-in candidate |
| --- | ---: | ---: |
| 100%, menu visible | 8.73 | 10.55 |
| 100%, hidden from 1 to 60 s | 6.81 | 7.00 |
| 125%, menu visible | 9.84 | 11.60 |
| 125%, hidden from 1 to 60 s | 6.83 | 6.92 |

Optional font files contributed 1676/1708 KiB PSS while the multilingual menu was visible and 0 KiB in all hidden checks at 1, 10 and 60 s. They were not mapped before the menu or for ordinary Latin/Cyrillic content. Hidden windows had no new frame receipts. Both ordinary-label crops matched byte-for-byte at each scale. In the multilingual comparison, Arabic and CJK crops changed as expected; actual selected glyphs, Arabic context/joining and RTL were also checked against the pinned files by the locked tests. Two scale pairs, one observation per arm and scenario, no latency distribution.

This is working display coverage for opt-in file paths, not color emoji, system font discovery, or proof of a real Chinese input-method session. It does not impose a new runtime dependency or automatically alter the user's system font selection. [Machine-readable exact observations](../benchmarks/native-classic-optional-fonts-evidence.json).
