#!/usr/bin/env bash
# Isolated diagnostic ELF; never report it as the exact product acceptance gate.
set -euo pipefail
umask 077
export LC_ALL=C

stage=${1:?stage required}
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ "${GITHUB_EVENT_NAME:-}" == push && "${GITHUB_REF:-}" == refs/heads/ci-lab/main-early-input-observer-v1 ]]
repo="$(git rev-parse --show-toplevel)"
cd "$repo"
qa="$repo/.github/qa/center-secondary"
fixture="$repo/scripts/fixtures/classic-early-route"
work="${RUNNER_TEMP:?}/main-early-input-observer-v1"
raw="$work/raw"
public="$repo/.main-early-input-public"
pkg="$work/packaging"
src="$work/source"
diag="$work/diagnostic-source"
target="$work/helpers"
h="$target/release/examples"
alias="$work/package/bin/start-menu"
product=53ba1b5e78afc0a00401abe5947c3a2427e18c0b
whole=d559a8e0a548edfe921375a21ca6f3ad66985a4a
app=7dfff61af3d46e0ac0aa87d4892dd8c97f654d03
exact_elf=31260ebc779911b1e441ade25b16d065256c1930289fcd72d9cf29726dc70872
overlay_sha=c56987979d662a187f7ea2d54bbac912837353380f0681a5b4d5f22b6e14d314
diagnostic_rs=a5990460857ad8aeac34127c82878b0d95bcf89b5ccb7a7d6dfe3dec7927357a

exact_source() {
    test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
    test "$(git rev-parse HEAD^1)" = "$product"
    test "$(git rev-parse "${product}^{tree}")" = "$whole"
    test "$(git rev-parse "$product:crates")" = "$app"
}
case "$stage" in
 prepare)
    test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
    test "$(git rev-parse HEAD^1^{tree})" = "$whole"
    test "$(git rev-parse HEAD^1:crates)" = "$app"
    git diff --exit-code HEAD^1 HEAD -- crates flake.nix flake.lock Cargo.toml Cargo.lock rust-toolchain.toml \
        packaging/arch packaging/share packaging/check-installed
    mkdir "$work" "$raw" "$src" "$diag" "$public"
    python3 -B scripts/test_ui_classic_frame_diagnostic.py
    exact_source
    git archive "$product" | tar -xf - -C "$src"
    test -f "$src/flake.nix" && test -f "$src/packaging/check-installed"
    cp -a "$src/." "$diag/"
    printf '%s  %s\n' "$overlay_sha" "$qa/frame-diagnostic-overlay.py" | sha256sum -c
    python3 -B "$qa/pending_overlay.py" "$diag" "$qa/frame-diagnostic-overlay.py" --check
    python3 -B "$qa/pending_overlay.py" "$diag" "$qa/frame-diagnostic-overlay.py"
    printf '%s  %s\n' "$diagnostic_rs" "$diag/crates/rshell-native-shm-spike/classic_wayland.rs" | sha256sum -c
    diff -qr "$src" "$diag" > "$raw/overlay-files.log" || test "$?" -eq 1
    test "$(wc -l < "$raw/overlay-files.log")" = 1
    grep -F 'classic_wayland.rs differ' "$raw/overlay-files.log" >/dev/null
    sha256sum "$qa/pending_overlay.py" | cut -d' ' -f1 > "$raw/diagnostic-overlay.txt"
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
      nix build --cores 2 --max-jobs 2 --no-write-lock-file --out-link "$work/package-exact" "path:$src#default"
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
    python3 -B "$qa/pending_check.py" --self-test
    python3 -B "$qa/exact_wire.py" "$fixture/server-route.c" "$work/exact_wire.c"
    cc -std=c11 -O2 -Wall -Wextra -Werror -fPIC -shared -I "$fixture" "$work/exact_wire.c" -ldl -o "$work/exact-wire.so"
    cc -std=c11 -O2 -Wall -Wextra -Werror -I "$work" -I "$fixture" "$fixture/wire-pilot.c" -ldl -o "$work/wire-pilot"
    "$work/wire-pilot" 2>"$raw/wire-pilot.log"
    test "$(grep -c '^qa-wire-t stamp=1 pid=7 id=1 ' "$raw/wire-pilot.log")" = 1
    yes=1
    wait "$pid_helper" || { echo "Locked fixtures failed."; yes=0; }
    wait "$pid_package" || { echo "Packaged exact Nix build failed."; yes=0; }
    test "$yes" = 1
    alias="$work/package-exact/bin/start-menu"
    test -L "$alias"
    bash "$src/packaging/check-installed" "$alias" "$raw/static-exact"
    sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1 > "$raw/elf.txt"
    ;;
 scheduled)
    exact_source
    alias="$work/package-exact/bin/start-menu"
    stamp="$(cat "$raw/elf.txt")"
    test "$(sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1)" = "$stamp"
    rc=0
    if [[ "$stamp" != "$exact_elf" ]]; then
        rc=1
    else
        nix shell --max-jobs 0 "${CENTER_SWAY:?}#sway" "$CENTER_SWAY#grim" --command \
           python3 -B "$repo/scripts/ui_classic_scheduled_early.py" \
           --cli "$alias" --pointer "$h/vpointer" --keyboard "$h/vkeyboard" \
           --pair "$work/paired-keyboard" --route-probe "$work/exact-wire.so" --out "$raw/$stage" \
           > "$raw/$stage.log" 2>&1 || rc=$?
    fi
    test "$(sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1)" = "$stamp"
    python3 -B "$qa/publish-scheduled.py" "$raw" "$public/$stage.json" "$GITHUB_SHA"
    exit "$rc"
    ;;
 diagnostic)
    exact_source
    nix build --cores 2 --max-jobs 2 --no-write-lock-file --out-link "$work/package" "path:$diag#default" \
      > "$raw/build-diagnostic.log" 2>&1 || { echo 'Diagnostic package build failed' >&2; exit 1; }
    test -L "$alias"
    bash "$src/packaging/check-installed" "$alias" "$raw/static-diagnostic"
    stamp="$(sha256sum "$(readlink -f "$alias")" | cut -d' ' -f1)"
    printf '%s\n' "$stamp" > "$raw/diagnostic-elf.txt"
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
