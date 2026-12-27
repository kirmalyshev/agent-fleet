#!/bin/sh
# A unit that fails for ever under five tries (kind=system). Passes: it ends up failed, and the
# log says why. Row: whether doctor names it.
. "$RIG/cases/lib.sh"
[ "$KIND" = system ] || { say "written for kind=system"; exit 2; }
check "the move" adopt
for u in herdr hub; do
    r "mkdir -p /run/systemd/system/agent-fleet-$u.service.d && printf '[Unit]\nStartLimitIntervalSec=300\nStartLimitBurst=5\n[Service]\nExecStart=\nExecStart=/bin/false\nRestartSteps=0\nRestartSec=1\n' >/run/systemd/system/agent-fleet-$u.service.d/fail.conf && systemctl daemon-reload && systemctl restart agent-fleet-$u.service" || :
    check "$u gives up within 60 s" within 60 r "systemctl is-failed -q agent-fleet-$u.service"
    row "$u says" "$(unit_log agent-fleet-$u | grep -iE 'start-limit|too quickly|Failed with' | tail -1)"
done
row "doctor says" "$(q 'timeout 20 agent-fleet doctor 2>&1' | grep -iE 'herdr|hub|service|unit' | head -3 | tr '\n' ' ')"
done_case
