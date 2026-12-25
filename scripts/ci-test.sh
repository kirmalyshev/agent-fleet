#!/bin/sh
# The whole `cargo test`, for CI's Linux job (#1563): every binary is built once, then the tests of
# tests/ run beside those of the crate's binary, whose tests mostly wait. Every test binary runs,
# and any failure fails the script.
#
# A few binaries of tests/ run in the job `setup-e2e` instead: the tests of tests/ ended this job
# about 8 s after the unit tests (#1563). `ci-test.sh elsewhere` runs those, and without an argument
# every other file of tests/ runs, so a new one runs here.
set -eu
elsewhere="dev_clean"
if [ "${1:-}" = elsewhere ]; then
    set --
    for t in $elsewhere; do set -- "$@" --test "$t"; done
    cargo test --no-fail-fast "$@"
    exit
fi
tests=
for f in tests/*.rs; do
    t=$(basename "$f" .rs)
    case " $elsewhere " in *" $t "*) ;; *) tests="$tests --test $t" ;; esac
done
cargo test --no-run
log=$(mktemp)
trap 'rm -f "$log"' EXIT
# Split on purpose: one `--test <name>` for each file.
# shellcheck disable=SC2086
cargo test --no-fail-fast $tests >"$log" 2>&1 &
others=$!
failed=0
cargo test --no-fail-fast --bins || failed=1
wait "$others" || failed=1
echo "--- the tests of tests/ ---"
cat "$log"
exit "$failed"
