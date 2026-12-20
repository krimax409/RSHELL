#!/usr/bin/env bash
# Realize both installed Nix packages on the same local scheduler.
# Caller verifies exact source SHAs/trees and validates the executables.
set -euo pipefail

if [[ $# != 4 ]]; then
    echo "usage: $0 BASELINE_FLAKE CANDIDATE_FLAKE ROOT_PREFIX EVIDENCE_DIR" >&2
    exit 2
fi
base_ref=$1
candidate_ref=$2
root=$3
out=$4
mkdir -p "$out"

attr=packages.x86_64-linux.default
base_drv="$(nix eval --no-write-lock-file --raw "$base_ref#$attr.drvPath")"
candidate_drv="$(nix eval --no-write-lock-file --raw "$candidate_ref#$attr.drvPath")"
test "$base_drv" != "$candidate_drv"

/usr/bin/time -p -o "$out/nix-realize.time" \
    nix build --no-write-lock-file --max-jobs 2 --cores 2 --option builders "" \
      --json --out-link "$root-packages" "$base_ref#default" "$candidate_ref#default" \
      > "$out/nix-build.json"

# Do not assume order in the JSON report or indexed Nix GC root symlinks.
jq -e --arg b "$base_drv" --arg c "$candidate_drv" \
    '([.[].drvPath] | sort) == ([$b,$c] | sort)' "$out/nix-build.json" >/dev/null
for role in base candidate; do
    key="${role}_drv"
    path="$(jq -er --arg drv "${!key}" \
        '.[] | select(.drvPath == $drv) | .outputs.out' "$out/nix-build.json")"
    [[ "$path" =~ ^/nix/store/[0-9a-z]+-start-menu- ]]
    test -L "$path/bin/start-menu"
    test -x "$path/bin/start-menu"
    ln -s "$path" "$root-$role"
    printf '%s\t%s\t%s\n' "$role" "${!key}" "$path"
done > "$out/nix-build-identities.tsv"
