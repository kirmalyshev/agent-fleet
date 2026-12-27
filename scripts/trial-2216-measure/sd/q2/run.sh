here=$(dirname "$0")
x() { docker exec af2216-q2 sh -c "$1"; }
for run in 1 2 3 4 5; do
    docker rm -f af2216-q2 >/dev/null 2>&1
    docker run -d --name af2216-q2 --memory=2g --memory-swap=2g --pids-limit=300 --cpus=2 --cgroupns=private \
        --security-opt writable-cgroups=true --tmpfs /run --tmpfs /run/lock -e container=docker af2216-systemd >/dev/null
    sleep 4
    docker cp "$here" af2216-q2:/opt/q2 >/dev/null && x 'chmod -R a+rX /opt/q2'
    docker exec -d af2216-q2 su - t -c 'sh /opt/q2/mux.sh; sleep 1000'
    sleep 3
    before=$(x 'systemctl show user@1000 -p MainPID --value')
    if [ $run = 1 ]; then
        x 'p=$(systemctl show user@1000 -p MainPID --value); echo "  manager adj $(cat /proc/$p/oom_score_adj), tmux adj $(cat /proc/$(pgrep -o tmux)/oom_score_adj), user@ OOMPolicy $(systemctl show user@1000 -p OOMPolicy --value)"
           for s in $(systemctl list-units --type=scope --plain --no-legend "session-*" | cut -d" " -f1); do echo "  $s OOMPolicy $(systemctl show $s -p OOMPolicy --value)"; done'
    fi
    sleep 60
    x "after=\$(systemctl show user@1000 -p MainPID --value)
       m=DEAD; [ \"\$after\" = $before ] && [ $before != 0 ] && m=alive
       echo \"run $run: manager=\$m tmux=\$(pgrep -f 'tmux new-session' | wc -l) quiet=\$(pgrep -f '^python3 -S /opt/q2/agent.py quiet\$' | wc -l) runaway=\$(pgrep -f '^python3 -S /opt/q2/agent.py runaway\$' | wc -l) levels_now=\$(pgrep -f level.py | wc -l) \$(grep -h '^oom_kill ' /sys/fs/cgroup/memory.events)\""
    x 'journalctl --no-pager 2>/dev/null | grep -iE "oom-kill|A process of this unit has been killed|Failed with result|Stopping (User|session)" | sed "s/^.*\]: //" | sort | uniq -c | sort -rn | head -4'
done
docker rm -f af2216-q2 >/dev/null
