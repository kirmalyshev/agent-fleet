#!/bin/sh
# The whole container short of memory. Passes: the greedy program is the one that ends; the
# server, the stand-in database and every stand-in keep their pid; no stand-in reads below 0.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
adj() { r "cat /proc/$1/oom_score_adj"; }
db=$(r 'systemctl show database.service -p MainPID --value')
row "oom_score_adj herdr/hub/host/database" "$(adj "$(server)")/$(adj "$(hub_pid)")/$(adj "$(daemons host | head -1)")/$(adj "$db")"
low=0
for p in $(standins); do a=$(adj "$p"); row "stand-in $p" "$a"; if [ "$a" -lt 0 ]; then low=1; fi; done
check "no stand-in is protected" is "$low" 0
set_=$(same_set)
in_pane "$(new_pane)" 'python3 /opt/rig/greedy.py 9000; echo $? >/tmp/greedy'
check "the greedy program ended" within 120 r 'test -s /tmp/greedy'
check "database stayed" alive "$db"
check "server and stand-ins stayed" is "$(same_set)" "$set_"
done_case
