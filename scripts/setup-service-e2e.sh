#!/bin/sh
# `agent-fleet setup --service` (#1901) under a real systemd, in a container of its own (2 GB,
# 2 CPUs, removed at the end): a new tmux fleet, stand-ins for the agent program and `gh`. The
# host's restart ends no agent; the hub or the host ended for memory comes back and the agents
# stay; after a restart of the whole container, with nobody signed in, hub, host and tmux are up;
# a hub that cannot start gives up and `setup --check` names it; `--remove` takes the units away.
# Needs docker and a binary that runs in the image (the default is this machine's Ubuntu).
# Usage: scripts/setup-service-e2e.sh <path to agent-fleet> [services|move|back]
# Without a group all three run side by side, each in a container and with a log of its own:
# `services` is all of the above, `move` a fleet in panes moving into services, `back` the way back
# and a move that is broken off.
set -eu
usage() { echo "usage: $0 <agent-fleet> [services|move|back]" >&2; exit 2; }
[ $# -eq 1 ] || [ $# -eq 2 ] || usage
if [ $# -eq 1 ]; then
  logs=$(mktemp -d)
  pids=
  for group in services move back; do
    (
      start=$(date +%s) status=0
      sh "$0" "$1" "$group" >"$logs/$group.log" 2>&1 || status=$?
      echo "$status $(($(date +%s) - start))" >"$logs/$group.end"
    ) &
    pids="$pids $!"
  done
  # A step that runs into its limit: say where each group that has not ended stands.
  cut_off() {
    for group in services move back; do
      [ -e "$logs/$group.end" ] && continue
      echo "setup-service-e2e $group: cut off; its last lines:" >&2
      tail -n 40 "$logs/$group.log" >&2 || true
    done
    kill $pids 2>/dev/null || true
    exit 1
  }
  trap cut_off INT TERM
  wait
  red=0
  for group in services move back; do
    read -r status took <"$logs/$group.end" || status=1 took=0
    if [ "$status" = 0 ]; then
      grep -E '^(==|kept:)' "$logs/$group.log" || true
      echo "setup-service-e2e $group: ok in ${took}s"
    else
      cat "$logs/$group.log"
      echo "setup-service-e2e $group: FAILED with $status after ${took}s" >&2
      red=1
    fi
  done
  rm -r "${logs:?}"
  exit $red
fi
group=$2
case $group in services | move | back) ;; *) usage ;; esac
fleet=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
image=${SETUP_SERVICE_IMAGE:-ubuntu:$(. /etc/os-release && echo "$VERSION_ID")}
name=af-service-e2e-$group-$$
out=$(mktemp)
end() {
  status=$?
  if [ $status -ne 0 ]; then
    docker exec "$name" sh -c 'journalctl --no-pager -n 60 _UID="$(id -u u)"' 2>/dev/null || true
  fi
  rm -f "$out"
  # SETUP_SERVICE_KEEP=1 leaves the container for a look.
  [ -n "${SETUP_SERVICE_KEEP:-}" ] && echo "kept: $name" >&2 ||
    docker rm -f "$name" >/dev/null 2>&1 || true
  exit $status
}
trap end EXIT
trap 'exit 1' INT TERM

docker run -d --name "$name" --memory 2g --memory-swap 2g --cpus 2 --cgroupns=private \
  --cap-add SYS_ADMIN --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
  --security-opt writable-cgroups=true --tmpfs /run --tmpfs /run/lock \
  -v "$fleet":/usr/local/bin/agent-fleet:ro "$image" sh -c '[ -x /usr/bin/systemctl ] || {
    apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq systemd \
      systemd-sysv dbus dbus-user-session libpam-systemd polkitd tmux git curl lsof python3 \
      >/dev/null; }; exec /sbin/init' >/dev/null

root() { docker exec -i "$name" "$@"; }
up() {
  for _ in $(seq 200); do
    case $(root systemctl is-system-running 2>/dev/null) in running | degraded) return 0 ;; esac
    sleep 3
  done
  echo "setup-service-e2e: the system did not come up" >&2
  return 1
}
up
root useradd -m -s /bin/bash u
# Not 1000 in every image: Ubuntu's has a user of its own there.
uid=$(root id -u u)

# The stand-ins call every program by its full path.
root sh -c 'mkdir -p /home/u/.local/bin; cat >/home/u/.local/bin/gh; chmod +x /home/u/.local/bin/gh' <<'GH'
#!/bin/sh
case "$1 $2" in "auth status") exit 0 ;; esac
echo '[]'
GH
root sh -c 'cat >/home/u/.local/bin/claude; chmod +x /home/u/.local/bin/claude' <<'CLAUDE'
#!/bin/bash
# The coordinator takes its role at its first brief and starts an agent.
case "$*" in
  "auth status") echo '{"loggedIn": true}'; exit 0 ;;
  --version) echo "1.0.0 (stand-in)"; exit 0 ;;
esac
first() {
  /usr/local/bin/agent-fleet role me root-coordinator
  [ -e "$HOME/spawned" ] && return
  : >"$HOME/spawned"
  /usr/local/bin/agent-fleet spawn o/r --title "First agent"
}
box() { printf '%s\n' '──────────────────────────────' '❯ ' '──────────────────────────────'; }
# A first message may name the brief's file (#3290): as the real one, it reads that file and
# keeps the line in its session file.
briefed() {
  case $1 in 'The file '*' is the brief the fleet gives you'*) ;; *) return 1 ;; esac
  brief=${1#The file }; brief=${brief%% is the brief the fleet gives you*}
  [ -r "$brief" ] || return 1
  sessions=${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$(pwd -P | /usr/bin/tr -c 'A-Za-z0-9\n' '-')
  /usr/bin/mkdir -p "$sessions" && printf '{"type":"user","timestamp":"%s","message":{"role":"user","content":"%s"}}\n' \
    "$(/usr/bin/date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" >>"$sessions/stand-in.jsonl"
}
for message; do :; done
turn() {
  /usr/bin/clear; printf '%s\n' "$1" '✻ Working… (esc to interrupt)'; box
  case " $args " in *" --name coordinator "*) first >>"$HOME/coordinator.log" 2>&1 & ;; esac
  /usr/bin/sleep 2; /usr/bin/clear; printf '%s\n' "$1"; box
}
args=$*
box
briefed "$message" && turn "$message"
while IFS= read -r line; do
  # The bash of a Mac (3.2) refuses a fraction: it would take a long prompt line by line.
  pause=0.2; [ "${BASH_VERSINFO[0]}" -ge 4 ] || pause=1
  while IFS= read -r -t "$pause" more; do line=$more; done
  turn "$line"
done
CLAUDE

# A repository whose origin reads as GitHub's and is a bare one here.
root sh -c 'cat >/home/u/ssh-here; chmod +x /home/u/ssh-here; chown -R u:u /home/u' <<'SSH'
#!/bin/sh
for last; do :; done
case "$last" in
  git-upload-pack*) exec /usr/bin/git upload-pack /home/u/origin.git ;;
  git-receive-pack*) exec /usr/bin/git receive-pack /home/u/origin.git ;;
esac
exit 1
SSH

user() {
  root su - u -c "export XDG_RUNTIME_DIR=/run/user/$uid LANG=C.UTF-8 ${proof:+AGENT_FLEET_TEST_PROOF_S=$proof}; PATH=\$HOME/.local/bin:\$PATH; $1"
}
# A retire is a person's (#2674): it runs at a terminal, which `script` gives.
person() { user "script -qec '$1' /dev/null </dev/null"; }
root systemctl start "user@$uid.service"
user 'git config --global core.sshCommand /home/u/ssh-here && git config --global ssh.variant simple &&
  git config --global user.name a && git config --global user.email a@example.com &&
  git init -q --bare -b main origin.git && git init -q -b main repo &&
  git -C repo remote add origin git@github.com:o/r.git &&
  git -C repo commit -q --allow-empty -m one && git -C repo push -q -u origin main'
# Its claude was told to trust the checkout, or `setup` would stop for the person.
user 'printf "{\"hasCompletedOnboarding\":true,\"projects\":{\"%s\":{\"hasTrustDialogAccepted\":true}}}" "$HOME/repo" >.claude.json'
# A busy machine under the container queues a spawn, the coordinator's own included.
user 'agent-fleet init >/dev/null &&
  sed -i "1i mux = \"tmux\"\nmax_load_per_core = 1000" .config/agent-fleet/fleet.toml'

fail() { echo "setup-service-e2e: $1" >&2; exit 1; }
# Empty: a service is watched for its real minute.
proof=
server() { user 'tmux -L agent-fleet-default display -p "#{pid}"'; }
units="agent-fleet-hub agent-fleet-host agent-fleet-tmux"
active() {
  for unit in $units; do
    user "systemctl --user is-active -q $unit" || fail "$unit is not active"
  done
}
answers() {
  for _ in $(seq 60); do
    user 'curl -sf -o /dev/null http://127.0.0.1:7710/' && return 0
    sleep 1
  done
  fail "the board does not answer"
}
# The agents' panes and the process in each.
panes() { user 'tmux -L agent-fleet-default list-panes -a -F "#{pane_id} #{pane_pid}"' | sort; }
main_pid() { user "systemctl --user show -p MainPID --value $1"; }

# The person's own tmux settings: none of them may count for the fleet's server.
user 'printf "%s\n" "set -g exit-empty on" "set -g base-index 5" \
  "set -g default-command \"sleep 1\"" >.tmux.conf'

# `setup --remove` asks in a terminal before it closes the coordinator: a tmux server of the
# person's own.
remove_with_yes() {
  user 'tmux -L person -f /dev/null new-session -d -x 200 -y 2000 -s p "bash --norc"'
  user 'tmux -L person send-keys -t p -l "agent-fleet setup --remove; echo ended-\$?"'
  user 'tmux -L person send-keys -t p Enter'
  screen() { user 'tmux -L person capture-pane -p -J -t p'; }
  soon() {
    for _ in $(seq 90); do screen | grep -q "$1" && return 0; sleep 1; done
    screen
    fail "never $2"
  }
  soon "Close it (yes/no)" "asked"
  user 'tmux -L person send-keys -t p -l yes'
  user 'tmux -L person send-keys -t p Enter'
  soon "^ended-" "ended"
  screen | grep -v '^$'
  screen | grep -q "^ended-0" || fail "--remove with yes failed"
  screen | grep -q "closed the coordinator's pane" || fail "the coordinator was not closed"
  for unit in $units; do
    user "test ! -e .config/systemd/user/$unit.service" || fail "$unit is still there"
  done
  ! user 'tmux -L agent-fleet-default list-sessions' >/dev/null 2>&1 || fail "a tmux server is left"
  user 'tmux -L person kill-server'
}

if [ $group = services ]; then
echo "== setup --service"
user 'cd repo && agent-fleet setup --service --agreed services --agreed work-without-asking --program claude </dev/null' >"$out" ||
  { cat "$out"; fail "setup --service failed"; }
cat "$out"
active
answers
user 'loginctl show-user u -p Linger --value' | grep -qx yes || fail "lingering is not on"
for _ in $(seq 60); do [ "$(panes | wc -l)" -ge 2 ] && break; sleep 2; done
before=$(panes)
[ "$(echo "$before" | wc -l)" -ge 2 ] || fail "no coordinator and agent: $before"

set_to() { user "tmux -L agent-fleet-default show -gv $1"; }
[ "$(set_to exit-empty) $(set_to base-index) $(set_to default-command)" = "off 0 " ] ||
  fail "tmux's service loaded ~/.tmux.conf"

coordinator=$(grep -o 'agent:[^ )]*/coordinator' "$out" | head -1)
[ -n "$coordinator" ] || fail "setup did not name the coordinator"

echo "== the host's service restarts"
user 'systemctl --user restart agent-fleet-host'
sleep 15
[ "$(panes)" = "$before" ] || fail "a host restart changed the panes: $(panes)"

echo "== the hub's and the host's own process, ended for memory"
for unit in agent-fleet-hub agent-fleet-host; do
  old=$(main_pid $unit)
  user "systemctl --user set-property --runtime $unit MemoryMax=2M MemorySwapMax=0"
  for _ in $(seq 30); do [ "$(main_pid $unit)" != "$old" ] && break; sleep 1; done
  user "systemctl --user set-property --runtime $unit MemoryMax=infinity MemorySwapMax=infinity"
  user "journalctl --user -u $unit --no-pager" | grep -q "oom-kill\|OOM killer" ||
    fail "$unit was not ended for memory"
  sleep 8
  user "systemctl --user reset-failed; systemctl --user start $unit"
  new=$(main_pid $unit)
  [ "$new" != 0 ] && [ "$new" != "$old" ] || fail "$unit did not come back"
  answers
  [ "$(panes)" = "$before" ] || fail "$unit ended for memory changed the panes: $(panes)"
done

echo "== the tmux server dies; a spawn asked for at once waits for the unit's server"
# What is left of the unit after its server is gone, and ignores being ended. Not a pane: this
# tmux puts each pane in a scope of its own, and what it runs itself stays in the unit's group.
user 'tmux -L agent-fleet-default run-shell -b "trap \"\" HUP TERM; exec sleep 20"'
sleep 1
root sh -c 'cat /proc/"$(pgrep -f "^sleep 20" | head -1)"/cgroup' | grep -q agent-fleet-tmux.service ||
  fail "nothing is left in the unit's group to hold it"
user "kill -9 $(server)"
sleep 1
state=$(user 'systemctl --user show agent-fleet-tmux -p ActiveState --value')
[ "$state" = deactivating ] || fail "the unit is $state, not deactivating"
user "cd repo && agent-fleet spawn o/r --title 'After the crash' --as $coordinator </dev/null" >"$out" ||
  { cat "$out"; fail "the spawn was not taken"; }
crashed() { user 'tmux -L agent-fleet-default list-windows -a -F "#{window_name}"' 2>/dev/null | grep -qi crash; }
for _ in $(seq 120); do
  crashed && break
  sleep 1
done
crashed || { user 'agent-fleet status' || true; fail "the agent did not come up"; }
[ "$(server)" = "$(main_pid agent-fleet-tmux)" ] || fail "the server is not the unit's"
servers=$(root ps -u u -o args= | grep -c '^[^ ]*tmux .*-D$\|^tmux: server')
[ "$servers" = 1 ] || { root ps -u u -o pid,cgroup,args; fail "$servers servers, not one"; }
user 'journalctl --user -u agent-fleet-host --no-pager' | grep -q "waits for agent-fleet-tmux" ||
  fail "the host did not say that it waits"

echo "== tmux's service stopped by hand: a spawn is refused, a server beside it is named"
user 'systemctl --user stop agent-fleet-tmux'
user "cd repo && agent-fleet spawn o/r --title 'With no server' --as $coordinator </dev/null" >"$out" 2>&1 &&
  { cat "$out"; fail "the spawn was taken with the unit stopped"; }
grep -q "agent-fleet-tmux.service is not running" "$out" || { cat "$out"; fail "not said why"; }
# A server of the person's reads their tmux settings, whose panes end after a second: this one
# has a command that lasts.
user 'tmux -L agent-fleet-default new-session -d -s fleet -n stray "sleep 600"'
user 'cd repo && agent-fleet setup --check </dev/null' >"$out" 2>&1 || true
grep -q "runs outside agent-fleet-tmux.service" "$out" || { cat "$out"; fail "--check missed the server"; }
user 'tmux -L agent-fleet-default kill-server && systemctl --user start agent-fleet-tmux'

echo "== a start beside a server is skipped; with that server gone the host starts the unit"
says() { user "systemctl --user show agent-fleet-tmux -p $1 --value"; }
# The starts so far count against the unit's limit of five in five minutes.
user 'systemctl --user reset-failed agent-fleet-tmux 2>/dev/null; systemctl --user stop agent-fleet-tmux'
user 'tmux -L agent-fleet-default new-session -d -s fleet -n stray "sleep 600"'
user 'systemctl --user start agent-fleet-tmux'
[ "$(says ActiveState) $(says Result)" = "inactive exec-condition" ] ||
  fail "not skipped: $(says ActiveState) $(says Result)"
sleep 12
[ "$(says ActiveState)" = inactive ] || fail "the unit was started beside a server"
user 'tmux -L agent-fleet-default kill-server'
for _ in $(seq 30); do [ "$(says ActiveState)" = active ] && break; sleep 1; done
[ "$(says ActiveState)" = active ] || fail "the host did not start the skipped unit"
[ "$(server)" = "$(main_pid agent-fleet-tmux)" ] || fail "the server is not the unit's"
user 'journalctl --user -u agent-fleet-host --no-pager' | grep -q "started agent-fleet-tmux.service" ||
  fail "the host did not say it started the unit"

echo "== a restart of the whole system, nobody signed in"
docker restart "$name" >/dev/null
up
for _ in $(seq 60); do user 'systemctl --user is-active -q agent-fleet-host' && break; sleep 2; done
active
answers

echo "== setup at once after the restart starts the coordinator that the list still names"
user 'cd repo && agent-fleet setup </dev/null' >"$out" || { cat "$out"; fail "setup after the restart failed"; }
cat "$out"
grep -q "which no longer runs\|the coordinator is up" "$out" || fail "setup said nothing of the coordinator"
windows=$(user 'tmux -L agent-fleet-default list-windows -a -F "#{window_name}"')
[ "$(echo "$windows" | grep -cx coordinator)" = 1 ] || fail "not one coordinator: $windows"
for _ in $(seq 30); do root pgrep -u u -f 'claude .*--name coordinator' >/dev/null && break; sleep 2; done
root pgrep -u u -f 'claude .*--name coordinator' >/dev/null || fail "no coordinator runs"

echo "== a hub that cannot start gives up and is named"
user 'systemctl --user stop agent-fleet-hub'
user 'setsid -f python3 -m http.server 7710 --bind 127.0.0.1 >/dev/null 2>&1'
sleep 1
user 'systemctl --user start agent-fleet-hub' || true
for _ in $(seq 90); do user 'systemctl --user is-failed -q agent-fleet-hub' && break; sleep 1; done
user 'systemctl --user is-failed -q agent-fleet-hub' || fail "the hub still starts again"
user 'agent-fleet setup --check' >"$out" || true
grep -q "agent-fleet-hub.service stopped after repeated faults" "$out" || { cat "$out"; fail "--check is silent"; }
user 'pkill -u u -f "[h]ttp.server 7710"'

echo "== setup again, then --remove"
user 'cd repo && agent-fleet setup </dev/null' >"$out" || { cat "$out"; fail "the second setup failed"; }
active
user 'agent-fleet setup --remove </dev/null' >"$out" || true
cat "$out"
grep -q "nothing was taken away" "$out" || fail "--remove did not refuse with agents up"
for agent in $(user "agent-fleet ps" | grep -o 's-first-agent' | head -1); do
  person "cd repo && agent-fleet retire $agent" || true
done
user 'tmux -L agent-fleet-default kill-window -a -t fleet 2>/dev/null; tmux -L agent-fleet-default kill-window -t fleet 2>/dev/null' || true
sleep 70

echo "== --remove with the hub down and a window of the person's"
user 'tmux -L agent-fleet-default new-window -d -t fleet -n mine 2>/dev/null ||
  tmux -L agent-fleet-default new-session -d -s fleet -n mine'
user 'systemctl --user stop agent-fleet-hub'
# Another folder than the unit's: the server is asked where the unit has it.
user 'mkdir -p other && TMUX_TMPDIR=$HOME/other agent-fleet setup --remove </dev/null' >"$out" ||
  { cat "$out"; fail "--remove failed"; }
cat "$out"
grep -q "left the service agent-fleet-tmux.service" "$out" || fail "--remove did not say it left tmux"
user 'systemctl --user is-active -q agent-fleet-tmux' || fail "tmux's service ended"
user 'tmux -L agent-fleet-default list-windows -a -F "#{window_name}"' | grep -qx mine ||
  fail "the window is gone"
user 'tmux -L agent-fleet-default kill-window -a -t fleet 2>/dev/null; tmux -L agent-fleet-default kill-window -t fleet' || true

user 'agent-fleet setup --remove </dev/null' >"$out" || { cat "$out"; fail "--remove failed"; }
cat "$out"
for unit in $units; do
  user "test ! -e .config/systemd/user/$unit.service" || fail "$unit is still there"
done

echo "== --remove with yes, the coordinator that setup started up"
user 'cd repo && agent-fleet setup --service --agreed services --program claude </dev/null' >"$out" ||
  { cat "$out"; fail "setup --service after --remove failed"; }
active
remove_with_yes
fi

if [ $group != services ]; then
echo "== a fleet in panes with its agents at work"
# A log of its own: what earlier steps left unanswered in the old one is no part of this.
user '{ [ ! -d .local/share/agent-fleet ] || mv .local/share/agent-fleet old-data; } &&
  cd repo && agent-fleet setup --program claude --agreed work-without-asking </dev/null' >"$out" ||
  { cat "$out"; fail "setup in panes failed"; }
windows() { user 'tmux -L agent-fleet-default list-windows -a -F "#{window_name}"'; }
# The panes that are no hub's and no host's, with the process in each, and the programs in them.
agents() {
  user 'tmux -L agent-fleet-default list-panes -a -F "#{window_name}|#{pane_id} #{pane_pid}"' |
    grep -v '^fleet ' | sort
  root ps -u u -o pid=,args= | grep '[/]home/u/.local/bin/claude .*--name' | awk '{print $1}' | sort
}
for _ in $(seq 60); do [ "$(agents | grep -c '|')" -ge 2 ] && break; sleep 2; done
# A pane is there before its spawn is answered, and a move waits for the answer.
sleep 20
working=$(agents)
[ "$(echo "$working" | grep -c '|')" -ge 2 ] || fail "no coordinator and agent: $working"
one_of_each() {
  for role in "hub --listen" "host --session"; do
    n=$(root ps -u u -o args= | grep -c "agent-fleet $role") || true
    [ "$n" = 1 ] || { root ps -u u -o pid,args; fail "$1: $n times 'agent-fleet $role'"; }
  done
  [ "$(agents)" = "$working" ] || fail "$1: the agents changed: $(agents)"
}
one_of_each "in panes"
# Where the move stands, as the record has it.
at() {
  root python3 -c 'import json; r = json.load(open("/home/u/.local/share/agent-fleet/setup-record.json"))
print(r.get("shift", {}).get("state", "none"))'
}
in_panes() {
  [ "$(at)" = panes ] || fail "$1: the record says $(at)"
  for unit in $units; do
    user "test ! -e .config/systemd/user/$unit.service" || fail "$1: $unit is still there"
  done
  for role in hub host; do
    [ "$(windows | grep -c "^fleet $role\$")" = 1 ] || fail "$1: not one pane of the $role: $(windows)"
  done
  answers
  one_of_each "$1"
}
in_services() {
  [ "$(at)" = services ] || fail "$1: the record says $(at)"
  for unit in agent-fleet-hub agent-fleet-host; do
    user "systemctl --user is-active -q $unit" || fail "$1: $unit is not active"
  done
  ! windows | grep -q '^fleet ' || fail "$1: a pane of the hub or the host is left: $(windows)"
  answers
  one_of_each "$1"
}

coordinator=$(user 'agent-fleet ps' | grep -o '^agent:[^ ]*/coordinator' | head -1)
[ -n "$coordinator" ] || fail "no coordinator is listed"
fi

if [ $group = move ]; then
echo "== a fleet in panes moves into services with its agents at work"
user 'cd repo && agent-fleet setup --service --agreed services </dev/null' >"$out" 2>&1 ||
  { cat "$out"; fail "the move failed"; }
cat "$out"
for unit in agent-fleet-hub agent-fleet-host; do
  user "systemctl --user is-active -q $unit" || fail "$unit is not active after the move"
done
answers
one_of_each "after the move"
! windows | grep -q '^fleet ' || fail "a pane of the hub or the host is left: $(windows)"
user 'agent-fleet setup --check </dev/null' >"$out" 2>&1 || true
! grep -q "stopped on the way" "$out" || { cat "$out"; fail "--check says the move is not done"; }

echo "== and back into panes"
user 'cd repo && agent-fleet setup --no-service --agreed services </dev/null' >"$out" 2>&1 ||
  { cat "$out"; fail "the way back failed"; }
cat "$out"
for unit in $units; do
  user "test ! -e .config/systemd/user/$unit.service" || fail "$unit is still there"
done
answers
one_of_each "after the way back"
for role in hub host; do
  [ "$(windows | grep -c "^fleet $role\$")" = 1 ] || fail "not one pane of the $role: $(windows)"
done

# The cases below are not about the minute a service is watched for.
proof=10
for broken in agent-fleet-hub agent-fleet-host; do
  echo "== a move whose $broken cannot start goes back"
  user "mkdir -p .config/systemd/user/$broken.service.d &&
    printf '[Service]\nExecStartPre=/bin/false\n' >.config/systemd/user/$broken.service.d/fail.conf"
  user 'cd repo && agent-fleet setup --service --agreed services </dev/null' >"$out" 2>&1 &&
    { cat "$out"; fail "the move did not fail"; }
  grep -q "going back" "$out" || { cat "$out"; fail "the way back was not said"; }
  in_panes "$broken cannot start"
  user "rm .config/systemd/user/$broken.service.d/fail.conf && systemctl --user daemon-reload"
done

echo "== a spawn asked for while the hub is being proved is not cut off"
user "cd repo && setsid -f sh -c 'agent-fleet setup --service --agreed services </dev/null >../move.log 2>&1'"
for _ in $(seq 300); do [ "$(at)" = hub_moving ] && break; sleep 0.2; done
[ "$(at)" = hub_moving ] || fail "the move never reached hub_moving: $(at)"
for _ in $(seq 30); do
  user "cd repo && agent-fleet spawn o/r --title 'During the move' --as $coordinator </dev/null" >"$out" 2>&1 && break
  sleep 1
done
for _ in $(seq 400); do
  case $(at) in services) break ;; panes) fail "the move went back: $(user '/usr/bin/cat move.log')" ;; esac
  sleep 1
done
[ "$(at)" = services ] || fail "the move did not end: $(at): $(user '/usr/bin/cat move.log')"
for _ in $(seq 120); do user 'agent-fleet ps' | grep -q during-the-move && break; sleep 1; done
windows | grep -qi during || { cat "$out"; user 'agent-fleet ps'; fail "the spawn was lost"; }

echo "== --remove after a move leaves no tmux server"
# `--remove` takes nothing while an agent other than the coordinator runs.
for agent in $(user 'agent-fleet ps' | grep -o '^agent:[^ ]*' | grep -v '/coordinator$'); do
  person "agent-fleet retire ${agent##*/} --as $coordinator" >"$out" 2>&1 ||
    { cat "$out"; fail "${agent##*/} was not retired"; }
done
for _ in $(seq 120); do
  user 'agent-fleet ps' | grep '^agent:' | grep -qv '/coordinator ' || break
  sleep 1
done
remove_with_yes

fi

if [ $group = back ]; then
proof=10
# Runs `setup <$1>` and ends it, as a closed terminal would, once the record says $2. One process
# watches inside the container: a state can last less than a `docker exec` takes.
killed_at() {
  root python3 -c '
import glob, json, os, signal, sys, time
record = "/home/u/.local/share/agent-fleet/setup-record.json"
end = time.time() + 300
while time.time() < end:
    time.sleep(0.01)
    try:
        if json.load(open(record)).get("shift", {}).get("state") != sys.argv[1]:
            continue
    except (OSError, ValueError):
        continue
    for f in glob.glob("/proc/[0-9]*/cmdline"):
        try:
            args = open(f, "rb").read().split(b"\0")
        except OSError:
            continue
        if args[:2] == [b"agent-fleet", b"setup"]:
            os.kill(int(f.split("/")[2]), signal.SIGKILL)
            sys.exit(0)
    sys.exit("no setup to end")
sys.exit("the state never came")
' "$2" &
  watcher=$!
  user "cd repo && setsid -f sh -c 'agent-fleet setup $1 --agreed services </dev/null >../move.log 2>&1'"
  wait $watcher || { user '/usr/bin/cat move.log'; fail "setup $1 was not ended in $2: $(at)"; }
  sleep 1
  [ "$(at)" = "$2" ] || fail "ended too late: the record says $(at), not $2"
}
finished() {
  user 'cd repo && agent-fleet setup </dev/null' >"$out" 2>&1 || { cat "$out"; fail "$1: setup did not finish it"; }
}
for state in hub_moving host_moving; do
  echo "== setup killed in $state, then run again"
  killed_at --service $state
  finished "killed in $state"
  in_services "killed in $state"
  echo "== setup --no-service killed, then run again"
  killed_at --no-service going_back
  finished "killed going back"
  in_panes "killed going back"
done

echo "== after a move, the server the panes were in ends: the unit's takes over"
user 'cd repo && agent-fleet setup --service --agreed services </dev/null' >"$out" 2>&1 ||
  { cat "$out"; fail "the move failed"; }
in_services "the last move"
user 'tmux -L agent-fleet-default kill-server'
for _ in $(seq 60); do
  user 'systemctl --user is-active -q agent-fleet-tmux' && break
  sleep 1
done
user 'systemctl --user is-active -q agent-fleet-tmux' || fail "the unit did not start"
[ "$(server)" = "$(main_pid agent-fleet-tmux)" ] || fail "the server is not the unit's"
user "cd repo && agent-fleet spawn o/r --title 'After the move' --as $coordinator </dev/null" >"$out" 2>&1 ||
  { cat "$out"; fail "the spawn was not taken"; }
for _ in $(seq 120); do windows 2>/dev/null | grep -qi move && break; sleep 1; done
windows | grep -qi move || { user 'agent-fleet ps' || true; fail "the agent did not come up"; }
echo "== the way back without a record of the panes, as an older setup's --remove leaves it"
root rm /home/u/.local/share/agent-fleet/setup.json
user 'cd repo && agent-fleet setup --no-service --agreed services </dev/null' >"$out" 2>&1 ||
  { cat "$out"; fail "the way back failed"; }
[ "$(at)" = panes ] || fail "the record says $(at)"
answers
echo "== --remove without a record of the panes takes the services away"
user 'cd repo && agent-fleet setup --service --agreed services </dev/null' >"$out" 2>&1 ||
  { cat "$out"; fail "the move failed"; }
root rm /home/u/.local/share/agent-fleet/setup.json
# `--remove` takes nothing while an agent other than the coordinator runs.
# Its name begins with the profile the spawn picked.
last=$(user 'agent-fleet ps' | grep -o '^agent:[^ ]*after-the-move' | head -1)
person "agent-fleet retire ${last##*/} --as $coordinator" >"$out" 2>&1 ||
  { cat "$out"; fail "the agent was not retired"; }
# The window goes before the retirement is on record, and the record is what `--remove` reads.
for _ in $(seq 120); do user 'agent-fleet ps' | grep -q after-the-move || break; sleep 1; done
! user 'agent-fleet ps' | grep -q after-the-move ||
  { user 'agent-fleet ps'; fail "the agent is still there"; }
# No coordinator runs since its server ended, so `--remove` has nothing to ask.
user 'cd repo && agent-fleet setup --remove </dev/null' >"$out" 2>&1 ||
  { cat "$out"; fail "--remove without a record of the panes failed"; }
cat "$out"
for unit in $units; do
  user "test ! -e .config/systemd/user/$unit.service" || fail "$unit is still there"
done

echo "== a move cut off, a restart and the way back: lingering stays, nobody signed in"
root loginctl disable-linger u
user 'cd repo && agent-fleet setup </dev/null' >"$out" 2>&1 || { cat "$out"; fail "setup in panes failed"; }
killed_at --service hub_moving
docker restart "$name" >/dev/null
up
for _ in $(seq 60); do user 'systemctl --user is-active -q agent-fleet-tmux' && break; sleep 1; done
user 'cd repo && agent-fleet setup --no-service --agreed services </dev/null' >"$out" 2>&1 ||
  { cat "$out"; fail "the way back failed"; }
[ "$(at)" = panes ] || fail "the record says $(at)"
grep -q "lingering stays on" "$out" || { cat "$out"; fail "it was not said that lingering stays"; }
user 'loginctl show-user u -p Linger --value' | grep -qx yes || fail "lingering was turned off"
user 'cd repo && agent-fleet setup </dev/null' >"$out" 2>&1 || { cat "$out"; fail "setup failed"; }
was=$(server)
sleep 30
[ "$(server)" = "$was" ] || fail "the server did not stay: $(server)"
windows | grep -qi coordinator || fail "the coordinator is gone: $(windows)"
# The unit is gone and its server still runs: `--remove` ends that one itself.
remove_with_yes
fi
echo "setup-service-e2e $group: ok"
