#!/bin/sh
# As t: herdr started by hand, hub and host as loops in two of its panes, stand-in agents.
set -eu
. /etc/rig/env
export LANG=C.UTF-8 SHELL=/bin/bash PATH=/usr/local/bin:/usr/bin:/bin XDG_RUNTIME_DIR=/run/user/1000
export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
git config --global user.email t@t; git config --global user.name t; git config --global init.defaultBranch main
r=$HOME/co
git init -q $r && cd $r
echo go >README; git add -A; git commit -qm x
# The made-up origin is a copy of the checkout: nothing is ever sent to it from here.
git clone -q --bare $r $HOME/origin.git; git remote add origin $HOME/origin.git; git fetch -q origin
agent-fleet init >/dev/null
cfg=$(dirname "$(find $HOME -name fleet.toml -path '*agent-fleet*' | head -1)")
cat >$cfg/fleet.toml <<T
session = "$SESSION"
brief = "brief.md"
max_load_per_core = 100.0
[comeback]
start = true
[profiles.pretend]
kind = "claude"
prefix = "t-"
[[rules]]
profile = "pretend"
T
echo go >$cfg/brief.md
s="--session $SESSION"; [ "$SESSION" != default ] || s=
mkdir -p $HOME/.config/herdr
printf '[session]\nresume_agents_on_restore = false\n' >>$HOME/.config/herdr/config.toml
setsid herdr $s server </dev/null >$HOME/herdr.log 2>&1 &
i=0; until herdr $s workspace list >/dev/null 2>&1; do i=$((i + 1)); [ $i -lt 100 ] || exit 1; sleep 0.2; done
pane() { herdr $s workspace create --cwd $HOME --label "$1" --no-focus | python3 -c 'import json,sys; print(json.load(sys.stdin)["result"]["root_pane"]["pane_id"])'; }
hub_pane=$(pane hub)
herdr $s pane run "$hub_pane" 'while :; do agent-fleet hub; sleep 2; done'
sleep 3
host_pane=$(pane host)
printf 'hub_pane=%s\nhost_pane=%s\n' "$hub_pane" "$host_pane" >$HOME/panes
herdr $s pane run "$host_pane" "while :; do agent-fleet host --session $SESSION --herdr-socket \"\$HERDR_SOCKET_PATH\" --host-name rig; sleep 2; done"
sleep 3
agent-fleet repo add --host-name rig --no-forge t/co $r >/dev/null
i=1
while [ $i -le ${AGENTS:-10} ]; do
    agent-fleet spawn t/co --title "a$i" --name "t-a$i" --host-name rig --host rig --as agent:rig/$SESSION/trial --no-queue 2>&1 | tail -1 | tee -a $HOME/spawned
    i=$((i + 1))
done
sleep 5
# The programs themselves: a spawn's lines come in no one order.
up=$(pgrep -f '^/usr/local/lib/standin/node /usr/local/lib/standin/claude' | grep -c . || :)
[ "$up" = "${AGENTS:-10}" ] || { echo "only $up of ${AGENTS:-10} agents came up: not a result" >&2; exit 1; }
