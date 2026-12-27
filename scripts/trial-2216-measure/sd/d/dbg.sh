export XDG_RUNTIME_DIR=/run/user/1000
. /tmp/env-herdr.sh
sc=$(cut -d: -f3 /proc/$$/cgroup)
echo "scope: ${sc##*/}"
systemctl --user show ${sc##*/} -p OOMPolicy -p TasksMax -p MemoryMax | tr '\n' ' '; echo
echo "memory.oom.group=$(cat /sys/fs/cgroup$sc/memory.oom.group) pids.max=$(cat /sys/fs/cgroup$sc/pids.max)"
echo "slice pids.max=$(cat /sys/fs/cgroup${sc%/*}/pids.max) memory.max=$(cat /sys/fs/cgroup${sc%/*}/memory.max)"
