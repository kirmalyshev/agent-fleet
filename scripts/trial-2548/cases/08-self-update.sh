#!/bin/sh
# The program replaced under hub and host, as an update does. Passes: the hub runs the new program
#; both units active. NOT yet known: whether a replaced file alone makes
# the host leave; the row says what it did.
. "$RIG/cases/lib.sh"
check "the move" adopt
h=$(hub_pid); o=$(daemons host)
r 'cp /usr/local/bin/agent-fleet /usr/local/bin/.new && echo >>/usr/local/bin/.new && mv /usr/local/bin/.new /usr/local/bin/agent-fleet'
# The hub starts the new file in place (same pid): what it runs is then the file at its path.
runs_new() { [ "$(r "stat -L -c %i /proc/$h/exe")" = "$(r 'stat -c %i /usr/local/bin/agent-fleet')" ]; }
check "the hub runs the new program within 90 s" within 90 runs_new
row "hub pid" "$([ "$(hub_pid)" = "$h" ] && echo "same, restarted in place" || echo new)"
row "the hub says" "$(unit_log agent-fleet-hub | grep -E 'replaced|not follow|cannot' | tail -2 | tr '\n' ' ')"
row "host after a replaced program" "$([ "$(daemons host)" = "$o" ] && echo same || echo new)"
row "exit codes" "$(unit_log agent-fleet-hub | grep -E 'status=|code=' | tail -2 | tr '\n' ' ')"
check "both units active" unit_ctl is-active agent-fleet-hub.service agent-fleet-host.service
done_case
