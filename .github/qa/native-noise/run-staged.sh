#!/usr/bin/env bash
# Genuine hosted lab. Wide release job and product sources remain untouched.
set -euo pipefail
stage=${1:?prepare, build, registration, preview, tray, or warm}
out=${OUT:?}
patchdir="$PWD/.github/qa/native-noise"
scratch="$RUNNER_TEMP/native-noise-copies"
mkdir -p "$out"
sha() { sha256sum -- "$1" | cut -d' ' -f1; }
check() { test "$1" = "$2"; }
product_commit=76d9791a4d2f737849576b9e9b0b20cc78082759
control=.noise-control-source
case "$stage" in
 prepare)
  check "$(git rev-parse HEAD)" "$GITHUB_SHA"
  check "$(git rev-parse HEAD^)" 7a7565b750d77b10cc10a4216ef40fdbf7632529
  check "$(git rev-parse HEAD^1^{tree})" a39613d34a4241b30f7540be1e95ca29ac92e8e0
  check "$(git rev-parse HEAD^^)" "$product_commit"
  check "$(git rev-parse "$product_commit^{tree}")" e603fd3e712a885b094ee06016954e390cff1bc3
  check "$(git rev-parse "$product_commit:crates")" d6107058cdc05a96a31d5f19881003615d5e3008
  check "$(git -C "$control" rev-parse HEAD)" 7dc74d76b138cf703ca1dfffd71fd1031e633bbd
  check "$(git -C "$control" rev-parse HEAD^{tree})" 76f0b703d4b44fbbd505f1e7c1a8b4f8aea39c0a
  check "$(git -C "$control" rev-parse HEAD:crates)" 430b8d2382c14cc4a8a7a5aebecbe43027973b21
  git diff --exit-code HEAD^ HEAD -- crates flake.lock flake.nix Cargo.lock rust-toolchain.toml
  mkdir "$scratch" "$scratch/base" "$scratch/candidate" "$scratch/pressure"
  git -C "$control" archive HEAD | tar -xf - -C "$scratch/base"
  git archive "$product_commit" | tar -xf - -C "$scratch/candidate"
  git archive HEAD | tar -xf - -C "$scratch/pressure"
  for role in base candidate; do
    for patch in preview-observer.patch preview-epochs.patch initial-owner-probe.patch atomic-probe-record.patch; do
      git -C "$scratch/$role" apply --check --include='crates/*' "$patchdir/$patch"
      git -C "$scratch/$role" apply --include='crates/*' "$patchdir/$patch"
    done
  done
  for f in classic_preview.rs classic_wayland.rs classic_bar_scene.rs classic_tray.rs; do
    cmp "$scratch/base/crates/rshell-native-shm-spike/$f" "$scratch/candidate/crates/rshell-native-shm-spike/$f"
  done
  for f in src/registration_probe.rs src/tray.rs src/lib.rs; do
    cmp "$scratch/base/crates/rshell-tray-core/$f" "$scratch/candidate/crates/rshell-tray-core/$f"
  done
  cmp "$scratch/base/crates/start-menu/src/capture.rs" "$scratch/candidate/crates/start-menu/src/capture.rs"
  cmp "$scratch/base/crates/rshell-native-shm-spike/Cargo.lock" "$scratch/candidate/crates/rshell-native-shm-spike/Cargo.lock"
  git -C "$scratch/pressure" apply --check "$PWD/scripts/fixtures/classic-sni-pressure-fixture.patch"
  git -C "$scratch/pressure" apply "$PWD/scripts/fixtures/classic-sni-pressure-fixture.patch"
  for test_file in test_gridlines test_ui_lab test_classic_sni_routes test_classic_first_preview_observer; do
    python3 -B "scripts/$test_file.py"
  done
  python3 -B scripts/inspect_native_sni_registration.py --self-test
  {
    printf 'source_baseline=%s\ncandidate=%s\nexact_app_base=%s\nexact_app_candidate=%s\nqa=%s\n' \
     "$(git -C "$control" rev-parse HEAD)" "$product_commit" "$(git -C "$control" rev-parse HEAD:crates)" \
     "$(git rev-parse "$product_commit:crates")" "$GITHUB_SHA"
    for patch in preview-observer.patch preview-epochs.patch initial-owner-probe.patch atomic-probe-record.patch; do
      printf '%s_sha=%s\n' "$patch" "$(sha "$patchdir/$patch")"
    done
    printf 'diagnostic_only=true\npaired_role_order=AB/BA\npaired_series_order=orthogonal-two-by-two\n'
    LC_ALL=C lscpu | grep -E '^(Architecture|CPU\(s\)|Threads? per core|Model name|Hypervisor vendor):'
  } > "$out/identities.txt"
  ;;
 build)
  private_log="$RUNNER_TEMP/native-noise-build"
  helper="$RUNNER_TEMP/native-noise-tools"
  prefix="$RUNNER_TEMP/native-noise-install"
  mkdir "$private_log" "$helper"
  (
    cargo build --jobs 2 --locked --release --manifest-path scripts/fixtures/classic-rust/Cargo.toml \
        --target-dir "$helper" --example vpointer --example vkeyboard --example live-preview-target
    # The reviewed pressure fixture modifies only the fixture export's included stock helper.
    cargo build --jobs 2 --locked --release --manifest-path "$scratch/pressure/scripts/fixtures/classic-rust/Cargo.toml" \
        --target-dir "$helper" --example gridlines_tray
  ) > "$private_log/fixtures.log" 2>&1 &
  fid=$!
  scripts/build_native_release_pair.sh "path:$scratch/base" "path:$scratch/candidate" "$prefix" "$private_log" > "$private_log/packages.log" 2>&1 &
  pid=$!
  ok=0
  wait "$fid" || ok=1
  wait "$pid" || ok=1
  if [[ "$ok" != 0 ]]; then
    # Plain diagnostic headlines only. Never copy logs or source paths.
    printf 'A locked fixture or package build failed; source identity and build status are preserved.\n' >&2
    exit 1
  fi
  base="$(readlink -f "$prefix-base")/bin/start-menu"
  candidate="$(readlink -f "$prefix-candidate")/bin/start-menu"
  for cli in "$base" "$candidate"; do
    test -L "$cli" && test -x "$cli"
    if env -i PATH="$PATH" HOME="$RUNNER_TEMP" timeout 4 "$cli" daemon --classic-lab >/dev/null 2>&1; then
      echo 'unguarded lab accepted' >&2; exit 1
    else
      test "$?" -lt 124
    fi
    if readelf -d "$(readlink -f "$cli")" | grep -Ei 'NEEDED.*(gpui|wgpu|lib(GL|EGL|GLES|vulkan|LLVM|gallium|gbm))'; then
      echo 'unexpected renderer dependency' >&2; exit 1
    fi
  done
  test "$(sha "$base")" != "$(sha "$candidate")"
  pressure="$helper/release/examples/gridlines_tray"
  rev="$(python3 -c 'import json; print(json.load(open("flake.lock"))["nodes"]["nixpkgs"]["locked"]["rev"])')"
  printf 'HELPERS=%s\nPRESSURE_TRAY=%s\nBASE_ALIAS=%s\nCANDIDATE_ALIAS=%s\nCENTER_SWAY=github:NixOS/nixpkgs/%s\n' \
    "$helper" "$pressure" "$base" "$candidate" "$rev" >> "$GITHUB_ENV"
  {
    printf 'same_literal_a_sha=%s\ncandidate_b_sha=%s\n' "$(sha "$base")" "$(sha "$candidate")"
    for tool in vpointer vkeyboard live-preview-target gridlines_tray; do
      printf 'fixture_%s_sha=%s\n' "$tool" "$(sha "$helper/release/examples/$tool")"
    done
    cat "$private_log/nix-realize.time"
  } > "$out/build-pins.txt"
  ;;
 registration|preview|warm|tray)
  export NOISE_PREVIEW_BLOCKS=20 NOISE_TRAY_BLOCKS=12
  for var in "${BASE_ALIAS:?}" "${CANDIDATE_ALIAS:?}" "${PRESSURE_TRAY:?}"; do test -x "$var"; done
  test -n "${HELPERS:?}"
  test -n "${CENTER_SWAY:?}"
  if [[ "$stage" == registration ]]; then
   rc=0
   nix shell --max-jobs 0 "$CENTER_SWAY#sway" "$CENTER_SWAY#grim" "$CENTER_SWAY#wayland-utils" --command \
      python3 -B scripts/run_sni_registration_pilot_hosted.py --baseline "$BASE_ALIAS" --candidate "$CANDIDATE_ALIAS" \
      --pointer "$HELPERS/release/examples/vpointer" --keyboard "$HELPERS/release/examples/vkeyboard" \
      --tray "$PRESSURE_TRAY" --out "$RUNNER_TEMP/registration-pilot" \
      > "$RUNNER_TEMP/registration-private.log" 2>&1 || rc=$?
   v="$RUNNER_TEMP/registration-pilot/registration-pilot.json"
   if [[ -s "$v" ]]; then cp "$v" "$out/registration-pilot.json"; else printf '{"complete":false,"diagnostic_only":true}\n' > "$out/registration-pilot.json"; fi
   exit "$rc"
  fi
  nix shell --max-jobs 0 "$CENTER_SWAY#sway" "$CENTER_SWAY#grim" "$CENTER_SWAY#wayland-utils" --command \
    bash scripts/run_native_noise_review_hosted.sh "$stage"
  ;;
 *) exit 2 ;;
esac
