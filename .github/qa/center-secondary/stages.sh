#!/usr/bin/env bash
# Exact canonical build; separately reviewed private hosted visual and controls fixtures.
set -euo pipefail
umask 077
export LC_ALL=C

stage=${1:?stage required}
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ "${GITHUB_EVENT_NAME:-}" == push && "${GITHUB_REF:-}" == refs/heads/ci-lab/center-secondary-exact-v2 ]]
repo="$(git rev-parse --show-toplevel)"
cd "$repo"
qa="$repo/.github/qa/center-secondary"
work="${RUNNER_TEMP:?}/center-secondary-exact"
raw="$work/raw"
public="$repo/.center-secondary-public"
pkg="$work/packaging"
src="$work/source"
target="$work/helpers"
h="$target/release/examples"
alias="$work/package/bin/start-menu"
product=91520a14060f38b7f9a3e3ae2a85d3d912ef9e0f
whole=5ff95927596319577106de7c829ac1d56ea344e2
app=101864d8d6990d184f472171c30308c2afac482d
packaged=b7bada60593c7944adb0e32c2b2e0daa982e9579
packaged_source=50d9cfadfa948c403a5c7713474810e9745afd97

exact_source() {
    test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
    git diff --exit-code HEAD^1 "$product" --
    test "$(git rev-parse "${product}^{tree}")" = "$whole"
    test "$(git rev-parse "$product:crates")" = "$app"
    test "$(git rev-parse "$product^1")" = "$packaged_source"
}
case "$stage" in
 prepare)
    test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
    test "$(git rev-parse HEAD^1^{tree})" = "$whole"
    test "$(git rev-parse HEAD^1:crates)" = "$app"
    test "$(git rev-parse HEAD^1^1)" = "$packaged"
    git diff --exit-code HEAD^1 HEAD -- crates flake.nix flake.lock Cargo.toml Cargo.lock rust-toolchain.toml \
      packaging/arch packaging/share packaging/check-installed
    mkdir "$work" "$raw" "$src" "$public"
    python3 -B scripts/test_ui_classic_center_secondary.py
    git worktree add --quiet --detach "$pkg" "$packaged"
    bash "$qa/restore-native-packaging-source.sh" "$pkg" "$packaged"
    test "$(git hash-object -t commit -w --stdin < "$qa/original-center.commit")" = "$product"
    exact_source
    git archive "$product" | tar -xf - -C "$src"
    test -f "$src/flake.nix" && test -f "$src/packaging/check-installed"
    rev="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["nodes"]["nixpkgs"]["locked"]["rev"])' "$src/flake.lock")"
    [[ "$rev" =~ ^[0-9a-f]{40}$ ]]
    printf 'CENTER_SWAY=github:NixOS/nixpkgs/%s\n' "$rev" >> "$GITHUB_ENV"
    printf 'original_product=%s\nwhole_tree=%s\ncrates_tree=%s\nqa_transport=%s\n' \
        "$product" "$whole" "$app" "$GITHUB_SHA" > "$raw/tree.txt"
    ;;
 build)
    exact_source
    (
      cargo build --jobs 2 --locked --release --example vpointer --example vkeyboard --example gridlines_tray \
        --manifest-path scripts/fixtures/classic-rust/Cargo.toml --target-dir "$target"
    ) > "$raw/helper-build.log" 2>&1 &
    pid_helper=$!
    (
      nix build --no-write-lock-file --out-link "$work/package" "path:$src#default"
    ) > "$raw/package-build.log" 2>&1 &
    pid_package=$!
    ime="$work/ime"
    mkdir "$ime"
    wayland-scanner client-header scripts/fixtures/input-method-unstable-v2.xml "$ime/input-method-v2.h"
    wayland-scanner private-code scripts/fixtures/input-method-unstable-v2.xml "$ime/input-method-v2.c"
    cc -Wall -Wextra -Werror -I"$ime" scripts/fixtures/classic-ime-peer.c "$ime/input-method-v2.c" \
      $(pkg-config --cflags --libs wayland-client) -o "$ime/ime-peer"
    yes=1
    wait "$pid_helper" || { echo "Locked fixture build failed."; yes=0; }
    wait "$pid_package" || { echo "Exact Nix default build failed."; yes=0; }
    test "$yes" = 1
    test -L "$alias"
    bash "$src/packaging/check-installed" "$alias" "$raw/static"
    sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1 > "$raw/elf.txt"
    ;;
 early|ime|tray|rollback)
    exact_source
    test -s "$raw/elf.txt"
    test "$(sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1)" = "$(cat "$raw/elf.txt")"
    tools=("$CENTER_SWAY#sway" "$CENTER_SWAY#grim")
    lab_runner=(nix shell --max-jobs 0 "${tools[@]}" --command)
    if [[ "$stage" != rollback ]]; then
      args=(--cli "$alias" --pointer "$h/vpointer" --keyboard "$h/vkeyboard" --stage "$stage" --out "$raw/$stage")
      if [[ "$stage" == ime ]]; then args+=(--ime-peer "$work/ime/ime-peer"); fi
      if [[ "$stage" == tray ]]; then args+=(--tray "$h/gridlines_tray"); fi
      tool=scripts/ui_classic_center_secondary.py
    else
      if ! nix build --no-write-lock-file --out-link "$work/gpui" "path:$src#gpui" > "$raw/gpui-build.log" 2>&1; then
        python3 -B "$qa/publish.py" "$stage" "$raw" "$public/$stage.json" "$GITHUB_SHA"
        echo "Exact GPUI fallback build failed." >&2
        exit 1
      fi
      gpui="$work/gpui/bin/start-menu"
      test -x "$gpui"
      sha256sum "$(readlink -f "$gpui")" | cut -d' ' -f1 > "$raw/gpui-elf.txt"
      args=(--cli "$alias" --keyboard "$h/vkeyboard" --out "$raw/$stage" --rollback-gpui "$gpui")
      tool=packaging/smoke-installed.py
      # As in the previous green rollback: the pinned UI shell supplies
      # the Lavapipe ICD and font configuration to lab_env. Keep the
      # packaged wrapper in charge of its own LD_LIBRARY_PATH.
      lab_runner=(nix develop --no-write-lock-file "path:$src#ui" --command env -u LD_LIBRARY_PATH)
    fi
    rc=0
    "${lab_runner[@]}" python3 -B "$repo/$tool" "${args[@]}" \
      > "$raw/$stage.log" 2>&1 || rc=$?
    python3 -B "$qa/publish.py" "$stage" "$raw" "$public/$stage.json" "$GITHUB_SHA"
    if [[ "$rc" != 0 ]]; then
      printf 'The %s lane reported an incomplete or failed proof; see sanitized artifact.\n' "$stage" >&2
      exit "$rc"
    fi
    ;;
 *)
    echo 'Unexpected stage.' >&2; exit 2 ;;
esac
