#!/usr/bin/env bash
# The scratch hub of one CI job: invented agents in a tmux server of its own, the gateway beside
# the hub. `up <work dir>` or `gateway <work dir>` (starts the gateway again).
set -euo pipefail
cmd=$1
work=$2
root=$(cd "$(dirname "$0")/../.." && pwd)
hub=$root/target/debug/agent-fleet
tunnel=$root/proof/1853/tunnel/target/debug
hub_port=17710
gateway_port=17720
export AGENT_FLEET_HOME=$work/fleet AGENT_FLEET_INSTANCE=proof

gateway() {
  nohup "$tunnel/gateway" serve "$work/keys" "127.0.0.1:$gateway_port" "127.0.0.1:$hub_port" \
    "$work/token" >>"$work/gateway.log" 2>&1 &
  echo $! >"$work/gateway.pid"
}
if [ "$cmd" = gateway ]; then
  gateway
  exit
fi

mkdir -p "$work/fleet"
(umask 077 && openssl rand -hex 24 >"$work/token")
[ -f "$work/keys/hub.key" ] || "$tunnel/gateway" keys "$work/keys"
socket=agent-fleet-proof
tmux -L $socket -f /dev/null new-session -d -s demo -x 60 -y 30 'sleep 3600'
nohup "$hub" --token-file "$work/token" hub --listen "127.0.0.1:$hub_port" >"$work/hub.log" 2>&1 &
base=http://127.0.0.1:$hub_port
auth="Authorization: Bearer $(cat "$work/token")"
for _ in $(seq 100); do curl -sf -H "$auth" "$base/board" >/dev/null && break; sleep 0.2; done
host=$(uname -n)
n=0
post() { # kind actor type data
  n=$((n + 1))
  curl -sf -H "$auth" -H 'Content-Type: application/json' "$base/events" -d "{\"id\":\"01ARZ3NDEKTSV4RRFFQ69G5F$(printf %02d $n)\",\"v\":1,\"ts\":\"$(date -u +%Y-%m-%dT%H:%M:%SZ)\",\"actor\":{\"kind\":\"$1\",\"id\":\"$2\"},\"project\":\"demo\",\"type\":\"$3\",\"data\":$4}" >/dev/null
}
for who in coordinator shop-lead; do
  pane=$(tmux -L $socket new-window -d -P -F '#{pane_id}' -t =demo: "$tunnel/claude $work/$who.typed")
  tmux -L $socket set-option -w -t "$pane" @fleet 1
  tmux -L $socket set-option -p -t "$pane" @fleet_name "$who"
  id=agent:$host/demo/$who
  post host "host:$host" agent.up "{\"agent\":\"$id\",\"host\":\"$host\",\"kind\":\"claude\",\"state\":\"idle\",\"pane\":\"$pane\"}"
  level=root-coordinator
  [ "$who" = shop-lead ] && level=domain-lead
  post agent "$id" agent.role "{\"agent\":\"$id\",\"level\":\"$level\"}"
done
gateway
