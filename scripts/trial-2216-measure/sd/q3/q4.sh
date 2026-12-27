# As user t, from a login session: split the delegated group, move panes, set limits.
g=/sys/fs/cgroup/system.slice/afmux.service
S='tmux -S /tmp/afmux.sock'
echo "  owner of the group: $(stat -c %U $g)  writer's own group: $(cut -d: -f3 /proc/self/cgroup)"
mkdir $g/mux && for p in $(cat $g/cgroup.procs); do echo $p > $g/mux/cgroup.procs; done
echo "+memory +pids" > $g/cgroup.subtree_control
for a in quiet runaway; do
    $S new-window -d -t f -n $a; sleep 1
    mkdir $g/$a && $S display -p -t f:$a '#{pane_pid}' > $g/$a/cgroup.procs && echo "  moved the pane shell of $a without root"
    echo 300M > $g/$a/memory.max; echo 0 > $g/$a/memory.swap.max; echo 40 > $g/$a/pids.max
done
$S send-keys -t f:quiet 'python3 -S /opt/q1/agent.py hup' Enter
$S send-keys -t f:runaway 'python3 -S /opt/q2/level.py 2>/dev/null' Enter
sleep 20
echo "  runaway: $(grep '^oom_kill ' $g/runaway/memory.events) peak $(cat $g/runaway/memory.peak); quiet: $(grep '^oom_kill ' $g/quiet/memory.events)"
