#!/bin/sh
# env: RIG_KEEP=
# A restart of the container stands for the reboot, nobody signing in. Passes: one herdr, one
# hub, one host, each in its unit; every session resumed once. Row: the old panes.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
ids=$(ids_known)
KILLED=$(date +%s)
check "restart" reboot_rig
sleep 30
for w in hub host; do
    check "one $w" is "$(daemons $w | count)" 1
    check "$w is in its unit" in_unit "$(daemons $w | head -1)" $w
done
check "one herdr server" is "$(servers | count)" 1
check "every session resumed once" returned "$ids"
row "panes after" "$(q "herdr $(herdr_s) pane list" | head -c 300)"
done_case
