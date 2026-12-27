# In the container, as root. Each case: the runaway held at 600M, then 30 s of the other's work.
cg() { echo /sys/fs/cgroup$(systemctl show $1 -p ControlGroup --value); }
stat() { grep -E '^(usage|system)_usec' $(cg af-run.slice)/cpu.stat | awk '{print $2}' | tr '\n' ' '; }
rep=0
one() {  # name, the other's slice, properties of the runaway's slice...
    name=$1 quiet=$2; shift 2
    if [ $name != alone ]; then
        systemctl set-property --runtime af-run.slice MemoryMax=600M MemorySwapMax=0 "$@"
        systemd-run -q --slice=af-run.slice --unit=run-$name-$rep -p OOMPolicy=continue sh -c \
            'for i in 1 2 3 4 5 6 7 8; do while :; do python3 -S /opt/cpu/level.py; sleep 0.2; done & done; wait'
        sleep 10; a=$(stat)
    fi
    n=$(timeout 90 systemd-run -q --pipe --wait --slice=$quiet --unit=quiet-$name-$rep python3 -S /opt/cpu/spin.py)
    line="$name: other agent's steps=$n"
    if [ $name != alone ]; then
        line="$line $(echo "$a $(stat)" | awk '{printf "; run slice CPUs=%.2f, of which kernel=%.2f", ($3-$1)/30e6, ($4-$2)/30e6}')"
        line="$line; runaway tasks at end=$(cat $(cg af-run.slice)/pids.current) oom_kill=$(awk '/^oom_kill /{print $2}' $(cg af-run.slice)/memory.events)"
        systemctl stop run-$name-$rep; systemctl stop af-run.slice; systemctl revert af-run.slice >/dev/null 2>&1
    fi
    echo "$line"
}
for rep in 1 2; do
    echo "-- run $rep"
    one alone af-quiet.slice
    one same_group af-run.slice
    one own_group af-quiet.slice
    one weight_20 af-quiet.slice CPUWeight=20
    one quota_50 af-quiet.slice CPUQuota=50%
done
