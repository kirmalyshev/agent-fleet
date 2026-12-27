#!/bin/sh
# The cases that restart, on a real boot. AF_BIN and HERDR_BIN as for rig.sh.
#   vm.sh up [kind] [kill] | case <nn> [kind] [kill] | down
set -eu
here=$(cd "$(dirname "$0")" && pwd)
N=af2548-vm
up() {
    kind=${1:-system} kill=${2:-process}
    : "${AF_BIN:?}" "${HERDR_BIN:?}"
    docker build -q -t af2548-vm "$here/vm" >/dev/null
    # `sleep` is the container's first process: after three hours it ends, and the VM with it.
    docker run -d --rm --name $N --memory=8g --memory-swap=8g --pids-limit=2000 --cpus=2 \
        --device /dev/kvm -v af2548-vmcache:/cache af2548-vm sleep 3h >/dev/null
    docker cp "$here/in" $N:/opt/rig
    docker cp "$AF_BIN" $N:/opt/rig/agent-fleet
    docker cp -L "$HERDR_BIN" $N:/opt/rig/herdr
    docker cp "$here/vm/boot.sh" $N:/opt/boot.sh
    docker exec -e AGENTS="${AGENTS:-10}" -e RIG_SESSION="${RIG_SESSION:-fleet}" $N sh /opt/boot.sh "$kind" "$kill"
}
down() { docker rm -f $N >/dev/null 2>&1 || :; docker volume rm af2548-vmcache >/dev/null 2>&1 || :; }
case ${1:-} in
up) shift; up "$@" ;;
case)
    n=$2; kind=${3:-system}; kill=${4:-process}
    f=$(ls "$here"/cases/"$n"-*.sh)
    docker rm -f $N >/dev/null 2>&1 || :
    for e in $(sed -n 's/^# env: //p' "$f"); do export "${e?}"; done
    up "$kind" "$kill"
    rc=0
    VM=1 N=$N KIND=$kind KILL=$kill RIG=$here timeout "${CASE_TIME:-2400}" sh "$f" || rc=$?
    docker rm -f $N >/dev/null 2>&1 || :
    echo "case $n $kind $kill (vm): rc=$rc" ;;
down) down ;;
*) sed -n 2,3p "$0" >&2; exit 2 ;;
esac
