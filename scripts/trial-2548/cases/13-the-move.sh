#!/bin/sh
# env: RIG_KEEP=
# Steps 0 to 6 with ten stand-ins. FAULT=3 or 4 breaks that step's unit, to try the way back;
# REBOOT=1 restarts between steps 4 and 5. Passes: every process the same before and after
# (without REBOOT; with it, every session resumed once); after a fault hub and host run in their panes again.
. "$RIG/cases/lib.sh"
[ "$KIND" = system ] || { say "written for kind=system"; exit 2; }
set -- $(panes); hp=$1; op=$2
# No command lists events: they are counted in the hub's own file, read only.
events() { q 'python3 -c "import sqlite3,os; print(sqlite3.connect(\"file:\"+os.path.expanduser(\"~/.local/share/agent-fleet/hub.db\")+\"?mode=ro\",uri=True).execute(\"select count(*) from events\").fetchone()[0])"'; }
set0=$(same_set); ev0=$(events); ids=$(ids_known)
row "step 0: stand-ins, events" "$(standins | count), $ev0"
check "the events are counted" test "$ev0" -gt 0
check "step 2: the units are there" unit_ctl cat agent-fleet-hub.service agent-fleet-herdr.service agent-fleet-host.service
r "systemd-analyze verify /etc/systemd/system/agent-fleet-*.service" || :
breaks() { r "mkdir -p /run/systemd/system/agent-fleet-$1.service.d && printf '[Service]\nExecStart=\nExecStart=/bin/false\nRestart=no\n' >/run/systemd/system/agent-fleet-$1.service.d/fault.conf && systemctl daemon-reload"; }
if [ "${FAULT:-}" = 3 ]; then breaks hub; fi
if [ "${FAULT:-}" = 4 ]; then breaks host; fi
if ! move_one "$hp" hub; then
    say "way back from 3"; back_one "$hp" hub
    check "the hub runs in its pane again" within 30 up_one hub
    check "every process the same" is "$(same_set)" "$set0"
elif ! { check "step 3: same events or more" test "$(events)" -ge "$ev0"; move_one "$op" host; }; then
    say "way back from 4"; back_one "$op" host; back_one "$hp" hub
    check "the hub runs in its pane again" within 30 up_one hub
    check "the host runs in its pane again" within 30 up_one host
    check "every process the same" is "$(same_set)" "$set0"
else
    sleep 20
    check "step 4: every process the same" is "$(same_set)" "$set0"
    if [ "${REBOOT:-}" = 1 ]; then check "restart between 4 and 5" reboot_rig; sleep 30; set0=$(same_set); fi
    unit_ctl enable --now agent-fleet-herdr.service
    sleep 5
    # After a reboot no herdr runs until its unit starts one: nothing to be unchanged.
    if [ "${REBOOT:-}" != 1 ]; then check "step 5: herdr's process unchanged" is "$(same_set)" "$set0"; fi
    if [ "${REBOOT:-}" = 1 ]; then
        check "every session resumed once" returned "$ids"
    else
        check "step 5: the unit says it waits" sh -c 'echo "$1" | grep -q waiting' - "$(unit_log agent-fleet-herdr)"
    fi
fi
done_case
