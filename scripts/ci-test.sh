#!/bin/sh
# Measurement only: the tests on two machines, by module.
set -eu
cargo test --no-run
first="retire:: hub:: merge:: client:: cli:: sweep:: scan:: signal:: kill:: idle:: dev:: job:: replay:: handoff:: heavy:: orphanpr:: bench:: cache:: tick:: watch:: standing:: tests:: tmpdir:: scorecard:: shown:: wakes:: flow:: hostseal:: adopt:: agent_id:: broadcast:: held:: hog:: idle_state:: pane:: presence:: proof:: prs:: queued:: recommend:: restart:: retire_state:: run_mode:: stall:: stats:: tell:: top:: tree:: ui::"
# Exact names, chosen by the first part of the path: a filter alone matches anywhere in it.
names=$(cargo test --bins -- --list --format terse | sed -n 's/: test$//p' |
    awk -F:: -v part="$PART" -v first="$first" '
        BEGIN { n = split(first, m, " "); for (i = 1; i <= n; i++) { sub(/::$/, "", m[i]); one[m[i]] = 1 } }
        (part == 1) == ($1 in one)')
if [ "$PART" = 1 ]; then
    exec cargo test --no-fail-fast --bins -- --exact $names
fi
log=$(mktemp)
trap 'rm -f "$log"' EXIT
cargo test --no-fail-fast --test '*' >"$log" 2>&1 &
others=$!
failed=0
cargo test --no-fail-fast --bins -- --exact $names || failed=1
wait "$others" || failed=1
cat "$log"
exit "$failed"
