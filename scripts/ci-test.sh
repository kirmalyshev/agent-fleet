#!/bin/sh
# Measurement only: the tests on two machines, by module.
set -eu
cargo test --no-run
first="retire:: hub:: merge:: client:: cli:: sweep:: scan:: signal:: kill:: idle:: dev:: job:: replay:: handoff:: heavy:: orphanpr:: bench:: cache:: tick:: watch:: standing:: tests:: tmpdir:: scorecard:: shown:: wakes:: flow:: hostseal:: adopt:: agent_id:: broadcast:: held:: hog:: idle_state:: pane:: presence:: proof:: prs:: queued:: recommend:: restart:: retire_state:: run_mode:: stall:: stats:: tell:: top:: tree:: ui::"
if [ "$PART" = 1 ]; then
    exec cargo test --no-fail-fast --bins -- $first
fi
skip=
for m in $first; do skip="$skip --skip $m"; done
log=$(mktemp)
trap 'rm -f "$log"' EXIT
cargo test --no-fail-fast --test '*' >"$log" 2>&1 &
others=$!
failed=0
cargo test --no-fail-fast --bins -- $skip || failed=1
wait "$others" || failed=1
cat "$log"
exit "$failed"
