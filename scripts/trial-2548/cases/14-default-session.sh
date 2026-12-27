#!/bin/sh
# env: RIG_SESSION=default
# The fleet in herdr's default session beside a person's own window (#1901 c). Rows: what a
# crash does to the window; what happens when the person opens herdr first. Passes: one server.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
in_pane "$(new_pane mine)" 'sleep 3004'; sleep 1
r "kill -9 $(server)"; sleep 20
check "one server" is "$(servers | count)" 1
row "the person's window after the crash" "$(q 'herdr workspace list' | grep -o '"label":"mine"' || echo gone)"
row "its program" "$(r "pgrep -fx 'sleep 3004' >/dev/null && echo alive || echo ended")"
unit_ctl stop agent-fleet-herdr.service; sleep 2
docker exec -d -u t -w /home/t -e TERM=xterm "$N" bash -c "$BIN script -qfc herdr /dev/null >/dev/null 2>&1"
sleep 3; unit_ctl start agent-fleet-herdr.service; sleep 5
check "the person first: one server" is "$(servers | count)" 1
row "whose server (group)" "$(cgroup "$(server)")"
check "the unit waits" unit_ctl is-active -q agent-fleet-herdr.service
done_case
