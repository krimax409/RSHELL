# Debian 13 amd64 proof (not a release)
Run the dedicated workflow on a packaging/debian-ci-* branch. It checks out
the exact application SHA and crates tree separately from this recipe, builds
with locked Rust 1.100.0 on Debian (not the Arch ELF), derives package
dependencies from symbol metadata, and tests a fresh Debian container.
The artifact is provisional unless result.txt, SHA256SUMS and reproducibility.txt exist.
The OCI amd64 manifests were resolved from Docker's official registry; local
cloud lacks Docker and the dated signed Debian snapshot timed out on a
read-only probe. A reachable, verified signed snapshot and two identical
builds would confirm end-to-end reproducibility; no rolling-mirror fallback.
The package does not start a daemon, modify configs, or ship GPUI.
Private Sway validates installed CLI and IPC only, not Hyprland 0.55/0.57,
fractional scale, IME or live previews. Do not bypass live-session guards.
The package installs the same upstream Geist v1.9.0 OFL text already checked
in the Nix/Arch packaging proof. Its pinned checksum is verified before use
and no embedded font bytes change. Maintainer confirmation of
application license/required notices is still a public-release gate.
