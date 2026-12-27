#!/bin/sh
# herdr's live handoff under the unit (socket method server.live_handoff, nothing downloaded).
# Passes: agents keep their pids; the unit is active beside the new server; a kill of THAT
# server brings the next one and every session back once. NOT yet known: its params.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
old=$(server); before=$(standins | sort)
row "handoff answers" "$(q "python3 -c 'import socket,json;s=socket.socket(socket.AF_UNIX);s.settimeout(20);s.connect(\"$(sock)\");s.sendall((json.dumps({\"id\":\"h\",\"method\":\"server.live_handoff\",\"params\":{}})+chr(10)).encode());print(s.recv(4000).decode().strip()[:300])'" 2>&1 | tail -1)"
sleep 10
row "herdr processes after the handoff" "$(r "ps -eo pid,args" | grep -E "[h]erdr .*server" | tr '\n' ';')"
check "a new server" new_of server "$old"
check "every agent kept its pid" is "$(standins | sort)" "$before"
check "the unit is active" unit_ctl is-active -q agent-fleet-herdr.service
row "new server's group; the unit's last line" "$(cgroup "$(server)"); $(unit_log agent-fleet-herdr | tail -1 | cut -c1-200)"
ids=$(ids_known); check "there is a server to kill" test -n "$(server)"
r "kill -9 $(server)"; sleep 5
check "after a kill of the handed-off server: the next, all back" returned "$ids"
done_case
