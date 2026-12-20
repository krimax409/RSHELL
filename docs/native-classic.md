# Native Classic and the default package

The default Nix package's `start-menu daemon` entry point is Native Classic.
The original GPUI package stays available as `#gpui`, without an implicit
runtime fallback, and `#native-test` still provides the direct test binary.
Use `start-menu quit` before changing renderer. Do not equate the old
one-row START/SEARCH prototype or its numbers with Classic.

`rshell-native-shm-spike --classic-lab` uses only the existing hosted CI
fixture. The private Sway compositor, mock Hyprland query socket, and real
private D-Bus connections must have the expected kernel peers. The catalog
accepts only the known harmless private fixture's literal `/bin/true` entries.
The comparison exercises each package's ordinary CLI routing. Native uses
its explicit hosted fixture option in CI, not a bypass of the live guard.
The live path authenticates Hyprland and never evicts an existing owner.
The installed lab option is for the hosted CI fixture only, not for launching
on a desktop.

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

The packaged native entry points cover the bar and launcher, workspace/task focus,
layout cycling, the normal catalog and configured pins, Unicode search and real
Wayland text-input-v3 IME (with XKB Compose fallback), SNI left/middle activation,
and nested DBusMenu through keyboard or pointer. The context menu scopes keyboard
focus to its own bar and never reuses a stale Wayland grab serial. Native previews
wait for a 400 ms task hover, track a real compositor window, and stop on departure
or source loss. Native uses the embedded Geist Mono fonts by default. To cover
additional scripts without scanning system font directories, start the daemon
with RSHELL_CLASSIC_FONT_FALLBACKS set to a colon-separated list of up to four
trusted absolute TTF, TTC, OTF or OTC paths. It opens those files only when
the renderer encounters an unsupported glyph, and releases their font data
once the launcher, popups and all bars are hidden. This explicit option
does not guarantee automatic desktop font discovery or color emoji.

Unread and DND are tied to the Noctalia notification provider;
they are not system-wide history.

Classic reads existing state conservatively. It preserves compatible
pinned data and updates compatible writable recent history without rewriting
unrecognised, corrupted, or managed state. Pin edits are still session-local
or available in GPUI, not claimed as native persistent drag/reorder. Tray
Hide/Show and taskbar option changes are session-local. The private UI lab
cannot invoke desktop power/control commands.

The tested scope is not complete GPUI parity. Spotify controls in task-hover
previews, pixel-for-pixel rendering, off-screen previews, display hotplug/lifecycle
and broader IME compatibility remain separate.

In the experimental folder-rename branch, click the title of an already
open pinned group or press F2 to edit it in place. Press Enter to save or
Escape to cancel without leaving the group. Closing the launcher cancels
an unconfirmed draft. The native editor keeps its own input-method state
and does not activate a tile when confirming a name. Empty names use
the same default as Classic. Changes are rejected if the saved pins
have changed or the state is not writable. No live
Hyprland/RTX, physical GPU/VRAM or laptop battery test is inferred from Sway.
The IME uses a real protocol peer, while the verified notification-command fixture
does not claim compatibility with other notification daemons.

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

The current [same-VM evidence](../benchmarks/native-classic-feature-parity-results.json)
records exact app and control SHAs, RSS/PSS/CPU, first input and all four restored
feature scenarios. The [earlier default-package measurements](../benchmarks/native-classic-default-results.json)
are retained for their older SHA. [Nix and Arch package evidence](https://github.com/krimax409/RSHELL/actions/runs/50548161648)
covers normal, cold and launcher-only starts; the Nix artifact also tests a manual
native → GPUI → native handoff. These artifacts are not a published release.
