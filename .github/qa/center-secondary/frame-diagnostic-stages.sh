#!/usr/bin/env bash
# Isolated diagnostic ELF; never report it as the exact product acceptance gate.
set -euo pipefail
umask 077
export LC_ALL=C

stage=${1:?stage required}
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ "${GITHUB_EVENT_NAME:-}" == push && "${GITHUB_REF:-}" == refs/heads/ci-lab/center-frame-diagnostic-v2 ]]
repo="$(git rev-parse --show-toplevel)"
cd "$repo"
qa="$repo/.github/qa/center-secondary"
fixture="$repo/scripts/fixtures/classic-early-route"
work="${RUNNER_TEMP:?}/center-frame-diagnostic-v2"
raw="$work/raw"
public="$repo/.center-frame-diagnostic-public"
pkg="$work/packaging"
src="$work/source"
diag="$work/diagnostic-source"
target="$work/helpers"
h="$target/release/examples"
alias="$work/package/bin/start-menu"
product=91520a14060f38b7f9a3e3ae2a85d3d912ef9e0f
whole=5ff95927596319577106de7c829ac1d56ea344e2
app=101864d8d6990d184f472171c30308c2afac482d
packaged=b7bada60593c7944adb0e32c2b2e0daa982e9579
packaged_source=50d9cfadfa948c403a5c7713474810e9745afd97
exact_elf=60f855d1eefb12722e1617cf9309ec20b4da01375177e34170b9c3a11394c540
overlay_sha=c56987979d662a187f7ea2d54bbac912837353380f0681a5b4d5f22b6e14d314
diagnostic_rs=470bb4c87f536bb8e5e69d140534c728f3d3525153fe50ad2abdbb133b5876e9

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
    mkdir "$work" "$raw" "$src" "$diag" "$public"
    python3 -B scripts/test_ui_classic_frame_diagnostic.py
    git worktree add --quiet --detach "$pkg" "$packaged"
    bash "$qa/restore-native-packaging-source.sh" "$pkg" "$packaged"
    test "$(git hash-object -t commit -w --stdin < "$qa/original-center.commit")" = "$product"
    exact_source
    git archive "$product" | tar -xf - -C "$src"
    test -f "$src/flake.nix" && test -f "$src/packaging/check-installed"
    cp -a "$src/." "$diag/"
    printf '%s  %s\n' "$overlay_sha" "$qa/frame-diagnostic-overlay.py" | sha256sum -c
    python3 -B "$qa/frame-diagnostic-overlay.py" "$diag" --check
    python3 -B "$qa/frame-diagnostic-overlay.py" "$diag"
    printf '%s  %s\n' "$diagnostic_rs" "$diag/crates/rshell-native-shm-spike/classic_wayland.rs" | sha256sum -c
    diff -qr "$src" "$diag" > "$raw/overlay-files.log" || test "$?" -eq 1
    test "$(wc -l < "$raw/overlay-files.log")" = 1
    grep -F 'classic_wayland.rs differ' "$raw/overlay-files.log" >/dev/null
    printf '%s\n' "$overlay_sha" > "$raw/diagnostic-overlay.txt"
    rev="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["nodes"]["nixpkgs"]["locked"]["rev"])' "$src/flake.lock")"
    [[ "$rev" =~ ^[0-9a-f]{40}$ ]]
    printf 'CENTER_SWAY=github:NixOS/nixpkgs/%s\n' "$rev" >> "$GITHUB_ENV"
    printf 'original_product=%s\nwhole_tree=%s\ncrates_tree=%s\nqa_transport=%s\n' \
        "$product" "$whole" "$app" "$GITHUB_SHA" > "$raw/tree.txt"
    ;;
 build)
    exact_source
    (
      cargo build --jobs 2 --locked --release --example vpointer --example vkeyboard \
        --manifest-path "$src/scripts/fixtures/classic-rust/Cargo.toml" --target-dir "$target"
    ) > "$raw/helper-build.log" 2>&1 &
    pid_helper=$!
    (
      nix build --no-write-lock-file --out-link "$work/package" "path:$diag#default"
    ) > "$raw/package-build.log" 2>&1 &
    pid_package=$!
    cc -std=gnu11 -Wall -Wextra -Werror -O2 -fPIC -shared \
       "$fixture/server-route.c" -ldl -o "$work/route-probe.so"
    cc -std=c11 -O2 -Wall -Wextra -Werror "$fixture/paired-keyboard.c" \
       -Wl,-l:libwayland-client.so.0 -Wl,-l:libxkbcommon.so.0 -o "$work/paired-keyboard"
    cc -std=gnu11 -Wall -Wextra -Werror -O2 -DRSHELL_ROUTE_PILOT \
       "$fixture/protocol-pilot.c" "$fixture/server-route.c" \
       -Wl,-l:libwayland-server.so.0 -ldl -o "$work/route-protocol-pilot"
    "$work/route-protocol-pilot" > "$raw/pilot.stdout" 2> "$raw/pilot.log"
    python3 -B scripts/test_ui_classic_scheduled_early.py --pilot-log "$raw/pilot.log"
    cc -std=gnu11 -Wall -Wextra -Werror -O2 -DRSHELL_ROUTE_PILOT \
       "$fixture/frame-protocol-pilot.c" "$fixture/server-route.c" \
       -Wl,-l:libwayland-server.so.0 -ldl -o "$work/frame-protocol-pilot"
    "$work/frame-protocol-pilot" > "$raw/frame-pilot.stdout" 2> "$raw/frame-pilot.log"
    python3 -B scripts/test_ui_classic_frame_diagnostic.py --pilot-log "$raw/frame-pilot.log"
    yes=1
    wait "$pid_helper" || { echo "Locked fixtures failed."; yes=0; }
    wait "$pid_package" || { echo "Instrumented Nix diagnostic build failed."; yes=0; }
    test "$yes" = 1
    test -L "$alias"
    bash "$src/packaging/check-installed" "$alias" "$raw/static"
    sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1 > "$raw/diagnostic-elf.txt"
    ;;
 diagnostic)
    exact_source
    stamp="$(cat "$raw/diagnostic-elf.txt")"
    test "$stamp" != "$exact_elf"
    test "$(sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1)" = "$stamp"
    rc=0
    nix shell --max-jobs 0 "${CENTER_SWAY:?}#sway" "$CENTER_SWAY#grim" --command \
       python3 -B "$repo/scripts/ui_classic_frame_diagnostic.py" \
       --cli "$alias" --pointer "$h/vpointer" --keyboard "$h/vkeyboard" \
       --pair "$work/paired-keyboard" --route-probe "$work/route-probe.so" --out "$raw/$stage" \
       > "$raw/$stage.log" 2>&1 || rc=$?
    python3 -B "$qa/publish-frame-diagnostic.py" "$raw" "$public/$stage.json" "$GITHUB_SHA"
    if [[ "$rc" != 0 ]]; then
        echo 'Insufficient joined instrumented frames. See the diagnostic artifact; this is not the exact gate.' >&2
        exit "$rc"
    fi
    ;;
 *) echo 'Unexpected stage.' >&2; exit 2 ;;
esac
