# Optional native-to-native Classic response and motion crossover

The existing GPUI/native stock RGB proof is unchanged. For the dedicated
native tier, opt in via workflow dispatch input native_motion_ab or apply the
classic-native-motion-ab label to the draft PR after the new traced renderer
is ready. The control is exactly e164dcd7bc55980bc658f93c60076da9804af95f;
candidate is the pinned native SHA (exact PR head for PR runs). Both native
ELFs use independently fingerprinted release dependencies and a private
ui_lab. The same runner, common CLI binary, SNI fixture, keyboard and pointer
helpers, launcher fixture and software environment are used.

At each 100% and 125% scale, run four AB/BA blocks and five repeats per
role. START via actual Wayland pointer, F10 via actual keyboard and public CLI
toggle each get a single early t after requested 33 ms and then the full
confirmed telegram result. Existing short <80 ms edge fixture and real
positive SNI activation remain enabled. Readback is independently required,
but reported edge p95 is actual compositor-enter to presentation from the
existing monotonic classic-edge-presentation trace; no readback substitution.

Separate untimed actions capture a real short hover over the first fixture
task, actual launcher focus (accepted t), and the safe mock target activation
via a real left click. Afterwards keep the pointer away and compare hidden
PNGs across a 2-second commit-free interval. The candidate must emit frame
trace during actual interaction, otherwise an empty hidden trace is not proof.
Legacy native control without the schema reports trace quiescence unknown,
while short-edge and hidden-pixel evidence are still retained. This proves a
sampled 2-second quiescent interval, not indefinite zero painting. Compositor
other clients and asynchronous GPU scanout are not measured.

Candidate warm whole-tree PSS/RSS/CPU are sampled like the legacy control
and published along with the actual-latency metric, raw screen PNGs,
partial failure diagnostics, trace events and exact ELF/source hashes under
classic-pair-evidence/native-motion. The 100 ms true-presentation p95 is
required for the candidate. A non-presented frame or missing data is not a
pass. Compare visual scores as evidence, not a byte-equality gate for
intentional animation during separate motion exercise.

No new hosted run was launched while preparing these files. Pure fixtures,
CLI and workflow syntax verify observer behavior, not available native
surfaces or compositor input/presentation in the cloud sandbox.

The native-only early START test uses the application's existing Wayland click
receipt, not the timestamp of a command placed in the virtual pointer FIFO.
Both arms must dispatch the real START click, then request the first `t` at
33–41 ms from that delivery, before checking its actual output pixels. A
missing/delayed driver receipt, a dropped character, and a missing compositor
frame all fail the same gate. F10 and CLI paths still use their original
injection/command timestamps; these are reported separately.
