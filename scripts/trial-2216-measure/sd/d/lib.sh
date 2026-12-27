here=$(dirname "$0")
x() { timeout 200 docker exec af2216-d sh -c "$1"; }
up() {
    docker rm -f af2216-d >/dev/null 2>&1
    docker run -d --name af2216-d --memory=2g --memory-swap=2g --pids-limit=600 --cpus=2 --cgroupns=private --security-opt writable-cgroups=true --tmpfs /run --tmpfs /run/lock -e container=docker af2216-systemd >/dev/null; sleep 4
    docker cp "$here/." af2216-d:/opt/d >/dev/null; x 'chmod -R a+rX /opt/d; sh /opt/d/setup.sh'
    docker exec -d af2216-d su - t -c 'sh /opt/d/mux.sh'; sleep 5
}
# Run scenario $1 in pane(s) $2, wait up to $3 s for it, print its log.
sc() {
    x "sh /opt/d/go.sh $1 ${2:-herdr tmux}"
    for a in ${2:-herdr tmux}; do
        i=0; while ! x "grep -q ' done' /tmp/$1-$a.log 2>/dev/null" && [ $i -lt ${3:-60} ]; do sleep 2; i=$((i+2)); done
        echo "  [$1 / $a pane]"; x "grep -v ' done' /tmp/$1-$a.log"
    done
}
