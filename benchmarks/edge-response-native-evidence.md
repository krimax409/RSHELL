# Native edge feasibility, not a feature-complete RSHELL

[GitHub Actions 50479899194](https://github.com/krimax409/RSHELL/actions/runs/50479899194)
and [raw captures and events](https://github.com/krimax409/RSHELL/actions/runs/50479899194/artifacts/17307020428).
Source `29639e7d1328c1b574e731df70516e4b01437361`; native ELF SHA-256
`9180fad3adca0cdcfe0aa92084cc1941f8c9818aa335718184c839513d9f9ead`.
One AMD EPYC 7763 runner (four logical CPUs), private Sway 1.9/Pixman,
one 640×480 logical output at 1×. The native client uses CPU SHM, not
GPUI/WGPU. Separate from the GPUI crossover; numbers are not a paired
speedup against a full bar or a physical GPU result.

| Pointer dwell | n | Enter to positive compositor readback p50 / p95 | Enter to real first START action confirmed p50 / p95 |
| --- | ---: | ---: | ---: |
| 80 ms | 24 | 95.78 / 95.89 ms | 96.09 / 96.24 ms |
| 60 ms | 24 | 63.73 / 63.92 ms | 64.04 / 64.26 ms |
| 40 ms | 24 | 47.67 / 47.83 ms | 47.98 / 48.16 ms |

The programs trace the actual Wayland enter in the native client. The
positive screencopy end is an upper bound for observed compositor
content, not a physical scanout timestamp. Straight after that image the
virtual pointer clicked (no more than 0.075 ms after readback in the
72 measured cycles). The action column includes that gap and receipt
of the authentic START click at the fixture socket. Each shade comparison
was against a calibrated, actually composited background. 72 of 72
measured clicks reached the fixture without retry, and 72 of 72 settled
hides restored that background while keeping the same Wayland surface.
The first 60 ms smoke (3 additional trials) is excluded from the table.

After Search and the second real hide the one-process tree used
**1.45–1.48 MiB PSS / 3.26–3.30 MiB RSS** (six sessions). All six
one-second windows had zero extra commits and no measured increase in
Linux process CPU ticks. The visibly idle checkpoint also had zero
commits. This isn't a claim of zero CPU cycles, and doesn't include
test compositor or terminal processes; neither is an RSHELL helper
doing application work. At this size the two pending SHM buffers
are bounded at 200 KiB including compositor mapping.

There were six distinct simulated short brushes, roughly 5.1 ms each,
with no reveal. That doesn't establish rejection of 40–79 ms brushes
with a reduced dwell, so the 80 ms policy is the first choice for a
follow-on implementation. Search handled the first decoded R and sent
exactly one fixture reload in all six sessions; 5.63–7.59 ms upper bound
from keyboard request to fixture receipt including submitting Enter.
After Enter and Escape, input went back to the *same* real `foot` window
without clicking it or forcing focus; its actual received bytes were
`abc`. The only focus grace is a one-shot 18 ms budget during active
editing for a transient leave/re-enter caused by a keyboard-device/map
change. Enter/Escape release immediately; hidden and visible idle do
not arm that timer.

This proves the timing and residency budget for one narrow frontend
with real Wayland START and Search input, not for shipping RSHELL. START
and Search send fixture commands; the real catalog, SNI tray, actual
menu and previews, IME, fractional DPI, multiple outputs, physical GPU,
and whole-shell appearance parity are not delivered by this frontend.
The normal GPUI application and the installed user session are unchanged.
