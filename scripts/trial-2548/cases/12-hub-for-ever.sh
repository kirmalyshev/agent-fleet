#!/bin/sh
# The hub fails for ever with no end to the tries. Passes: it is still being tried; the rows
# say who speaks of it, and after how long.
. "$RIG/cases/lib.sh"
[ "$KIND" = system ] || { say "written for kind=system"; exit 2; }
check "the move" adopt
r "mkdir -p /run/systemd/system/agent-fleet-hub.service.d && printf '[Service]\nExecStart=\nExecStart=/bin/false\n' >/run/systemd/system/agent-fleet-hub.service.d/fail.conf && systemctl daemon-reload && systemctl restart agent-fleet-hub.service" || :
start=$(r 'date +%s')
sleep 60
check "not given up" r '! systemctl is-failed -q agent-fleet-hub.service'
row "restarts after 60 s" "$(r 'systemctl show agent-fleet-hub.service -p NRestarts --value')"
row "host's first line of it, seconds after" "$(r "journalctl -u agent-fleet-host --since=@$start -o short-unix --no-pager | grep -iE 'hub|connect|refused' | head -1" | awk -v s="$start" '{printf "%d: %s", $1-s, $0}' | head -c 200)"
row "a command says" "$(q 'timeout 20 agent-fleet ps 2>&1' | tail -2 | tr '\n' ' ')"
row "doctor says" "$(q 'timeout 20 agent-fleet doctor 2>&1' | grep -i hub | head -2 | tr '\n' ' ')"
done_case
