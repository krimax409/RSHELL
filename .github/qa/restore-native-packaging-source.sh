#!/usr/bin/env bash
# Reattach reviewed commit identities to the exact same public source bytes.
# GitHub's Git Database API creates its own commit metadata. These three plain
# commit objects preserve git archive's original timestamp and commit header.
set -euo pipefail
export LC_ALL=C
repo=$(cd -- "${1:?reviewed checkout path}" && pwd -P)
published=${2:?exact published commit SHA}
[[ "$published" =~ ^[0-9a-f]{40}$ ]]
git_repo() { git -C "$repo" "$@"; }

original=50d9cfadfa948c403a5c7713474810e9745afd97
approved_base=7dc74d76b138cf703ca1dfffd71fd1031e633bbd
packaging_tree=83914492d679143bf29bcb961bc01ba558626fd0
title_tree=b1f46ef0fce6edae2333d741d6f49397e331f170
scoped_tree=e603fd3e712a885b094ee06016954e390cff1bc3
app_tree=d6107058cdc05a96a31d5f19881003615d5e3008

test "$(git_repo rev-parse --show-toplevel)" = "$repo"
test "$(git_repo rev-parse HEAD)" = "$published"
test -z "$(git_repo status --porcelain --untracked-files=all)"
test "$(git_repo rev-parse "${published}^{tree}")" = "$packaging_tree"
test "$(git_repo rev-parse "${published}:crates")" = "$app_tree"
test "$(git_repo rev-parse "${published}^1^{tree}")" = "$scoped_tree"
git_repo merge-base --is-ancestor "$approved_base" "$published"

# The middle tree differs from the title-only tree in exactly flake.nix.
temp=$(mktemp -d)
trap 'rm -rf -- "$temp"' EXIT
base_flake=$(git_repo rev-parse "${approved_base}:flake.nix")
GIT_INDEX_FILE="$temp/index" git_repo read-tree "$scoped_tree"
GIT_INDEX_FILE="$temp/index" git_repo update-index --cacheinfo "100644,$base_flake,flake.nix"
test "$(GIT_INDEX_FILE="$temp/index" git_repo write-tree)" = "$title_tree"

exact_commit() {
    local expected="$1"
    test "$(git_repo hash-object -t commit -w --stdin)" = "$expected"
}
exact_commit 899abd8abc88c5c03eb88ceda346ec9cf5d55165 <<'COMMIT'
tree b1f46ef0fce6edae2333d741d6f49397e331f170
parent 7dc74d76b138cf703ca1dfffd71fd1031e633bbd
author Codex <codex@openai.com> 1797745007 +0200
committer Codex <codex@openai.com> 1797754184 +0200

Stage the validated title-only Hyprland snapshot path
COMMIT
exact_commit 58e6aef6dc1e5ac4df543106811b15dacde220ee <<'COMMIT'
tree e603fd3e712a885b094ee06016954e390cff1bc3
parent 899abd8abc88c5c03eb88ceda346ec9cf5d55165
author Codex <codex@openai.com> 1797745007 +0200
committer Codex <codex@openai.com> 1797754184 +0200

Stage the measured Nix cache input scope independently
COMMIT
exact_commit 50d9cfadfa948c403a5c7713474810e9745afd97 <<'COMMIT'
tree 83914492d679143bf29bcb961bc01ba558626fd0
parent 58e6aef6dc1e5ac4df543106811b15dacde220ee
author Codex <codex@openai.com> 1797758006 +0200
committer Codex <codex@openai.com> 1797758006 +0200

Port Native Classic packaging onto scoped Nix source
COMMIT

git_repo diff --exit-code "$published" "$original" --
git_repo -c advice.detachedHead=false checkout --detach "$original"
test "$(git_repo rev-parse HEAD)" = "$original"
test -z "$(git_repo status --porcelain --untracked-files=all)"
printf 'public_transport_sha=%s\nreviewed_sha=%s\nreviewed_tree=%s\nreviewed_app_tree=%s\n' \
   "$published" "$original" "$packaging_tree" "$app_tree"
