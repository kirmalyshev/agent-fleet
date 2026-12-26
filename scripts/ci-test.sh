#!/bin/sh
# The whole `cargo test`, for CI's Linux job (#1563): every binary is built once, then the tests of
# tests/ run beside those of the crate's binary, whose tests mostly wait. Every test binary runs,
# and any failure fails the script, as does, on a pull request, a test that runs for over 60 s, and
# a file or folder the tests leave in their TMPDIR (#2306). On a push that is named and not red: a
# red `main` holds every merge, and no pull request can show what `two_hosts` leaves.
#
# A few binaries of tests/ run in the job `setup-e2e` instead: the tests of tests/ ended this job
# about 8 s after the unit tests (#1563). `ci-test.sh elsewhere` runs those, under the same checks,
# and without an argument every other file of tests/ runs, so a new one runs here.
set -eu
elsewhere="dev_clean"
tests=
if [ "${1:-}" = elsewhere ]; then
    # Nothing to run beside them: they are the run in front, whose output shows as it comes.
    first=
    for t in $elsewhere; do first="$first --test $t"; done
else
    first=--bins
    for f in tests/*.rs; do
        t=$(basename "$f" .rs)
        case " $elsewhere " in *" $t "*) ;; *) tests="$tests --test $t" ;; esac
    done
    cargo test --no-run
fi
log=$(mktemp)
binlog=$(mktemp)
passed=$(mktemp)
# The tests' own TMPDIR, empty: what is in it afterwards, a test left behind.
left=$(mktemp -d)
# Under `set -e` a failure here would end the trap and turn a green run red, saying nothing.
trap 'rm -f "$log" "$binlog" "$passed"; chmod -R u+rwX "$left" || true; rm -rf "$left" || true' EXIT
export TMPDIR="$left"
others=
if [ -n "$tests" ]; then
    # Split on purpose: one `--test <name>` for each file.
    # shellcheck disable=SC2086
    cargo test --no-fail-fast $tests >"$log" 2>&1 &
    others=$!
fi
failed=0
# Through `tee`, so that a run cut by its time limit has shown what it ran. A pipe hides the
# status: only a success leaves a mark, and no mark is a failure.
# shellcheck disable=SC2086
{ if cargo test --no-fail-fast $first 2>&1; then echo ok >"$passed"; fi; } | tee "$binlog"
[ -s "$passed" ] || failed=1
if [ -n "$others" ]; then
    wait "$others" || failed=1
    echo "--- the tests of tests/ ---"
    cat "$log"
fi
if [ -n "$(ls -A "$left")" ]; then
    level=error
    if [ "${GITHUB_EVENT_NAME:-}" = push ]; then level=warning; fi
    echo "::$level::the tests left these in their TMPDIR. A test takes away what it makes: hold a tempfile::TempDir for as long as the folder is used."
    ls -A "$left" | head -40
    if [ "$level" = error ]; then failed=1; fi
fi
# The job ends with its slowest test, on every pull request: one that waits out a limit goes in
# green and costs each of them a minute (#1563). A pull request is red for it; a push is not, since
# there `two_hosts` runs too, up to 51 s on a slow runner, and a red `main` holds every merge.
slow=$(sed -n 's/^test \(.*\) has been running for over 60 seconds$/\1/p' "$binlog" "$log")
if [ -n "$slow" ] && [ "${GITHUB_EVENT_NAME:-}" != push ]; then
    for t in $slow; do
        echo "::error::$t ran for over 60 s. Find what it waits for: the test job of every PR ends with its slowest test."
    done
    failed=1
fi
exit "$failed"
