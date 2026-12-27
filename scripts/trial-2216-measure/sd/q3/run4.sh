here=$(dirname "$0")
x() { docker exec af2216-q3 sh -c "$1"; }
up() {
    docker rm -f af2216-q3 >/dev/null 2>&1
    docker run -d --name af2216-q3 --memory=2g --memory-swap=2g --pids-limit=300 --cpus=2 --cgroupns=private \
        --security-opt writable-cgroups=true --tmpfs /run --tmpfs /run/lock -e container=docker af2216-systemd >/dev/null
    sleep 4
    docker cp "$here" af2216-q3:/opt/q3 >/dev/null; docker cp "$here/../q1" af2216-q3:/opt/q1 >/dev/null; docker cp "$here/../q2" af2216-q3:/opt/q2 >/dev/null
    x 'chmod -R a+rX /opt'
}
echo "== multiplexer in a delegated system unit"
up
x 'timeout 60 systemd-run --uid=t -p Delegate=yes --service-type=forking --unit=afmux tmux -S /tmp/afmux.sock new-session -d -s f 2>&1; sleep 1; echo "  OOMPolicy $(systemctl show afmux -p OOMPolicy --value)"'
docker exec -d af2216-q3 su - t -c 'sh /opt/q3/q4.sh > /tmp/q4.log 2>&1; sleep 1000'
sleep 35; x 'cat /tmp/q4.log; sh /opt/q3/q4state.sh'
for ev in 'systemctl kill --kill-whom=main -s KILL user@1000' 'systemctl start user@1000; sleep 3; systemctl kill --kill-whom=main -s TERM user@1000' 'systemctl start user@1000; sleep 3; timeout 100 systemctl restart user@1000' 'loginctl terminate-user t'; do
    x "$ev" >/dev/null 2>&1; sleep 8; echo " after: $ev"; x 'sh /opt/q3/q4state.sh'
done
docker rm -f af2216-q3 >/dev/null
