# On the host: a fresh container for each event.
here=$(dirname "$0")
up() {
    docker rm -f af2216-sd >/dev/null 2>&1
    docker run -d --name af2216-sd --memory=2g --memory-swap=2g --pids-limit=300 --cpus=2 --cgroupns=private \
        --security-opt writable-cgroups=true --tmpfs /run --tmpfs /run/lock -e container=docker af2216-systemd >/dev/null
    sleep 4
    docker cp "$here" af2216-sd:/opt/q1 >/dev/null && docker exec af2216-sd chmod -R a+rX /opt/q1
}
x() { docker exec af2216-sd sh -c "$1"; }
state() { echo " $1"; x 'sh /opt/q1/state.sh'; }
for case in reinstall logout; do
    echo "== $case"
    up
    if [ $case = logout ]; then
        x 'su - t -c "sh /opt/q1/mux.sh"'
        state 'just after logout'
    else
        docker exec -d af2216-sd su - t -c 'sh /opt/q1/mux.sh; sleep 1000'
        sleep 8
        state before
    fi
    case $case in
        kill) x 'systemctl kill --kill-whom=main -s KILL user@1000' ;;
        term) x 'systemctl kill --kill-whom=main -s TERM user@1000' ;;
        restart) x 'timeout 120 systemctl restart user@1000' ;;
        reinstall) x 'apt-get update -qq >/dev/null && apt-get install -y -qq --reinstall systemd libpam-systemd </dev/null 2>&1 > /tmp/apt.log; echo "apt rc=$?"; grep -ciE "Setting up (systemd|libpam-systemd) " /tmp/apt.log; journalctl --no-pager | grep -ci reexecut; systemctl show user@1000 -p MainPID' ;;
        logout) x "grep -E '^ *#? *(KillUserProcesses|UserStopDelaySec)' /etc/systemd/logind.conf /usr/lib/systemd/logind.conf 2>/dev/null" ;;
    esac
    sleep 5; state '5 s after'
    sleep 100; state '105 s after'
done
docker rm -f af2216-sd >/dev/null
