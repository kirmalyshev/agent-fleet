#!/bin/sh
# #2234: `agent-fleet setup` on a tmux machine, with a program that is already installed: its own
# HOME, a real tmux and the machine's own shell, stand-ins for the agent program and `gh`. The
# stand-ins are those of tests/setup_tmux.rs, which needs a built program. Setup must end with a
# coordinator up and `setup --check` must find nothing. `setup --remove`, answered yes in a
# person's terminal, takes it all at the first run; `setup` right after it starts it all again, and
# the next `--remove` leaves nothing but what it says it keeps. So it needs a release with #2404:
# 0.1.3 and older do not take their coordinator (#2379).
# Needs git, tmux, lsof, curl, python3.
# Usage: scripts/setup-released-tmux.sh <path to agent-fleet>
set -eu
[ $# -eq 1 ] || { echo "usage: $0 <agent-fleet>" >&2; exit 2; }
fleet=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
# Short: a tmux socket's path has a limit.
t=$(mktemp -d /tmp/af.XXXXXX)
t=$(cd "$t" && pwd -P) # a Mac's /tmp is a link
mkdir -p "$t/bin" "$t/sh" "$t/home" "$t/t" "$t/tmp" "$t/repo"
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
# A first message may name the brief's file (#3290): as the real one, it reads that file and
# keeps the line in its session file.
briefed() {
  case $1 in 'The file '*' is the brief the fleet gives you'*) ;; *) return 1 ;; esac
  brief=${1#The file }; brief=${brief%% is the brief the fleet gives you*}
  [ -r "$brief" ] || return 1
  sessions=${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$(pwd -P | tr -c 'A-Za-z0-9\n' '-')
  mkdir -p "$sessions" && printf '{"type":"user","timestamp":"%s","message":{"role":"user","content":"%s"}}\n' \
    "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" >>"$sessions/stand-in.jsonl"
}
for message; do :; done
turn() {
  clear; printf '%s\n' "$1" '✻ Working… (esc to interrupt)'; box; sleep 1; clear; printf '%s\n' "$1"; box
}
box
briefed "$message" && turn "$message"
while IFS= read -r line; do
  while IFS= read -r -t 1 more; do line=$more; done
  [ "$line" = /exit ] && exit 0 # as claude does
  turn "$line"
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
    TMUX_TMPDIR="$t/t" TMPDIR="$t/tmp" "$@"
}
# The fleet's server by its socket's whole path: with `-L`, tmux goes to /tmp when the folder is
# gone, and `kill-server` would end the server of a person's own fleet.
tm() { run tmux -S "$t/t/tmux-$(id -u)/agent-fleet-default" "$@"; }
panes() { tm list-panes -a -F '#{pane_id} #{session_name}:#{window_name} runs #{pane_current_command}'; }
# The person's own terminal is on a server of its own: a window of theirs on the fleet's server
# would rightly keep that server up.
own() { run tmux -S "$t/t/own" "$@"; }
screen() { own capture-pane -p -J -S - -t mine; }
end() {
  status=$?
  if [ $status -ne 0 ]; then
    for p in $(tm list-panes -a -F '#{pane_id}' 2>/dev/null); do
      echo "--- pane $p"; tm capture-pane -p -J -S -100 -t "$p" 2>/dev/null | tail -30
    done
  fi
  own kill-server >/dev/null 2>&1 || true
  tm kill-server >/dev/null 2>&1 || true
  rm -rf "$t"
  exit $status
}
trap end EXIT
trap 'exit 1' INT TERM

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

setup() { (cd "$t/repo" && run agent-fleet setup "$@" </dev/null); }
said() { grep -qF "$1" "$t/out" || { echo "setup-tmux: no \"$1\"" >&2; exit 1; }; }
show() { echo "\$ agent-fleet setup $*"; setup "$@" >"$t/out" 2>&1 && code=0 || code=$?; cat "$t/out"; }
exits() { [ "$code" -eq "$1" ] || { echo "setup-tmux: exit $code, not $1" >&2; exit 1; }; }

port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
# Its claude has not been told to trust the checkout: `setup` stops for the person, before it
# starts anything (#2495). 0.1.4 and older have no such stop.
case $(run agent-fleet --version) in
"agent-fleet 0.1.4 "*) ;;
*)
  show --program claude --port "$port"
  exits 1
  said "has started nothing yet"
  grep -qE "tell Claude that you trust|Trust your project|Trust your folder" "$t/out" ||
    { echo "setup-tmux: the stop does not ask for the folder's trust" >&2; exit 1; }
  ;;
esac
# The person says yes, as that claude would write it down.
printf '{"hasCompletedOnboarding":true,"projects":{"%s":{"hasTrustDialogAccepted":true}}}' "$t/repo" >"$t/home/.claude.json"

# Everything there is before setup, to tell at the end what it left. Not counted: what it says it
# keeps, the checkout's git data, the history of the person's own shell, and `gh`'s own state: a
# login shell of a Mac puts the real `gh` before the stand-in, and the host runs it.
# Nor the session file the stand-in `claude` writes, as a real one does.
files() {
  find "$t/home" "$t/t" "$t/tmp" "$t/repo" ! -type d ! -path "$config/*" ! -path "$data/*" \
    ! -path "$t/repo/.git/*" ! -name .bash_history ! -name .zsh_history ! -path '*/.zsh_sessions/*' \
    ! -path "$t/home/.local/state/gh/*" ! -path '*/.claude/projects/*/stand-in.jsonl' |
    sort
}
files >"$t/before"
start=$(date +%s)
show --program claude --port "$port" --agreed work-without-asking
exits 0
said "the coordinator is up"
echo "setup-tmux: the coordinator is up $(($(date +%s) - start)) s after setup began"
grep -q '^session = "fleet"$' "$config/fleet.toml"

# What tmux made of the machine: its shell, the panes, and what a pane's shell finds.
echo "setup-tmux: tmux default-shell $(tm show -gv default-shell)"
panes
own new-session -d -x 200 -y 2000 -s mine -c "$t/repo"
# Types a line into the person's terminal.
type_() {
  own send-keys -t mine -l "$1"
  own send-keys -t mine Enter
}
# Waits until that terminal shows a line that matches.
shows() {
  for _ in $(seq 240); do screen | grep -q "$1" && return 0; sleep 0.5; done
  screen | grep -v '^$' >&2
  echo "setup-tmux: the terminal never shows \"$1\"" >&2
  exit 1
}
# shellcheck disable=SC2016 # The pane's shell expands it; the line typed does not hold the word.
type_ 'clear; command -v claude gh agent-fleet tmux; echo "shell $0"; echo found-$((1+1))'
shows found-2
screen | grep -v '^$'

show --check
exits 0
said "Nothing to fix."

# `setup --remove` as a person types it, answered yes: it takes the coordinator at this one run,
# and the fleet's tmux server ends with its last window.
remove() {
  own clear-history -t mine
  # shellcheck disable=SC2016 # The terminal's shell expands it.
  type_ "clear; '$t/bin/agent-fleet' setup --remove; echo ended-\$?"
  shows 'Close it (yes/no)\|^ended-'
  ! screen | grep -q '^ended-' || { screen | grep -v '^$' | tee "$t/out"; }
  screen | grep -q 'Close it (yes/no)' ||
    { echo "setup-tmux: --remove does not ask to close the coordinator (#2379)" >&2; exit 1; }
  type_ yes
  shows '^ended-'
  screen | grep -v '^$' | tee "$t/out"
  said "ended-0"
  said "closed the coordinator's pane"
  said "closed the host's pane"
  said "closed the hub's pane"
  said "Kept: the settings"
  ! grep -qF "left " "$t/out" || { echo "setup-tmux: --remove left something" >&2; exit 1; }
  for _ in $(seq 60); do tm list-sessions >/dev/null 2>&1 || break; sleep 0.5; done
  ! tm list-sessions >/dev/null 2>&1 || { panes >&2; echo "setup-tmux: the tmux server stays" >&2; exit 1; }
  [ ! -e "$data/setup.json" ]
}
remove
echo "setup-tmux: the first --remove took it all"

# Right after it, as a person would: no flag, and no wait for the host that was ended.
start=$(date +%s)
show
exits 0
said "started the host"
said "the coordinator is up"
echo "setup-tmux: set up again in $(($(date +%s) - start)) s"
show --check
exits 0
said "Nothing to fix."
remove

# Nothing is left: no process, no port or socket that answers, and no file but what is kept.
own kill-server
rc=0
curl -s -o /dev/null -m 2 "http://127.0.0.1:$port/" || rc=$?
[ "$rc" -eq 7 ] || { echo "setup-tmux: the hub's port still answers (curl exit $rc)" >&2; exit 1; }
running() {
  # shellcheck disable=SC2009 # A Mac's pgrep prints no command lines.
  ps -A -ww -o args= | grep -F -e "$t/" -e "127.0.0.1:$port" | grep -v grep || true
}
for _ in $(seq 60); do [ -n "$(running)" ] || break; sleep 0.5; done
[ -z "$(running)" ] || { running >&2; echo "setup-tmux: still running" >&2; exit 1; }
files >"$t/after"
# tmux leaves the file of a socket whose server ended.
new=$(comm -13 "$t/before" "$t/after" | while IFS= read -r f; do [ -S "$f" ] || printf '%s\n' "$f"; done)
[ -z "$new" ] || { echo "$new" >&2; echo "setup-tmux: files left that --remove does not say" >&2; exit 1; }
echo "setup-tmux: ok"
