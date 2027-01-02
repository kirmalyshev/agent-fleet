#!/bin/sh
# The merge-result gate (#1051): builds and tests the merge of the PR head into the base tip, made
# locally, not the PR head. `agent-fleet merge` runs it from the base branch's tree with the head
# sha as $1 and
# AGENT_FLEET_MERGE_PR=<owner/repo>#<pr>. Use it as `[merge] gate = "scripts/merge-gate.sh"` in
# the machine fleet.toml of the merging host (the repository has no fleet.toml gate of its own).
# It builds in one warm worktree, `merge-gate.result` next to the checkout, with its own target/.
# A PR whose body lacks a line for what its files owe (#2836, `owes_table` below) is refused before
# anything is built; `merge-gate.sh --owes` says the same by hand, for a plan or a branch.
# It first runs scripts/lint-agents.sh (#1053) and `cargo fmt --check` on the merge result, and
# for a change of the board page webkit-gate.sh (#2113), which needs Bun, docker and an image.
# Then `cargo clippy --all-targets` and a short check (#2696): the tests of the changed files and
# the guards below, not the whole suite. NOT PROVED before a merge: that a test of an unchanged
# module still passes with this change; main's full run on GitHub finds that, after the merge. A
# change that maps to no test runs the whole suite and says why, and AGENT_FLEET_GATE_FULL=1
# always does.
# With one PR whose head already holds the base tip, the merge result is the head's own tree: when
# GitHub's required checks are green at that head, nothing but lint-agents and the replay runs,
# unless the PR changes .github/, scripts/, .agent-fleet/ or what cargo builds from. GitHub runs
# no `two_hosts` on a PR, so that test is then not run before the merge either.
# Up to 3 failed tests get a second run by themselves (#2224), none of a file the gate's PRs
# change; each is listed in issue $flaky_issue. When they pass, the gate's last lines say what each
# said on the first run, and name the file that keeps both runs' output
# (`merge-gate.logs/<pr>.<time>.flaky.log`, 7 days). The price: a rare race these PRs bring in through a
# file they do not touch can pass on the second run.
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
# The merged program of the last gate that passed is kept beside the checkout (`merge-gate.program`,
# one file, written over) and is the next gate's base program when its base is that very tree, built
# by the same toolchain in the same environment (#2696). Anything else builds the base tip.
# With AGENT_FLEET_MERGE_STACK="<pr>:<head> ..." (`agent-fleet merge --batch`, #2006), $1 is not a
# PR head but the tip of the batch's stack on the base tip, one commit per PR in that order: the
# gate fetches and checks every head, tests the tip as it is and prints `passed tree <tree>`.
set -eu

# What a change owes (#2836): each question is asked only where the change touches its subject, and
# the file that asked is named. One table, for the plan, the pull request and the gate:
# `<lines>;<paths>;<added line>`, the last two extended regexps, an empty one for any change.
# tests/ and test modules in files of their own ask nothing.
owes_table() {
    cat <<'TABLE'
onboarding documents;^docs/fleet\.example\.toml$;
onboarding documents;^src/.*\.rs$;#\[(arg|command)\(
onboarding documents roll-back;^src/fleet_config(\.rs$|/);^[[:space:]]*(pub(\([a-z]+\))? )?[a-z_0-9]+: [A-Z_a-z<(&].*,$|#\[serde\((default|rename|alias)
onboarding analyses;^(agents/[^/]*\.md|docs/brief\.example\.md|src/merge/rules\.rs)$;
diagram documents;^src/(setup\.rs|cli/onboard(\.rs$|/));"[^"]*[A-Za-z]+ [A-Za-z]+ [A-Za-z]+
diagram documents;^(web/src|src/board-app)/.*\.(tsx|ts|js)$;>[A-Z][a-z]+( [a-z]+)+|['"`][A-Z][a-z]+( [a-z]+)+[.?:'"`]
statistics;^src/(stats\.rs|per_pr\.rs|event\.rs)$;
statistics;^src/state(\.rs$|/);Known::
analyses;^src/(roles|decide|priority|spawn/routing|merge/mode|merge/readers)\.rs$;
roll-back;^schema/.*\.json$;
roll-back;^src/.*\.rs$;#\[serde\((default|rename|alias|tag|skip_serializing_if)
removed-later;^src/(retire|sweep|kill|leftovers|tmpdir|merge)(\.rs$|/);(fn [a-z_]*refus|Refus[a-z]*[({:]|"[^"]*(refused|not removed|not merged|is kept|held))
mac;^src/platform(\.rs$|/);
TABLE
}
owes_question() {
    case $1 in
        onboarding) echo "what a new fleet is asked, told and given, and how a fleet that exists gets it" ;;
        diagram) echo "a picture beside what a person must understand or choose, and the operator's yes with its link" ;;
        statistics) echo "which numbers change their meaning, from which day" ;;
        analyses) echo "whether the way of an analysis and of a proposed improvement still holds" ;;
        documents) echo "README, START, FIRST-DAY, USE, GUIDE: changed here, or in the draft that goes with the release" ;;
        roll-back) echo "the wire rule, a roll back with the last release's program, \`replay: expected\`" ;;
        removed-later) echo "what removes later what a new refusal leaves waiting" ;;
        mac) echo "where it was seen on a Mac, or that it was not" ;;
    esac
}
# `<line>\t<file>` for each line owed by the files on stdin, with the first file that asked. With $1
# and $2, two commits, a row's added line must be in the file's diff; without them the path asks,
# and a row for any Rust file says nothing.
owes_of() {
    files=$(grep -Ev '^tests/|/tests(\.rs$|/)' || :)
    owes_table | while IFS=';' read -r keys paths added; do
        [ -n "${1-}" ] || [ "$paths" != '^src/.*\.rs$' ] || continue
        for f in $(echo "$files" | grep -E "$paths" || :); do
            [ -z "$added" ] || [ -z "${1-}" ] ||
                git diff --no-renames -U0 "$1" "$2" -- ":(top)$f" </dev/null |
                sed -n '/^+++ /d; s/^+//p' | grep -Eq "$added" || continue
            for k in $keys; do printf '%s\t%s\n' "$k" "$f"; done
        done
    done | awk -F'\t' '!seen[$1]++'
}
# The lines that the body in the file $2 lacks of what is owed ($1, as `owes_of` prints it). A line
# is `<name>: <answer>`, a list mark or bold around the name allowed. Refused: no line, an empty
# one, and `none` with no reason. Whether a reason is good is the reader's to judge.
owes_missing() {
    text=$(tr -d '\r' <"$2" | tr '[:upper:]' '[:lower:]')
    echo "$1" | while IFS="$(printf '\t')" read -r k f; do
        [ -n "$k" ] || continue
        name=$(echo "$k" | tr '-' ' ')
        said=$(printf '%s\n' "$text" |
            sed -n "s/^[[:space:]]*\([-*+] \)\{0,1\}[*_]*$name[*_]*:[*_]*\(.*\)/=\2/p")
        if [ -z "$said" ]; then
            why_="no line"
        elif echo "$said" | grep -Eq '^=[[:space:]]*$'; then
            why_="an empty line"
        elif echo "$said" | grep -Eq '^=[[:space:]]*none[[:space:][:punct:]]*$'; then
            why_="none with no reason"
        else
            continue
        fi
        echo "  $name: $why_ (asked by $f): $(owes_question "$k")"
    done
}
# By hand, read only: `--owes <path>...` for a plan; `--owes [--body <file>]` for this branch against
# origin/main; `--owes --pr <n>` for a pull request. Exit 1 when a line is missing.
owes_by_hand() {
    body=
    pr_=
    while [ $# -gt 0 ]; do
        case $1 in
            --body) body=${2:?--body <file>}; shift 2 ;;
            --pr) pr_=${2:?--pr <number>}; shift 2 ;;
            -*) echo "merge-gate.sh --owes [--body <file>] [--pr <n>] [<path>...]" >&2; exit 2 ;;
            *) break ;;
        esac
    done
    if [ $# -gt 0 ]; then
        owed=$(printf '%s\n' "$@" | owes_of)
    else
        tip=HEAD
        if [ -n "$pr_" ]; then
            git fetch -q origin "refs/pull/$pr_/head"
            tip=$(git rev-parse FETCH_HEAD)
            body=$(mktemp)
            trap 'rm -f "$body"' EXIT
            gh pr view "$pr_" --json body --jq .body >"$body"
        fi
        from_=$(git merge-base "${AGENT_FLEET_MERGE_BASE:-origin/main}" "$tip")
        owed=$(git diff --no-renames --name-only "$from_" "$tip" | owes_of "$from_" "$tip")
    fi
    [ $# -eq 0 ] ||
        echo "by the paths alone; a new command or flag, or a serde field, in any file owes onboarding, documents or roll back too" >&2
    if [ -z "$body" ]; then
        echo "$owed" | while IFS="$(printf '\t')" read -r k f; do
            [ -z "$k" ] || echo "$(echo "$k" | tr '-' ' '): asked by $f: $(owes_question "$k")"
        done
        return 0
    fi
    missing=$(owes_missing "$owed" "$body")
    [ -z "$missing" ] || { printf 'the body lacks:\n%s\n' "$missing"; return 1; }
    echo "the body answers every line owed"
}
if [ "${1-}" = --owes ]; then
    shift
    owes_by_hand "$@"
    exit
fi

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

# For the test runs alone, never for the gate's own git work: the tests' clones start no upkeep of
# git's own (#2306), by the file of the tree that is tested. git passes over a file that is missing.
no_upkeep="GIT_CONFIG_SYSTEM=$tree/tests/no-upkeep.gitconfig"

# A clock time in front (UTC): a lot's log says when each step and side ran. Nothing reads a line by
# its start.
step() { echo "$(date -u +%T) merge gate: $*"; }
now() { date +%s; }
fail() { echo "MERGE GATE: $*" >&2; exit 1; }
# cargo <args>, its output kept in the log; a failure says what failed.
build() {
    what=$1
    [ "${2-}" != --no-run ] || what="$1 --no-run"
    step "cargo $what"
    : >"$log"
    from=$(now)
    front cargo "$@" >"$log" 2>&1 || {
        "$here/gate-report.sh" "$log" >&2
        echo "the whole output: $log" >&2
        fail "cargo $what failed on the merge result"
    }
    step "cargo $what took $(($(now) - from))s"
}
# Steps beside the others (#2696): the board's WebKit tests and the fold
# of the replay. Each writes `$logs/$n.<step>.side.log`, and
# `<exit> <seconds>` to `.rc` when it ends.
sides=
# The long steps in front, by pid: they run in the background too, as sh answers a TERM sent to
# it alone only once the command it waits for in front has ended.
fronts=
front() {
    "$@" &
    fronts=$!
    front_rc=0
    wait "$fronts" || front_rc=$?
    fronts=
    return "$front_rc"
}
# side <step> <program> <args>...: the program is the step's own process, so a TERM reaches it.
side() {
    s=$1
    shift
    rm -f "$logs/$n.$s.rc"
    (
        c=
        trap '[ -z "$c" ] || { kill "$c" && wait "$c"; } 2>/dev/null; exit 143' TERM
        from=$(now)
        "$@" >"$logs/$n.$s.side.log" 2>&1 </dev/null &
        c=$!
        rc=0
        wait "$c" || rc=$?
        echo "$rc $(($(now) - from))" >"$logs/$n.$s.rc"
    ) &
    eval "pid_$s=\$!"
    sides="$sides $s"
}
# Waits for the step $1 and sets `rc` and `took`. A step that left no result is a refusal.
await_side() {
    eval "p=\$pid_$1"
    wait "$p" 2>/dev/null || :
    left=
    for s in $sides; do [ "$s" = "$1" ] || left="$left $s"; done
    sides=$left
    [ -f "$logs/$n.$1.rc" ] || {
        tail -n 20 "$logs/$n.$1.side.log" >&2
        fail "the $1 step ended with no result"
    }
    read -r rc took <"$logs/$n.$1.rc"
}
# No step is left running when the gate ends, whatever ends it. The steps not judged yet are
# said as stopped, never as failed: a batch blames by the words of a failure.
stop_sides() {
    [ -n "$sides$fronts" ] || return 0
    # Not to end by our own signal: the gate keeps the exit code of its refusal.
    trap '' TERM
    pids=$fronts
    for p in $fronts; do kill "$p" 2>/dev/null || :; done
    for s in $sides; do
        [ -f "$logs/$n.$s.rc" ] || step "stopped: the $s step"
        eval "p=\$pid_$s"
        pids="$pids $p"
        kill "$p" 2>/dev/null || :
    done
    # Where the gate leads its process group (`agent-fleet merge` starts it so), what the steps
    # started goes too. Elsewhere there is no such group, and this does nothing.
    kill -s TERM -- "-$$" 2>/dev/null || :
    i=0
    while [ "$i" -lt 10 ]; do
        running=
        for p in $pids; do ! kill -0 "$p" 2>/dev/null || running="$running $p"; done
        [ -n "$running" ] || break
        sleep 1
        i=$((i + 1))
    done
    for p in ${running:-}; do kill -9 "$p" 2>/dev/null || :; done
    wait 2>/dev/null || :
    sides=
    fronts=
}
# The copy of the merge result's program goes too: it is large, and can be built again.
trap 'stop_sides; rm -f "$logs/$n.merged"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
# Where the test step's time went, from the logs $@: the compile, and each test binary of 10 s or
# more.
slow() {
    awk -v at="$(date -u +%T) " '/Finished `test` profile/ { sub(/.* in /, ""); if ($0 + 0 > 1 || /m /) print at "merge gate: compiling the tests took " $0; next }
        $1 == "Running" { bin = $2 == "unittests" ? $3 : $2 }
        /^test result:/ && $NF + 0 >= 10 { print at "merge gate: " bin " ran " $NF }' "$@"
}
flaky_issue=${AGENT_FLEET_GATE_FLAKY_ISSUE:-2536}
# What the second run has to say, printed last: `agent-fleet merge` shows the end of the output.
second=
say_second() {
    second="$second$(date -u +%T) $1
"
}
# The failed tests of the red run whose whole output is $1, as `<target>\t<test>` lines. Fails
# unless cargo names, for every red target, as many tests as its result line counts: a test
# program that crashed or was killed has none.
failed_tests() {
    awk '
        /^ *Running / { n = 0; list = 0; count = 0 }
        /^failures:$/ { n = 0; list = 1; next }
        list && /^    [A-Za-z0-9_:]+$/ { name[++n] = $1; next }
        list && /^$/ { next }
        { list = 0 }
        /^test result: FAILED\. / { for (i = 2; i <= NF; i++) if ($i == "failed;") count = $(i - 1) }
        /^error: test failed, to rerun pass `/ {
            target = $0; sub(/^[^`]*`/, "", target); sub(/`.*/, "", target)
            if (count > 0 && count == n) {
                named[target] = 1
                for (i = 1; i <= n; i++) print target "\t" name[i]
            }
            count = 0; n = 0
        }
        /^error: [0-9]+ targets? failed:$/ { final = 1; next }
        final && /^    `.*`$/ {
            target = $0; sub(/^ *`/, "", target); sub(/`$/, "", target)
            total++
            if (!(target in named) || target !~ /^--(lib|(bin|test) [A-Za-z0-9_-]+)$/) bad = 1
            next
        }
        { final = 0 }
        END { exit bad || !total }
    ' "$1"
}
# The files of the test $2 of the target $1; nothing when they are not found. A unit test's is
# the longest part of its path that is a file, and for a file of tests also the module above it.
test_files() {
    case $1 in
    "--test "*)
        t=${1#--test }
        [ ! -f "tests/$t.rs" ] || echo "tests/$t.rs"
        [ ! -d "tests/$t" ] || git ls-files "tests/$t"
        ;;
    *)
        path=$2
        while case $path in *::*) true ;; *) false ;; esac do
            path=${path%::*}
            d=src/$(echo "$path" | sed 's|::|/|g')
            for f in "$d.rs" "$d/mod.rs"; do
                [ -f "$f" ] || continue
                echo "$f"
                case ${path##*::} in *tests*)
                    up=${d%/*}
                    for above in "$up.rs" "$up/mod.rs"; do [ ! -f "$above" ] || echo "$above"; done
                    [ "$up" != src ] || echo src/main.rs
                    ;;
                esac
                return 0
            done
        done
        ;;
    esac
}
# Why the failed tests in the file $1 get no second run; nothing when they do.
no_second_run() {
    count=$(wc -l <"$1")
    [ "$count" -le 3 ] || { echo "$((count)) tests failed, more than 3"; return; }
    command -v timeout >/dev/null 2>&1 || { echo "no \`timeout\` on this machine"; return; }
    changed=$(git diff --name-only "$base_tip" HEAD)
    if echo "$changed" | grep -Eq '^(tests/[^/]+/|\.cargo/|build\.rs$|Cargo\.(toml|lock)$)'; then
        echo "these PRs change what the tests share or are built from"
        return
    fi
    while IFS="$tab" read -r target name; do
        files=$(test_files "$target" "$name")
        [ -n "$files" ] || { echo "no file found for $name"; return; }
        for f in $files; do
            ! echo "$changed" | grep -qxF "$f" || { echo "$name is in $f, which these PRs change"; return; }
        done
    done <"$1"
}
# One comment on the list's issue for the tests in the file $1, which the second run $2.
list_flaky() {
    repo=${pr%#*}
    before=$(timeout 60 gh issue view "$flaky_issue" --repo "$repo" --json comments \
        --jq '.comments[] | select((.createdAt | fromdate) > now - 604800) | .body' </dev/null 2>/dev/null) || {
        before=
        say_second "merge gate: could not read issue #$flaky_issue: whether a test was listed before is not known"
    }
    prs=
    for m in ${stack:-$n}; do prs="$prs #${m%%:*}"; done
    body=
    while IFS="$tab" read -r target name; do
        body="$body- \`$target $name\`: $2 the second run, load ${load%%[ ,]*}, $(date -u +%Y-%m-%d),$prs
"
        ! echo "$before" | grep -qF "\`$target $name\`:" ||
            say_second "merge gate: listed twice in 7 days: $name: open an issue with an owner"
    done <"$1"
    timeout 60 gh issue comment "$flaky_issue" --repo "$repo" --body "$body" </dev/null >/dev/null 2>&1 ||
        say_second "merge gate: could not list the second run in issue #$flaky_issue"
}
# What the test $1 said when it failed, from $log, which holds the first run before the second: the
# first lines of its message, each cut, as the gate's last 4 KiB hold three tests of them.
first_words() {
    awk -v head="---- $1 stdout ----" '
        $0 == head { on = 1; next }
        on && (/^---- / || /^failures:$/) { exit }
        on && NF { print "    " substr($0, 1, 250); if (++n == 4) exit }
    ' "$log"
}
# A second run of the failed tests of the red runs in $@, their whole output in $log after it.
# Returns whether all of them passed.
second_run() {
    tab=$(printf '\t')
    list="$logs/$n.failed"
    : >"$list"
    why=
    for out in "$@"; do
        failed_tests "$out" >>"$list" || why="a red test program does not name its failed tests"
        [ "$out" = "$log" ] || cat "$out" >>"$log"
    done
    [ -n "$why" ] || why=$(no_second_run "$list")
    if [ -n "$why" ]; then
        step "no second run: $why"
        return 1
    fi
    step "second run of $(($(wc -l <"$list"))) failed test(s), by themselves"
    until_s=$(($(now) + ${AGENT_FLEET_GATE_RETRY_SECS:-300}))
    result=passed
    for target in $(cut -f1 "$list" | sort -u | tr ' ' '#'); do
        target=$(echo "$target" | tr '#' ' ')
        names=$(awk -F "$tab" -v t="$target" '$1 == t { print $2 }' "$list")
        want=$(($(echo "$names" | wc -l)))
        left=$((until_s - $(now)))
        again="$logs/$n.again"
        # shellcheck disable=SC2086
        { [ "$left" -gt 0 ] &&
            front env "$no_upkeep" timeout -k 10 "$left" cargo test $target -- --exact --test-threads=1 $names >"$again" 2>&1 </dev/null &&
            grep -q "^test result: ok\. $want passed;" "$again"; } || result=failed
        [ ! -f "$again" ] || cat "$again" >>"$log"
        rm -f "$again"
    done
    list_flaky "$list" "$result"
    while IFS="$tab" read -r target name; do
        say_second "merge gate: $result on a second run: $target $name"
        # A red one has its words in the gate's report already.
        [ "$result" != passed ] || second="$second$(first_words "$name")
"
    done <"$list"
    rm -f "$list"
    [ "$result" = passed ]
}
# The machine's load before the tests add to it, and the live tmux tests' tool.
before_tests() {
    # The machine's load before the tests add to it: two gates' times compare only at like load.
    load=$(uptime | sed 's/.*load average[s]*: *//')
    step "load at the start of the test step: $load"
    # Not refused: a host without tmux could merge nothing, and the PR's CI runs those tests.
    tmux -V >/dev/null 2>&1 || step "tmux is missing on this host: the live tmux tests are skipped here"
}
# The whole suite, after its compile: `two_hosts`, one test of half a minute that mostly waits,
# runs beside every other test binary (#1790).
run_tests() {
    before_tests
    build test --no-run
    slow "$log"
    start_fold
    others=--bins
    for f in tests/*.rs tests/*/main.rs; do
        [ -f "$f" ] || continue
        name=${f#tests/}
        name=${name%/main.rs}
        name=${name%.rs}
        [ "$name" = two_hosts ] || others="$others --test $name"
    done
    beside_args=
    [ ! -f tests/two_hosts.rs ] || beside_args="--test two_hosts -- $skip"
    # Every target runs: a second run of the failed tests must not stand for ones never run.
    test_step "$others -- $skip" "$beside_args"
}
# `cargo test` with the arguments $1, and beside it with $2 when given. Both are waited for, and
# either refuses.
test_step() {
    step "cargo test"
    from=$(now)
    beside="$logs/$n.two_hosts.log"
    pid=
    if [ -n "$2" ]; then
        # shellcheck disable=SC2086
        env "$no_upkeep" cargo test --no-fail-fast $2 >"$beside" 2>&1 &
        pid=$!
    fi
    failed=
    # shellcheck disable=SC2086
    env "$no_upkeep" cargo test --no-fail-fast $1 >"$log" 2>&1 &
    main=$!
    fronts="$pid $main"
    wait "$main" || failed=$log
    if [ -n "$pid" ]; then
        wait "$pid" || failed="$failed $beside"
    fi
    fronts=
    if [ -n "$failed" ]; then
        # Read before the second run adds to the log.
        report=$(for out in $failed; do "$here/gate-report.sh" "$out"; done)
        # shellcheck disable=SC2086
        second_run $failed || {
            echo "$report" >&2
            echo "the whole output: $log" >&2
            printf %s "$second" >&2
            fail "cargo test failed on the merge result"
        }
    fi
    step "cargo test took $(($(now) - from))s"
    # A short check whose names match nothing would pass having proved nothing.
    ran=$(cat "$log" ${pid:+"$beside"} | awk '/^test result:/ { n += $4 } END { print n + 0 }')
    if [ -n "${meant:-}" ] && [ "$ran" = 0 ]; then
        fail "cargo test failed on the merge result: no test ran where $meant were meant"
    fi
    if [ -n "$second" ]; then
        # A name of its own: a later gate of this PR does not write over these words.
        kept="$logs/$n.$(date -u +%m%d-%H%M%S).flaky.log"
        mv "$log" "$kept"
        say_second "merge gate: the whole output of both runs: $kept"
    else
        slow "$log" ${pid:+"$beside"}
    fi
    rm -f "$beside"
}

# What the short check always runs, whatever changed: test programs of tests/, and unit tests by
# their whole name. tests/merge_gate_script.rs fails when a name here no longer exists.
guard_targets='module_pairs program_names forge_gate readme_diagrams'
guard_tests='
event::tests::committed_schema_is_current
remote_pane::tests::who_can_read_is_said_in_the_same_words_in_the_docs
cli::remote_board::tests::the_docs_say_what_init_says
cli::tests::the_start_page_names_the_programs_the_code_knows
cli::tests::each_command_and_flag_of_the_setup_guide_exists
cli::tasks::tests::the_help_and_the_shipped_texts_show_the_context_example
'
# The module of the source file $1 as the test names start.
module_of() {
    case $1 in
    src/main.rs) echo "tests::" ;;
    *) m=${1#src/}; m=${m%.rs}; m=${m%/mod}; echo "$m::" | sed 's|/|::|g' ;;
    esac
}
# `<included file> <source that includes it>`, a line each, for the merge result's sources.
includes() {
    git grep -E -o 'include_(str|bytes)!\("[^"]+"\)' -- src tests 2>/dev/null | awk '
        { at = index($0, ":"); by = substr($0, 1, at - 1); what = substr($0, at + 1)
          sub(/^[^"]*"/, "", what); sub(/".*/, "", what)
          dir = by; sub(/\/[^\/]*$/, "", dir); n = split(dir "/" what, part, "/"); top = 0
          for (i = 1; i <= n; i++)
              if (part[i] == "..") top--; else if (part[i] != ".") path[++top] = part[i]
          full = path[1]; for (i = 2; i <= top; i++) full = full "/" path[i]
          print full " " by }'
}
# The files that name the script $1: in src/, tests/ and build.rs, and those of the scripts and
# workflows that call it. A script another script calls is named by what names that one too.
named_by() {
    todo=$1
    done_=
    while [ -n "$todo" ]; do
        s=${todo%% *}
        case $todo in *" "*) todo=${todo#* } ;; *) todo= ;; esac
        case " $done_ " in *" $s "*) continue ;; esac
        done_="$done_ $s"
        for by in $(git grep -lF -e "${s##*/}" -- src tests build.rs scripts .github 2>/dev/null); do
            case $by in
            "$s") ;;
            scripts/*) todo="${todo:+$todo }$by" ;;
            *) echo "$by" ;;
            esac
        done
    done | sort -u
}
# Adds to pick's `sources` and `targets` what runs for the files that name $1; `named` lists them.
run_named() {
    named=$(named_by "$1")
    for b in $named; do
        case $b in
        src/*.rs) sources="$sources $b" ;;
        tests/*/main.rs) t=${b#tests/}; targets="$targets ${t%/main.rs}" ;;
        tests/*/*) why="$1 is named by $b, which the tests share" ;;
        tests/*.rs) t=${b#tests/}; targets="$targets ${t%.rs}" ;;
        .github/*) targets="$targets ci_workflow" ;;
        build.rs) why="$1 is named by build.rs" ;;
        esac
    done
}
# Sorts the changed files into `sources` (whose unit tests run) and `targets` (of tests/), or sets
# `why`, the reason for the whole suite.
pick() {
    why=
    sources=
    targets=$guard_targets
    table=$(includes)
    for f in $(git -c core.quotepath=off diff --no-renames --name-only "$base_tip" HEAD); do
        by=$(echo "$table" | awk -v f="$f" '$1 == f { print $2 }')
        for b in $by; do
            case $b in
            src/*.rs) sources="$sources $b" ;;
            tests/*/*) why="$f is read by $b, which the tests share" ;;
            tests/*.rs) b=${b#tests/}; targets="$targets ${b%.rs}" ;;
            esac
        done
        case $f in
        src/*.rs) sources="$sources $f" ;;
        tests/*/main.rs) t=${f#tests/}; [ ! -f "$f" ] || targets="$targets ${t%/main.rs}" ;;
        tests/*/*) why="$f is shared by the tests of tests/" ;;
        tests/*.rs) t=${f#tests/}; [ ! -f "$f" ] || targets="$targets ${t%.rs}" ;;
        # A list a test reads (`tests/*.txt`): the tests that name it. No code naming it: all.
        tests/*)
            run_named "$f"
            case $named in *.rs*) ;; *) [ -n "$by" ] || why="$f is named by no test" ;; esac ;;
        # The guard of the schema covers it.
        schema/*) ;;
        # A workflow or an action runs every test of the workflows, as one may build the name it
        # reads, and the tests that name it.
        .github/*)
            for t in tests/*workflow*.rs; do
                [ ! -f "$t" ] || { t=${t#tests/}; targets="$targets ${t%.rs}"; }
            done
            run_named "$f" ;;
        # The gate's own: what decides what runs and what is red.
        scripts/merge-gate* | scripts/gate-report.sh | scripts/webkit-gate.sh | scripts/lint-agents.sh)
            why="$f is the gate's own" ;;
        # Any other script runs the tests that name it (#2696); one nothing names is like a doc.
        scripts/*)
            run_named "$f"
            [ -n "$named" ] || step "no test names $f" ;;
        Cargo.* | build.rs | .cargo/* | programs/*) why="$f changes what is built or run" ;;
        # Workspaces of their own, which no run of this gate tests; web/ has the step above.
        desktop/* | mobile/* | web/*) step "no test here for $f" ;;
        src/*) [ -n "$by" ] || why="$f is in src/ and no source includes it" ;;
        docs/* | *.md) [ -n "$by" ] || step "no test reads $f beyond the guards" ;;
        *) [ -n "$by" ] || why="$f is not mapped to a test" ;;
        esac
    done
}
# Whether $1 is a file of src/platform/ that src/platform.rs compiles only on another system than
# this one: its tests are not there to run, in no suite here.
other_system() {
    case $1 in src/platform/*.rs) ;; *) return 1 ;; esac
    file_of=${1#src/platform/}
    case $(uname -s) in Linux) here_os=linux ;; Darwin) here_os=macos ;; *) here_os=other ;; esac
    # The line above `mod <name>;` says for which system it is.
    over=$(grep -B1 -xF "mod ${file_of%.rs};" src/platform.rs 2>/dev/null | grep 'cfg(.*target_os')
    case $over in
    '') return 1 ;;
    *"not("*) case $over in *"\"$here_os\""*) return 0 ;; *) return 1 ;; esac ;;
    *) case $over in *"\"$here_os\""*) return 1 ;; *) return 0 ;; esac ;;
    esac
}
# The short check: the guards, the unit tests of `sources` and the programs `targets`. A source
# with tests that the names do not show runs the whole suite instead.
short_tests() {
    wanted=
    for t in $(printf '%s\n' $targets | sort -u); do wanted="$wanted --test $t"; done
    build test --no-run --bin agent-fleet $wanted
    slow "$log"
    start_fold
    # shellcheck disable=SC2086
    all=$(cargo test -q --bin agent-fleet -- --list $skip 2>"$log" </dev/null) ||
        { cat "$log" >&2; fail "cargo test failed on the merge result: the tests cannot be listed"; }
    all=$(echo "$all" | sed -n 's/: test$//p')
    names=
    for t in $guard_tests; do
        echo "$all" | grep -qxF "$t" || fail "the guard test $t is not there: mend the list in merge-gate.sh"
        names="$names $t"
    done
    for f in $(printf '%s\n' $sources | sort -u); do
        m=$(module_of "$f")
        own=$(echo "$all" | awk -v m="$m" 'index($0, m) == 1')
        if [ -n "$own" ]; then
            step "tests of $f: $(($(echo "$own" | wc -l))) under $m"
            names="$names $(echo "$own" | tr '\n' ' ')"
        elif other_system "$f"; then
            step "$f is of another system: its tests run only on main's run there"
        elif [ -f "$f" ] && grep -Eq '^[[:space:]]*#\[(tokio::)?test[](]' "$f"; then
            step "whole suite: $f has tests and none is named $m"
            run_tests
            return
        else
            step "$f has no test of its own"
        fi
    done
    names=$(printf '%s\n' $names | sort -u | tr '\n' ' ')
    meant=$(($(echo "$names" | wc -w)))
    step "running $meant unit tests and the test programs:$(echo "$wanted" | sed 's/ --test//g')"
    before_tests
    test_step "--bin agent-fleet -- --exact $names" "$wanted -- $skip"
}
# Whether GitHub has passed the very tree this run would test (#2696): one PR, its head holds the
# base tip, so the merge result is the head's tree, and every check the base requires passed at
# that head. Anything unclear is no.
github_passed() {
    one=${stack:-$n:$head}
    case $one in *" "*) return 1 ;; esac
    m=${one%%:*}
    h=${one#*:}
    git merge-base --is-ancestor "$base_tip" "$h" || return 1
    [ "$(git rev-parse 'HEAD^{tree}')" = "$(git rev-parse "$h^{tree}")" ] || return 1
    # A change of what checks or builds: GitHub's green was made by the PR's own version of it.
    ! git diff --no-renames --name-only "$base_tip" HEAD |
        grep -Eq '^(\.github|scripts|\.agent-fleet|\.cargo)/|(^|/)(Cargo\.(toml|lock)|build\.rs)$' || return 1
    command -v timeout >/dev/null 2>&1 || return 1
    repo=${pr%#*}
    base=$(timeout 60 gh pr view "$m" --repo "$repo" --json baseRefName --jq .baseRefName </dev/null) &&
        need=$(timeout 60 gh api "repos/$repo/branches/$base" \
            --jq '.protection.required_status_checks.contexts[]' </dev/null) &&
        got=$(timeout 60 gh pr checks "$m" --repo "$repo" --required --json name,bucket \
            --jq '.[] | .bucket + " " + .name' </dev/null) || return 1
    [ -n "$need" ] && echo "$got" | grep -q '^pass ' || return 1
    ! echo "$got" | grep -Evq '^(pass|skipping) ' || return 1
    while IFS= read -r c; do
        echo "$got" | grep -qxF -e "pass $c" -e "skipping $c" || return 1
    done <<EOF
$need
EOF
    # Read last: a push during the reads above shows here.
    [ "$(timeout 60 gh pr view "$m" --repo "$repo" --json headRefOid --jq .headRefOid </dev/null)" = "$h" ]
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
    # -f: a tree somebody deleted left its record. No prune: that also takes the record of a tree
    # another git is adding in this checkout, and its add fails (#2997).
    git worktree add -q -f --detach "$tree" "$base_tip"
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

# What the change owes (#2836), before anything is built: each PR's body answers for its own files.
# By the base's own table, so a PR cannot take a row from its own check.
# owes_gate <pr> <from> <to>
owes_gate() {
    owed=$(git diff --no-renames --name-only "$2" "$3" | owes_of "$2" "$3")
    [ -n "$owed" ] || return 0
    step "what #$1 owes: $(echo "$owed" | cut -f1 | tr '\n' ' ')"
    said_=$(gh pr view "$1" --repo "${pr%#*}" --json body --jq .body </dev/null) ||
        fail "cannot read the body of #$1"
    missing=$(printf '%s\n' "$said_" | owes_missing "$owed" /dev/stdin)
    [ -z "$missing" ] || {
        printf 'the body of #%s lacks:\n%s\n' "$1" "$missing" >&2
        # A batch blames a PR by the words `tripped on the merge result` (src/merge/stack.rs).
        fail "what #$1 owes tripped on the merge result: its body does not say it (above): add a line \`<name>: <answer>\` for each to its body, \`none, <reason>\` where nothing is owed; by hand: scripts/merge-gate.sh --owes --pr $1"
    }
}
if [ -z "$stack" ]; then
    owes_gate "$n" "$base_tip" HEAD
else
    commits=$(git rev-list --reverse --first-parent "$base_tip..$head")
    for m in $stack; do
        c=$(echo "$commits" | head -n 1)
        commits=$(echo "$commits" | tail -n +2)
        owes_gate "${m%%:*}" "$c^" "$c"
    done
fi

# The reducer replay (#1052). What it is run for: the list in the base tip and the one in the merge
# result together, so a PR can add to the list its own gate reads and never take from it (#2714).
reducer=$({ git show "$base_tip:scripts/replay-files.txt" 2>/dev/null || :
    git show HEAD:scripts/replay-files.txt 2>/dev/null || :; } |
    sed -e '/^#/d' -e '/^$/d' -e 's/\./\\./g' -e 's/[^/]$/&$/' | sort -u | paste -sd'|' -)
# No list at all: every file.
if [ -n "$reducer" ]; then reducer="^($reducer)"; else reducer=.; fi
replay_wanted() {
    [ -n "${AGENT_FLEET_REPLAY_DB:-}" ] &&
        git diff --name-only "$base_tip" HEAD | grep -Eq "$reducer"
}
# Whether the base tip's program waits for its fold.
based=
# The base tip's tree, checked out for its build.
prepare_old() {
    step "reducer touched: replaying the event log against the base tip"
    old="$(dirname "$tree")/merge-gate.replay"
    if [ ! -e "$old/.git" ]; then
        git worktree add -q -f --detach "$old" "$base_tip"
    fi
    trim "$old"
    (cd "$old" && git checkout -q -f --detach "$base_tip" && git clean -qfd) ||
        fail "cannot build the base tip for the replay"
}
build_base() {
    front sh -c 'cd "$1" && exec cargo build -q' sh "$old" ||
        fail "cannot build the base tip for the replay"
}
# One program is kept (#2696): the merged one of the last gate that passed, as the next gate's base
# program where its base is the very tree that was built. Beside it, in `.key`, what it is taken by.
kept="$(dirname "$tree")/merge-gate.program"
built_key=
# What the program that cargo makes of the tree $1 depends on, run in a checkout of that tree. The
# commit and the number built into the program differ under one tree; the fold reads neither.
program_key() {
    echo "tree $1"
    echo "command cargo build"
    echo "toolchain $(rustc -vV 2>/dev/null | tr '\n' ' ')"
    echo "env $(env | grep -E '^(CARGO_[A-Z0-9_]*|RUSTC[A-Z0-9_]*|RUSTFLAGS|RUSTUP_TOOLCHAIN)=' | sort | git hash-object --stdin)"
}
# Why the kept program does not stand for a build of the base tip in $old; nothing when it does.
not_kept() {
    [ -f "$kept" ] && [ -f "$kept.key" ] || { echo "no program is kept"; return; }
    now_=$(cd "$old" && program_key "$(git rev-parse 'HEAD^{tree}')")
    for part in tree command toolchain env; do
        line=$(echo "$now_" | grep "^$part ")
        [ "$line" != "toolchain " ] || { echo "the toolchain cannot be read"; return; }
        [ "$(grep "^$part " "$kept.key")" = "$line" ] ||
            { echo "the kept program differs in its $part"; return; }
    done
    [ "$(grep '^program ' "$kept.key")" = "program $(git hash-object --no-filters "$kept")" ] ||
        echo "the kept file is not the one that was noted"
}
# Sets `base_program`: the kept one, else built.
base_ready() {
    why_=$(not_kept)
    if [ -z "$why_" ]; then
        base_program=$kept
        step "replay: the base program is the kept one, built from this very tree"
        return 0
    fi
    step "replay: $why_: building the base tip"
    from=$(now)
    build_base
    base_program="$old/target/debug/agent-fleet"
    step "replay: building the base tip took $(($(now) - from))s"
}
# Takes a copy of the merged program that was just built, and notes what it was built from.
copy_merged() {
    cp target/debug/agent-fleet "$logs/$n.merged" || fail "cannot copy the merge result's program"
    if git diff --quiet HEAD; then
        built_key=$(program_key "$(git rev-parse 'HEAD^{tree}')")
    else
        step "replay: the tree was changed: this program is not kept"
    fi
}
# Only after a pass. The note goes first and comes back last: cut short, nothing is taken.
keep_program() {
    [ -n "$built_key" ] || return 0
    rm -f "$kept.key"
    mv -f "$logs/$n.merged" "$kept" &&
        { echo "$built_key"; echo "program $(git hash-object --no-filters "$kept")"; } >"$kept.key.new" &&
        mv -f "$kept.key.new" "$kept.key" ||
        { step "replay: could not keep the merged program"; return 0; }
    step "replay: the merged program is kept for the next gate"
}
# The memory the fold beside the cargo steps asks for, in MB: the compile takes some 13 GB
# and the fold 9 (#2696, measured here), and 8 GB stay for the rest of the machine.
fold_min_mb=${AGENT_FLEET_GATE_FOLD_MIN_MB:-30720}
# The memory available now, in MB; nothing where it cannot be read.
free_mb() { awk '/^MemAvailable:/ { print int($2 / 1024) }' /proc/meminfo 2>/dev/null || :; }
# Once: the fold starts, on a copy of the merge result's program that no later build touches.
start_fold() {
    [ -n "$based" ] || return 0
    based=
    from=$(now)
    build build -q
    step "replay: building the merged program took $(($(now) - from))s"
    copy_merged
    step "replay: the fold starts"
    side fold "$logs/$n.merged" api replay "$AGENT_FLEET_REPLAY_DB" \
        --against "$base_program" --days "${AGENT_FLEET_REPLAY_DAYS:-7}"
}

skip=
while IFS= read -r t; do
    case $t in ''|'#'*) ;; *) skip="$skip --skip $t" ;; esac
done < "$here/merge-gate.known-failures"

mkdir -p "$logs"
find "$logs" -type f -name '*.log' -mtime +7 -delete
# What a killed gate left: the copy of a program is large.
find "$logs" -type f \( -name '*.merged' -o -name '*.rc' \) -mtime +0 -delete
# AGENTS.md rules (#1053), by the base's own script so a PR cannot weaken its check. The merge
# result's diff against the base tip is the PR's change. Always: GitHub ran the PR's own script.
step "lint-agents"
AGENTS_LINT_BASE=$base_tip "$here/lint-agents.sh" HEAD || fail "lint-agents tripped on the merge result"
if [ "${AGENT_FLEET_GATE_FULL:-}" != 1 ] && github_passed; then
    step "GitHub passed this very tree at the head of #$m: nothing is built or tested here"
else
    # The board page (#2113): before the build, as it takes seconds. A change of the web packages
    # or the theme runs five times.
    changed=$(git diff --name-only "$base_tip" HEAD)
    runs=
    if echo "$changed" | grep -Eq '^(src/board-next\.html$|web/)'; then
        runs=1
        if echo "$changed" | grep -Eq '^web/(package\.json$|bun\.lock$|src/theme/)'; then runs=5; fi
    fi
    build fmt --check
    if [ -n "${runs:-}" ]; then
        step "the board page changed: WebKit, $runs run(s), beside the cargo steps"
        side webkit sh "$here/webkit-gate.sh" "$runs" "$logs/$n.webkit"
    fi
    # Both programs of the replay first, so that the fold runs beside clippy, the compile and the
    # tests and is not the last to end. In the chain of builds, not beside it: with WebKit beside,
    # two builds at once took more memory than the machine often has free. Short of memory, the
    # merged program is built and the fold started after the compile of the tests.
    if replay_wanted; then
        prepare_old
        base_ready
        based=1
        free=$(free_mb)
        if [ "${free:-0}" -ge "$fold_min_mb" ]; then
            step "replay: ${free:-0} MB available: the fold runs beside the other steps"
            start_fold
        else
            step "replay: ${free:-0} MB available, under $fold_min_mb: the fold starts after the compile"
        fi
    fi
    # No `cargo build` before these: `cargo test` builds the binary too, and alone it does that while
    # it compiles the tests. The first red stops the fold.
    build clippy --all-targets -- -D warnings
    if [ "${AGENT_FLEET_GATE_FULL:-}" = 1 ]; then
        step "whole suite: AGENT_FLEET_GATE_FULL is set"
        run_tests
    else
        pick
        if [ -n "$why" ]; then
            step "whole suite: $why"
            run_tests
        else
            short_tests
        fi
    fi
fi
# The fold and WebKit, where they ran beside the tests.
folded=
case " $sides " in *" fold "*)
    await_side fold
    folded=$rc
    out=$(cat "$logs/$n.fold.side.log")
    echo "$out"
    step "replay: folding the log both ways took ${took}s"
    ;;
esac
case " $sides " in *" webkit "*)
    await_side webkit
    if [ "$rc" = 0 ]; then
        cat "$logs/$n.webkit.side.log"
    else
        # Beside the compile and the tests it may miss a time limit: its word counts alone.
        step "WebKit was red beside the other steps: one run by itself"
        front sh "$here/webkit-gate.sh" "$runs" "$logs/$n.webkit" || exit 1
    fi
    ;;
esac
rm -f "$log"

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
if replay_wanted; then
    # Not folded beside the tests: nothing was built above, as GitHub's run stood for it.
    if [ -z "$folded" ]; then
        prepare_old
        from=$(now)
        front cargo build -q || fail "cannot build the merge result for the replay"
        copy_merged
        base_ready
        from=$(now)
        folded=0
        out=$(target/debug/agent-fleet api replay "$AGENT_FLEET_REPLAY_DB" \
            --against "$base_program" --days "${AGENT_FLEET_REPLAY_DAYS:-7}" 2>&1) ||
            folded=$?
        echo "$out"
        step "replay: folding the log both ways took $(($(now) - from))s"
    fi
    # It exits 1 on a difference and on any error: only its "places differ" line is a difference.
    rc=$folded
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
keep_program
rm -f "$logs/$n."*.rc "$logs/$n."*.side.log
[ -z "$stack" ] || step "passed tree $(git rev-parse 'HEAD^{tree}')"
step "passed at $(git rev-parse --short HEAD)"
printf %s "$second" >&2
