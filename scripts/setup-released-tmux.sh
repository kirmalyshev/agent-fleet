#!/bin/sh
# #2234: `agent-fleet setup` on a tmux machine, with a program that is already installed: its own
# HOME, a real tmux and the machine's own shell, stand-ins for the agent program and `gh`. The
# stand-ins and steps are those of tests/setup_tmux.rs, which needs a built program. Setup must end
# with a coordinator up, `setup --check` must find nothing, and `setup --remove` takes it away.
# Needs git, tmux, lsof, curl, python3.
# Usage: scripts/setup-released-tmux.sh <path to agent-fleet>
set -eu
[ $# -eq 1 ] || { echo "usage: $0 <agent-fleet>" >&2; exit 2; }
fleet=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
# Short: a tmux socket's path has a limit.
t=$(mktemp -d /tmp/af.XXXXXX)
t=$(cd "$t" && pwd -P) # a Mac's /tmp is a link
mkdir -p "$t/bin" "$t/sh" "$t/home" "$t/t" "$t/repo"
: >"$t/agent-fleet" # the mark by which a host's /tmp sweep knows a folder left behind
ln -s "$fleet" "$t/bin/agent-fleet"
ln -s "$(command -v tmux)" "$t/bin/tmux"
ln -s "$(command -v lsof)" "$t/bin/lsof"
# Its shell is named `claude`: a host knows an agent by its process's name.
ln -s /bin/bash "$t/sh/claude"
{
  echo "#!$t/sh/claude"
  cat <<'CLAUDE'
case "$*" in
  "auth status") echo '{"loggedIn": true}'; exit 0 ;;
  --version) echo "1.0.0 (stand-in)"; exit 0 ;;
esac
box() { printf '%s\n' '──────────────────────────────' '❯ ' '──────────────────────────────'; }
box
while IFS= read -r line; do
  while IFS= read -r -t 1 more; do line=$more; done
  [ "$line" = /exit ] && exit 0 # as claude does
  clear; printf '%s\n' "$line" '✻ Working… (esc to interrupt)'; box; sleep 1; clear; printf '%s\n' "$line"; box
done
CLAUDE
} >"$t/bin/claude"
printf '#!/bin/sh\necho "[]"\n' >"$t/bin/gh"
chmod +x "$t/bin/claude" "$t/bin/gh"

# The shell a new person's terminal has there.
case $(uname) in
Darwin) shell=/bin/zsh config="$t/home/Library/Application Support/agent-fleet" data=$config ;;
*) shell=/bin/bash config=$t/home/.config/agent-fleet data=$t/home/.local/share/agent-fleet ;;
esac
# Nothing of the caller's: not its fleet, not its tmux. `LANG` is empty, as a service or a bare
# shell may have it (#1901).
run() {
  env -i HOME="$t/home" PATH="$t/bin:/usr/bin:/bin" SHELL="$shell" TERM=xterm LANG= \
    TMUX_TMPDIR="$t/t" "$@"
}
# The fleet's server by its socket's whole path: with `-L`, tmux goes to /tmp when the folder is
# gone, and `kill-server` would end the server of a person's own fleet.
tm() { run tmux -S "$t/t/tmux-$(id -u)/agent-fleet-default" "$@"; }
panes() { tm list-panes -a -F '#{pane_id} #{session_name}:#{window_name} runs #{pane_current_command}'; }
end() {
  status=$?
  if [ $status -ne 0 ]; then
    for p in $(tm list-panes -a -F '#{pane_id}' 2>/dev/null); do
      echo "--- pane $p"; tm capture-pane -p -J -S -100 -t "$p" 2>/dev/null | tail -30
    done
  fi
  tm kill-server >/dev/null 2>&1 || true
  rm -rf "$t"
  exit $status
}
trap end EXIT
trap 'exit 1' INT TERM

setup() { (cd "$t/repo" && run agent-fleet setup "$@" </dev/null); }
said() { grep -qF "$1" "$t/out" || { echo "setup-tmux: no \"$1\"" >&2; exit 1; }; }
show() { echo "\$ agent-fleet setup $*"; setup "$@" >"$t/out" 2>&1 && code=0 || code=$?; cat "$t/out"; }
exits() { [ "$code" -eq "$1" ] || { echo "setup-tmux: exit $code, not $1" >&2; exit 1; }; }

echo "setup-tmux: $(uname -sr), $(run tmux -V), SHELL=$shell, bash $(/bin/bash -c 'echo $BASH_VERSION')"
run git -C "$t/repo" init -q
run git -C "$t/repo" remote add origin https://github.com/o/r.git
# The machine file of a tmux machine, as `init` writes it, with room for a busy runner.
(cd "$t/repo" && run agent-fleet init >/dev/null)
{
  printf '%s\n' 'mux = "tmux"' 'max_load_per_core = 100000.0' 'min_disk_free_gb = 0' \
    'min_memory_free_gb = 0'
  cat "$config/fleet.toml"
} >"$t/fleet.toml"
mv "$t/fleet.toml" "$config/fleet.toml"

port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
start=$(date +%s)
show --program claude --port "$port"
exits 0
said "the coordinator is up"
said "the coordinator runs on the model \`opus\`"
echo "setup-tmux: the coordinator is up $(($(date +%s) - start)) s after setup began"
grep -q '^session = "fleet"$' "$config/fleet.toml"

# What tmux made of the machine: its shell, the panes, and what a pane's shell finds.
echo "setup-tmux: tmux default-shell $(tm show -gv default-shell)"
panes
tm new-session -d -x 200 -y 50 -s mine
screen() { tm capture-pane -p -J -S -200 -t mine; }
# Types a line into the pane, and waits for the text it is to lead to.
typed() {
  tm send-keys -t mine -l "$1"
  tm send-keys -t mine Enter
  for _ in $(seq 120); do screen | grep -qF "$2" && return 0; sleep 0.5; done
  echo "setup-tmux: the pane does not say \"$2\"" >&2
  exit 1
}
# shellcheck disable=SC2016 # The pane's shell expands it; the line typed does not hold the word.
typed 'clear; command -v claude gh agent-fleet tmux; echo "shell $0"; echo found-$((1+1))' found-2
screen | grep -v '^$'

show --check
exits 0
said "Nothing to fix."

# On tmux setup records no pane for the coordinator it started, so (0.1.3, #2379) `--remove` does
# not take it for its own: it names it as an agent of the fleet and takes nothing away.
show --remove
exits 1
said "nothing was taken away"
said "/fleet/coordinator"
echo "setup-tmux: FAULT (#2379): --remove does not take the coordinator that setup started"
# The way round: end the coordinator in its own window, wait until the fleet no longer lists it,
# then --remove, again for as long as it takes.
ended=$(date +%s)
tm send-keys -t fleet:coordinator -l /exit
tm send-keys -t fleet:coordinator Enter
listed() { (cd "$t/repo" && run agent-fleet ps) | grep -q /fleet/coordinator; }
for _ in $(seq 60); do listed || break; sleep 2; done
! listed || { echo "setup-tmux: ps still names the coordinator" >&2; exit 1; }
echo "setup-tmux: ps no longer names the coordinator $(($(date +%s) - ended)) s after /exit"
removes=0
while :; do
  removes=$((removes + 1))
  show --remove
  grep -qF "Kept: the settings" "$t/out" && break
  [ $removes -lt 6 ] || { echo "setup-tmux: --remove does not get through" >&2; exit 1; }
  sleep 10
done
echo "setup-tmux: --remove got through at try $removes"
rc=0
curl -s -o /dev/null -m 2 "http://127.0.0.1:$port/" || rc=$?
[ "$rc" -eq 7 ] || { echo "setup-tmux: the hub's port still answers (curl exit $rc)" >&2; exit 1; }
[ ! -e "$data/setup.json" ]
echo "setup-tmux: left in tmux after --remove:"
panes
# shellcheck disable=SC2009 # A Mac's pgrep prints no command lines.
left=$(ps -A -ww -o args= | grep -F -- "127.0.0.1:$port" | grep -v grep || true)
[ -z "$left" ] || { echo "setup-tmux: still running: $left" >&2; exit 1; }
# What stays is the coordinator's window with its shell, on the fleet's own tmux server.
[ "$(panes | grep -v ' mine:' | grep -c -v ':coordinator ')" -eq 0 ] ||
  { echo "setup-tmux: a pane of the fleet is left" >&2; exit 1; }
tm kill-server
echo "setup-tmux: ok"
