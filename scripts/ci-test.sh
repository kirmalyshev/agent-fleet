#!/bin/sh
# The whole `cargo test`, for CI's Linux jobs (#1563), in the part its argument names:
#   ci-test.sh bins       the tests of the crate's binary (job `test`)
#   ci-test.sh files      every file of tests/ but those below (job `test-files`)
#   ci-test.sh elsewhere  those below (job `setup-e2e`)
# Every test binary runs, and any failure fails the script, as does, on a pull request, a test that
# runs for over 60 s, and a file or folder the tests leave in their TMPDIR (#2306). On a push that
# is named and not red: a red `main` holds every merge, and no pull request can show what
# `two_hosts` leaves.
#
# A new file of tests/ runs in `files`.
set -eu
elsewhere="dev_clean setup_tmux_again"
run=
case "${1:-}" in
bins)
    # Every test binary is built, not these alone: the cache this job saves is the other jobs'.
    cargo test --no-run
    run=--bins
    ;;
files)
    for f in tests/*.rs; do
        t=$(basename "$f" .rs)
        case " $elsewhere " in *" $t "*) ;; *) run="$run --test $t" ;; esac
    done
    ;;
elsewhere)
    for t in $elsewhere; do run="$run --test $t"; done
    ;;
*)
    echo "usage: $0 bins|files|elsewhere" >&2
    exit 2
    ;;
esac
log=$(mktemp)
shown=$(mktemp)
# The tests' own TMPDIR, empty: what is in it afterwards, a test left behind.
left=$(mktemp -d)
# Under `set -e` a failure here would end the trap and turn a green run red, saying nothing.
trap 'rm -f "$log" "$shown"; chmod -R u+rwX "$left" || true; rm -rf "$left" || true' EXIT
export TMPDIR="$left"
failed=0
# Split on purpose: one `--test <name>` for each file.
# shellcheck disable=SC2086
cargo test --no-fail-fast $run >"$log" 2>&1 &
tests=$!
# Shown as it comes, so that a run cut by its time limit has shown what it ran. Read from the file,
# not a pipe: a process a test leaves would hold a pipe open, and the job with it.
tail -n +1 -f --pid="$tests" "$log" | tee "$shown"
wait "$tests" || failed=1
# `tail` can end with its process gone and the last line unread (#1563): what it did not show.
tail -c +"$(($(wc -c <"$shown") + 1))" "$log"
# A run killed in the middle of a line: what is said next starts its own.
[ -z "$(tail -c 1 "$log")" ] || echo
if [ -n "$(ls -A "$left")" ]; then
    level=error
    if [ "${GITHUB_EVENT_NAME:-}" = push ]; then level=warning; fi
    echo "::$level::the tests left these in their TMPDIR. A test takes away what it makes: hold a tempfile::TempDir for as long as the folder is used."
    # Whose it is shows in what it holds and when it was last changed (#2511): time (UTC), bytes
    # and path, no contents. Each leftover first, then what is in them, 3 deep; 40 lines in all.
    listed() { TZ=UTC0 find "$left" "$@" -printf '%TY-%Tm-%TdT%TH:%TM:%TS %s %P\n' 2>/dev/null | sort -k3; }
    { listed -mindepth 1 -maxdepth 1; listed -mindepth 2 -maxdepth 4; } |
        sed 's/\.[0-9]* /Z /' | head -40
    if [ "$level" = error ]; then failed=1; fi
fi
# The job ends with its slowest test, on every pull request: one that waits out a limit goes in
# green and costs each of them a minute (#1563). A pull request is red for it; a push is not, since
# there `two_hosts` runs too, up to 51 s on a slow runner, and a red `main` holds every merge.
slow=$(sed -n 's/^test \(.*\) has been running for over 60 seconds$/\1/p' "$log")
if [ -n "$slow" ] && [ "${GITHUB_EVENT_NAME:-}" != push ]; then
    for t in $slow; do
        echo "::error::$t ran for over 60 s. Find what it waits for: the test job of every PR ends with its slowest test."
    done
    failed=1
fi
exit "$failed"
