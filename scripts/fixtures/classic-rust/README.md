# Standalone Classic lab clients

This workspace builds the existing Rust test examples, not RSHELL:
`vpointer`, `vkeyboard`, `gridlines_tray` (which includes the existing tray-core
fixture) and `live-preview-target`. The source files and their private-session
guards are unchanged. The separate lockfile pins the fixture dependency closure
without adding anything to the application's Cargo or Nix inputs.

Use this only for native feature/gallery/Center jobs on a GitHub-hosted private
Wayland lab. Keep official GPUI/native A/B on its existing exact control and
shared-fixture path. A fast feature job is not an A/B or a substitute for the
packaged native guard, real Wayland presentation, or required tests.

## Hosted feature-only job recipe

On the exact candidate checkout with the repo's Rust toolchain, install
`libxkbcommon-dev`, `libwayland-dev`, `libwayland-bin`, `pkg-config`,
`dbus-daemon`, and the ordinary lab fonts. Install Nix as in the paired
workflow. On a warmed Rust cache the helper compile can be offline; to prefill a
fresh cache use `cargo fetch --locked --manifest-path
scripts/fixtures/classic-rust/Cargo.toml --target <rust-host-triple>`.
Cache this lockfile's Cargo registry and dedicated target independently of GPUI.

```bash
set -euo pipefail
manifest=scripts/fixtures/classic-rust/Cargo.toml
tool_target="$RUNNER_TEMP/classic-standalone"
helpers="$tool_target/release/examples"
work="$RUNNER_TEMP/classic-feature-only"
mkdir -p "$work"

cargo build --locked --release --examples --manifest-path "$manifest" --target-dir "$tool_target"
sha256sum \
  "$manifest" "${manifest%/*}/Cargo.lock" \
  crates/start-menu/examples/{vpointer,vkeyboard,gridlines_tray,live-preview-target}.rs \
  crates/rshell-tray-core/examples/gridlines_tray.rs \
  "$helpers"/{vpointer,vkeyboard,gridlines_tray,live-preview-target} > "$work/fixtures.sha256"

# Retain the existing exact Nix app build, package/closure and guard gates.
native="$(nix build --no-write-lock-file --no-link --print-out-paths .#default)/bin/start-menu"
test -x "$native"
python3 - "$native" > "$work/arms.json" <<'PY'
import json
import sys
exe = sys.argv[1]
print(json.dumps({"native": {
    "launch": [exe, "daemon", "--classic-lab"],
    "toggle": [exe, "toggle", "--classic-lab"],
    "quit": [exe, "quit", "--classic-lab"],
    "expected_edge_dwell_ms": 0,
}}))
PY

xml=scripts/fixtures/input-method-unstable-v2.xml
wayland-scanner client-header "$xml" "$work/input-method-v2.h"
wayland-scanner private-code "$xml" "$work/input-method-v2.c"
cc -Wall -Wextra -Werror -I"$work" scripts/fixtures/classic-ime-peer.c \
  "$work/input-method-v2.c" $(pkg-config --cflags --libs wayland-client) -o "$work/ime-peer"
rev="$(python3 -c 'import json; print(json.load(open("flake.lock"))["nodes"]["nixpkgs"]["locked"]["rev"])')"
pkgs="github:NixOS/nixpkgs/$rev"
nix shell --max-jobs 0 "$pkgs#sway" "$pkgs#grim" "$pkgs#wayland-utils" --command \
  python3 -B scripts/ui_classic_feature_parity.py --config "$work/arms.json" \
    --pointer "$helpers/vpointer" --keyboard "$helpers/vkeyboard" --tray "$helpers/gridlines_tray" \
    --ime-peer "$work/ime-peer" --preview-target "$helpers/live-preview-target" \
    --out "$work/proof" --cases ime notifications tray preview preview-static
```

For the Center branch, its hosted test or gallery can use the same
`--pointer "$helpers/vpointer" --keyboard "$helpers/vkeyboard"` with the exact
packaged Center CLI. On branches with the private MPRIS fixture, build it
independently using `cargo build --locked --release --example
classic-center-mpris-peer -p rshell-tray-core` (no GPUI compile), and pass it to
the hosted Center extras smoke. Preserve the existing private Sway/D-Bus
checks and artifact results. Do not have this lane consume or replace the
normal paired GPUI fixtures.
