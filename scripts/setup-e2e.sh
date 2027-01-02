#!/bin/sh
# `agent-fleet setup` on a clean machine (#1899): its own HOME, a real herdr and stand-ins for the
# agent program and `gh`. One command must end with the hub, the host, a repository and a
# coordinator up, and the coordinator starts one agent, so every First step of the board is ticked;
# a second run changes nothing; with the yes, the last test (#2151) goes through to one card and leaves
# the checkout as it was; `--remove` takes it away. Needs git, herdr, lsof, curl, python3.
# Usage: scripts/setup-e2e.sh <path to agent-fleet>
set -eu
[ $# -eq 1 ] || { echo "usage: $0 <agent-fleet>" >&2; exit 2; }
fleet=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
herdr=$(command -v herdr)
# Short: a herdr socket's path has a limit.
t=$(mktemp -d /tmp/af.XXXXXX)
t=$(cd "$t" && pwd -P) # a Mac's /tmp is a link
mkdir -p "$t/bin" "$t/home"
: >"$t/agent-fleet" # the mark by which a host's /tmp sweep knows a folder left behind
ln -s "$fleet" "$t/bin/agent-fleet"
ln -s "$herdr" "$t/bin/herdr"
ln -s "$(command -v lsof)" "$t/bin/lsof" # wherever the system keeps it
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
# The agent of setup's test (#2151): it answers the coordinator in one sentence.
case "$*" in */reader/fleet-settings.json*)
  (for i in $(seq 1 60); do
     agent-fleet tell coordinator DONE o/r "An empty project, made for a test." && break; sleep 2
   done; date +%s >"$HOME/answered") >>"$HOME/reader.log" 2>&1 & ;;
esac
# The coordinator's part in that test, as setup's note says it: an agent, its answer, one card,
# and the card's id as the report. Between turns it hears only what is rung into its pane, as the
# real one: a `read` every two seconds hid that the answer waited five minutes to ring (#2951).
plays_the_test() {
  task='' answered='' rung=''
  for i in $(seq 1 300); do
    sleep 2
    now=$(wc -c <"$HOME/coordinator.rings")
    [ "$now" != "$rung" ] || continue
    rung=$now
    heard=$(agent-fleet read)
    printf '%s\n' "$heard"
    if [ -z "$task" ]; then
      case $heard in *"setup's own test"*)
        task=$(printf '%s\n' "$heard" | grep -o '(ack [0-9A-Z]*)' | tail -1 | tr -d '()' | cut -d' ' -f2)
        echo "Read the project." >"$HOME/reader.md"
        agent-fleet spawn o/r --title "Read the project" --name reader --brief "$HOME/reader.md"
        agent-fleet tell reader GO "$task" "read the project" ;;
      esac
    fi
    case $heard in *"made for a test"*) answered=1; date +%s >"$HOME/heard" ;; esac
    [ -n "$task" ] && [ -n "$answered" ] || continue
    card=$(agent-fleet ask setup-test "Your fleet works. Did it get your project right?" \
      --rule "setup's test" --why "only you know what your project is" \
      --option "Yes, that is right" --option "Not quite, say what is wrong…" \
      --context "- This is setup's test. It says: \"An empty project, made for a test.\"" |
      grep -o '[0-9A-Z]\{26\}' | tail -1)
    agent-fleet tell human:board DONE "$task" "$card"
    return
  done
}
rings=/dev/null
# The coordinator takes its role and starts the one agent; that agent only stays at its prompt.
case "$*" in *"agent-fleet role me root-coordinator"*)
  rings=$HOME/coordinator.rings
  : >>"$rings"
  (for i in $(seq 1 30); do agent-fleet role me root-coordinator && break; sleep 2; done
    [ -e "$HOME/spawned" ] || {
      : >"$HOME/spawned"
      # A runner fresh from its build is over the spawn's load limit for minutes, and the spawn
      # would wait in the queue.
      for f in "$HOME/.config/agent-fleet/fleet.toml" "$HOME/Library/Application Support/agent-fleet/fleet.toml"; do
        [ -e "$f" ] || continue
        { echo 'max_load_per_core = 1000'; cat "$f"; } >"$f.new" && mv "$f.new" "$f"
      done
      agent-fleet spawn o/r --title "First agent"
      # Only the first coordinator: a later one that still listened would outlive its `--remove`.
      plays_the_test
    }
  ) >>"$HOME/coordinator.log" 2>&1 & ;;
esac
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
box() { printf '%s\n──────────────────────────────\n❯ \n──────────────────────────────\n' "$1"; }
# What is typed into it does not show, and after the first of it the screen says it works.
stty -echo -icanon
box ''
briefed "$message" || head -c 1 >/dev/null
echo rung >>"$rings"
box '✻ Working…'
# Not `exec`: the multiplexer knows the agent by this process's name.
cat >>"$rings"
sleep 3600
CLAUDE
# Stands in for the browser: notes what it was given, and fails while `$t/no-browser` is there.
cat >"$t/bin/browser" <<BROWSER
#!/bin/sh
[ ! -e "$t/no-browser" ] || exit 1
printf '%s\n' "\$1" >>"$t/opened"
BROWSER
chmod +x "$t/bin/gh" "$t/bin/claude" "$t/bin/browser"
: >"$t/opened"

# Where the program itself puts them in that HOME: a Mac has one folder for both.
case $(uname) in
Darwin) config="$t/home/Library/Application Support/agent-fleet" data=$config ;;
*) config=$t/home/.config/agent-fleet data=$t/home/.local/share/agent-fleet ;;
esac

# Nothing of the caller's: not its fleet, not its herdr.
run() {
  env -i HOME="$t/home" PATH="$t/bin:/usr/bin:/bin" SHELL=/bin/sh TERM=xterm \
    BROWSER="$t/bin/browser" "$@"
}
end() {
  status=$?
  if [ $status -ne 0 ]; then
    for p in $(run herdr pane list 2>/dev/null | grep -o '"pane_id":"[^"]*"' | cut -d'"' -f4); do
      echo "--- pane $p"; run herdr pane read "$p" 2>/dev/null | tail -20
    done
  fi
  run herdr server stop >/dev/null 2>&1 || true
  run herdr --session garden server stop >/dev/null 2>&1 || true
  run herdr --session spare server stop >/dev/null 2>&1 || true
  run herdr --session walk server stop >/dev/null 2>&1 || true
  run herdr --session lane server stop >/dev/null 2>&1 || true
  rm -rf "$t"
  exit $status
}
trap end EXIT
trap 'exit 1' INT TERM

# The repository's origin reads as GitHub's and is a bare one here: what stands in for ssh runs
# the one program git asks of the other end.
cat >"$t/bin/ssh-here" <<SSH
#!/bin/sh
for last; do :; done
case "\$last" in
  git-upload-pack*) exec git upload-pack "$t/origin.git" ;;
  git-receive-pack*) exec git receive-pack "$t/origin.git" ;;
esac
exit 1
SSH
chmod +x "$t/bin/ssh-here"
run git config --global core.sshCommand "$t/bin/ssh-here"
run git config --global ssh.variant simple
run git config --global user.name a
run git config --global user.email a@example.com
run git init -q --bare -b main "$t/origin.git"
run git init -q -b main "$t/repo"
# Its claude was told to trust the checkout, or `setup` would stop for the person.
printf '{"hasCompletedOnboarding":true,"projects":{"%s":{"hasTrustDialogAccepted":true}}}' "$t/repo" >"$t/home/.claude.json"
run git -C "$t/repo" remote add origin git@github.com:o/r.git
run git -C "$t/repo" commit -q --allow-empty -m one
run git -C "$t/repo" push -q -u origin main
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')

setup() { (cd "$t/repo" && run agent-fleet setup "$@" </dev/null); }
# Whatever the line on the board says, the next one says where the coordinator is talked to.
talk="Talk to the coordinator there, in the tab Panes."
said() { grep -qF "$1" "$t/out" || { echo "setup-e2e: no \"$1\"" >&2; exit 1; }; }
show() { echo "\$ agent-fleet setup $*"; setup "$@" >"$t/out" 2>&1 && code=0 || code=$?; cat "$t/out"; }
exits() { [ "$code" -eq "$1" ] || { echo "setup-e2e: exit $code, not $1" >&2; exit 1; }; }

# A fleet.toml that cannot be read stops it before anything starts.
mkdir -p "$config"
echo 'mux = ' >"$config/fleet.toml"
show --port "$port"
exits 1
said "fleet.toml cannot be read"
for part in "What failed:" "On this computer now:" "What to do next:"; do said "$part"; done
if grep -qF "✓ started" "$t/out"; then echo "setup-e2e: started on an unread file" >&2; exit 1; fi
rm "$config/fleet.toml"

opens() { [ "$(wc -l <"$t/opened")" -eq "$1" ] || { echo "setup-e2e: the browser did not run $1 times" >&2; exit 1; }; }

start=$(date +%s)
# A browser that fails: the run is good, gives the command and claims nothing.
: >"$t/no-browser"
show --port "$port" --agreed work-without-asking
rm "$t/no-browser"
exits 0
grep -q '"work-without-asking"' "$data/setup-record.json"
grep -q '"coordinator_up"' "$data/setup-record.json"
echo "setup-e2e: first run took $(($(date +%s) - start)) s"
for line in "started the herdr server" "started the hub" "started the host" "connected o/r" \
  "the coordinator is up" "run \`agent-fleet ui\` in your own terminal" "$talk"; do
  said "$line"
done
# What the fleet cleans up by itself is said before anything starts (#2957).
cleans="The fleet cleans up your project by itself"
said "$cleans"
awk -v c="$cleans" 'index($0, c) { said = 1 } /✓ started/ { exit !said }' "$t/out" ||
  { echo "setup-e2e: started before it said what is cleaned up" >&2; exit 1; }
opens 0
if grep -qF "I opened the board" "$t/out"; then echo "setup-e2e: claimed an open" >&2; exit 1; fi
token=$(cat "$data/token")
if grep -qF "$token" "$t/out"; then echo "setup-e2e: the token was printed" >&2; exit 1; fi

# Every one of the board's First steps is ticked: the coordinator has started the agent.
ticked() {
  printf 'header = "Authorization: Bearer %s"\n' "$token" |
    curl -sf -K - "http://127.0.0.1:$port/state" |
    python3 -c 'import json, sys
f = json.load(sys.stdin).get("first_steps", {})
sys.exit(not (f.get("machine") and f.get("repository") and f.get("coordinator") and f.get("agent")))'
}
for _ in $(seq 120); do ticked && break; sleep 1; done
ticked || { cat "$t/home/coordinator.log" >&2; echo "setup-e2e: the first steps are not ticked" >&2; exit 1; }
echo "setup-e2e: every first step ticked $(($(date +%s) - start)) s after setup began"

panes() { run herdr pane list | grep -o '"pane_id"' | wc -l; }
before=$(panes)
if grep -qF "The coordinator is in herdr" "$t/out"; then echo "setup-e2e: offered a chat with no T3 Code" >&2; exit 1; fi
# T3 Code installed, and not open (#2227): a good run ends by saying how to move into a chat.
mkdir -p "$t/home/.local/bin"
printf '#!/bin/sh\nexit 0\n' >"$t/home/.local/bin/t3"
chmod +x "$t/home/.local/bin/t3"
# Over ssh the browser here is not the person's: it does not run.
(cd "$t/repo" && run env SSH_CONNECTION="198.51.100.4 5000 203.0.113.7 22" agent-fleet setup </dev/null) >"$t/out" 2>&1
said "in your own terminal"
said "$talk"
said "The coordinator is in herdr. For a chat in T3 Code"
[ "$(grep -cF "agent-fleet coordinator move --to t3code" "$t/out")" -eq 1 ] ||
  { echo "setup-e2e: the move is not said once" >&2; exit 1; }
rm "$t/home/.local/bin/t3"
opens 0
show
exits 0
said "kept the settings"
if grep -qF "$cleans" "$t/out"; then echo "setup-e2e: a fleet that runs was told of the cleanup" >&2; exit 1; fi
said "the hub answers"
said "the coordinator is up"
if grep -qF "✓ started" "$t/out"; then echo "setup-e2e: a second run started something" >&2; exit 1; fi
# The browser works now: the board opens, signed in, and only this once.
said "I opened the board in your browser"
said "$talk"
opens 1
grep -qE "http://127.0.0.1:$port/#(token|code)=" "$t/opened"
if grep -qF "$(cat "$data/token")" "$t/out"; then echo "setup-e2e: the token was printed" >&2; exit 1; fi
show
exits 0
said "setup opened it in your browser before"
said "$talk"
opens 1
[ "$(panes)" -eq "$before" ]

# The last test (#2151), with the yes: a task, an agent, one card. The person's checkout is as it
# was, its uncommitted and staged files too, and the agent's worktree and branch are gone.
echo changed >"$t/repo/uncommitted"
echo added >"$t/repo/staged"
run git -C "$t/repo" add staged
theirs() {
  run git -C "$t/repo" status --porcelain
  run git -C "$t/repo" rev-parse HEAD
  run git -C "$t/repo" branch --show-current
  run git -C "$t/repo" ls-files -s
  run git -C "$t/repo" for-each-ref refs/heads
  cat "$t/repo/uncommitted" "$t/repo/staged"
}
theirs >"$t/before"
tested=$(date +%s)
# A run that is cut off in the middle of the test, as an AI program may end a long command.
run sh -c 'cd "$1" && echo $$ >"$2" && exec agent-fleet setup --agreed test-task' sh \
  "$t/repo" "$t/cut.pid" >"$t/out" 2>&1 </dev/null &
cut=$!
for _ in $(seq 600); do grep -q "Now the test" "$t/out" && break; sleep 0.1; done
said "Now the test"
kill "$(cat "$t/cut.pid")"
wait "$cut" || true
if grep -q '"proof"' "$data/setup-record.json"; then
  echo "setup-e2e: the cut run ended its test" >&2; exit 1
fi
show --test
exits 0
echo "setup-e2e: the last test took $(($(date +%s) - tested)) s"
# From the agent's answer until the coordinator was rung with it; the digest's window is 300 s.
waited=$(($(cat "$t/home/heard") - $(cat "$t/home/answered")))
echo "setup-e2e: the coordinator heard the answer after $waited s"
[ "$waited" -lt 120 ] || { echo "setup-e2e: the answer waited for the digest" >&2; exit 1; }
for line in "The coordinator started an agent for it" "The agent answered" \
  "The answer is in your Inbox" "the test's agent is retired"; do said "$line"; done
grep -q '"proven"' "$data/setup-record.json"
tries=$(printf 'header = "Authorization: Bearer %s"\n' "$token" |
  curl -sf -K - "http://127.0.0.1:$port/state" |
  python3 -c 'import json, sys
work = json.load(sys.stdin).get("given_work", {})
print(sum("/chat/setuptest" in (w.get("chat") or "") for w in work.values()))')
[ "$tries" -eq 1 ] || { echo "setup-e2e: $tries tasks for one test" >&2; exit 1; }
theirs >"$t/after"
diff "$t/before" "$t/after" || { echo "setup-e2e: the test changed the checkout" >&2; exit 1; }
if run git -C "$t/repo" worktree list | grep -q reader; then
  echo "setup-e2e: the test's worktree stayed" >&2; exit 1
fi
show --test
exits 0
said "the fleet passed its test on"
run git -C "$t/repo" reset -q
rm "$t/repo/uncommitted" "$t/repo/staged"

# The skill for the person's own chats (#2192), on trial: a normal setup says nothing of it, and
# its own command writes it where Claude Code reads it, and takes away only it.
skill="$t/home/.claude/skills/fleet/SKILL.md"
if grep -qiF "chat-skill" "$t/out"; then echo "setup-e2e: a normal setup offers the skill" >&2; exit 1; fi
[ ! -e "$skill" ]
show --chat-skill
exits 0
said "on trial"
grep -q '^name: fleet$' "$skill"
grep -q '"chat-skill"' "$data/setup-record.json"
show --chat-skill --remove
exits 0
[ ! -e "$skill" ]
[ "$(panes)" -eq "$before" ]
show --chat-skill
exits 0

show --check
exits 0
said "Nothing to fix."

# A second fleet beside the first (#2180). Told to share its session, where only one agent can be
# `coordinator`, it stops before it starts anything.
port2=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
show --instance garden --session default --port "$port2"
exits 1
said "holds the coordinator of the fleet \`default\`"
said "agent-fleet --instance garden setup --session garden"
[ "$(panes)" -eq "$before" ]
[ ! -e "$data/instances/garden/token" ]

# With no `--session` it gets a session of its own name, its board opens too, and every command
# it is told names it.
show --instance garden --port "$port2" --agreed work-without-asking
exits 0
said "(agent:"
said "/garden/coordinator)"
said "I opened the board in your browser"
said "agent-fleet --instance garden setup --remove"
if grep -qE '`agent-fleet (ui|setup)' "$t/out"; then echo "setup-e2e: a command without the fleet" >&2; exit 1; fi
opens 2
grep -qE "http://127.0.0.1:$port2/#(token|code)=" "$t/opened"
if grep -qF "$(cat "$data/instances/garden/token")" "$t/out"; then echo "setup-e2e: the token was printed" >&2; exit 1; fi
[ "$(panes)" -eq "$before" ]

# Taking the second away leaves the first running.
take_away() {
  own=$(run herdr workspace create --label mine --no-focus)
  own_ws=$(echo "$own" | grep -o '"workspace_id":"[^"]*"' | head -1 | cut -d'"' -f4)
  own_pane=$(echo "$own" | grep -o '"pane_id":"[^"]*"' | head -1 | cut -d'"' -f4)
  run herdr pane run "$own_pane" "agent-fleet --instance $1 setup --remove" >/dev/null
  run herdr pane wait-output "$own_pane" --match "(yes/no)" --timeout 30000 >/dev/null
  run herdr pane run "$own_pane" yes >/dev/null
  run herdr pane wait-output "$own_pane" --match "every worktree" --timeout 60000 >/dev/null
  run herdr pane read "$own_pane" --source recent-unwrapped --lines 200 >"$t/out"
  said "closed the hub's pane"
  # Nothing here took a pane over, so each still holds what setup started, and goes.
  if grep -qF "left pane" "$t/out"; then
    cat "$t/out"; echo "setup-e2e: --remove of $1 left a pane" >&2; exit 1
  fi
  run herdr workspace close "$own_ws" >/dev/null
}
take_away garden

# A fleet with a coordinator up and no record, as one built by hand: it stays in its session.
port4=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
show --instance shed --session walk --port "$port4" --agreed work-without-asking
exits 0
opens 3
mv "$data/instances/shed/setup.json" "$t/shed-setup.json"
all=$(panes)
show --instance shed
exits 0
said "/walk/coordinator)"
[ "$(panes)" -eq "$all" ]
mv "$t/shed-setup.json" "$data/instances/shed/setup.json"
take_away shed
show --check
exits 0
said "Nothing to fix."
[ "$(panes)" -eq "$before" ]

# A person at a terminal is given the time to stop after the lines (#2957), whether they gave
# everything or, as README has it, are asked for the repository before them. Who says yes to a
# merge is asked there, so that question is the time to stop. Ctrl-C there leaves nothing, and the
# next run is as the first; Enter takes "ask" and goes on.
port5=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
theirs=$(run herdr workspace create --label theirs --no-focus)
theirs_ws=$(echo "$theirs" | grep -o '"workspace_id":"[^"]*"' | head -1 | cut -d'"' -f4)
theirs_pane=$(echo "$theirs" | grep -o '"pane_id":"[^"]*"' | head -1 | cut -d'"' -f4)
by_person="agent-fleet --instance lane setup --session lane --port $port5 --repo o/r --checkout $t/repo --program claude"
run herdr pane run "$theirs_pane" "$by_person" >/dev/null
run herdr pane wait-output "$theirs_pane" --match "Your choice" --timeout 30000 >/dev/null
run herdr pane read "$theirs_pane" | tee "$t/out"
# The end of the lines: the pane may be too low for all of them.
said "All the rules:"
run herdr pane send-keys "$theirs_pane" ctrl+c >/dev/null
nothing_yet() {
  sleep 2
  for left in "$data/instances/lane" "$config/instances/lane"; do
    [ ! -e "$left" ] || { echo "setup-e2e: $1: there is $left" >&2; exit 1; }
  done
  if curl -s -o /dev/null -m 2 "http://127.0.0.1:$port5/"; then
    echo "setup-e2e: $1: a hub runs" >&2; exit 1
  fi
}
nothing_yet "after Ctrl-C"
# `--program`: a machine with more programs than the stand-in is asked for that one first.
run herdr pane run "$theirs_pane" \
  "clear; cd $t/repo && agent-fleet --instance lane setup --session lane --port $port5 --program claude" >/dev/null
run herdr pane wait-output "$theirs_pane" --match "Which repository" --timeout 30000 >/dev/null
run herdr pane send-keys "$theirs_pane" enter >/dev/null
run herdr pane wait-output "$theirs_pane" --match "Your choice" --timeout 30000 >/dev/null
nothing_yet "at the question after the lines"
run herdr pane send-keys "$theirs_pane" enter >/dev/null
run herdr pane wait-output "$theirs_pane" --match "the coordinator is up" --timeout 180000 >/dev/null
grep -qx 'mode = "ask"' "$config/instances/lane/fleet.toml" ||
  { echo "setup-e2e: Enter at the merge question did not write ask" >&2; exit 1; }
for _ in $(seq 60); do [ "$(wc -l <"$t/opened")" -eq 4 ] && break; sleep 1; done
opens 4
run herdr pane wait-output "$theirs_pane" --match "$talk" --timeout 30000 >/dev/null
# Over ssh, with no browser to open, a person gets the ways to the board, and the same line.
run herdr pane run "$theirs_pane" "clear; env -u BROWSER SSH_CONNECTION='198.51.100.4 5000 203.0.113.7 22' \
agent-fleet --instance lane setup --program claude" >/dev/null
run herdr pane wait-output "$theirs_pane" --match "ssh -" --timeout 60000 >/dev/null
# The line below the ways, not the last run's. The pane holds the token: nothing of it is shown.
below() {
  run herdr pane read "$theirs_pane" |
    awk -v t="$talk" '/ssh -/ { ways = 1 } ways && index($0, t) { ok = 1 } END { exit !ok }'
}
for _ in $(seq 60); do below && break; sleep 0.5; done
below || { echo "setup-e2e: over ssh no \"$talk\"" >&2; exit 1; }
opens 4
take_away lane
run herdr workspace close "$theirs_ws" >/dev/null
[ "$(panes)" -eq "$before" ]

# A session where an agent no fleet knows has the name: the start fails, and the reason is in
# plain words, without herdr's JSON and without a window to look at.
env -i HOME="$t/home" PATH="$t/bin:/usr/bin:/bin" SHELL=/bin/sh TERM=xterm \
  herdr --session spare server >/dev/null 2>&1 &
for _ in $(seq 50); do run herdr --session spare pane list >/dev/null 2>&1 && break; sleep 0.2; done
by_hand=$(run herdr --session spare workspace create --label hand --no-focus |
  grep -o '"pane_id":"[^"]*"' | head -1 | cut -d'"' -f4)
run herdr --session spare pane run "$by_hand" claude >/dev/null
for _ in $(seq 100); do
  run herdr --session spare agent rename "$by_hand" coordinator >/dev/null 2>&1 && break
  sleep 0.2
done
port3=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
show --instance tea --session spare --port "$port3" --agreed work-without-asking
exits 1
said "the coordinator could not be started: another agent in the herdr session \`spare\` already has the name"
if grep -qE 'agent_name_taken|has not taken its role' "$t/out"; then echo "setup-e2e: the reason is not in plain words" >&2; exit 1; fi

# The agent the coordinator started runs: it is named and nothing goes.
show --remove
exits 1
said "The fleet runs agents, so nothing was taken away"
said "s-first-agent"
[ "$(panes)" -eq "$before" ]

# The host's processes, by their command line: it runs this test's own `agent-fleet`. Not by
# their folder, which nothing can read: the host is not dumpable.
hosts() {
  ps -A -ww -o pid=,args= | awk -v f="$t/bin/agent-fleet" '$2 == f && $3 == "host" { print $1 }'
}
# Waits until the hub's port refuses and each process given has ended, and says which did not.
# `agent-fleet ps` cannot tell: with the hub gone it answers from the replica and succeeds.
await_gone() {
  until_at=$(($(date +%s) + ${SETUP_E2E_GONE_SECONDS:-30}))
  while :; do
    rc=0
    curl -s -o /dev/null -m 2 "http://127.0.0.1:$port/" || rc=$?
    alive=
    for p in "$@"; do
      if kill -0 "$p" 2>/dev/null; then alive="$alive $p"; fi
    done
    if [ "$rc" -eq 7 ] && [ -z "$alive" ]; then return 0; fi
    if [ "$(date +%s)" -ge "$until_at" ]; then
      [ "$rc" -eq 7 ] || echo "setup-e2e: the hub's port $port still does not refuse (curl exit $rc)" >&2
      [ -z "$alive" ] || echo "setup-e2e: the old host still runs:$alive" >&2
      return 1
    fi
    sleep 0.2
  done
}

# A restart of the machine: the server and all in it are gone. One command brings the fleet back.
old=$(hosts)
[ -n "$old" ] || { echo "setup-e2e: no host process found before the restart" >&2; exit 1; }
run herdr server stop >/dev/null
# shellcheck disable=SC2086
await_gone $old
show
exits 0
for line in "started the herdr server" "started the hub" "started the host" "the coordinator is up"; do
  said "$line"
done
# The host is proved gone: its lock is free and it reported as this build. So no wait (#2477).
if grep -qF "for its next report" "$t/out"; then echo "setup-e2e: waited for a host that is gone" >&2; exit 1; fi
# herdr brings its panes back: they are taken again, and none is added.
[ "$(panes)" -eq "$before" ]

# The coordinator runs and there is no terminal to say yes in: nothing goes.
show --remove
exits 1
said "nothing was taken away"
# It names the coordinator it would close, with what herdr calls its workspace.
said "in workspace \`coordinator\`"
said "setup started it"
[ "$(panes)" -eq "$before" ]

# A person's own pane is a terminal: there the yes can be typed. The agent is down since the
# restart, and its worktree's workspace still stands under the coordinator's.
mine=$(run herdr workspace create --label mine --no-focus)
ws=$(echo "$mine" | grep -o '"workspace_id":"[^"]*"' | head -1 | cut -d'"' -f4)
pane=$(echo "$mine" | grep -o '"pane_id":"[^"]*"' | head -1 | cut -d'"' -f4)
run herdr pane run "$pane" "agent-fleet setup --remove" >/dev/null
run herdr pane wait-output "$pane" --match "(yes/no)" --timeout 30000 >/dev/null
run herdr pane run "$pane" yes >/dev/null
run herdr pane wait-output "$pane" --match "run this again" --timeout 60000 >/dev/null
run herdr pane read "$pane" | tee "$t/out"
said "so it stays"
left=$(run herdr pane list | python3 -c 'import json, sys
print(*{p["workspace_id"] for p in json.load(sys.stdin)["result"]["panes"] if "/worktrees/" in p["cwd"]})')
[ -n "$left" ]
for w in $left; do run herdr workspace close "$w" >/dev/null; done
run herdr pane run "$pane" "clear; agent-fleet setup --remove" >/dev/null
run herdr pane wait-output "$pane" --match "(yes/no)" --timeout 30000 >/dev/null
# While the question waits, the host ends and its pane is used for something else.
host=$(python3 -c 'import json, sys
print(next(p["pane"] for p in json.load(open(sys.argv[1]))["panes"] if p["role"] == "host"))' \
  "$data/setup.json")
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
exits 0
said "stopped the herdr server"
[ ! -e "$data/setup.json" ]
# The last `--remove` also takes the skill away, unchanged as it is.
[ ! -e "$skill" ]
# Set up again at once: the host that --remove ended reported a moment ago.
run agent-fleet setup </dev/null | tee "$t/out"
said "started the host"
said "the coordinator is up"
run agent-fleet setup --remove </dev/null >/dev/null 2>&1 || :
echo "setup-e2e: ok"
