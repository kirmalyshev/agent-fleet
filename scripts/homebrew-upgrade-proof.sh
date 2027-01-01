#!/usr/bin/env bash
# `brew upgrade` from the release before to <version>, with a fleet that `setup` started (#1834):
# hub and host go on to the new version by themselves, the coordinator stays up, no event is
# refused and no accepted write is lost. A stand-in is the agent program, another `gh`.
# For a throwaway machine: it installs and upgrades with Homebrew.
set -euo pipefail
new=${1:?usage: homebrew-upgrade-proof.sh <version>}
[ "${CI:-}" = true ] || { echo "for a throwaway machine only: set CI=true there" >&2; exit 2; }

export HOMEBREW_NO_AUTO_UPDATE=1 # or brew takes the tap back to its head before installing
unset HOMEBREW_NO_INSTALL_CLEANUP # as a user has it: a runner sets it, and the old one stays
# Short: a herdr socket's path has a limit.
dir=$(mktemp -d /tmp/up.XXXXXX)
dir=$(cd "$dir" && pwd -P) # a Mac's /tmp is a link
mkdir -p "$dir/bin" "$dir/home"
writer='' at='the start'

cat >"$dir/bin/gh" <<'GH'
#!/bin/sh
case "$1 $2" in "auth status") exit 0 ;; esac
echo '[]'
GH
# Takes the coordinator's role on its first message, then stays at its prompt.
cat >"$dir/bin/claude" <<'CLAUDE'
#!/bin/sh
case "$*" in
  "auth status") echo '{"loggedIn": true}'; exit 0 ;;
  --version) echo "1.0.0 (stand-in)"; exit 0 ;;
esac
case "$*" in *"agent-fleet role me root-coordinator"*)
  (for i in $(seq 1 30); do agent-fleet role me root-coordinator && break; sleep 2; done) >>"$HOME/coordinator.log" 2>&1 & ;;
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
stty -echo -icanon
box ''
briefed "$message" || head -c 1 >/dev/null
box '✻ Working…'
# Not `exec`: the multiplexer knows the agent by this process's name.
cat >/dev/null
sleep 3600
CLAUDE
chmod +x "$dir/bin/gh" "$dir/bin/claude"

# The fleet's own HOME: nothing of the caller's.
run() {
  env -i HOME="$dir/home" PATH="$dir/bin:$(dirname "$brew"):/usr/bin:/bin:/usr/sbin:/sbin" \
    SHELL=/bin/sh TERM=xterm AGENT_FLEET_HOST=proofhost "$@"
}
panes() {
  for p in $(run herdr pane list 2>/dev/null | grep -o '"pane_id":"[^"]*"' | cut -d'"' -f4); do
    echo "--- pane $p"
    run herdr pane read "$p" 2>/dev/null || true
  done
}

end() {
  rc=$?
  [ -z "$writer" ] || touch "$dir/stop"
  if [ "$rc" != 0 ]; then
    echo "::error title=The upgrade to $new failed::Release $new is published and stays so; this job only checks the upgrade, after the release. It failed at: $at."
    panes | tail -60
    tail -30 "$dir/writer.log" 2>/dev/null || true
  fi
  run herdr server stop >/dev/null 2>&1 || true
}
trap end EXIT

fail() {
  at="$at: $1"
  exit 1
}

brew=$(command -v brew)
at='finding the release before in the tap'
brew tap kirmalyshev/tap >/dev/null
tap=$(brew --repository kirmalyshev/tap)
head=$(git -C "$tap" rev-parse HEAD)
old='' before=''
for commit in $(git -C "$tap" log --format=%H -- Formula/agent-fleet.rb); do
  v=$(git -C "$tap" show "$commit:Formula/agent-fleet.rb" |
    sed -n 's|.*/releases/download/v\{0,1\}\([^/]*\)/.*|\1|p' | sed -n 1p)
  [ -n "$v" ] || fail "no version in the tap's formula at $commit"
  if [ "$v" != "$new" ]; then
    old=$v before=$commit
    break
  fi
done
if [ -z "$old" ]; then
  echo "::notice::the tap has no release before $new: there is no upgrade to check"
  exit 0
fi

at="installing $old from the tap's history"
brew uninstall agent-fleet >/dev/null 2>&1 || true
git -C "$tap" checkout -q "$before"
brew install kirmalyshev/tap/agent-fleet
git -C "$tap" checkout -q "$head"
agent-fleet --version | grep -qF "agent-fleet $old " || fail "installed $(agent-fleet --version)"

at="setting up a fleet with $old"
git init -q "$dir/repo"
git -C "$dir/repo" -c user.name=a -c user.email=a@example.invalid commit -q --allow-empty -m one
git -C "$dir/repo" remote add origin https://github.com/o/r.git
# The person's yes to claude about this folder, as claude writes it down: without it `setup` stops
# for the person (#2495).
printf '{"hasCompletedOnboarding":true,"projects":{"%s":{"hasTrustDialogAccepted":true}}}' "$dir/repo" >"$dir/home/.claude.json"
run agent-fleet setup --repo o/r --checkout "$dir/repo" --program claude --port 7719 --agreed work-without-asking
hub=$(pgrep -f 'agent-fleet hub --listen 127.0.0.1:7719')
host=$(pgrep -f 'agent-fleet host --session default')
coordinator_up() { run agent-fleet setup --check 2>/dev/null | grep -q 'the coordinator is up'; }
coordinator_up || fail "setup left no coordinator"

at="writing while brew upgrades"
(
  i=0
  while [ ! -e "$dir/stop" ]; do
    i=$((i + 1))
    if run agent-fleet task add "task:o/r/n$i" --as agent:proofhost/default/writer; then echo "ok $i"; else echo "failed $i"; fi
    sleep 1
  done
) >"$dir/writer.log" 2>&1 &
writer=$!
sleep 10
grep -q '^ok ' "$dir/writer.log" || fail "no write was accepted before the upgrade"

at="brew upgrade from $old to $new"
brew upgrade kirmalyshev/tap/agent-fleet
upgraded=$(grep -c '^ok ' "$dir/writer.log")
agent-fleet --version | grep -qF "agent-fleet $new " || fail "installed $(agent-fleet --version)"
commit=$(agent-fleet --version | awk '{print $3}')

at="hub and host going on to $new"
# Each starts the new program under its own pid, by the path that stays across upgrades; `brew` has
# removed the old one. A sealed process shows nobody its file, so its command line is asked.
again() { ps -o args= -p "$1" 2>/dev/null | grep -q '/opt/agent-fleet/bin/agent-fleet '; }
reported() { run agent-fleet state --json | jq -r '.hosts.proofhost.commit // empty'; }
for _ in $(seq 60); do
  if again "$hub" && again "$host" && [ "$(reported)" = "$commit" ]; then break; fi
  sleep 3
done
again "$hub" || fail "the hub (pid $hub) did not start the new program"
again "$host" || fail "the host (pid $host) did not start the new program"
[ "$(reported)" = "$commit" ] || fail "the hub does not have the host's report from $new"
[ ! -e "$(brew --cellar)/agent-fleet/$old" ] || fail "$old is still installed"
coordinator_up || fail "the coordinator is not up after the upgrade"

at="nothing refused and nothing lost"
sleep 5
touch "$dir/stop"
wait "$writer"
if panes | grep -E 'newer than|the hub (has )?refused'; then
  fail "an event was refused or not read"
fi
run agent-fleet state --json >"$dir/state.json"
[ "$(jq '.unknown // 0' "$dir/state.json")" = 0 ] || fail "the hub skips events it cannot read"
sed -n 's|^ok |task:o/r/n|p' "$dir/writer.log" | sort >"$dir/accepted"
jq -r '.tasks | keys[]' "$dir/state.json" | sort >"$dir/kept"
lost=$(comm -23 "$dir/accepted" "$dir/kept")
[ -z "$lost" ] || fail "accepted and gone: $lost"
accepted=$(wc -l <"$dir/accepted")
[ "$accepted" -gt "$upgraded" ] || fail "no write was accepted after the upgrade"
grep -B3 '^failed ' "$dir/writer.log" || true # what a person saw of each
echo "$old to $new with hub and host running: $accepted writes accepted, all there; $(grep -c '^failed ' "$dir/writer.log" || true) failed during the upgrade"
