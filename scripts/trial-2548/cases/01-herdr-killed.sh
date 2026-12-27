#!/bin/sh
# Passes: a NEW server within 30 s, in the unit's group; every session resumed once.
# Run with kill=process and kill=mixed: one row each for a person's own nohup work.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
in_pane "$(new_pane)" 'nohup sleep 3000 >/dev/null 2>&1 &'
sleep 2; ids=$(ids_known); old=$(server)
r "kill -9 $old"
check "a new server within 30 s" within 30 new_of server "$old"
check "it is in herdr's unit" in_unit "$(server)" herdr
check "every session resumed once, within 120 s" within 120 back_once "$ids"
row "nohup work of a person after the kill" "$(r "pgrep -fx 'sleep 3000' >/dev/null && echo alive || echo ended")"
row "resumed / known" "$(ids_resumed | count) / $(echo "$ids" | count)"
done_case
