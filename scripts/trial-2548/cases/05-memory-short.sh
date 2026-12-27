#!/bin/sh
# herdr's unit at MemoryMax=2G, a greedy program in a pane. Passes: it ends; the server and
# every stand-in keep their pid.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
unit_ctl set-property --runtime agent-fleet-herdr.service MemoryMax=2G MemorySwapMax=0
set_=$(same_set)
in_pane "$(new_pane)" 'python3 /opt/rig/greedy.py 3000; echo greedy-ended $? >/tmp/greedy'
check "the greedy program ended" within 60 r 'test -s /tmp/greedy'
check "nothing else ended" is "$(same_set)" "$set_"
row "greedy" "$(r 'cat /tmp/greedy')"
done_case
