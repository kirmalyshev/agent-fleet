#!/bin/sh
# env: RIG_KEEP=
# A person without root: run with kind=user. Rows: what is there after a restart with linger,
# after the manager is killed, and after a restart without linger. Passes: with linger, all three.
. "$RIG/cases/lib.sh"
[ "$KIND" = user ] || { say "run me with kind=user"; exit 2; }
check "the move" adopt
up() { printf 'herdr=%s hub=%s host=%s' "$(servers | count)" "$(daemons hub | count)" "$(daemons host | count)"; }
check "restart, linger on" reboot_rig; sleep 30
row "linger on, after restart" "$(up)"
check "all three are back" is "$(up)" "herdr=1 hub=1 host=1"
r "kill -9 \$(systemctl show user@1000.service -p MainPID --value)"; sleep 30
row "manager killed" "$(up) user@=$(r 'systemctl is-active user@1000.service')"
r 'loginctl disable-linger t'; check "restart, linger off" reboot_rig; sleep 30
row "linger off, nobody signed in" "$(up)"
done_case
