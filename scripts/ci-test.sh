#!/bin/sh
# The whole `cargo test`, for CI's Linux job (#1563): every binary is built once, then the tests of
# tests/ run beside those of the crate's binary, whose tests mostly wait. The long binaries of
# tests/ run beside each other too, each in a run of its own; the rest share one. Every test
# binary runs, and any failure fails the script.
set -eu
# Binaries of tests/ that take some seconds or more. A name with no file in tests/ fails its run.
long="built_binary ci_workflow dev_clean dev_env two_hosts"
rest=
for f in tests/*.rs tests/*/main.rs; do
    [ -f "$f" ] || continue
    name=${f#tests/}
    name=${name%/main.rs}
    name=${name%.rs}
    case " $long " in
        *" $name "*) ;;
        *) rest="$rest --test $name" ;;
    esac
done
cargo test --no-run
logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
runs=
for name in $long; do
    cargo test --no-fail-fast --test "$name" >"$logs/$name" 2>&1 &
    runs="$runs $name:$!"
done
if [ -n "$rest" ]; then
    # shellcheck disable=SC2086
    cargo test --no-fail-fast $rest >"$logs/rest" 2>&1 &
    runs="$runs rest:$!"
fi
failed=0
cargo test --no-fail-fast --bins || failed=1
# Each run's output is printed whole, one after another, once it has ended.
for run in $runs; do
    status=ok
    wait "${run#*:}" || { status=FAILED; failed=1; }
    echo "--- tests/: ${run%:*}: $status ---"
    cat "$logs/${run%:*}"
done
exit "$failed"
