#!/bin/sh
# What stopping herdr's unit does to work that outlived a pane. Rows for process and mixed.
# Passes: after a start every session is resumed once (none held by a survivor).
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
in_pane "$(new_pane)" 'nohup setsid sleep 3001 >/dev/null 2>&1 & nohup sleep 3002 >/dev/null 2>&1 & sleep 3003 &'
sleep 2; ids=$(ids_known)
unit_ctl stop agent-fleet-herdr.service
sleep 5
for n in 3001 3002 3003; do row "sleep $n after stop" "$(r "pgrep -fx 'sleep $n' >/dev/null && echo alive || echo ended")"; done
row "stand-ins left" "$(standins | count)"
unit_ctl start agent-fleet-herdr.service
check "every session resumed once" within 120 back_once "$ids"
done_case
