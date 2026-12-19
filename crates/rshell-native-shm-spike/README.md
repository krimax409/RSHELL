# Experimental persistent native edge (not a replacement for RSHELL)
Standalone, one-output Linux Wayland client with the same dependencies as
the old residency-edge / live listener. Builds no RSHELL or GPU runtime and
spawns no children. Only accepts a disposable private directory named
`rshell-shm-lab-*` and requires the actual Wayland socket peer to be the
expected test compositor (Linux SO_PEERCRED checks PID and UID).

A single permanent overlay layer and surface with a fixed 40 logical px frame
are created once. Its sparse transparent hidden buffer accepts input only
in the lowest 2 px. Real pointer entry starts the ordinary 80 ms dwell; a
brief brush cancels it. After dwell, actual CPU-rasterized pixels, a 40 px input
region, and keyboard focus only after a deliberate Search click are submitted in one commit on that
same surface. It switches back after 450 ms out, stays put while editing,
doesn't reserve desktop space, and doesn't create, replay, or share a
Wayland pointer serial. A click delivered before reveal is not replayed.
State is a bounded ASCII query, booleans, a deadline, and three static action
records. One Wayland fd blocks until an event or actual dwell/hide deadline;
no periodic timer. CPU buffer allocation is bounded to two pending immutable
submissions, and uses integer output scale.

START sends `show\n` to *the isolated fixture's* private `action.sock`;
SEARCH accepts keyboard input from compositor-granted focus and filters SHOW,
HIDE, or RELOAD; Enter sends the selected action to the same endpoint. The
protocol words are RSHELL-compatible, but the spike intentionally cannot
control the real RSHELL socket. Smoke verifies reception, not a GPUI menu
opening. This does **not** implement GPUI UI parity, SNI/DBusMenu activation,
settings, tasks, previews, launch, icons, app catalog, fractional DPI, multiple
outputs or desktop input methods. It honors the compositor’s XKB keymap and
modifiers, then accepts ASCII letters for its small command vocabulary;
no shortcut, repeat, compose, or IME parity is claimed.
Same layer/client is necessary but not sufficient for pixel continuity,
correct rapid clicks, or coexistence with actual menu/tray popup grabs.

## Run tests
```sh
cargo test --locked
cargo build --locked --bin rshell-native-shm-spike --example vpointer
python3 smoke-native.py --tools /usr/bin --binaries target/debug --report evidence.json
```
Headless Sway/Pixman, grim, wtype, libxkbcommon development files, and Python Pillow required. vpointer is
reused from the existing RSHELL UI lab. All tools get a separately created
private runtime, input goes through a genuine compositor, and no existing
display or application socket is used. Retain the report for individual
samples, exact focus/click serial evidence, same layer surface identity,
readback, and process PSS/RSS/idle ticks. Native trace is observed from
the subprocess fd (an upper bound, not a compositor presentation timestamp).
Screen-probe timing includes the grim request, compositor readback, process
overhead and PNG decode; raw sub-100ms measurement on a given host requires
evidence. The fixture launch/readback checks no visual flicker only at
sampled points, not globally. Keep score separate from formal single-VM A/B.

Current cloud sandbox could build and lint the client but disallowed
opening the private Wayland socket before any real input/frame test. Do not
interpret unit tests as compositor measurements.

For the pixel proof also install `swaybg`. The test calibrates an explicit
solid #214263 Wayland background before starting the bar; a single grim crop
covers a control pixel outside the layer and a target pixel inside START.
On failure the report contains the recent RGB samples and native monotonic
pointer/commit/buffer trace; neighboring .probe.png and .output.png files
preserve the last comparison and a best-effort full screencopy. A restored
background is required after every hidden commit, and every reveal still
requires the first actual Wayland click without retry.

Repeated identical role configures are acknowledged without scheduling a
redraw. Keyboard interactivity stays off while hidden or showing the
ordinary bar, becomes exclusive only after a real Search click, and is
released after selection, Escape or actual focus loss. The smoke checks
zero extra commits in settled hidden and visible idle, no focus before
Search, same-surface activation, a one-click/one-key-sequence search and
focus release. Even on a later failure the JSON keeps completed START
click/hide timings separately from Search.

The focus smoke also needs `foot` (and an installed monospace font). A
floating `rshell-proof-focus` terminal at the top of the private Sway
output is a real xdg-toplevel outside the bar/probe. Its raw PTY must
receive exactly `a` before Search, `b` after selecting RELOAD, and `c`
after cancelling a separate Search with Escape. Tests require the same
Sway tree container to regain focus and actual compositor keyboard
delivery: there is no scripted focus restoration or click on the terminal.

While Search is active, a compositor keyboard leave may be immediately
followed by enter on the same surface when a keyboard/keymap changes. A
single 18 ms event-loop deadline permits the matching enter without
discarding the query; actual sustained focus loss cancels Search. It is
not a periodic timer, accepts no keys while unfocused, and does not
delay explicit Enter/Escape teardown. The smoke distinguishes a transient
leave from the actual leave after the keyboard mode is released.

## Real catalogue slice (opt-in, still private)

`--catalog` replaces only the fixture actions. The native SHM layer and 80 ms
dwell are unchanged. START opens an inline search on that same surface; the
best RSHELL-ranked result is actionable by Enter or a real pointer click.
A private Sway F10 binding invokes `--private-show RUNTIME DISPLAY SWAY_PID`;
the checked 0600 Unix datagram is integrated with the Wayland event wait.
No focus is requested from pointer dwell alone, and no Wayland input serial
is passed to another client.

The runner must provide the exact private XDG environment and owned fixture
catalogue required by `native_catalog.rs`. That path reuses RSHELL's actual
desktop-entry and Exec parsing, search ranking and state schema. It displays
one result, remembers launches only in this process, rejects host paths,
symlinks, terminal entries and D-Bus activation, and starts only the trusted
runner's fixture executable with an environment allowlist. It deliberately does
not call the installed application launcher or the session bus. The same
non-catalogue binary invocation is still the old fixture control.

The current small bitmap frontend accepts ASCII letters only and renders at
integer buffer scale. One output/seat, no SNI, IME, accessibility, arrows,
fractional equivalence or production rollout is claimed.

On a private Sway runner with `sway swaybg swaymsg grim wtype` and Python Pillow:

```sh
cargo test --locked --all-targets
cargo build --release --locked --bin rshell-native-shm-spike --example vpointer
python3 -B smoke-catalog.py --tools /usr/bin --binaries target/release --report catalog-smoke.json
```

The smoke asserts negative compositor identity, actual F10 mapped by Sway,
real layer keyboard enter, changed pixels after input, no focus on dwell,
one surface, and two Exec witnesses written by the launched fixtures
(Enter and pointer). PSS/RSS snapshots are from the binary with the real
catalogue in hidden and editing states, not a paired benchmark. The cloud
sandbox used for code review cannot create AF_UNIX sockets, so do not mark
this compositor smoke as passed unless run on the private runner.

An optional `--output-percent 125` uses Sway's 800×600 physical mode at
125%, keeping the same 640×480 logical geometry. The JSON checks and records
the actual compositor scale, physical and logical modes, and the client's
observed **integer** buffer scales. It is not a fractional-scale protocol
or viewport implementation; no equivalence claim is made from this check.

Pass `--repeat 8` for ten total alternating input observations (five per
entry point, including the initial two external launches). Timing fields
are monotonic stamps from protocol handling and screenshot readback. Input
is intentionally sent after real keyboard enter; the observation is not a
claim that earlier keys could not be lost. Bare smoke samples are not a
paired p95 benchmark. The report also includes idle PSS/RSS four seconds
after both launches and a confirmed hidden frame.

### Private combined catalogue + shared SNI proof

`--catalog-tray` keeps the same permanent Wayland layer as `--catalog`,
but also uses the exact shared `rshell-tray-core` backend in-process. It
requires the existing native catalogue fixture guard, and a connected
`sni-bus` socket in that canonical private runtime, owned by the current
UID and served by the explicitly expected private D-Bus PID. It never
falls back to the real session bus. The same worker that queues tray
events notifies a nonblocking fd; hidden NewIcon updates do not draw.
The compositor event loop has no new periodic timer. The visual proof
renders just the real 16×16 Item0 pixmap and sends one left Activate.
It intentionally omits native DBusMenu/right-click, other SNI items,
path icons, previews and production UX parity.

Build the existing fixture without GPUI with
`cargo build --locked --release -p rshell-tray-core --example gridlines_tray`.
Run `smoke-catalog.py --catalog-tray-fixture /abs/path/to/gridlines_tray`
for the combined trial, or add `--without-tray` for a matched control:
the same build, private D-Bus and watcher run, but the client stays in
`--catalog` without starting its SNI backend. With neither flag the
standalone catalog-only smoke still works as before. Both keep real F10/START and checked private desktop actions.
The combined case also checks a hidden NewIcon causes no commit, exact
changed/restored SNI pixels, physical click serial and one external
D-Bus activation count, and four seconds of post-use hidden idle with
no child processes or further Wayland commits. Do not compare it with
the software GPUI runtime or real hardware VRAM without a separate
coordinated experiment.
