#!/bin/sh
# The merge-result gate (#1051): builds and tests GitHub's merge of the PR into the base, not the
# PR head. `agent-fleet merge` runs it from the base branch's tree with the head sha as $1 and
# AGENT_FLEET_MERGE_PR=<owner/repo>#<pr>. Use it as `[merge] gate = "scripts/merge-gate.sh"` in
# the machine fleet.toml of the merging host (the repository has no fleet.toml gate of its own).
# It builds in one warm worktree, `merge-gate.result` next to the checkout, with its own target/.
# Tests named in merge-gate.known-failures (this script's own directory, so base branch content)
# are skipped: host-specific failures that pass in CI.
set -eu

head=${1:?usage: merge-gate.sh <head sha>}
pr=${AGENT_FLEET_MERGE_PR:?AGENT_FLEET_MERGE_PR is not set}
n=${pr##*#}
here=$(cd "$(dirname "$0")" && pwd)
base_tip=$(git rev-parse HEAD)
common=$(git rev-parse --path-format=absolute --git-common-dir)
tree="$(dirname "$(dirname "$common")")/merge-gate.result"

step() { echo "merge gate: $*"; }
fail() { echo "MERGE GATE: $*" >&2; exit 1; }

step "fetching refs/pull/$n/merge"
git fetch -q origin "+refs/pull/$n/merge:refs/merge-gate/$n" ||
    fail "no merge ref for #$n (GitHub has not computed it, or the PR conflicts)"
merge=$(git rev-parse "refs/merge-gate/$n")
[ "$(git rev-parse "$merge^2")" = "$head" ] ||
    fail "the merge ref of #$n is not the merge of head $head; retry once GitHub recomputes it"
git merge-base --is-ancestor "$base_tip" "$merge^1" ||
    fail "the merge ref of #$n was computed on a base older than $base_tip; retry once GitHub recomputes it"

if [ ! -e "$tree/.git" ]; then
    git worktree prune
    git worktree add -q --detach "$tree" "$merge"
fi
cd "$tree"
git checkout -q -f --detach "$merge"
git clean -qfd

skip=
while IFS= read -r t; do
    case $t in ''|'#'*) ;; *) skip="$skip --skip $t" ;; esac
done < "$here/merge-gate.known-failures"

step "cargo build"
cargo build || fail "cargo build failed on the merge result"
step "cargo clippy"
cargo clippy --all-targets -- -D warnings || fail "cargo clippy failed on the merge result"
step "cargo test"
# shellcheck disable=SC2086
cargo test -- $skip || fail "cargo test failed on the merge result"
step "passed at $(git rev-parse --short HEAD)"
