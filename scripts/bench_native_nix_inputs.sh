#!/usr/bin/env bash
# Verify installed Nix cache behavior for ordinary fixture edits, not wall-clock intuition.
set -euo pipefail
[[ -n "${GITHUB_ACTIONS:-}" && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ $# == 4 ]]
control=$1
candidate=$2
identities=$3
out=$4
mkdir -p "$out"
scratch=$(mktemp -d "$RUNNER_TEMP/native-input-scope.XXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
base_gold=$(awk '$1=="base"{print $2}' "$identities")
native_gold=$(awk '$1=="candidate"{print $2}' "$identities")
native_path=$(awk '$1=="candidate"{print $3}' "$identities")
for role in control candidate; do
    source_path="${!role}"
    mkdir "$scratch/$role"
    git -C "$source_path" archive HEAD | tar -xf - -C "$scratch/$role"
done
orig="path:$scratch/control"
new="path:$scratch/candidate"
derive() {
    nix eval --offline --no-write-lock-file --raw "$1#packages.x86_64-linux.$2.drvPath"
}
receipt() {
    printf '%s\t%s\t%s\n' "$1" "$2" "$3" >> "$out/probe-derivations.tsv"
}
base_initial=$(derive "$orig" default)
candidate_initial=$(derive "$new" default)
test "$base_initial" = "$base_gold"
test "$candidate_initial" = "$native_gold"
test "$base_initial" != "$candidate_initial"
base_gpui=$(derive "$orig" gpui)
candidate_gpui=$(derive "$new" gpui)
test "$base_gpui" = "$candidate_gpui"
receipt checkout_original native "$base_initial"
receipt checkout_filtered native "$candidate_initial"
receipt both_original_sources gpui "$base_gpui"
for p in "$scratch/control" "$scratch/candidate"; do
    printf '\n// CI-only harmless edit to the private test fixture.\n' >> "$p/crates/start-menu/examples/live-preview-target.rs"
done
base_fixture=$(derive "$orig" default)
candidate_fixture=$(derive "$new" default)
test "$base_fixture" != "$base_initial"
test "$candidate_fixture" = "$candidate_initial"
receipt fixture_edit_original native "$base_fixture"
receipt fixture_edit_filtered native "$candidate_fixture"
for p in "$scratch/control" "$scratch/candidate"; do
    printf '\n// CI-only harmless edit to an isolated GPUI backend.\n' >> "$p/crates/third-party/gpui-fast-wgpu/src/wgpu_renderer.rs"
done
base_vendor=$(derive "$orig" default)
candidate_vendor=$(derive "$new" default)
test "$base_vendor" != "$base_fixture"
test "$candidate_vendor" = "$candidate_initial"
receipt vendor_edit_original native "$base_vendor"
receipt vendor_edit_filtered native "$candidate_vendor"
# Same VM, both earlier closures already available. The edited control should
# rebuild; the edited candidate must return exactly the existing cached path.
nix build --offline --no-write-lock-file --dry-run "$orig#default" > "$out/edited-original-dry-run.log" 2>&1
grep -Fq "$base_vendor" "$out/edited-original-dry-run.log"
nix build --offline --no-write-lock-file --dry-run "$new#default" > "$out/edited-filtered-dry-run.log" 2>&1
if grep -Fq "$candidate_vendor" "$out/edited-filtered-dry-run.log"; then
    echo "filtered package still reports a build after excluded edits" >&2
    exit 1
fi
/usr/bin/time -p -o "$out/edited-original.time" \
    nix build -L --offline --no-write-lock-file --max-jobs 2 --cores 2 \
        --no-link --json "$orig#default" > "$out/edited-original.json" 2> "$out/edited-original-build.log"
/usr/bin/time -p -o "$out/edited-filtered.time" \
    nix build --offline --no-write-lock-file --max-jobs 2 --cores 2 \
        --no-link --json "$new#default" > "$out/edited-filtered.json" 2> "$out/edited-filtered-build.log"
test "$(jq -er '.[0].drvPath' "$out/edited-original.json")" = "$base_vendor"
test "$(jq -er '.[0].outputs.out' "$out/edited-filtered.json")" = "$native_path"
test "$(jq -er '.[0].outputs.out' "$out/edited-original.json")" != "$native_path"
expected=$(sha256sum "$(readlink -f "$native_path/bin/start-menu")" | cut -d' ' -f1)
base_path=$(jq -er '.[0].outputs.out' "$out/edited-original.json")
test "$(sha256sum "$(readlink -f "$base_path/bin/start-menu")" | cut -d' ' -f1)" = "$expected"
# Positive controls: real shared and Native inputs still invalidate the build.
printf '\n// CI-only positive shared source control.\n' >> "$scratch/candidate/crates/start-menu/src/capture/resample.rs"
new_shared=$(derive "$new" default)
test "$new_shared" != "$candidate_vendor"
receipt shared_source_change_filtered native "$new_shared"
printf '\n// CI-only positive native source control.\n' >> "$scratch/candidate/crates/rshell-native-shm-spike/classic_notifications.rs"
new_native=$(derive "$new" default)
test "$new_native" != "$new_shared"
receipt native_source_change_filtered native "$new_native"
printf 'cached native output reused=%s\nruntime_elf_sha256=%s\n' "$native_path" "$expected" > "$out/probe-result.txt"
