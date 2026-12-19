# Opt-in native Classic checkpoint

The default Nix package, `start-menu daemon`, and the old native measurement
prototype are unchanged as entry points. This branch carries the Wayland
WouldBlock fix from #9. Do not equate the old one-row START/SEARCH prototype,
its numbers, or the user's desktop screenshot with Classic.

`rshell-native-shm-spike --classic-lab` uses only the existing hosted CI
fixture. The private Sway compositor, mock Hyprland query socket, and real
private D-Bus connections must have the expected kernel peers. The catalog
accepts only the known harmless private fixture's literal `/bin/true` entries.
The ordinary RSHELL CLI controls both IPC sockets in the comparison. The
private fixture is not accepted by `--live-classic`, which uses the existing
authenticated live Hyprland path and never replaces an existing owner.
This draft is not an installation recommendation.

The bar is a per-output top layer with an invisible 2-logical-pixel edge.
With auto-hide enabled, entering that edge reveals the bar without an
intent timer (0 ms default). A real, brief edge crossing can now reveal
the bar; set `RSHELL_CLASSIC_EDGE_DWELL_MS=80` on the native process to
restore the previous intent filter. Values 0–2000 ms are accepted;
an unset or invalid value uses 0 ms. The 450 ms hide grace, menu/popup
holds, and Classic motion are unchanged. Displaying a frame still takes
a compositor refresh; 0 ms is not a claim about presentation latency.
Opening Classic maps a separate full-output keyboard overlay and places
only the panel's colored pixels in a synchronized subsurface. Wayland keeps
ownership of focus, initial keyboard events and pointer coordinates. Widths
are logical; viewporter-backed integer buffer dimensions follow the actual
preferred fractional scale, not a forced 2× raster. Hidden bars submit a
single transparent buffer and have no repaint timer; the clock ticks only
while a bar is visible. Stateful XDG, Hyprland and SNI inputs are not
decorative labels. File art is decoded outside the event/first-frame path
and retained in a bounded cache; visible rows and actual hit rectangles
share a pass.

Current scope: visible Classic-style controls and launcher, workspace/task
focus, layout cycling, the normal catalog and configured pins, Unicode
search/navigation, folder selection, launcher actions, SNI left/middle
activation, and pointer-operated context and overflow menus. Tray Hide/Show
and taskbar option changes are trial-local. A D-Bus reply cannot borrow a
Wayland grab serial from a different surface or an old input event, so the
first context path is pointer-only. Open/action confirmations are local to
the authenticated session; the CI lane cannot invoke desktop power/control
commands.
An opt-in Classic launch reads existing state without recovery or mutation;
pin changes and launch history are session-local at this checkpoint.
Do not claim complete Classic parity: context/overflow keyboard grabbing and
submenu parity, tray-name fallback edge cases, writable
drag/reorder/rename, IME/compose, live preview and hotplug/lifecycle edges
still need separate evidence or implementation. No physical GPU
performance or live Hyprland presentation test is inferred from Sway.

The paired workflow pins both source SHAs, captures the actual stock
GPUI Classic and candidate at 100% and 125% on one runner, uses deterministic
fixture assets and real Wayland input, and keeps raw crops/input/whole-tree
PSS/RSS. An archived reference is not same-run comparison evidence. The
target remains 20 MiB settled hidden tree PSS and p95 below 100 ms including
the configured dwell (0 ms by default); a missing or red
visual/input/latency check is not a passing result. Compare the old fixed
80 ms build and the new default separately from explicit positive-dwell
negative cases, which should reject brief edge grazes.

See the [final same-VM report](../benchmarks/native-classic-final.md) for
exact source SHAs, original frames, input receipts and measured latency,
footprint and remaining discrepancies. The earlier evidence is retained in
[the checkpoint report](../benchmarks/native-classic-first-cross.md).

## Motion on the native surfaces

The first bar and launcher surfaces are complete and clickable before any
motion. START, hit rectangles, the launcher plane and its keyboard focus do
not move or fade. A short warm accent on the existing hairline, and bounded
hover/press transitions, use the same Classic palette. Setting
`RSHELL_CLASSIC_REDUCE_MOTION=1` disables these additions for the native
entry point; it does not change the default GPUI mode.

Input or visibility starts a transition, and only a pending compositor
`wl_surface.frame` can schedule a continuation. A frame permit never
replaces buffer-release backpressure. Once settled or hidden, motion stops;
this does not remove the ordinary visible clock or launcher caret. Partial
frames clear and redraw only the changed raster region, rounded outwards in
physical pixels. The cache exists only while a surface is visible, and the
new Wayland buffer still contains a complete valid image. This prototype
continues copying that image into SHM; damage is not a claim that buffer
transfer itself is partial. See the [paired motion workflow](../benchmarks/native-classic-motion-ab.md).
