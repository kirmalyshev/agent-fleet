# Read by every case. N, KIND, KILL and RIG come from rig.sh.
set -u
BIN='export PATH=/usr/local/bin:/usr/bin:/bin XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus;'
q() { docker exec -u t -w /home/t "$N" bash -c "$BIN $1"; }
r() { docker exec "$N" sh -c "$1"; }
FAILS=0
say() { printf '%s\n' "$*"; }
check() { # check "what counts" command…
    what=$1; shift
    if "$@" >/dev/null 2>&1; then say "PASS $what"; else say "FAIL $what"; FAILS=$((FAILS + 1)); fi
}
row() { printf 'ROW  %s | %s | %s\n' "$KIND/$KILL" "$1" "$2"; }
done_case() { [ "$FAILS" -eq 0 ]; }
within() { # within <seconds> command…
    end=$(($(date +%s) + $1)); shift
    until "$@" >/dev/null 2>&1; do [ "$(date +%s)" -lt "$end" ] || return 1; sleep 1; done
}
is() { [ "$1" = "$2" ]; }
new_of() { n=$("$1"); [ -n "$n" ] && [ "$n" != "$2" ]; } # new_of server <old pid>
session() { r '. /etc/rig/env; echo $SESSION'; }
herdr_s() { s=$(session); [ "$s" = default ] && echo || echo "--session $s"; }
sock() { s=$(session); [ "$s" = default ] && echo /home/t/.config/herdr/herdr.sock || echo "/home/t/.config/herdr/sessions/$s/herdr.sock"; }
servers() { r "pgrep -f '^(/usr/local/bin/)?herdr (--session [^ ]+ )?server\$'" || :; }
server() { servers | head -1; }
count() { grep -c . || :; }
daemons() { r "pgrep -f '^(/usr/local/bin/)?agent-fleet $1( |\$)'" || :; }
hub_pid() { daemons hub | head -1; }
cgroup() { r "cut -d: -f3 /proc/$1/cgroup"; }
in_unit() { cgroup "$1" | grep -q "agent-fleet-$2"; }
alive() { r "test -e /proc/$1"; }
standins() { r "pgrep -f '^/usr/local/lib/standin/node /usr/local/lib/standin/claude'" || :; }
# pid and start time of every process that must not change
same_set() { for p in $(standins) $(server); do r "awk '{print \$1\":\"\$22}' /proc/$p/stat"; done | sort; }
ids_known() { q 'python3 -c "import json;[print(v[\"id\"]) for v in json.load(open(\"/home/t/.local/share/agent-fleet/sessions.json\")).values()]"' | sort; }
ids_resumed() { r "ps -eo args" | sed -n 's#.*standin/claude .*--resume \([0-9a-f-]*\).*#\1#p' | sort; }
back_once() { [ "$(ids_resumed)" = "$1" ]; } # every session of before, each once
unit_ctl() { if [ "$KIND" != system ]; then q "systemctl --user $*"; else r "systemctl $*"; fi; }
unit_log() { if [ "$KIND" != system ]; then q "journalctl --user -u $1 --no-pager"; else r "journalctl -u $1 --no-pager"; fi; }
new_pane() { q "herdr $(herdr_s) workspace create --cwd /tmp --no-focus ${1:+--label $1}" | python3 -c 'import json,sys;print(json.load(sys.stdin)["result"]["root_pane"]["pane_id"])'; }
in_pane() { q "herdr $(herdr_s) pane run $1 $(printf '%q' "$2")"; } # in_pane <pane> <command line>
panes() { q '. ~/panes; echo $hub_pane $host_pane'; }
stop_pane_loop() { # stop_pane_loop <pane> <hub|host>: as a person, Ctrl-C until it is gone
    for _ in 1 2 3 4 5; do
        q "herdr $(herdr_s) pane send-keys $1 ctrl+c" >/dev/null 2>&1
        sleep 2
        [ -z "$(daemons "$2")" ] && return 0
    done
    return 1
}
start_pane_loop() { # the way back: the same line into the same pane
    case $2 in
    hub) in_pane "$1" 'while :; do agent-fleet hub; sleep 2; done' ;;
    host) in_pane "$1" "while :; do agent-fleet host --session $(session) --herdr-socket \"\$HERDR_SOCKET_PATH\" --host-name rig; sleep 2; done" ;;
    esac
}
up_one() { [ -n "$(daemons "$1")" ]; }
gone_one() { [ -z "$(daemons "$1")" ]; }
move_one() { # move_one <pane> <hub|host>
    stop_pane_loop "$1" "$2" || return 1
    unit_ctl enable --now "agent-fleet-$2.service" || return 1
    within 30 up_one "$2"
}
back_one() { # back_one <pane> <hub|host>
    unit_ctl disable --now "agent-fleet-$2.service"
    within 20 gone_one "$2"
    start_pane_loop "$1" "$2"
}
adopt() { # the move, steps 3 to 5, with no proofs: for the cases that start from units
    set -- $(panes)
    move_one "$1" hub && move_one "$2" host && unit_ctl enable --now agent-fleet-herdr.service
}
into_unit() { # the server started by hand is ended, so that the unit's own holds the panes
    ids=$(ids_known); r "kill -9 $(server)"; check "return (the server is the unit's now)" within 120 back_once "$ids"
}
reboot_rig() {
    docker restart "$N" >/dev/null
    i=0
    until docker exec "$N" systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'; do
        i=$((i + 1)); [ $i -lt 150 ] || return 1; sleep 0.2
    done
    docker exec "$N" systemd-run --quiet --on-active=1h systemctl halt
}
# In the VM (vm.sh) the same words go over ssh, on stdin so that nothing is quoted twice.
if [ -n "${VM:-}" ]; then
    r() { printf '%s\n' "$1" | docker exec -i "$N" ssh vm sudo sh; }
    q() { printf 'cd; %s %s\n' "$BIN" "$1" | docker exec -i "$N" ssh vm sudo -u t -H bash; }
    booted() { r 'systemctl is-system-running | grep -qE "running|degraded"'; }
    reboot_rig() { r 'systemctl reboot' || :; sleep 15; within 120 booted; }
fi
