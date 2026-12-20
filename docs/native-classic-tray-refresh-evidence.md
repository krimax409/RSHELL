# Native Classic: refresh large tray icons without keeping a second decoded copy

The isolated candidate borrows selected binary pixel data from one StatusNotifier reply, but only after a real same-owner refresh is independently confirmed. Initial registration and a newly assigned bus owner follow the original owned decoder and original icon encoding. If the borrow cannot be used, the same received reply can use the legacy path; it does not need another property request. Successful and rejected experiments remain separate from the main branch.

- [Exact green candidate `522f3c6` and paired hosted run](https://github.com/krimax409/RSHELL/actions/runs/50580021762), [raw verified archive](https://github.com/krimax409/RSHELL/actions/runs/50580021762/artifacts/17348041407).
- Exact same-job control `65fa0b36d5e94f3bc68a3b0c86228fe43f58c68d` vs candidate `522f3c617ebc4655c4e4ca9798feaa1f29b1848b`. One Intel Xeon Platinum 8573C VM, private Sway/Pixman and a private D-Bus service that supplies identical icons to both arms. Two alternating blocks per scale and workload.
- One actual small, large solid, or large high-entropy tray icon profile, each with a four-icon same-data update. The measured CPU is total RSHELL process-tree CPU across that update window, **not** screen or input latency. PSS and RSS are sampled process-tree values; a sampled peak is not guaranteed to catch the maximum.

| Controlled four-icon burst | Whole-tree CPU before | Whole-tree CPU after | Sampled peak whole-tree PSS before | After |
| --- | ---: | ---: | ---: | ---: |
| Small icon profile | 3.26–3.40 ms | 1.81–1.95 ms | 6.67–7.40 MiB | 6.63–6.70 MiB |
| Large, solid or high entropy | 642.14–677.06 ms | 16.41–39.19 ms | 129.03–139.74 MiB | 9.75–14.11 MiB |

Large-icon paired median PSS savings during the update window: 1.92–2.04 MiB, distinct from the peak improvement. All original held and settled-memory gates passed without increasing their +0.5 MiB tolerance. Pixel fingerprints matched in every paired scenario. The borrowing path accepted zero initial and zero replacement-owner reads, four genuine same-owner reads in each tested case, and the next legitimate refresh of the replacement owner. A real left-click on the replacement icon reached its owner without activating an adjacent item.

The separate real Wayland pressure test had 12 quiet and 12 active-burst first-input attempts per scale and arm. All attempted symbols arrived. The edge time is actual enter-to-presentation; the key time is an upper bound through a verified screenshot, not a keyboard dispatch timestamp alone:

| Under burst, p95 | 100% control → candidate | 125% control → candidate |
| --- | ---: | ---: |
| Edge → presented working bar | 16.028 → 16.009 ms | 16.033 → 16.072 ms |
| First key request → observed correct symbol | 26.785 → 27.271 ms | 47.666 → 43.790 ms |

The earlier always-use-borrow variant [failed the cold / held PSS gates](https://github.com/krimax409/RSHELL/actions/runs/50577582990/artifacts/17346932433) with some increases of 0.74–2.03 MiB at initial load and a late outlier. Its first-input observer also used an incorrect absolute Y and did not hit START in either arm. Those are not app first-input measurements, and the narrowed candidate above did not relax any gate. An [earlier encoding alternative](https://github.com/krimax409/RSHELL/actions/runs/50566731994/artifacts/17342491142) was also rejected, including a real CPU penalty; these files do not recommend it.

This experiment demonstrates the expensive repeat-update path, not improvements to normal-profile idle, physical GPU behavior, or every real SNI application. Native and its explicit GPUI rollback must still pass together when these changes are integrated. Reproducible recorded data: [`benchmarks/native-classic-tray-refresh-evidence.json`](../benchmarks/native-classic-tray-refresh-evidence.json).
