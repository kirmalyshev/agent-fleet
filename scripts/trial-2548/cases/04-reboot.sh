#!/bin/sh
# env: RIG_KEEP=
# A restart of the container stands for the reboot, nobody signing in. Passes: one herdr, one
# hub, one host, each in its unit; every session resumed once. Row: the old panes.
. "$RIG/cases/lib.sh"
check "the move" adopt
into_unit
ids=$(ids_known)
# What the two files of a return hold as the restart comes (#2787): with SETTLE=0 it comes at once.
row "before restart: return.json" "$(q 'cat ~/.local/share/agent-fleet/return.json' | python3 -c 'import json,sys;print({k.split("/")[-1]:(v.get("state",v)) for k,v in json.load(sys.stdin)["agents"].items()})')"
row "before restart: mux-up.json" "$(q 'cat ~/.local/share/agent-fleet/mux-up.json' | python3 -c 'import json,sys;print(sorted(k.split("/")[-1] for k in json.load(sys.stdin)["agents"]))')"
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
