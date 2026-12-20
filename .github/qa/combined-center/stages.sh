#!/usr/bin/env bash
# Exact canonical build; separately reviewed private hosted visual and controls fixtures.
set -euo pipefail
umask 077
export LC_ALL=C

stage=${1:?stage required}
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ "${GITHUB_EVENT_NAME:-}" == push && "${GITHUB_REF:-}" == refs/heads/ci-lab/combined-center-smoke-v1 ]]
repo="$(git rev-parse --show-toplevel)"
cd "$repo"
qa="$repo/.github/qa/combined-center"
work="${RUNNER_TEMP:?}/combined-center-exact"
raw="$work/raw"
public="$repo/.center-smoke-public"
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
    git diff --exit-code HEAD^1 HEAD -- flake.nix flake.lock Cargo.lock rust-toolchain.toml packaging \
      crates/rshell-native-shm-spike crates/rshell-tray-core/src crates/start-menu/src
    mkdir "$work" "$raw" "$src" "$public"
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
      cargo build --jobs 2 --locked --release --example vpointer --example vkeyboard --example classic-center-mpris-peer \
        --manifest-path scripts/fixtures/classic-rust/Cargo.toml --target-dir "$target"
    ) > "$raw/helper-build.log" 2>&1 &
    pid_helper=$!
    (
      nix build --no-write-lock-file --out-link "$work/package" "path:$src#default"
    ) > "$raw/package-build.log" 2>&1 &
    pid_package=$!
    yes=1
    wait "$pid_helper" || { echo "Locked fixture build failed."; yes=0; }
    wait "$pid_package" || { echo "Exact Nix default build failed."; yes=0; }
    test "$yes" = 1
    test -L "$alias"
    bash "$src/packaging/check-installed" "$alias" "$raw/static"
    if env -i PATH="$PATH" timeout 4 "$h/classic-center-mpris-peer" > "$raw/unguarded-fixture.log" 2>&1; then
      echo "The MPRIS fixture accepted an unvalidated session." >&2
      exit 1
    fi
    grep -Fq 'not an opted-in hosted center lab' "$raw/unguarded-fixture.log"
    sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1 > "$raw/elf.txt"
    ;;
 gallery|controls)
    exact_source
    test -s "$raw/elf.txt"
    test "$(sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1)" = "$(cat "$raw/elf.txt")"
    common=(--cli "$alias" --pointer "$h/vpointer" --keyboard "$h/vkeyboard" --mpris-peer "$h/classic-center-mpris-peer")
    tools=("${CENTER_SWAY:?}#sway" "$CENTER_SWAY#grim" "$CENTER_SWAY#wayland-utils")
    if [[ "$stage" == gallery ]]; then
      for scale in 1.0 1.25; do
        if ! nix shell --max-jobs 0 "${tools[@]}" --command \
           python3 -B scripts/ui_classic_center_gallery.py --fast --scale "$scale" \
           "${common[@]}" --out "$raw/gallery-$scale" > "$raw/gallery-$scale.log" 2>&1; then
          printf 'Guarded %s gallery did not finish. Raw fixture output is not published.\n' "$scale" >&2
          exit 1
        fi
      done
    else
      if ! nix shell --max-jobs 0 "${tools[@]}" --command \
         python3 -B scripts/ui_classic_center_extras_smoke.py "${common[@]}" --out "$raw/controls" \
         > "$raw/controls.log" 2>&1; then
        printf 'Guarded controls/input did not finish. Raw fixture output is not published.\n' >&2
        exit 1
      fi
    fi
    python3 -B "$qa/publish.py" "$stage" "$raw" "$public/$stage" "$GITHUB_SHA"
    ;;
 *)
    echo 'Unexpected stage.' >&2; exit 2 ;;
esac
