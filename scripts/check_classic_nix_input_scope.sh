#!/usr/bin/env bash
# Run only disposable source evaluations on the hosted package comparison runner.
set -euo pipefail
test "${GITHUB_ACTIONS:-}" = true
test "${RUNNER_OS:-}" = Linux
base="${1:?baseline checkout}"
product="${2:?exact candidate product commit}"
out="${3:?output directory}"
root="${RUNNER_TEMP:?}/classic-narrow-input-scope"
mkdir -p "$out"
mkdir "$root"
mkdir "$root/base" "$root/candidate"
git -C "$base" archive HEAD | tar -xf - -C "$root/base"
git archive "$product" | tar -xf - -C "$root/candidate"
eval_drv() { nix eval --offline --no-write-lock-file --raw "path:$root/$1#packages.x86_64-linux.default.drvPath"; }
base_before="$(eval_drv base)"
candidate_before="$(eval_drv candidate)"
for arm in base candidate; do
  printf '\n// synthetic test-fixture-only change\n' >> "$root/$arm/crates/rshell-tray-core/examples/gridlines_tray.rs"
done
base_example="$(eval_drv base)"
candidate_example="$(eval_drv candidate)"
printf '\n// synthetic installed-source change\n' >> "$root/candidate/crates/start-menu/src/hypr.rs"
candidate_runtime="$(eval_drv candidate)"
jq -n --arg bb "$base_before" --arg cb "$candidate_before" --arg be "$base_example" \
   --arg ce "$candidate_example" --arg cr "$candidate_runtime" \
   '{scope:"Nix flake input derivations from exact disposable source archives; no profile change",
     baseline:{original:$bb,example_changed:$be},candidate:{original:$cb,example_changed:$ce,runtime_changed:$cr},
     base_example_invalidates_package:($bb!=$be),candidate_example_reuses_package:($cb==$ce),
     candidate_runtime_invalidates_package:($ce!=$cr)}' > "$out/nix-input-scope.json"
jq -e '.base_example_invalidates_package and .candidate_example_reuses_package and .candidate_runtime_invalidates_package' "$out/nix-input-scope.json" >/dev/null
