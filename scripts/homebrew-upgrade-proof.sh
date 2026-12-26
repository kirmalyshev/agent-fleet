#!/usr/bin/env bash
# `brew upgrade` from the release before to <version>, with a hub and a host running (#1834):
# both go on to the new version by themselves, no event is refused and no accepted write is lost.
# For a throwaway machine: it installs and upgrades with Homebrew.
set -euo pipefail
new=${1:?usage: homebrew-upgrade-proof.sh <version>}
[ "${CI:-}" = true ] || { echo "for a throwaway machine only: set CI=true there" >&2; exit 2; }

export HOMEBREW_NO_AUTO_UPDATE=1 # or brew takes the tap back to its head before installing
unset HOMEBREW_NO_INSTALL_CLEANUP # as a user has it: a runner sets it, and the old one stays
dir=$HOME/upgrade-proof
export AGENT_FLEET_HOME=$dir/fleet AGENT_FLEET_CONFIG_DIR=$dir/fleet
export AGENT_FLEET_HUB=http://127.0.0.1:7719 AGENT_FLEET_HOST=proofhost
mkdir -p "$dir"
hub='' host='' writer='' at='the start'

end() {
  rc=$?
  [ -z "$writer" ] || touch "$dir/stop"
  if [ "$rc" != 0 ]; then
    echo "::error title=The upgrade to $new failed::Release $new is published and stays so; this job only checks the upgrade, after the release. It failed at: $at."
    for f in hub host writer; do
      echo "--- $f.log"
      tail -30 "$dir/$f.log" 2>/dev/null || true
    done
  fi
  [ -z "$host$hub" ] || kill $host $hub 2>/dev/null || true
  herdr --session proof server stop >/dev/null 2>&1 || true
}
trap end EXIT

fail() {
  at="$at: $1"
  exit 1
}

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

at="starting a hub and a host of $old"
agent-fleet init >"$dir/init.log" 2>&1
herdr --session proof server >"$dir/herdr.log" 2>&1 &
export HERDR_SOCKET_PATH=$HOME/.config/herdr/sessions/proof/herdr.sock HERDR_SESSION=proof
for _ in $(seq 30); do [ -S "$HERDR_SOCKET_PATH" ] && break; sleep 1; done
[ -S "$HERDR_SOCKET_PATH" ] || fail "herdr made no socket"
agent-fleet hub --listen 127.0.0.1:7719 >"$dir/hub.log" 2>&1 &
hub=$!
sleep 3
agent-fleet host --session proof >"$dir/host.log" 2>&1 &
host=$!
sleep 10

at="writing while brew upgrades"
(
  i=0
  while [ ! -e "$dir/stop" ]; do
    i=$((i + 1))
    if agent-fleet task add "task:o/r/n$i" --as agent:proofhost/proof/writer; then echo "ok $i"; else echo "failed $i"; fi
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
# A sealed process shows nobody its file, so each is asked for by what it says: it started the
# new program under the same pid, and `brew` has removed the old one.
hub_again() { [ "$(sed -n '/binary replaced; starting the new one/,$p' "$dir/hub.log" | grep -c 'listening on')" -gt 0 ]; }
host_again() { [ "$(sed -n '/upgraded; restarting/,$p' "$dir/host.log" | grep -c ' session=proof ')" -gt 0 ]; }
reported() { agent-fleet state --json | jq -r '.hosts.proofhost.commit // empty'; }
for _ in $(seq 60); do
  if hub_again && host_again && [ "$(reported)" = "$commit" ]; then break; fi
  sleep 3
done
kill -0 "$hub" 2>/dev/null || fail "the hub (pid $hub) is gone"
kill -0 "$host" 2>/dev/null || fail "the host (pid $host) is gone"
hub_again || fail "the hub did not start the new program"
host_again || fail "the host did not start the new program"
[ "$(reported)" = "$commit" ] || fail "the hub does not have the host's report from $new"
[ ! -e "$(brew --cellar)/agent-fleet/$old" ] || fail "$old is still installed"

at="nothing refused and nothing lost"
sleep 5
touch "$dir/stop"
wait "$writer"
if grep -hE 'newer than|the hub (has )?refused' "$dir/hub.log" "$dir/host.log"; then
  fail "an event was refused or not read"
fi
agent-fleet state --json >"$dir/state.json"
[ "$(jq '.unknown // 0' "$dir/state.json")" = 0 ] || fail "the hub skips events it cannot read"
sed -n 's|^ok |task:o/r/n|p' "$dir/writer.log" | sort >"$dir/accepted"
jq -r '.tasks | keys[]' "$dir/state.json" | sort >"$dir/kept"
lost=$(comm -23 "$dir/accepted" "$dir/kept")
[ -z "$lost" ] || fail "accepted and gone: $lost"
accepted=$(wc -l <"$dir/accepted")
[ "$accepted" -gt "$upgraded" ] || fail "no write was accepted after the upgrade"
grep -B3 '^failed ' "$dir/writer.log" || true # what a person saw of each
echo "$old to $new with hub and host running: $accepted writes accepted, all there; $(grep -c '^failed ' "$dir/writer.log" || true) failed during the upgrade"
