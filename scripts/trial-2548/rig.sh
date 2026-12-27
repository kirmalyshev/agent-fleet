#!/bin/sh
# On the computer itself. AF_BIN and HERDR_BIN name the two programs to try.
#   rig.sh build | up [kind] [kill] [hours] | case <nn> [kind] [kill] | sh | down
# kind: system (default), user, middle. kill: herdr's KillMode, process (default) or mixed.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
N=${RIG_NAME:-af2548}
up() {
    kind=${1:-system} kill=${2:-process} hours=${3:-3}
    : "${AF_BIN:?}" "${HERDR_BIN:?}"
    docker run -d ${RIG_KEEP---rm} --name "$N" --hostname rig --memory=8g --memory-swap=8g --pids-limit=2000 --cpus=2 \
        --cgroupns=private --security-opt writable-cgroups=true --tmpfs /run --tmpfs /run/lock \
        -e container=docker af2548 >/dev/null
    wait_boot
    # It ends by itself, whatever happens to the script that started it.
    docker exec "$N" systemd-run --quiet --on-active="${hours}h" systemctl halt
    docker cp "$here/in" "$N:/opt/rig"
    docker cp "$AF_BIN" "$N:/opt/rig/agent-fleet"
    docker cp -L "$HERDR_BIN" "$N:/opt/rig/herdr"
    docker exec -e AGENTS="${AGENTS:-10}" -e RIG_SESSION="${RIG_SESSION:-fleet}" "$N" sh /opt/rig/setup.sh "$kind" "$kill"
}
wait_boot() {
    i=0
    until docker exec "$N" systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'; do
        i=$((i + 1)); [ $i -lt 100 ] || { echo "no boot" >&2; exit 1; }; sleep 0.2
    done
}
case ${1:-} in
build) docker build -q -t af2548 "$here" ;;
up) shift; up "$@" ;;
case)
    n=$2; kind=${3:-system}; kill=${4:-process}
    f=$(ls "$here"/cases/"$n"-*.sh)
    docker rm -f "$N" >/dev/null 2>&1 || :
    # A case may say what its fleet is to be: `# env: NAME=value`.
    for e in $(sed -n 's/^# env: //p' "$f"); do export "${e?}"; done
    up "$kind" "$kill" 1
    rc=0
    # Run from outside: a case may restart the container.
    N=$N KIND=$kind KILL=$kill RIG=$here timeout "${CASE_TIME:-2400}" sh "$f" || rc=$?
    docker rm -f "$N" >/dev/null 2>&1 || :
    echo "case $n $kind $kill: rc=$rc" ;;
sh) docker exec -it "$N" bash ;;
down) docker rm -f "$N" ;;
*) sed -n 2,4p "$0" >&2; exit 2 ;;
esac
