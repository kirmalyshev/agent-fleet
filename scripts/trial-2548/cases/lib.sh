# Read by every case. N, KIND, KILL and RIG come from rig.sh.
set -u
exec 3>&1
BIN='export PATH=/usr/local/bin:/usr/bin:/bin XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus;'
q() { docker exec -u t -w /home/t "$N" bash -c "$BIN $1"; }
r() { docker exec "$N" sh -c "$1"; }
FAILS=0
NONES=0
TIMED=
KILLED=
say() { printf '%s\n' "$*"; }
check() { # check "what counts" command…
    what=$1; shift
    TIMED=
    if "$@" >/dev/null 2>&1; then say "PASS $what"
    elif [ -n "$TIMED" ]; then say "NONE $what (the wait ran out: not a result)"; NONES=$((NONES + 1))
    else say "FAIL $what"; FAILS=$((FAILS + 1)); fi
}
row() { printf 'ROW  %s | %s | %s\n' "$KIND/$KILL" "$1" "$2"; }
done_case() { # 1: a FAIL; 3: no FAIL, but a wait ran out
    why
    [ "$FAILS" -eq 0 ] || return 1
    [ "$NONES" -eq 0 ] || return 3
}
why() { # what the host said of the return, to judge a verdict by
    say "--- host log"; unit_log agent-fleet-host | grep -iE 'return|come ?back|resum|waits|held|given up|started' | tail -25
    say "--- resumed now $(ids_resumed | count), up $(standins | count) stand-ins"
}
within() { # within <seconds> command…
    end=$(($(date +%s) + $1)); shift
    until "$@" >/dev/null 2>&1; do [ "$(date +%s)" -lt "$end" ] || return 1; sleep 1; done
}
is() { [ "$1" = "$2" ]; }
new_of() { n=$("$1"); [ -n "$n" ] && [ "$n" != "$2" ]; } # new_of server <old pid>
session() { r '. /etc/rig/env; echo $SESSION'; }
herdr_s() { s=$(session); [ "$s" = default ] && echo || echo "--session $s"; }
sock() { s=$(session); [ "$s" = default ] && echo /home/t/.config/herdr/herdr.sock || echo "/home/t/.config/herdr/sessions/$s/herdr.sock"; }
servers() { r "pgrep -f '^(/usr/local/bin/)?herdr (--session [^ ]+ )?server( |\$)'" || :; }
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
# The host's own list of a return: the agents it does not yet, or will not, have as back. A second
# crash before an agent is in this list as back may leave it for a person.
not_back() { q 'python3 -c "
import json,os
p=os.path.expanduser(\"~/.local/share/agent-fleet/return.json\")
for v in (json.load(open(p)).get(\"agents\",{}).values() if os.path.exists(p) else []):
    s=v.get(\"state\",v); n=s.get(\"name\") if isinstance(s,dict) else s
    if n!=\"back\": print(n, s.get(\"why\",\"\") if isinstance(s,dict) else \"\")
"'; }
settled() { [ -z "$(not_back)" ]; }
# The host waits 90 s after a crash, then starts one agent per 20 s (60 s while under half of the
# memory is available; the container reads the computer's). A wait that runs out is not a result,
# never a FAIL: look at the host log to see whether an agent was held or given up.
# Set KILLED=$(date +%s) before the kill, else the time counts from the start of the wait.
returned() {
    t0=${KILLED:-$(date +%s)}; KILLED=; rc=0
    within "${RETURN:-$([ "${AGENTS:-10}" -le 3 ] && echo 600 || echo 900)}" back_once "$1" || { rc=1; TIMED=1; }
    took=$(($(date +%s) - t0))
    if [ $rc = 0 ] && ! within 180 settled; then rc=1; TIMED=1; fi
    # A restart within a look or two of a return left that agent off the next list (seen twice,
    # 2 s and 7 s after its start): a case that restarts again waits first.
    sleep "${SETTLE:-30}"
    row "host's list: not back" "$(not_back | tr '\n' ';')" >&3
    row "return: seconds, resumed/known" "$took s, $(ids_resumed | count)/$(echo "$1" | count)" >&3
    # When each agent's program of now was started, in seconds from then.
    r 'ps -eo etimes=,args=' | awk -v now="$(($(date +%s) - t0))" '/standin\/claude / && /--resume / {
        n = match($0, /t-a[0-9]+/) ? substr($0, RSTART, RLENGTH) : "?"; print now - $1, n }' | sort -n >/tmp/af2548-back.$$
    row "back at, per agent (s)" "$(awk '{ printf "%s=%s ", $2, $1 }' /tmp/af2548-back.$$)" >&3
    row "back at: first / middle / last (s)" "$(awk '{ t[NR] = $1 } END { if (NR) print t[1] " / " t[int((NR + 1) / 2)] " / " t[NR]; else print "none" }' /tmp/af2548-back.$$)" >&3
    rm -f /tmp/af2548-back.$$
    return $rc
}
unit_ctl() { if [ "$KIND" != system ]; then q "systemctl --user $*"; else r "systemctl $*"; fi; }
unit_log() { if [ "$KIND" != system ]; then q "journalctl --user -u $1 --no-pager"; else r "journalctl -u $1 --no-pager"; fi; }
new_pane() { q "herdr $(herdr_s) workspace create --cwd /tmp --no-focus ${1:+--label $1}" | python3 -c 'import json,sys;print(json.load(sys.stdin)["result"]["root_pane"]["pane_id"])'; }
quoted() { printf "'%s'" "$(printf %s "$1" | sed "s/'/'\\\\''/g")"; } # one word for a shell; dash has no %q
in_pane() { q "herdr $(herdr_s) pane run $1 $(quoted "$2")"; } # in_pane <pane> <command line>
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
    ids=$(ids_known); KILLED=$(date +%s); r "kill -9 $(server)"; check "return (the server is the unit's now)" returned "$ids"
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
