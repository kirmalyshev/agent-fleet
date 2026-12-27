#!/bin/sh
# Passes: exactly one server afterwards, whoever started it; every session resumed once.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
ids=$(ids_known); s=$(herdr_s)
docker exec -d -u t -w /home/t -e TERM=xterm "$N" bash -c "$BIN while :; do script -qfc 'herdr $s' /dev/null >/dev/null 2>&1; sleep 0.2; done"
sleep 3
r "kill -9 $(server)"
sleep 20
check "one server, not two" is "$(servers | count)" 1
row "who won (group of the server)" "$(cgroup "$(server)")"
check "every session resumed once" within 120 back_once "$ids"
done_case
