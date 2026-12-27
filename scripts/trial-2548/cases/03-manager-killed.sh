#!/bin/sh
# The user's manager killed, then killed with herdr. Passes by kind: system and middle: user@
# is active again; system: herdr never ended in the first round, and the user bus answers
# afterwards. user: rows only.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
socks() { r "find /run/user/1000 -type s 2>/dev/null | sort | tr '\n' ' '"; }
who() { printf 'user@=%s herdr=%s hub=%s host=%s' "$(r 'systemctl is-active user@1000.service')" "$(servers | tr '\n' ',')" "$(daemons hub | tr '\n' ',')" "$(daemons host | tr '\n' ',')"; }
for round in manager manager-and-herdr; do
    before=$(who); was=$(socks); srv=$(server)
    m=$(r 'systemctl show user@1000.service -p MainPID --value')
    if [ "$round" = manager ]; then r "kill -9 $m"; else r "kill -9 $m $srv"; fi
    row "$round: before" "$before"
    row "$round: sockets before" "$was"
    for t in 1 5 15 40; do sleep "$t"; row "$round: after another $t s" "$(who)"; done
    row "$round: sockets after" "$(socks)"
    if [ "$KIND" != user ]; then
        check "$round: user@ is active again" r 'systemctl is-active -q user@1000.service'
    fi
    if [ "$KIND" = system ]; then
        if [ "$round" = manager ]; then check "herdr never ended" is "$(server)" "$srv"; fi
        check "$round: the user bus answers" q 'systemctl --user is-system-running | grep -qE "running|degraded"'
    fi
done
done_case
