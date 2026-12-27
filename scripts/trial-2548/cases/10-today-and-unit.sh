#!/bin/sh
# env: AGENTS=1
# What a pane has today and lacks under the unit. Passes: the unit's pane allows no fewer open
# files. The rest is a table, today against unit, then commands with the user's manager down.
. "$RIG/cases/lib.sh"
probe='{ umask; id; for f in n u c l; do echo "-$f soft $(ulimit -S$f) hard $(ulimit -H$f)"; done; env | cut -d= -f1 | sort | tr "\n" " "; echo; } >'
probe_to() { in_pane "$(new_pane)" "$probe $1"; sleep 3; }
probe_to /tmp/today
check "the move" adopt
into_unit
probe_to /tmp/unit
r 'diff -y -W 200 /tmp/today /tmp/unit' | sed 's/^/ROW  pane today vs unit | /'
names() { r "grep -E '^[A-Z_]+( |\$)' $1 | tail -1 | tr ' ' '\n' | grep . | sort >$1.env"; }
names /tmp/today; names /tmp/unit
row "variables only today's pane has" "$(r 'comm -23 /tmp/today.env /tmp/unit.env' | tr '\n' ' ')"
row "variables only the unit's pane has" "$(r 'comm -13 /tmp/today.env /tmp/unit.env' | tr '\n' ' ')"
soft_n() { r "awk '/^-n /{print \$3}' $1"; }
check "open files not fewer" test "$(soft_n /tmp/unit)" -ge "$(soft_n /tmp/today)"
r "systemctl mask --runtime user@1000.service; systemctl stop user@1000.service"
for c in 'agent-fleet ps' 'agent-fleet run --heavy -- true' 'agent-fleet doctor' 'systemctl --user is-active default.target' 'systemd-run --user --scope true' 'ssh-add -l' 'git -C ~/co fetch -q'; do
    row "manager down: $c" "$(q "timeout 30 $c 2>&1; echo rc=\$?" | grep -v '^ *$' | tail -2 | tr '\n' ' ')"
done
done_case
