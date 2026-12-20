#!/usr/bin/env bash
# Stage only for GitHub-hosted CI; never emulate hosted flags on the desktop.
set -euo pipefail
umask 077
export PYTHONDONTWRITEBYTECODE=1
[[ $EUID -ne 0 && ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted ]]
repo="$(git rev-parse --show-toplevel)"
qa="$(realpath "$(dirname "$0")")"
work="${RUNNER_TEMP:?}/rshell-hypr-blur-lab"
stage="${1:?pass preflight or compare}"
[[ "$stage" == preflight || "$stage" == compare ]]
mkdir -p "$work/private" "$work/public/$stage"
pin=f13cc2263db2091fb4650f8029eb334455cbde33
pkgs="github:NixOS/nixpkgs/$pin"
fixture="$work/private/fixture"
if [[ ! -x "$work/private/target/release/examples/blur-control" ]]; then
mkdir -p "$fixture/scripts/fixtures" "$fixture/crates/start-menu"
cp -R "$repo/scripts/fixtures/classic-rust" "$fixture/scripts/fixtures/"
cp -R "$repo/crates/start-menu/examples" "$fixture/crates/start-menu/"
manifest="$fixture/scripts/fixtures/classic-rust/Cargo.toml"
cp "$qa/blur-control.rs" "$(dirname "$manifest")/"
cat >>"$manifest" <<'MANIFEST'

[[example]]
name = "blur-control"
path = "blur-control.rs"
MANIFEST
cargo build --locked --release --jobs 2 --manifest-path "$manifest" \
  --target-dir "$work/private/target" --example vpointer --example vkeyboard --example blur-control
fi
helper="$work/private/target/release/examples"
args=()
if [[ "$stage" == compare ]]; then
  args+=(--stock "${RSHELL_HYPR_STOCK:?}" --candidate "${RSHELL_HYPR_CANDIDATE:?}")
  args+=(--gpui "${RSHELL_HYPR_GPUI:?}")
fi
rc=0
PYTHONPATH="$repo/scripts" nix shell --max-jobs 0 \
 "$pkgs#hyprland" "$pkgs#sway" "$pkgs#swaybg" "$pkgs#grim" "$pkgs#wayland-utils" --command \
 python3 -B "$qa/probe.py" --pointer "$helper/vpointer" --keyboard "$helper/vkeyboard" \
 --control "$helper/blur-control" --out "$work/private/$stage" --scales 1 1.25 "${args[@]}" \
 > "$work/private/$stage.log" 2>&1 || rc=$?
for scale in 1.0 1.25; do
 src="$work/private/$stage/$scale"
 mkdir "$work/public/$stage/$scale"
 for name in result.json preflight.json startup.json base.png off.png on.png launcher-stock-off.png launcher-stock-on.png launcher-candidate-off.png launcher-candidate-on.png launcher-gpui-off.png launcher-gpui-on.png; do
   if [[ -f "$src/$name" ]]; then cp "$src/$name" "$work/public/$stage/$scale/$name"; fi
 done
done
if [[ "$rc" != 0 ]]; then echo "Nested Hyprland blur calibration is incomplete; read safe result.json if present." >&2; fi
exit "$rc"
