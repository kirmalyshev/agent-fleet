export XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
M=1048576
hog='x=bytearray(400<<20); x[::4096]=b"1"*len(x[::4096])'
systemd-run --user --scope --quiet --slice=af-t.slice -- true
systemd-run --user --scope --quiet --slice=af-t.slice -- sleep 60 & sleep 1
d=/sys/fs/cgroup$(systemctl --user show af-t.slice -p ControlGroup --value)
echo "path: $d"
show() { echo "$1: all[$(grep -E '^(oom|oom_kill|oom_group_kill) ' $d/memory.events | tr '\n' ' ')] local[$(grep -E '^(oom|oom_kill|oom_group_kill) ' $d/memory.events.local | tr '\n' ' ')]"; }
run() { systemd-run --user --scope --quiet --slice=af-t.slice -p OOMPolicy=kill -p MemoryMax=$1 -p MemorySwapMax=0 -- python3 -c "$hog" >/dev/null 2>&1; echo "rc=$?"; sleep 1; }
show start
run 200M; show "over the command's cap"
systemctl --user set-property --runtime af-t.slice MemoryMax=200M MemorySwapMax=0
run 1G; show "over the agent's cap, command's higher"
run infinity; show "over the agent's cap, command unlimited"
systemctl --user set-property --runtime af-t.slice MemoryMax=infinity
systemctl --user set-property --runtime af.slice MemoryMax=200M MemorySwapMax=0
run 1G; show "over the cap of all agents"
