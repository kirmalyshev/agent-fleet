#!/bin/sh
# The whole `cargo test`, for CI's Linux job (#1563): every binary is built once, then the tests of
# tests/ run beside those of the crate's binary, whose tests mostly wait. Every test binary runs,
# and any failure fails the script.
set -eu
cargo test --no-run
log=$(mktemp)
trap 'rm -f "$log"' EXIT
cargo test --no-fail-fast --test '*' >"$log" 2>&1 &
others=$!
failed=0
cargo test --no-fail-fast --bins || failed=1
wait "$others" || failed=1
echo "--- the tests of tests/ ---"
cat "$log"
exit "$failed"
