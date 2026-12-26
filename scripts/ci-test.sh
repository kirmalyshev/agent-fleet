#!/bin/sh
# The whole `cargo test`, for CI's Linux job (#1563): every binary is built once, and the tests of
# tests/ start as soon as the program and their own binaries are there, while cargo still builds the
# crate's test program, the longest unit (12 to 15 s on a runner). Every test binary runs once, any
# failure fails the script, as does, on a pull request, a test that runs for over 60 s.
set -eu
# What `cargo test` gives a test it starts, and the tests read.
export CARGO_MANIFEST_DIR="$PWD"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
log=$tmp/others
binlog=$tmp/bins
# The programs of tests/, by the names cargo gives them, in the order it runs them.
wanted=$(for f in tests/*.rs; do basename "$f" .rs; done)

# Each after the other, as `cargo test` does, with its line before it.
run_others() {
    rc=0
    for name in $wanted; do
        exe=$(sed -n "s/^test true $name //p" "$tmp/built")
        echo "     Running tests/$name.rs ($exe)"
        "$exe" || rc=1
    done
    return "$rc"
}

ready() {
    grep -q '^bin false ' "$tmp/built" || return 1
    for name in $wanted; do
        grep -q "^test true $name " "$tmp/built" || return 1
    done
}

# A line for each program cargo has built, as it is built, and one when it is done. A message
# that reads otherwise gives no line, and then something below is missing and the script fails.
mkfifo "$tmp/messages"
cargo test --no-run --message-format=json-render-diagnostics |
    jq -r --unbuffered 'if .reason == "compiler-artifact" and .executable then
        "\(.target.kind[0]) \(.profile.test) \(.target.name) \(.executable)"
      elif .reason == "build-finished" then "finished \(.success)"
      else empty end' >"$tmp/messages" &
: >"$tmp/built"
others=
while read -r line; do
    echo "$line" >>"$tmp/built"
    if [ -z "$others" ] && ready; then
        run_others >"$log" 2>&1 &
        others=$!
    fi
done <"$tmp/messages"
grep -qx 'finished true' "$tmp/built" || { echo "ci-test: the build failed"; exit 1; }
[ -n "$others" ] || { echo "ci-test: cargo did not name the program and every file of tests/"; exit 1; }
for name in $(sed -n 's/^test true \([^ ]*\) .*/\1/p' "$tmp/built"); do
    [ -f "tests/$name.rs" ] || { echo "ci-test: the test binary $name is run by nothing here"; exit 1; }
done
failed=0
# Through `tee`, so that a run cut by its time limit has shown what it ran. A pipe hides the
# status: the word in the log says it.
{ cargo test --no-fail-fast --bins 2>&1 || echo "ci-test: the crate's tests failed"; } | tee "$binlog"
! grep -qx "ci-test: the crate's tests failed" "$binlog" || failed=1
wait "$others" || failed=1
echo "--- the tests of tests/ ---"
cat "$log"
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
