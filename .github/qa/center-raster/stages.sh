#!/usr/bin/env bash
# Archived stock and the single reviewed Center patch, never the active desktop.
set -euo pipefail
umask 077
export LC_ALL=C PYTHONDONTWRITEBYTECODE=1
stage=${1:?stage required}
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ "${GITHUB_EVENT_NAME:-}" == push && "${GITHUB_REF:-}" == refs/heads/ci-lab/center-scoped-raster-ab-v1 ]]
repo="$(git rev-parse --show-toplevel)"
cd "$repo"
test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
qa="$repo/.github/qa/center-raster"
work="${RUNNER_TEMP:?}/center-scoped-raster"
public="$work/public"
raw="$work/raw"
b=91520a14060f38b7f9a3e3ae2a85d3d912ef9e0f
base_tree=5ff95927596319577106de7c829ac1d56ea344e2
base_app=101864d8d6990d184f472171c30308c2afac482d
base_elf=60f855d1eefb12722e1617cf9309ec20b4da01375177e34170b9c3a11394c540
c=3635402e5ddd23e75135a42c6e7978ff95ab7c97
candidate_tree=d559a8e0a548edfe921375a21ca6f3ad66985a4a
candidate_app=7dfff61af3d46e0ac0aa87d4892dd8c97f654d03
base_transport=615372a5914c39d0ae02d48699f9a7ccc07e97b8
package_transport=b7bada60593c7944adb0e32c2b2e0daa982e9579
package=50d9cfadfa948c403a5c7713474810e9745afd97
allow=crates/rshell-native-shm-spike/classic_wayland.rs
src_b="$work/source-stock"
src_c="$work/source-candidate"
wc_b="$work/git-stock"
wc_c="$work/git-candidate"
alias_b="$work/stock/bin/start-menu"
alias_c="$work/candidate/bin/start-menu"
h="$work/fixture-target/release/examples"

exact() {
    test "$(git -C "$wc_b" rev-parse HEAD)" = "$b"
    test "$(git -C "$wc_c" rev-parse HEAD)" = "$c"
    test "$(git rev-parse "$b^{tree}")" = "$base_tree"
    test "$(git rev-parse "$c^{tree}")" = "$candidate_tree"
    test "$(git rev-parse "$b:crates")" = "$base_app"
    test "$(git rev-parse "$c:crates")" = "$candidate_app"
    test "$(git rev-parse "$c^1")" = "$b"
    test "$(git diff --name-only "$b" "$c" --)" = "$allow"
    for checkout in "$wc_b" "$wc_c"; do
        test -z "$(git -C "$checkout" status --porcelain --untracked-files=all)"
    done
}
built() {
    exact
    test -L "$alias_b" && test -L "$alias_c"
    test "$(sha256sum "$(readlink -f "$alias_b")" | cut -d' ' -f1)" = "$base_elf"
    test "$(sha256sum "$(readlink -f "$alias_c")" | cut -d' ' -f1)" = "$(cat "$raw/candidate.elf")"
    test "$(cat "$raw/candidate.elf")" != "$base_elf"
}
need_sway() {
    [[ "${CENTER_SWAY:-}" =~ ^github:NixOS/nixpkgs/[a-f0-9]{40}$ ]]
}
case "$stage" in
 prepare)
    test "$(git rev-parse HEAD^1)" = "$base_transport"
    test "$(git rev-parse HEAD^1^1)" = "$package_transport"
    test "$(git rev-parse "$base_transport^{tree}")" = "$base_tree"
    git diff --exit-code HEAD^1 HEAD -- crates flake.nix flake.lock Cargo.toml Cargo.lock rust-toolchain.toml packaging
    mkdir "$work" "$raw" "$public" "$src_b" "$src_c" "$public/visual" "$public/memory" "$public/arch"
    git worktree add --quiet --detach "$work/packaging-parent" "$package_transport"
    bash "$qa/restore-native-packaging-source.sh" "$work/packaging-parent" "$package_transport"
    test "$(git hash-object -t commit -w --stdin < "$qa/original-center.commit")" = "$b"
    test "$(git rev-parse "$b^1")" = "$package"
    GIT_INDEX_FILE="$work/candidate.index" git read-tree "$b"
    GIT_INDEX_FILE="$work/candidate.index" git apply --cached --whitespace=error-all "$qa/candidate.patch"
    test "$(GIT_INDEX_FILE="$work/candidate.index" git write-tree)" = "$candidate_tree"
    test "$(git hash-object -t commit -w --stdin < "$qa/candidate.commit")" = "$c"
    git worktree add --quiet --detach "$wc_b" "$b"
    git worktree add --quiet --detach "$wc_c" "$c"
    exact
    git archive "$b" | tar -xf - -C "$src_b"
    git archive "$c" | tar -xf - -C "$src_c"
    rev="$(python3 -B -c 'import json,sys; print(json.load(open(sys.argv[1]))["nodes"]["nixpkgs"]["locked"]["rev"])' "$src_b/flake.lock")"
    [[ "$rev" =~ ^[0-9a-f]{40}$ ]]
    printf 'CENTER_SWAY=github:NixOS/nixpkgs/%s\n' "$rev" >> "$GITHUB_ENV"
    printf 'stock=%s\nstock_tree=%s\ncandidate=%s\ncandidate_tree=%s\ncandidate_app=%s\nqa=%s\n' \
        "$b" "$base_tree" "$c" "$candidate_tree" "$candidate_app" "$GITHUB_SHA" > "$public/identity.txt"
    python3 -B "$qa/exact-center-pss-smoke.py" --self-test
    PYTHONPATH="$repo/scripts" python3 -B "$qa/center-rasterpages-pss-ab.py" --self-test
    PYTHONPATH="$repo/scripts" python3 -B "$qa/rasterpages_ab.py" --help >/dev/null
    ;;
 build)
    exact
    mkdir "$work/fixture-src"
    cp -a "$src_b/." "$work/fixture-src/"
    fixture="$work/fixture-src/scripts/fixtures/classic-rust"
    cp "$qa/classic-center-mpris-peer.rs" "$fixture/"
    cat >> "$fixture/Cargo.toml" <<'PEER'

[[example]]
name = "classic-center-mpris-peer"
path = "classic-center-mpris-peer.rs"
PEER
    (
      cargo build --jobs 2 --locked --release --example vpointer --example vkeyboard \
        --example gridlines_tray --example classic-center-mpris-peer \
        --manifest-path "$fixture/Cargo.toml" --target-dir "$work/fixture-target"
    ) > "$raw/fixture.log" 2>&1 &
    pid_fixture=$!
    (
      nix build --cores 2 --max-jobs 2 --no-write-lock-file --out-link "$work/stock" "path:$src_b#default"
    ) > "$raw/stock-build.log" 2>&1 &
    pid_stock=$!
    (
      nix build --cores 2 --max-jobs 2 --no-write-lock-file --out-link "$work/candidate" "path:$src_c#default"
    ) > "$raw/candidate-build.log" 2>&1 &
    pid_candidate=$!
    ok=1
    wait "$pid_fixture" || { echo "Locked Wayland/MPRIS fixtures failed."; ok=0; }
    wait "$pid_stock" || { echo "Exact stock Nix package failed."; ok=0; }
    wait "$pid_candidate" || { echo "Exact candidate Nix package failed."; ok=0; }
    test "$ok" = 1
    bash "$src_b/packaging/check-installed" "$alias_b" "$raw/check-stock"
    bash "$src_c/packaging/check-installed" "$alias_c" "$raw/check-candidate"
    sha256sum "$(readlink -f "$alias_c")" | cut -d' ' -f1 > "$raw/candidate.elf"
    built
    printf 'stock_elf=%s\ncandidate_elf=%s\n' "$base_elf" "$(cat "$raw/candidate.elf")" >> "$public/identity.txt"
    ;;
 visual)
    built
    need_sway
    rc=0
    PYTHONPATH="$repo/scripts" nix shell --max-jobs 0 "$CENTER_SWAY#sway" "$CENTER_SWAY#grim" --command \
      python3 -B "$qa/rasterpages_ab.py" --stock "$alias_b" --candidate "$alias_c" \
      --pointer "$h/vpointer" --keyboard "$h/vkeyboard" --mpris-peer "$h/classic-center-mpris-peer" \
      --out "$raw/rgb" > "$raw/visual.log" 2>&1 || rc=$?
    cp "$public/identity.txt" "$public/visual/identity.txt"
    if [[ -f "$raw/rgb/result.json" ]]; then
        cp "$raw/rgb/result.json" "$public/visual/result.json"
    fi
    if [[ "$rc" != 0 ]]; then
        echo 'RGB/keyboard/lifecycle proof failed or incomplete; see typed result when available.' >&2
        exit "$rc"
    fi
    ;;
 pss)
    built
    need_sway
    rc=0
    nix shell --max-jobs 0 "$CENTER_SWAY#sway" "$CENTER_SWAY#grim" --command \
      python3 -B "$qa/center-rasterpages-pss-ab.py" --base-repo "$wc_b" --base-cli "$alias_b" \
      --candidate-repo "$wc_c" --candidate-cli "$alias_c" --candidate-sha "$c" \
      --candidate-tree "$candidate_tree" --candidate-app "$candidate_app" \
      --candidate-elf "$(cat "$raw/candidate.elf")" --candidate-change "$allow" \
      --qa "$repo" --harness-dir "$qa" --pointer "$h/vpointer" --keyboard "$h/vkeyboard" \
      --tray "$h/gridlines_tray" --out "$raw/pss" > "$raw/pss.log" 2>&1 || rc=$?
    cp "$public/identity.txt" "$public/memory/identity.txt"
    if [[ -f "$raw/pss/result.json" ]]; then
        cp "$raw/pss/result.json" "$public/memory/result.json"
    fi
    python3 -B - "$public/memory/environment.json" <<'PY'
import json,platform,re,sys
from pathlib import Path
src=Path("/proc/cpuinfo").read_text()
model=re.search(r"^model name\s*:\s*([A-Za-z0-9 ()+_.@/-]{1,120})$",src,re.M)
Path(sys.argv[1]).write_text(json.dumps({"cpu":model[1] if model else "unknown",
    "kernel":platform.release(),"compositor_source":"pinned Nix Sway","renderer":"Pixman"})+"\n")
PY
    if [[ "$rc" != 0 ]]; then
        echo 'Center PSS fix not proved across both crossover blocks; see per-arm evidence.' >&2
        exit "$rc"
    fi
    ;;
 arch)
    exact
    image='docker.io/library/archlinux@sha256:77c25013573c376b92eb96021aa0e2920d7430c0cb81c44dcfe98838d4b05b4a'
    out="$raw/arch-kit"
    mkdir "$out"
    # Archive only tracked, reviewable source for the different UID in the
    # disposable image. Do not mount the owner's private Git worktree.
    arch_source="$raw/arch-mounted-source"
    install -d -m 755 "$arch_source"
    (umask 022; git archive "$c" | tar -xf - -C "$arch_source")
    (
       cd "$wc_c"
       TZ=UTC LC_ALL=C packaging/arch/make-release-source 0.1.0 "$c" "$out"
    )
    (cd "$out"; sha256sum --strict -c SHA256SUMS)
    cp "$out/SOURCE" "$public/arch/source.txt"
    docker pull "$image" > "$raw/arch-pull.log" 2>&1
    rc=0
    docker run --rm --env GITHUB_ACTIONS --env RUNNER_ENVIRONMENT \
        -v "$arch_source:/candidate:ro" -v "$out:/release:rw" -v "$qa/arch:/helpers:ro" \
        "$image" bash /helpers/arch-run > "$raw/arch-test.log" 2>&1 || rc=$?
    for path in ARCH-SHA256SUMS arch/sway-version.txt arch/wayland/result.json \
      arch/packaged-first-input/{cold-show,no-bar,reload}/result.json; do
        if [[ -f "$out/$path" ]]; then
            install -D -m 600 "$out/$path" "$public/arch/$path"
        fi
    done
    if [[ "$rc" != 0 ]]; then
        echo 'Candidate Arch package/keyboard smoke did not pass.' >&2
        grep -E '^error:|^==> ERROR|^AssertionError:|^RuntimeError:|^SubprocessError:|^use the real' \
            "$raw/arch-test.log" | tail -n 8 || true
        exit "$rc"
    fi
    ;;
 *) echo 'Unexpected Center raster CI stage.' >&2; exit 2 ;;
esac
