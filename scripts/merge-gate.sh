#!/bin/sh
# The merge-result gate (#1051): builds and tests the merge of the PR head into the base tip, made
# locally, not the PR head. `agent-fleet merge` runs it from the base branch's tree with the head
# sha as $1 and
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
# The fetched base tip `agent-fleet merge` passes: HEAD of a checkout on the base branch may lag it.
base_tip=${AGENT_FLEET_MERGE_BASE:-$(git rev-parse HEAD)}
common=$(git rev-parse --path-format=absolute --git-common-dir)
tree="$(dirname "$(dirname "$common")")/merge-gate.result"

step() { echo "merge gate: $*"; }
fail() { echo "MERGE GATE: $*" >&2; exit 1; }

# Build the merge here, not from GitHub's refs/pull/N/merge: that ref goes stale after a base push
# and stays so until something touches the PR (#1084). The result is the fetched base tip plus this
# head, which is what the squash merge will hold.
step "fetching the head of #$n"
git fetch -q origin "+refs/pull/$n/head:refs/merge-gate/$n" ||
    fail "cannot fetch the head of #$n"
[ "$(git rev-parse "refs/merge-gate/$n")" = "$head" ] ||
    fail "the head of #$n is not $head any more; retry with the new head"

if [ ! -e "$tree/.git" ]; then
    git worktree prune
    git worktree add -q --detach "$tree" "$base_tip"
fi
cd "$tree"
git checkout -q -f --detach "$base_tip"
git clean -qfd
step "merging $head into $base_tip"
git -c user.name=merge-gate -c user.email=merge-gate@localhost \
    merge -q --no-ff --no-edit "$head" >/dev/null ||
    fail "#$n does not merge cleanly into $base_tip"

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
