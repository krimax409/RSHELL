# Competitor smoke: scoped comparison only

Noctalia is **native v5.8.0**, upstream commit
[102ad37](https://github.com/noctalia-dev/noctalia/commit/102ad37c506cfa11607b041bb1f32e9c1cac1b36),
built by nixpkgs [23bf3288](https://github.com/NixOS/nixpkgs/blob/23bf3288d87fd6d46b0f2ef6e7050b770839f5d6/pkgs/by-name/no/noctalia/package.nix).
The release archive is source only. Both this package and its Mesa must be
present in a binary cache. No unpinned or older Qt/Quickshell fallback.
RSHELL is separately built from its exact production candidate source.

A push on an explicitly named `research/noctalia-three-arm/*` test branch runs one
hosted smoke only. Inspect the actual screenshot and Noctalia renderer logs
before reporting results. A failed preflight is not a memory measurement.
The workflow runs three pairs per Noctalia profile in alternating order.
Each memory point is the median of three process-tree samples 200 ms apart. Interpret startup latency as a sampled bound; it uses wide image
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

## Three-arm measurement

`research/noctalia-three-arm/*` schedules three fresh trials per role per
profile, with each role occupying each position exactly once per three
blocks. RSHELL base and candidate are independently built from immutable
commits. The full-default private profile remains separate.

JSONL records measured tree memory, idle CPU over a quiet 3-second interval,
test PID identity in raw smaps_rollup samples, and rendered evidence. Times
bound the first matching compositor capture, not GPU scan-out or keyboard
readiness. Do not rank IPC ACK times: RSHELL and Noctalia implement distinct
protocols. Default-private Noctalia may paint wallpaper before its bar; no
cold bar time is emitted for that arm. RSHELL uses Ubuntu Mesa while Noctalia
uses pinned Nix Mesa, and neither uses a physical GPU here.

## Desktop catalog isolation

Native Noctalia v5.8.0 [scans canonical system data directories even with
XDG_DATA_DIRS set](https://github.com/noctalia-dev/noctalia/blob/v5.8.0/src/system/desktop_entry.cpp#L512-L541).
In the initial three-way run it rendered system desktop entries the RSHELL
fixture did not include. Do not treat those competitor numbers as matched.

The follow-up masks only the two canonical `applications` directories with
empty read-only bind mounts inside a private GitHub runner mount namespace.
Applications run as the normal runner user; packages, fonts, icons, and the
host/global directories are unchanged. The script confirms mount isolation
and records and compares all 51 desktop-entry content hashes across trials.
The graphics mappings are additional diagnostic context, not adapter proof.
