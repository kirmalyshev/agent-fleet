# As root. An agent stand-in and its commands in one slice held at 600M; beside it 30 s of a
# second agent's work. The runaway is the command: eight chains that never stop asking.
cg() { echo /sys/fs/cgroup$(systemctl show $1 -p ControlGroup --value); }
stat() { grep -E '^(usage|system)_usec' $(cg af-run.slice)/cpu.stat | awk '{print $2}' | tr '\n' ' '; }
one() {  # name, rep, OOMPolicy of the commands' unit, properties of the slice...
    name=$1 rep=$2 policy=$3; shift 3
    if [ $name != alone ]; then
        systemctl set-property --runtime af-run.slice MemoryMax=600M MemorySwapMax=0 "$@"
        systemd-run -q --slice=af-run.slice --unit=agent-$name-$rep sleep 1000
        systemd-run -q --slice=af-run.slice --unit=cmd-$name-$rep -p OOMPolicy=$policy -p RemainAfterExit=yes python3 -S -c '
import subprocess
ps = [subprocess.Popen(["sh", "-c", "while :; do python3 -S /opt/c/level.py; sleep 0.2; done"]) for _ in range(8)]
[p.wait() for p in ps]'
        sleep 10; a=$(stat)
    fi
    n=$(timeout 90 systemd-run -q --pipe --wait --slice=af-quiet.slice --unit=quiet-$name-$rep python3 -S /opt/c/spin.py)
    line="$name: second agent's steps=$n"
    if [ $name != alone ]; then
        line="$line $(echo "$a $(stat)" | awk '{printf "; runaway slice CPUs=%.2f (kernel %.2f)", ($3-$1)/30e6, ($4-$2)/30e6}')"
        line="$line; tasks in slice at end=$(cat $(cg af-run.slice)/pids.current) agent=$(systemctl is-active agent-$name-$rep) commands=$(systemctl show cmd-$name-$rep -p Result --value) oom_kill=$(awk '/^oom_kill /{print $2}' $(cg af-run.slice)/memory.events)"
        systemctl stop cmd-$name-$rep agent-$name-$rep; systemctl reset-failed; systemctl stop af-run.slice; systemctl revert af-run.slice >/dev/null 2>&1
    fi
    echo "$line"
}
for rep in 1 2; do
    echo "-- run $rep"
    one alone $rep continue
    one no_setting $rep continue
    one quota_quarter $rep continue CPUQuota=50%
    one quota_half $rep continue CPUQuota=100%
    one oom_group $rep kill
done
