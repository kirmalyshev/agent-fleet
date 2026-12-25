#!/bin/sh
# The merge-result gate (#1051): builds and tests the merge of the PR head into the base tip, made
# locally, not the PR head. `agent-fleet merge` runs it from the base branch's tree with the head
# sha as $1 and
# AGENT_FLEET_MERGE_PR=<owner/repo>#<pr>. Use it as `[merge] gate = "scripts/merge-gate.sh"` in
# the machine fleet.toml of the merging host (the repository has no fleet.toml gate of its own).
# It builds in one warm worktree, `merge-gate.result` next to the checkout, with its own target/.
# It first runs scripts/lint-agents.sh (#1053) and `cargo fmt --check` on the merge result, and
# for a change of the board page webkit-gate.sh (#2113), which needs Bun, docker and an image.
# Tests named in merge-gate.known-failures (this script's own directory, so base branch content)
# are skipped: host-specific failures that pass in CI.
# What cargo prints goes to `merge-gate.logs/<pr>.log` next to the checkout; a failed step prints
# a short report of it (gate-report.sh) and that path (#1760). A pass removes the file; the next
# gate removes one older than 7 days.
# With AGENT_FLEET_REPLAY_DB=<event log> set and a PR that touches the reducer or the event types
# (#1052), it also folds that log with the base tip's build and with the merge result's
# (`agent-fleet api replay`) and refuses on a difference in any path the PR body does not name in
# a line `replay: expected /path ...` (#2055; a path covers what is below it). Only state paths
# and counts print; the log stays on this host.
# With AGENT_FLEET_MERGE_STACK="<pr>:<head> ..." (`agent-fleet merge --batch`, #2006), $1 is not a
# PR head but the tip of the batch's stack on the base tip, one commit per PR in that order: the
# gate fetches and checks every head, tests the tip as it is and prints `passed tree <tree>`.
set -eu

head=${1:?usage: merge-gate.sh <head sha>}
pr=${AGENT_FLEET_MERGE_PR:?AGENT_FLEET_MERGE_PR is not set}
n=${pr##*#}
here=$(cd "$(dirname "$0")" && pwd)
# The fetched base tip `agent-fleet merge` passes: HEAD of a checkout on the base branch may lag it.
base_tip=${AGENT_FLEET_MERGE_BASE:-$(git rev-parse HEAD)}
common=$(git rev-parse --path-format=absolute --git-common-dir)
tree="$(dirname "$(dirname "$common")")/merge-gate.result"
logs="$(dirname "$tree")/merge-gate.logs"
log="$logs/$n.log"

# File and line in a panic or a backtrace, without the rest of the debug info: the test compile
# takes about half as long (#1790).
export CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only

step() { echo "merge gate: $*"; }
now() { date +%s; }
fail() { echo "MERGE GATE: $*" >&2; exit 1; }
# cargo <args>, its output kept in the log; a failure says what failed.
build() {
    what=$1
    [ "${2-}" != --no-run ] || what="$1 --no-run"
    step "cargo $what"
    : >"$log"
    from=$(now)
    cargo "$@" >"$log" 2>&1 || {
        "$here/gate-report.sh" "$log" >&2
        echo "the whole output: $log" >&2
        fail "cargo $what failed on the merge result"
    }
    step "cargo $what took $(($(now) - from))s"
}
# Where the test step's time went, from the logs $@: the compile, and each test binary of 10 s or
# more.
slow() {
    awk '/Finished `test` profile/ { sub(/.* in /, ""); if ($0 + 0 > 1 || /m /) print "merge gate: compiling the tests took " $0; next }
        $1 == "Running" { bin = $2 == "unittests" ? $3 : $2 }
        /^test result:/ && $NF + 0 >= 10 { print "merge gate: " bin " ran " $NF }' "$@"
}
# The tests, after their compile: `two_hosts`, one test of half a minute that mostly waits, runs
# beside every other test binary (#1790). Both are waited for, and either refuses.
run_tests() {
    # The machine's load before the tests add to it: two gates' times compare only at like load.
    step "load at the start of the test step: $(uptime | sed 's/.*load average[s]*: *//')"
    # Not refused: a host without tmux could merge nothing, and the PR's CI runs those tests.
    tmux -V >/dev/null 2>&1 || step "tmux is missing on this host: the live tmux tests are skipped here"
    build test --no-run
    slow "$log"
    others=--bins
    for f in tests/*.rs tests/*/main.rs; do
        [ -f "$f" ] || continue
        name=${f#tests/}
        name=${name%/main.rs}
        name=${name%.rs}
        [ "$name" = two_hosts ] || others="$others --test $name"
    done
    step "cargo test"
    from=$(now)
    beside="$logs/$n.two_hosts.log"
    pid=
    if [ -f tests/two_hosts.rs ]; then
        # shellcheck disable=SC2086
        cargo test --test two_hosts -- $skip >"$beside" 2>&1 &
        pid=$!
    fi
    failed=
    # shellcheck disable=SC2086
    cargo test $others -- $skip >"$log" 2>&1 || failed=$log
    if [ -n "$pid" ]; then
        wait "$pid" || failed="$failed $beside"
    fi
    for out in $failed; do
        "$here/gate-report.sh" "$out" >&2
        echo "the whole output: $out" >&2
    done
    [ -z "$failed" ] || fail "cargo test failed on the merge result"
    step "cargo test took $(($(now) - from))s"
    slow "$log" ${pid:+"$beside"}
    rm -f "$beside"
}

# The gate's trees are its own, one gate at a time holds the lock, and all in their target/ can be
# built again: over the limit it is removed whole and this run builds from nothing (#1805). Never a
# link, which could name another tree's.
max_kb=${AGENT_FLEET_GATE_TARGET_MAX_KB:-20971520}
trim() {
    [ -d "$1/target" ] && [ ! -L "$1/target" ] || return 0
    kb=$(du -sk "$1/target" 2>/dev/null | cut -f1)
    [ -n "$kb" ] && [ "$kb" -gt "$max_kb" ] || return 0
    step "$1/target is $((kb / 1048576)) GB, over $((max_kb / 1048576)): removing it"
    (cd "$1" && cargo clean -q --target-dir "$1/target") || step "could not remove $1/target"
}

# Build the merge here, not from GitHub's refs/pull/N/merge: that ref goes stale after a base push
# and stays so until something touches the PR (#1084). The result is the fetched base tip plus this
# head, which is what the squash merge will hold.
# The PR $1 is at the head $2 on GitHub.
fetch_head() {
    step "fetching the head of #$1"
    git fetch -q origin "+refs/pull/$1/head:refs/merge-gate/$1" ||
        fail "cannot fetch the head of #$1"
    [ "$(git rev-parse "refs/merge-gate/$1")" = "$2" ] ||
        fail "the head of #$1 is not $2 any more; retry with the new head"
}
stack=${AGENT_FLEET_MERGE_STACK:-}
# This run's alone: a test that runs this script must not take it for its own.
unset AGENT_FLEET_MERGE_STACK
if [ -n "$stack" ]; then
    for m in $stack; do fetch_head "${m%%:*}" "${m#*:}"; done
else
    fetch_head "$n" "$head"
fi

if [ ! -e "$tree/.git" ]; then
    git worktree prune
    git worktree add -q --detach "$tree" "$base_tip"
fi
cd "$tree"
git checkout -q -f --detach "$base_tip"
git clean -qfd
trim "$tree"
if [ -n "$stack" ]; then
    step "testing the stack $head on $base_tip"
    git merge-base --is-ancestor "$base_tip" "$head" ||
        fail "the stack $head is not on $base_tip"
    git checkout -q -f --detach "$head"
else
    step "merging $head into $base_tip"
    git -c user.name=merge-gate -c user.email=merge-gate@localhost \
        merge -q --no-ff --no-edit "$head" >/dev/null ||
        fail "#$n does not merge cleanly into $base_tip"
fi

skip=
while IFS= read -r t; do
    case $t in ''|'#'*) ;; *) skip="$skip --skip $t" ;; esac
done < "$here/merge-gate.known-failures"

# AGENTS.md rules (#1053), by the base's own script so a PR cannot weaken its check. The merge
# result's diff against the base tip is the PR's change.
step "lint-agents"
AGENTS_LINT_BASE=$base_tip "$here/lint-agents.sh" HEAD || fail "lint-agents tripped on the merge result"

mkdir -p "$logs"
find "$logs" -type f -name '*.log' -mtime +7 -delete
# The board page (#2113): before the build, as it takes seconds. A change of the web packages
# or the theme runs five times.
changed=$(git diff --name-only "$base_tip" HEAD)
if echo "$changed" | grep -Eq '^(src/board-next\.html$|web/)'; then
    runs=1
    if echo "$changed" | grep -Eq '^web/(package\.json$|bun\.lock$|src/theme/)'; then runs=5; fi
    step "the board page changed: WebKit, $runs run(s)"
    sh "$here/webkit-gate.sh" "$runs" "$logs/$n.webkit" || exit 1
fi
build fmt --check
# No `cargo build` first: `cargo test` builds the binary too, and alone it does that while it
# compiles the tests.
build clippy --all-targets -- -D warnings
run_tests
rm -f "$log"

# The reducer replay (#1052). Reducer inputs: the fold, the event types, the idle state.
reducer='^src/(state\.rs|state/|event\.rs|idle_state\.rs)'
# The PRs whose own change touches them: in a stack, each must name the difference.
touching() {
    if [ -z "$stack" ]; then
        echo "$n"
        return
    fi
    commits=$(git rev-list --reverse --first-parent "$base_tip..$head")
    for m in $stack; do
        c=$(echo "$commits" | head -n 1)
        commits=$(echo "$commits" | tail -n +2)
        if git diff --name-only "$c^" "$c" | grep -Eq "$reducer"; then echo "${m%%:*}"; fi
    done
}
if [ -n "${AGENT_FLEET_REPLAY_DB:-}" ] &&
    git diff --name-only "$base_tip" HEAD | grep -Eq "$reducer"; then
    step "reducer touched: replaying the event log against the base tip"
    from=$(now)
    old="$(dirname "$tree")/merge-gate.replay"
    if [ ! -e "$old/.git" ]; then
        git worktree prune
        git worktree add -q --detach "$old" "$base_tip"
    fi
    trim "$old"
    (cd "$old" && git checkout -q -f --detach "$base_tip" && git clean -qfd &&
        cargo build -q) || fail "cannot build the base tip for the replay"
    step "replay: building the base tip took $(($(now) - from))s"
    from=$(now)
    # It exits 1 on a difference and on any error: only its "places differ" line is a difference.
    rc=0
    out=$(target/debug/agent-fleet api replay "$AGENT_FLEET_REPLAY_DB" \
        --against "$old/target/debug/agent-fleet" --days "${AGENT_FLEET_REPLAY_DAYS:-7}" 2>&1) || rc=$?
    echo "$out"
    step "replay: folding the log both ways took $(($(now) - from))s"
    if [ "$rc" = 0 ]; then
        step "replay: no difference"
    else
        echo "$out" | grep -Eq '^replay: [0-9]+ places differ' ||
            fail "the replay did not run to the end (exit $rc)"
        # The paths of the `replay: expected` lines of the PR's body, or of the bodies of the
        # stacked PRs that touch the reducer, taken together; a lone `/` names nothing.
        named=$(for p in $(touching); do
            gh pr view "$p" --repo "${pr%#*}" --json body --jq .body
            echo
        done | tr -d '\r' |
            sed -n 's/^replay: expected[[:space:]]//p' | tr -s '[:space:]' '\n' |
            sed -n 's|/*$||; /^\//p')
        # The shapes under none of them, compared as text: `*` is a character here.
        unnamed=$(echo "$out" | NAMED="$named" awk '
            BEGIN { paths = split(ENVIRON["NAMED"], named, "\n") }
            /^replay: [0-9]+ places differ in [0-9]+ shapes$/ { want = $6; next }
            want && /^  [0-9]+ x / {
                seen++
                path = $0
                sub(/^  [0-9]+ x /, "", path)
                for (i = 1; i <= paths; i++)
                    if (named[i] != "" && (path == named[i] || index(path, named[i] "/") == 1))
                        next
                print
            }
            END { if (!want || seen != want) print "  (the list of shapes did not read whole)" }')
        if [ -n "$unnamed" ]; then
            printf 'differs, and the PR body does not name it:\n%s\n' "$unnamed" >&2
            fail "the fold of the event log changed in paths not named (above); if intended, name each in a line of the PR body (of one of the stacked PRs that touch the reducer): replay: expected /path /other/*/path"
        fi
        step "replay: every difference is named as expected"
    fi
fi
# Said last, so nobody takes a pass for a replayed one (#2006).
if [ -z "${AGENT_FLEET_REPLAY_DB:-}" ] &&
    git diff --name-only "$base_tip" HEAD | grep -Eq "$reducer"; then
    echo "MERGE GATE: REPLAY SKIPPED: this changes the reducer or the event types and AGENT_FLEET_REPLAY_DB is not set, so nothing checked how the event log folds" >&2
fi
[ -z "$stack" ] || step "passed tree $(git rev-parse 'HEAD^{tree}')"
step "passed at $(git rev-parse --short HEAD)"
