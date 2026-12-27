# runs as user t inside the container, from a cgroup outside user@ (like a login session)
export XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
cat /proc/self/cgroup
EAT='x=bytearray(150<<20); x[::4096]=b"1"*len(x[::4096]); import time; time.sleep(2)'
show() { systemctl --user show "$1" -p LoadState -p ActiveState -p Result 2>&1 | tr '\n' ' '; echo; }
echo "--- A: scope, its only process ended for memory"
systemd-run --user --scope --quiet --unit=a1 -p MemoryMax=80M -p MemorySwapMax=0 -p OOMPolicy=continue -- python3 -c "$EAT"; echo "rc=$?"; sleep 1; show a1.scope
echo "--- B: same, OOMPolicy=stop, with a second process"
systemd-run --user --scope --quiet --unit=b1 -p MemoryMax=80M -p MemorySwapMax=0 -p OOMPolicy=stop -- sh -c "python3 -c '$EAT'; sleep 2; echo survived"; echo "rc=$?"; sleep 1; show b1.scope
echo "--- C: scope with continue: child ended, the shell lives"
systemd-run --user --scope --quiet --unit=c1 -p MemoryMax=80M -p MemorySwapMax=0 -p OOMPolicy=continue -- sh -c "python3 -c '$EAT'; echo shell lives; grep oom /sys/fs/cgroup\$(cut -d: -f3 /proc/self/cgroup)/memory.events.local; sleep 1"; sleep 1; show c1.scope
echo "--- D: a slice for each agent holds the limit, a scope in it"
systemd-run --user --scope --quiet --slice=af-d1.slice --unit=d1 -p OOMPolicy=continue -- true
systemctl --user set-property --runtime af-d1.slice MemoryMax=80M MemorySwapMax=0 TasksMax=50; echo "set rc=$?"
systemd-run --user --scope --quiet --slice=af-d1.slice --unit=d2 -p OOMPolicy=continue -- python3 -c "$EAT"; echo "rc=$?"; sleep 3; show d2.scope; show af-d1.slice
SL=/sys/fs/cgroup$(systemctl --user show af-d1.slice -p ControlGroup --value); echo "$SL"; cat $SL/memory.events $SL/memory.events.local | tr '\n' ' '; echo; cat $SL/memory.peak $SL/memory.max $SL/pids.max
echo "--- E: move a running process (outside user@) into a scope"
sleep 30 & P=$!; cat /proc/$P/cgroup
busctl --user call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager StartTransientUnit 'ssa(sv)a(sa(sv))' e1.scope fail 3 PIDs au 1 $P Slice s af-e1.slice OOMPolicy s continue 0; sleep 1; cat /proc/$P/cgroup; kill $P
echo "--- F: TasksMax counts threads"
systemd-run --user --scope --quiet --unit=f1 -p TasksMax=20 -- python3 -c '
import threading,time
n=0
try:
    for i in range(50): threading.Thread(target=time.sleep,args=(1,),daemon=True).start(); n+=1
except RuntimeError as e: print("threads started before refusal:",n)'
echo "--- G: raise oom_score_adj of another own process, then lower it"
sleep 5 & P=$!; echo 800 > /proc/$P/oom_score_adj; echo "raise rc=$?"; echo 500 > /proc/$P/oom_score_adj; echo "lower rc=$? now $(cat /proc/$P/oom_score_adj)"; kill $P
