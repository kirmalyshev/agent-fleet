. $(dirname "$0")/lib.sh
up
x "sh /opt/d/go.sh many herdr"; sleep 25; x 'grep -v " done" /tmp/many-herdr.log'
x 'journalctl --no-pager -o cat | grep -E "afc-|af-herdr|oom-kill:|Out of memory|oom_reaper|Killed process|Stopping|Failed with" | cut -c1-200 | head -40'
x 'grep . /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/af.slice/af-herdr.slice/memory.events*'
docker rm -f af2216-d >/dev/null
