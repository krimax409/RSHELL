# Competitor smoke: scoped comparison only

Noctalia is **native v5.8.0**, upstream commit
[102ad37](https://github.com/noctalia-dev/noctalia/commit/102ad37c506cfa11607b041bb1f32e9c1cac1b36),
built by nixpkgs [23bf3288](https://github.com/NixOS/nixpkgs/blob/23bf3288d87fd6d46b0f2ef6e7050b770839f5d6/pkgs/by-name/no/noctalia/package.nix).
The release archive is source only. Both this package and its Mesa must be
present in a binary cache. No unpinned or older Qt/Quickshell fallback.
RSHELL is separately built from its exact production candidate source.

A push on an explicitly named `research/noctalia-preflight/*` test branch runs one
hosted smoke only. Inspect the actual screenshot and Noctalia renderer logs
before reporting results. A failed preflight is not a memory measurement.
The workflow runs three pairs per Noctalia profile in alternating order.
Each memory point is the median of three process-tree samples 200 ms apart. Do not compare startup latency from this smoke; it uses wide image
crops with intentionally conservative waits. No physical GPU/VRAM claim.

Both arms use 1152×800 Sway/Pixman, one empty default workspace named `1`,
51 desktop-entry fixtures and four synthetic StatusNotifier items. RSHELL's
mock Hyprland describes the same empty workspace. The preflight rejects
additional workspaces or visible XDG/Xwayland clients. This compares an empty
desktop only; a populated-taskbar comparison needs equal real fixture windows
and a matching Hyprland snapshot. Compare actual visible frames, not the
daemon socket or IPC command return.

Noctalia's default-private lane disables plugin sources, startup downloads,
telemetry and polkit and pre-seeds the private setup marker. System D-Bus and
PipeWire are not connected to the outside. It preserves other shipped feature
defaults; this is **not** an unrestricted desktop on real services. The
bar+launcher lane additionally suppresses optional features in config but
some underlying services instantiate regardless of the visible widgets.
Do not label it a process-level pure bar-only configuration.
