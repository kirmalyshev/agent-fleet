#!/bin/sh
# `agent-fleet setup` on a clean machine (#1899): its own HOME, a real herdr and stand-ins for the
# agent program and `gh`. One command must end with the hub, the host, a repository and a
# coordinator up; a second run changes nothing; `--remove` takes it away. Needs git, herdr, lsof.
# Usage: scripts/setup-e2e.sh <path to agent-fleet>
set -eu
[ $# -eq 1 ] || { echo "usage: $0 <agent-fleet>" >&2; exit 2; }
fleet=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
herdr=$(command -v herdr)
# Short: a herdr socket's path has a limit.
t=$(mktemp -d /tmp/af.XXXXXX)
mkdir -p "$t/bin" "$t/home"
: >"$t/agent-fleet" # the mark by which a host's /tmp sweep knows a folder left behind
ln -s "$fleet" "$t/bin/agent-fleet"
ln -s "$herdr" "$t/bin/herdr"
cat >"$t/bin/gh" <<'GH'
#!/bin/sh
case "$1 $2" in "auth status") exit 0 ;; esac
echo '[]'
GH
# Takes the role as the real one does on its first message, then stays at its prompt.
cat >"$t/bin/claude" <<'CLAUDE'
#!/bin/sh
case "$*" in
  "auth status") echo '{"loggedIn": true}'; exit 0 ;;
  --version) echo "1.0.0 (stand-in)"; exit 0 ;;
esac
(for i in $(seq 1 30); do agent-fleet role me root-coordinator && break; sleep 2; done) >/dev/null 2>&1 &
printf '\n──────────────────────────────\n❯ \n──────────────────────────────\n'
# Not `exec`: the multiplexer knows the agent by this process's name.
sleep 3600
CLAUDE
chmod +x "$t/bin/gh" "$t/bin/claude"

# Nothing of the caller's: not its fleet, not its herdr.
run() { env -i HOME="$t/home" PATH="$t/bin:/usr/bin:/bin" SHELL=/bin/sh TERM=xterm "$@"; }
end() {
  status=$?
  if [ $status -ne 0 ]; then
    for p in $(run herdr pane list 2>/dev/null | grep -o '"pane_id":"[^"]*"' | cut -d'"' -f4); do
      echo "--- pane $p"; run herdr pane read "$p" 2>/dev/null | tail -20
    done
  fi
  run herdr server stop >/dev/null 2>&1 || true
  rm -rf "$t"
  exit $status
}
trap end EXIT
trap 'exit 1' INT TERM

run git init -q "$t/repo"
run git -C "$t/repo" remote add origin https://github.com/o/r.git
run git -C "$t/repo" -c user.name=a -c user.email=a@example.com commit -q --allow-empty -m one
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')

setup() { (cd "$t/repo" && run agent-fleet setup "$@" </dev/null); }
said() { grep -qF "$1" "$t/out" || { echo "setup-e2e: no \"$1\"" >&2; exit 1; }; }
show() { echo "\$ agent-fleet setup $*"; setup "$@" >"$t/out" 2>&1 && code=0 || code=$?; cat "$t/out"; }

# A fleet.toml that cannot be read stops it before anything starts.
mkdir -p "$t/home/.config/agent-fleet"
echo 'mux = ' >"$t/home/.config/agent-fleet/fleet.toml"
show --port "$port"
[ "$code" -eq 1 ]
said "fleet.toml cannot be read"
if grep -qF "✓ started" "$t/out"; then echo "setup-e2e: started on an unread file" >&2; exit 1; fi
rm "$t/home/.config/agent-fleet/fleet.toml"

start=$(date +%s)
show --port "$port"
[ "$code" -eq 0 ]
echo "setup-e2e: first run took $(($(date +%s) - start)) s"
for line in "started the herdr server" "started the hub" "started the host" "connected o/r" \
  "the host serves o/r" "the coordinator is up" "The board: http://127.0.0.1:$port/"; do
  said "$line"
done
token=$(cat "$t/home/.local/share/agent-fleet/token")
if grep -qF "$token" "$t/out"; then echo "setup-e2e: the token was printed" >&2; exit 1; fi

# The board's First steps: the machine, the repository and the coordinator are ticked.
ticked() {
  printf 'header = "Authorization: Bearer %s"\n' "$token" |
    curl -sf -K - "http://127.0.0.1:$port/state" |
    python3 -c 'import json, sys
f = json.load(sys.stdin).get("first_steps", {})
sys.exit(not (f.get("machine") and f.get("repository") and f.get("coordinator")))'
}
for _ in $(seq 30); do ticked && break; sleep 1; done
ticked || { echo "setup-e2e: the first steps are not ticked" >&2; exit 1; }

panes() { run herdr pane list | grep -o '"pane_id"' | wc -l; }
before=$(panes)
show
[ "$code" -eq 0 ]
said "kept the settings"
said "the hub answers"
said "the coordinator is up"
if grep -qF "✓ started" "$t/out"; then echo "setup-e2e: a second run started something" >&2; exit 1; fi
[ "$(panes)" -eq "$before" ]

show --check
[ "$code" -eq 0 ]
said "Nothing to fix."

# A restart of the machine: the server and all in it are gone. One command brings the fleet back.
run herdr server stop >/dev/null
for i in $(seq 1 30); do run agent-fleet ps >/dev/null 2>&1 || break; sleep 1; done
show
[ "$code" -eq 0 ]
for line in "started the herdr server" "started the hub" "started the host" "the coordinator is up"; do
  said "$line"
done
# herdr brings its panes back: they are taken again, and none is added.
[ "$(panes)" -eq "$before" ]

# The coordinator runs and there is no terminal to say yes in: nothing goes.
show --remove
[ "$code" -eq 1 ]
said "nothing was taken away"
[ "$(panes)" -eq "$before" ]

# A person's own pane is a terminal: there the yes can be typed.
mine=$(run herdr workspace create --label mine --no-focus)
ws=$(echo "$mine" | grep -o '"workspace_id":"[^"]*"' | head -1 | cut -d'"' -f4)
pane=$(echo "$mine" | grep -o '"pane_id":"[^"]*"' | head -1 | cut -d'"' -f4)
run herdr pane run "$pane" "agent-fleet setup --remove" >/dev/null
run herdr pane wait-output "$pane" --match "(yes/no)" --timeout 30000 >/dev/null
# While the question waits, the host ends and its pane is used for something else.
host=$(python3 -c 'import json, sys
print(next(p["pane"] for p in json.load(open(sys.argv[1]))["panes"] if p["role"] == "host"))' \
  "$t/home/.local/share/agent-fleet/setup.json")
run herdr pane send-keys "$host" ctrl+c >/dev/null
sleep 2
run herdr pane run "$host" "sleep 600" >/dev/null
sleep 2
run herdr pane run "$pane" yes >/dev/null
run herdr pane wait-output "$pane" --match "every worktree" --timeout 60000 >/dev/null
run herdr pane read "$pane" | tee "$t/out"
said "closed the coordinator's pane"
said "left pane $host"
said "closed the hub's pane"
said "it holds other workspaces"
# The person closes what is theirs, and nothing is left for the server to hold.
run herdr workspace close "$ws" >/dev/null
run herdr pane close "$host" >/dev/null
show --remove
[ "$code" -eq 0 ]
said "stopped the herdr server"
[ ! -e "$t/home/.local/share/agent-fleet/setup.json" ]
echo "setup-e2e: ok"
