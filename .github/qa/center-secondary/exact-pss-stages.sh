#!/usr/bin/env bash
# Independent exact-ELF PSS/maps control, not a repeated full release A/B.
set -euo pipefail
umask 077
export LC_ALL=C

stage=${1:?stage required}
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ "${GITHUB_EVENT_NAME:-}" == push && "${GITHUB_REF:-}" == refs/heads/ci-lab/center-exact-pss-held-v1 ]]
repo="$(git rev-parse --show-toplevel)"
cd "$repo"
qa="$repo/.github/qa/center-secondary"
work="${RUNNER_TEMP:?}/center-exact-pss-held"
raw="$work/raw"
public="$repo/.center-exact-pss-public"
pkg="$work/packaging"
src="$work/source"
product_checkout="$work/product-checkout"
target="$work/helpers"
h="$target/release/examples"
alias="$work/package/bin/start-menu"
product=91520a14060f38b7f9a3e3ae2a85d3d912ef9e0f
whole=5ff95927596319577106de7c829ac1d56ea344e2
app=101864d8d6990d184f472171c30308c2afac482d
packaged=b7bada60593c7944adb0e32c2b2e0daa982e9579
packaged_source=50d9cfadfa948c403a5c7713474810e9745afd97
elf=60f855d1eefb12722e1617cf9309ec20b4da01375177e34170b9c3a11394c540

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
    python3 -B "$qa/exact-center-pss-smoke.py" --self-test
    git worktree add --quiet --detach "$pkg" "$packaged"
    bash "$qa/restore-native-packaging-source.sh" "$pkg" "$packaged"
    test "$(git hash-object -t commit -w --stdin < "$qa/original-center.commit")" = "$product"
    exact_source
    git archive "$product" | tar -xf - -C "$src"
    git worktree add --quiet --detach "$product_checkout" "$product"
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
        --manifest-path "$src/scripts/fixtures/classic-rust/Cargo.toml" --target-dir "$target"
    ) > "$raw/helper-build.log" 2>&1 &
    pid_helper=$!
    (
      nix build --no-write-lock-file --out-link "$work/package" "path:$src#default"
    ) > "$raw/package-build.log" 2>&1 &
    pid_package=$!
    yes=1
    wait "$pid_helper" || { echo "Locked fixtures failed."; yes=0; }
    wait "$pid_package" || { echo "Exact Nix default build failed."; yes=0; }
    test "$yes" = 1
    test -L "$alias"
    bash "$src/packaging/check-installed" "$alias" "$raw/static"
    sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1 > "$raw/elf.txt"
    ;;
 pss)
    exact_source
    test "$(git -C "$product_checkout" rev-parse HEAD)" = "$product"
    test "$(git -C "$product_checkout" rev-parse HEAD^{tree})" = "$whole"
    stamp="$(cat "$raw/elf.txt")"
    test "$stamp" = "$elf"
    test "$(sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1)" = "$stamp"
    rc=0
    nix shell --max-jobs 0 "${CENTER_SWAY:?}#sway" "$CENTER_SWAY#grim" --command \
       python3 -B "$qa/exact-center-pss-smoke.py" --repo "$product_checkout" --qa "$repo" \
       --cli "$alias" --pointer "$h/vpointer" --keyboard "$h/vkeyboard" --tray "$h/gridlines_tray" \
       --out "$raw/$stage" --pairs 2 --expected-elf "$elf" > "$raw/$stage.log" 2>&1 || rc=$?
    python3 -B "$qa/publish-exact-pss.py" "$raw" "$public/$stage.json" "$GITHUB_SHA"
    if [[ "$rc" != 0 ]]; then
        echo 'The PSS comparison failed or is incomplete; see per-pair diagnostic evidence.' >&2
        exit "$rc"
    fi
    ;;
 *) echo 'Unexpected stage.' >&2; exit 2 ;;
esac
