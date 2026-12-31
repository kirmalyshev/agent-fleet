#!/usr/bin/env bash
# The scratch hubs of one CI job, invented and on loopback. `up|stop|start <a|b> <work dir>`,
# `link <a|b> <work dir>`, `remove <a|b> <work dir> <device>`. PHONE_HOST is how the simulator or
# emulator reaches this machine.
set -euo pipefail
cmd=$1 which=$2 work=$3
hub=$(cd "$(dirname "$0")/../../.." && pwd)/target/debug/agent-fleet
case $which in a) board=17710 phones=17720 ;; b) board=17711 phones=17721 ;; esac
home=$work/$which

# How often this hub has said that it holds its phones' port: another process may answer there.
heard() { grep -cF "listening for phones on 127.0.0.1:$phones" "$work/hub-$which.log" 2>/dev/null || true; }
start() {
  local before board_up=
  before=$(heard)
  env -u AGENT_FLEET_HUB HOME="$home" XDG_DATA_HOME="$home/data" XDG_CONFIG_HOME="$home/config" \
    AGENT_FLEET_CONFIG_DIR="$home/machine" AGENT_FLEET_HOME="$home/fleet" \
    AGENT_FLEET_HERDR=false AGENT_FLEET_ORCA=false \
    nohup "$hub" --token-file "$home/token" --host-name h hub --listen "127.0.0.1:$board" \
    >>"$work/hub-$which.log" 2>&1 &
  echo $! >"$home/pid"
  for _ in $(seq 100); do
    curl -sf -H "Authorization: Bearer $(cat "$home/token")" "http://127.0.0.1:$board/board" >/dev/null && board_up=1
    [ -n "$board_up" ] && [ "$(heard)" -gt "${before:-0}" ] && return
    sleep 0.2
  done
  echo "hub $which did not start, or did not get port $phones for phones" >&2
  return 1
}
post() {
  curl -sf -H "Authorization: Bearer $(cat "$home/token")" -H 'Content-Type: application/json' \
    "http://127.0.0.1:$board$1" -d "$2"
}
case $cmd in
  up)
    mkdir -p "$home/machine"
    (umask 077 && openssl rand -hex 24 >"$home/token")
    printf '[phones]\nlisten = "127.0.0.1:%s"\naddress = "%s:%s"\n' "$phones" "${PHONE_HOST:-127.0.0.1}" "$phones" \
      >"$home/machine/fleet.toml"
    start
    ;;
  start) start ;;
  stop)
    pid=$(cat "$home/pid")
    kill "$pid"
    # Gone, not only told to go: the next look at it must find it away.
    for _ in $(seq 100); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
    ;;
  link) post /phones/pair '{}' | sed -n 's/.*"link":"\([^"]*\)".*/\1/p' ;;
  remove) post /phones/remove "{\"name\":\"$4\"}" ;;
esac
